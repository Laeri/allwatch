//! `files` table operations.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, Clone, serde::Serialize)]
#[allow(dead_code)] // mirrors the DB row; not every column is read yet
pub struct FileRow {
    pub id: i64,
    pub source_id: i64,
    pub rel_path: String,
    pub abs_path: String,
    pub deleted: bool,
}

/// Ensure a `files` row exists for `(source_id, rel_path)`, bumping `last_seen_at`
/// and refreshing `abs_path`. Returns the file id. Does not change `deleted`.
pub fn upsert(
    conn: &Connection,
    source_id: i64,
    rel_path: &str,
    abs_path: &str,
    now: i64,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO files(source_id, rel_path, abs_path, first_seen_at, last_seen_at, deleted)
         VALUES (?1, ?2, ?3, ?4, ?4, 0)
         ON CONFLICT(source_id, rel_path)
         DO UPDATE SET last_seen_at = ?4, abs_path = ?3",
        params![source_id, rel_path, abs_path, now],
    )?;
    let id: i64 = conn.query_row(
        "SELECT id FROM files WHERE source_id = ?1 AND rel_path = ?2",
        params![source_id, rel_path],
        |r| r.get(0),
    )?;
    Ok(id)
}

/// Re-point an existing file row from `old_rel_path` to a new path within the
/// same source (a rename/move), preserving its id — and therefore its whole
/// timeline. Clears `deleted` and refreshes `abs_path`/`last_seen_at`.
///
/// Returns `Ok(None)` when there is nothing to move (no row at `old_rel_path`)
/// or when a *different* row already occupies the destination path; in both
/// cases the caller falls back to recording a plain delete + create, so the
/// `UNIQUE(source_id, rel_path)` invariant always holds.
pub fn rename_within_source(
    conn: &Connection,
    source_id: i64,
    old_rel_path: &str,
    new_rel_path: &str,
    new_abs_path: &str,
    now: i64,
) -> Result<Option<i64>> {
    let id = match find_id(conn, source_id, old_rel_path)? {
        Some(id) => id,
        None => return Ok(None),
    };
    if let Some(other) = find_id(conn, source_id, new_rel_path)? {
        if other != id {
            return Ok(None); // destination occupied — caller handles delete+create
        }
    }
    conn.execute(
        "UPDATE files SET rel_path = ?2, abs_path = ?3, deleted = 0, last_seen_at = ?4 WHERE id = ?1",
        params![id, new_rel_path, new_abs_path, now],
    )?;
    Ok(Some(id))
}

/// Look up a file id by source and relative path.
pub fn find_id(conn: &Connection, source_id: i64, rel_path: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM files WHERE source_id = ?1 AND rel_path = ?2",
            params![source_id, rel_path],
            |r| r.get(0),
        )
        .optional()?)
}

