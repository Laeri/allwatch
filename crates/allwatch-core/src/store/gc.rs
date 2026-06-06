//! Garbage collection: age-based retention, size-cap eviction, blob GC, VACUUM.
//!
//! A per-file *floor* is always preserved: the newest revision and the newest
//! content (non-deletion) revision, so every known file remains restorable.

use anyhow::Result;
use rusqlite::{Connection, params};

use crate::config::Config;

use super::{Store, blobs, change_sets, meta};

/// Revision ids that must never be evicted: the newest revision and newest
/// content revision per file (so every file stays restorable), plus every
/// revision pinned by a user label (a label is a durable safety net).
const FLOOR: &str = "SELECT MAX(id) FROM revisions GROUP BY file_id \
     UNION SELECT MAX(id) FROM revisions WHERE blob_hash IS NOT NULL GROUP BY file_id \
     UNION SELECT id FROM revisions WHERE change_set_id IN \
        (SELECT id FROM change_sets WHERE pinned = 1)";

const EVICT_CHUNK: i64 = 500;

/// Inputs for a GC run.
#[derive(Debug, Clone, Copy)]
pub struct GcOptions {
    pub now: i64,
    /// Delete revisions older than this many seconds (`None` = unlimited).
    pub retention_secs: Option<i64>,
    /// Total stored-blob byte budget; oldest revisions evicted above this.
    pub max_total_bytes: u64,
    /// Minimum seconds between VACUUMs.
    pub vacuum_every_secs: i64,
}