/// List files for a source, ordered by relative path.
pub fn list_for_source(conn: &Connection, source_id: i64) -> Result<Vec<FileRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, source_id, rel_path, abs_path, deleted
         FROM files WHERE source_id = ?1 ORDER BY rel_path",
    )?;
    let rows = stmt
        .query_map(params![source_id], |r| {
            Ok(FileRow {
                id: r.get(0)?,
                source_id: r.get(1)?,
                rel_path: r.get(2)?,
                abs_path: r.get(3)?,
                deleted: r.get::<_, i64>(4)? != 0,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// A file's revision rollup for the `overview` command: how many revisions it
/// has, when it last changed, and the latest revision's content hash and size
/// (for the working-copy dirty check — the size lets callers skip hashing when
/// the on-disk length already differs). `last_blob_hash` is `None` for a file
/// whose newest revision is a deletion marker (or that has no revisions).
#[derive(Debug, Clone, serde::Serialize)]
pub struct FileOverview {
    pub id: i64,
    pub rel_path: String,
    pub abs_path: String,
    pub deleted: bool,
    pub revisions: i64,
    pub last_change_at: Option<i64>,
    #[serde(serialize_with = "crate::util::serde_hex::serialize_opt")]
    pub last_blob_hash: Option<Vec<u8>>,
    pub last_size_orig: Option<i64>,
}

/// Per-file revision rollup for a source, most-recently-changed first.
pub fn overview_for_source(conn: &Connection, source_id: i64) -> Result<Vec<FileOverview>> {
    let mut stmt = conn.prepare(
        "SELECT f.id, f.rel_path, f.abs_path, f.deleted,
                COUNT(r.id), MAX(r.captured_at),
                (SELECT blob_hash FROM revisions
                 WHERE file_id = f.id ORDER BY captured_at DESC, id DESC LIMIT 1),
                (SELECT size_orig FROM revisions
                 WHERE file_id = f.id ORDER BY captured_at DESC, id DESC LIMIT 1)
         FROM files f LEFT JOIN revisions r ON r.file_id = f.id
         WHERE f.source_id = ?1
         GROUP BY f.id
         ORDER BY MAX(r.captured_at) DESC, f.rel_path",
    )?;
    let rows = stmt
        .query_map(params![source_id], |r| {
            Ok(FileOverview {
                id: r.get(0)?,
                rel_path: r.get(1)?,
                abs_path: r.get(2)?,
                deleted: r.get::<_, i64>(3)? != 0,
                revisions: r.get(4)?,
                last_change_at: r.get(5)?,
                last_blob_hash: r.get(6)?,
                last_size_orig: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Look up a file row by its canonical absolute path (across all sources).
/// Lets non-interactive commands accept a file path instead of a numeric id.
pub fn find_by_abs_path(conn: &Connection, abs_path: &str) -> Result<Option<FileRow>> {
    Ok(conn
        .query_row(
            "SELECT id, source_id, rel_path, abs_path, deleted FROM files WHERE abs_path = ?1",
            params![abs_path],
            |r| {
                Ok(FileRow {
                    id: r.get(0)?,
                    source_id: r.get(1)?,
                    rel_path: r.get(2)?,
                    abs_path: r.get(3)?,
                    deleted: r.get::<_, i64>(4)? != 0,
                })
            },
        )
        .optional()?)
}

/// Fetch a single file row by id.
pub fn get(conn: &Connection, id: i64) -> Result<Option<FileRow>> {
    Ok(conn
        .query_row(
            "SELECT id, source_id, rel_path, abs_path, deleted FROM files WHERE id = ?1",
            params![id],
            |r| {
                Ok(FileRow {
                    id: r.get(0)?,
                    source_id: r.get(1)?,
                    rel_path: r.get(2)?,
                    abs_path: r.get(3)?,
                    deleted: r.get::<_, i64>(4)? != 0,
                })
            },
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, sources};

    fn store_with_source() -> (Store, i64) {
        let mut store = Store::open_in_memory().unwrap();
        let sid = store
            .transaction(|c| sources::upsert(c, "/tmp/repo", "repo", "explicit", true, true, 1))
            .unwrap();
        (store, sid)
    }

    fn last_seen(conn: &Connection, id: i64) -> i64 {
        conn.query_row(
            "SELECT last_seen_at FROM files WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn upsert_is_idempotent_and_refreshes_metadata() {
        let (mut store, sid) = store_with_source();
        let (first, second) = store
            .transaction(|c| {
                let first = upsert(c, sid, "a.txt", "/tmp/repo/a.txt", 10)?;
                // Same (source, rel_path): same row, bumped last_seen, refreshed abs_path.
                let second = upsert(c, sid, "a.txt", "/tmp/repo/moved/a.txt", 20)?;
                Ok((first, second))
            })
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(last_seen(store.conn(), first), 20);
        let row = get(store.conn(), first).unwrap().unwrap();
        assert_eq!(row.abs_path, "/tmp/repo/moved/a.txt");
    }

    #[test]
    fn rename_within_source_preserves_the_row_id() {
        let (mut store, sid) = store_with_source();
        let (orig, moved) = store
            .transaction(|c| {
                let orig = upsert(c, sid, "a.txt", "/tmp/repo/a.txt", 10)?;
                let moved = rename_within_source(c, sid, "a.txt", "b.txt", "/tmp/repo/b.txt", 20)?;
                Ok((orig, moved))
            })
            .unwrap();
        assert_eq!(
            moved,
            Some(orig),
            "identity (and timeline) follows the move"
        );
        assert_eq!(find_id(store.conn(), sid, "a.txt").unwrap(), None);
        assert_eq!(find_id(store.conn(), sid, "b.txt").unwrap(), Some(orig));
    }

    #[test]
    fn rename_returns_none_when_source_path_is_absent() {
        let (mut store, sid) = store_with_source();
        let moved = store
            .transaction(|c| {
                rename_within_source(c, sid, "ghost.txt", "b.txt", "/tmp/repo/b.txt", 20)
            })
            .unwrap();
        assert_eq!(moved, None);
    }

    #[test]
    fn rename_returns_none_when_destination_is_occupied() {
        let (mut store, sid) = store_with_source();
        let moved = store
            .transaction(|c| {
                upsert(c, sid, "a.txt", "/tmp/repo/a.txt", 10)?;
                upsert(c, sid, "b.txt", "/tmp/repo/b.txt", 10)?;
                // b.txt already exists as a different row -> caller must delete+create instead.
                rename_within_source(c, sid, "a.txt", "b.txt", "/tmp/repo/b.txt", 20)
            })
            .unwrap();
        assert_eq!(moved, None);
    }

    #[test]
    fn overview_for_source_rolls_up_and_orders_by_recency() {
        use crate::store::revisions::{self, EventKind, NewRevision};
        use crate::store::{blobs, sources};

        let mut store = Store::open_in_memory().unwrap();
        let sid = store
            .transaction(|c| {
                let sid = sources::upsert(c, "/tmp/repo", "repo", "explicit", true, true, 1)?;
                let a = upsert(c, sid, "a.txt", "/tmp/repo/a.txt", 1)?;
                let b = upsert(c, sid, "b.txt", "/tmp/repo/b.txt", 1)?;
                let rev = |file_id, body: &[u8], at| {
                    NewRevision::content(
                        file_id,
                        blobs::hash(body),
                        blobs::compress(body, 9).unwrap(),
                        body.len() as u64,
                        9,
                        at,
                        Some(0o644),
                        EventKind::Modify,
                    )
                };
                // a.txt: two revisions, newest at t=30; b.txt: one at t=20.
                revisions::insert(c, &rev(a, b"a1", 10))?;
                revisions::insert(c, &rev(a, b"a2", 30))?;
                revisions::insert(c, &rev(b, b"bbb", 20))?;
                Ok(sid)
            })
            .unwrap();

        let rows = overview_for_source(store.conn(), sid).unwrap();
        assert_eq!(rows.len(), 2);
        // Most-recently-changed first: a.txt (t=30) before b.txt (t=20).
        assert_eq!(rows[0].rel_path, "a.txt");
        assert_eq!(rows[0].revisions, 2);
        assert_eq!(rows[0].last_change_at, Some(30));
        assert_eq!(
            rows[0].last_blob_hash.as_deref(),
            Some(blobs::hash(b"a2").as_bytes().as_slice()),
        );
        assert_eq!(rows[1].rel_path, "b.txt");
        assert_eq!(rows[1].revisions, 1);
        assert_eq!(rows[1].last_change_at, Some(20));
    }

    #[test]
    fn list_for_source_is_ordered_by_rel_path() {
        let (mut store, sid) = store_with_source();
        store
            .transaction(|c| {
                upsert(c, sid, "zeta.txt", "/tmp/repo/zeta.txt", 1)?;
                upsert(c, sid, "alpha.txt", "/tmp/repo/alpha.txt", 1)?;
                upsert(c, sid, "mid.txt", "/tmp/repo/mid.txt", 1)?;
                Ok(())
            })
            .unwrap();
        let paths: Vec<String> = list_for_source(store.conn(), sid)
            .unwrap()
            .into_iter()
            .map(|f| f.rel_path)
            .collect();
        assert_eq!(paths, ["alpha.txt", "mid.txt", "zeta.txt"]);
    }
}