impl GcOptions {
    /// Derive GC options from the config at time `now`.
    pub fn from_config(cfg: &Config, now: i64) -> Result<Self> {
        let retention_secs = match cfg.storage.retention_days {
            0 => None,
            d => Some(d as i64 * 86_400),
        };
        Ok(Self {
            now,
            retention_secs,
            max_total_bytes: cfg.storage.max_total_bytes()?,
            vacuum_every_secs: cfg.storage.vacuum_every_secs()? as i64,
        })
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct GcStats {
    pub revisions_deleted: usize,
    pub blobs_deleted: usize,
    pub change_sets_deleted: usize,
    pub vacuumed: bool,
    pub size_before: u64,
    pub size_after: u64,
}

/// Delete revisions older than `cutoff`, preserving the per-file floor.
fn delete_old(conn: &Connection, cutoff: i64) -> Result<usize> {
    let sql = format!("DELETE FROM revisions WHERE captured_at < ?1 AND id NOT IN ({FLOOR})");
    Ok(conn.execute(&sql, params![cutoff])?)
}

/// Remove blobs no longer referenced by any revision.
fn gc_blobs(conn: &Connection) -> Result<usize> {
    Ok(conn.execute("DELETE FROM blobs WHERE refcount <= 0", [])?)
}

/// Evict oldest revisions (outside the floor) until stored blob bytes fit the
/// budget. Returns the number of revisions deleted.
fn evict_to_size(conn: &Connection, max_bytes: u64) -> Result<usize> {
    let mut total = 0usize;
    let sql = format!(
        "DELETE FROM revisions WHERE id IN (\
            SELECT id FROM revisions WHERE id NOT IN ({FLOOR}) \
            ORDER BY captured_at ASC, id ASC LIMIT ?1)"
    );
    loop {
        if blobs::total_stored_bytes(conn)? <= max_bytes {
            break;
        }
        let deleted = conn.execute(&sql, params![EVICT_CHUNK])?;
        gc_blobs(conn)?; // so the next size check reflects the freed blobs
        total += deleted;
        if deleted == 0 {
            break; // only floor revisions remain
        }
    }
    Ok(total)
}

/// Run a full GC pass. Deletes run in one transaction; VACUUM (if due) runs after.
pub fn run(store: &mut Store, opts: &GcOptions) -> Result<GcStats> {
    let size_before = meta::db_size_bytes(store.conn())?;

    let (revisions_deleted, blobs_deleted, change_sets_deleted) = store.transaction(|c| {
        let mut revs = 0usize;
        if let Some(secs) = opts.retention_secs {
            if secs > 0 {
                revs += delete_old(c, opts.now - secs)?;
            }
        }
        revs += evict_to_size(c, opts.max_total_bytes)?;
        let blobs = gc_blobs(c)?;
        let change_sets = change_sets::delete_orphans(c)?;
        meta::set_i64(c, meta::LAST_GC_AT, opts.now)?;
        Ok((revs, blobs, change_sets))
    })?;

    let mut vacuumed = false;
    let last_vacuum = meta::get_i64(store.conn(), meta::LAST_VACUUM_AT)?;
    let due = opts.now - last_vacuum >= opts.vacuum_every_secs;
    if revisions_deleted > 0 && due {
        store.conn().execute_batch("VACUUM;")?;
        meta::set_i64(store.conn(), meta::LAST_VACUUM_AT, opts.now)?;
        vacuumed = true;
    }

    let size_after = meta::db_size_bytes(store.conn())?;
    Ok(GcStats {
        revisions_deleted,
        blobs_deleted,
        change_sets_deleted,
        vacuumed,
        size_before,
        size_after,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::revisions::{self, EventKind, NewRevision};
    use crate::store::{files, sources};

    fn rev(file_id: i64, content: &[u8], at: i64) -> NewRevision {
        NewRevision::content(
            file_id,
            blobs::hash(content),
            blobs::compress(content, 9).unwrap(),
            content.len() as u64,
            9,
            at,
            Some(0o644),
            EventKind::Modify,
        )
    }

    fn seed(n: usize) -> (Store, i64) {
        let mut store = Store::open_in_memory().unwrap();
        let fid = store
            .transaction(|c| {
                let sid = sources::upsert(c, "/r", "r", "explicit", true, true, 0)?;
                let fid = files::upsert(c, sid, "a.txt", "/r/a.txt", 0)?;
                for i in 0..n {
                    // distinct content each time -> a new revision + blob
                    let body = format!("content version {i}");
                    revisions::insert(c, &rev(fid, body.as_bytes(), (i as i64) + 1))?;
                }
                Ok(fid)
            })
            .unwrap();
        (store, fid)
    }

    fn never_vacuum(now: i64) -> GcOptions {
        GcOptions {
            now,
            retention_secs: None,
            max_total_bytes: u64::MAX,
            vacuum_every_secs: i64::MAX / 2,
        }
    }

    #[test]
    fn retention_keeps_floor() {
        let (mut store, fid) = seed(3); // revisions at t=1,2,3
        let opts = GcOptions {
            retention_secs: Some(1000),
            ..never_vacuum(10_000) // cutoff = 9000, all 3 are older
        };
        let stats = run(&mut store, &opts).unwrap();
        assert_eq!(stats.revisions_deleted, 2);
        let remaining = revisions::list_for_file(store.conn(), fid).unwrap();
        assert_eq!(remaining.len(), 1);
        let blob_count: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(blob_count, 1, "orphan blobs should be collected");
    }

    #[test]
    fn size_eviction_keeps_floor() {
        let (mut store, fid) = seed(5);
        // Tiny budget forces eviction down to the floor (1 revision).
        let opts = GcOptions {
            max_total_bytes: 1,
            ..never_vacuum(10_000)
        };
        let stats = run(&mut store, &opts).unwrap();
        assert_eq!(stats.revisions_deleted, 4);
        let remaining = revisions::list_for_file(store.conn(), fid).unwrap();
        assert_eq!(remaining.len(), 1);
        // The surviving revision is the newest.
        assert_eq!(remaining[0].captured_at, 5);
        let blob_count: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(blob_count, 1);
    }

    #[test]
    fn nothing_deleted_when_within_limits() {
        let (mut store, fid) = seed(4);
        let stats = run(&mut store, &never_vacuum(10_000)).unwrap();
        assert_eq!(stats.revisions_deleted, 0);
        assert_eq!(
            revisions::list_for_file(store.conn(), fid).unwrap().len(),
            4
        );
    }

    #[test]
    fn refcount_decremented_on_delete() {
        // A blob referenced by two revisions keeps refcount 1 after one is evicted.
        let mut store = Store::open_in_memory().unwrap();
        let fid = store
            .transaction(|c| {
                let sid = sources::upsert(c, "/r", "r", "explicit", true, true, 0)?;
                let fid = files::upsert(c, sid, "a.txt", "/r/a.txt", 0)?;
                revisions::insert(c, &rev(fid, b"A", 1))?;
                revisions::insert(c, &rev(fid, b"B", 2))?;
                revisions::insert(c, &rev(fid, b"A", 3))?; // references blob A again
                Ok(fid)
            })
            .unwrap();
        let a = blobs::hash(b"A");
        let before: i64 = store
            .conn()
            .query_row(
                "SELECT refcount FROM blobs WHERE hash=?1",
                [a.as_bytes().as_slice()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(before, 2);
        // Evict everything but the floor (newest = the second A at t=3, plus newest content same).
        let opts = GcOptions {
            max_total_bytes: 1,
            ..never_vacuum(10_000)
        };
        run(&mut store, &opts).unwrap();
        let after: i64 = store
            .conn()
            .query_row(
                "SELECT refcount FROM blobs WHERE hash=?1",
                [a.as_bytes().as_slice()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(after, 1, "one A revision survives in the floor");
        let _ = fid;
    }

    #[test]
    fn pinned_label_survives_gc() {
        use crate::store::change_sets;
        let mut store = Store::open_in_memory().unwrap();
        store
            .transaction(|c| {
                let sid = sources::upsert(c, "/r", "r", "explicit", true, true, 0)?;
                let fid = files::upsert(c, sid, "a.txt", "/r/a.txt", 0)?;
                revisions::insert(c, &rev(fid, b"v1", 1))?;
                revisions::insert(c, &rev(fid, b"v2", 2))?;
                // Pin the current state ("v2") as a label.
                change_sets::insert_label(c, "before refactor", 3)?;
                revisions::insert(c, &rev(fid, b"v3", 4))?;
                Ok(())
            })
            .unwrap();

        // Aggressive retention: everything outside the floor is old enough to drop.
        let opts = GcOptions {
            retention_secs: Some(1),
            ..never_vacuum(10_000)
        };
        run(&mut store, &opts).unwrap();

        // The label's pinned snapshot of "v2" survives despite being old.
        let pinned: i64 = store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM revisions r JOIN change_sets cs ON cs.id = r.change_set_id \
                 WHERE cs.pinned = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pinned, 1, "the label's snapshot revision is pinned");
        let labels: i64 = store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM change_sets WHERE kind = 'user-label'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(labels, 1, "the label change set itself is preserved");
    }

    #[test]
    fn orphan_auto_changeset_swept() {
        use crate::store::change_sets;
        let mut store = Store::open_in_memory().unwrap();
        store
            .transaction(|c| {
                let sid = sources::upsert(c, "/r", "r", "explicit", true, true, 0)?;
                let fid = files::upsert(c, sid, "a.txt", "/r/a.txt", 0)?;
                let cs = change_sets::open_auto(c, 1)?;
                let mut r1 = rev(fid, b"v1", 1);
                r1.change_set_id = Some(cs);
                revisions::insert(c, &r1)?;
                let mut r2 = rev(fid, b"v2", 2);
                r2.change_set_id = Some(cs);
                revisions::insert(c, &r2)?;
                // A newer revision keeps the floor off the old, grouped ones.
                revisions::insert(c, &rev(fid, b"v3", 3))?;
                Ok(())
            })
            .unwrap();

        let opts = GcOptions {
            retention_secs: Some(1),
            ..never_vacuum(10_000)
        };
        let stats = run(&mut store, &opts).unwrap();
        assert!(stats.change_sets_deleted >= 1);
        let after: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM change_sets", [], |r| r.get(0))
            .unwrap();
        assert_eq!(after, 0, "the now-empty auto change set is swept");
    }
}
