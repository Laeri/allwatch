//! SQLite-backed history store.
//!
//! The daemon opens a long-lived read/write [`Store`] (the primary writer); the
//! TUI/GUI open read-only ones. A few short operations (CLI `restore`/`gc`, TUI
//! `track`) also open brief read/write connections, relying on WAL + the 5s
//! `busy_timeout` to serialize against the daemon. All content is stored as
//! deduped, zstd-compressed, content-addressed blobs referenced by revisions.

pub mod blobs;
pub mod change_sets;
pub mod files;
pub mod gc;
pub mod meta;
pub mod migrations;
pub mod overrides;
pub mod revisions;
pub mod sources;

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::OpenFlags;

/// Re-export so downstream crates can name the transaction connection type.
pub use rusqlite::Connection;

/// A handle to the history database.
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open (creating if needed) a read/write store at `path`, applying pragmas
    /// and migrations. WAL mode allows the TUI to read while the daemon writes.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("opening database {}", path.display()))?;
        configure_rw(&conn)?;
        migrations::migrate(&conn)?;
        Ok(Store { conn })
    }

    /// Open an in-memory store (for tests).
    #[allow(dead_code)]
    pub fn open_in_memory() -> Result<Store> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys=ON;")?;
        migrations::migrate(&conn)?;
        Ok(Store { conn })
    }

    /// Open a read-only store (for the TUI). The database must already exist.
    pub fn open_readonly(path: &Path) -> Result<Store> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)
            .with_context(|| format!("opening database read-only {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        Ok(Store { conn })
    }

    /// Borrow the underlying connection.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Run `f` inside a transaction, committing on `Ok`.
    pub fn transaction<T>(&mut self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let tx = self.conn.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }
}

fn configure_rw(conn: &Connection) -> Result<()> {
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")?;
    // journal_mode returns the resulting mode as a row.
    let _mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    conn.pragma_update(None, "wal_autocheckpoint", 1000)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::revisions::{EventKind, NewRevision, Outcome};
    use super::*;

    fn rev(file_id: i64, content: &[u8], at: i64, kind: EventKind) -> NewRevision {
        let h = blobs::hash(content);
        NewRevision::content(
            file_id,
            h,
            blobs::compress(content, 9).unwrap(),
            content.len() as u64,
            9,
            at,
            Some(0o644),
            kind,
        )
    }

    fn delete_rev(file_id: i64, at: i64) -> NewRevision {
        NewRevision {
            file_id,
            hash: None,
            compressed: None,
            size_orig: 0,
            zstd_level: 9,
            captured_at: at,
            mode_bits: None,
            event_kind: EventKind::Delete,
            change_set_id: None,
            old_rel_path: None,
            is_binary: false,
        }
    }

    fn setup() -> (Store, i64, i64) {
        let mut store = Store::open_in_memory().unwrap();
        let (sid, fid) = store
            .transaction(|c| {
                let sid = sources::upsert(c, "/tmp/repo", "repo", "explicit", true, true, 1)?;
                let fid = files::upsert(c, sid, "a.txt", "/tmp/repo/a.txt", 1)?;
                Ok((sid, fid))
            })
            .unwrap();
        (store, sid, fid)
    }

    #[test]
    fn dedupe_collapses_identical_content() {
        let (mut store, _sid, fid) = setup();
        store
            .transaction(|c| {
                assert!(matches!(
                    revisions::insert(c, &rev(fid, b"hello", 10, EventKind::Create))?,
                    Outcome::Inserted(_)
                ));
                // Same content again -> skipped.
                assert_eq!(
                    revisions::insert(c, &rev(fid, b"hello", 11, EventKind::Modify))?,
                    Outcome::Skipped
                );
                Ok(())
            })
            .unwrap();
        let revs = revisions::list_for_file(store.conn(), fid).unwrap();
        assert_eq!(revs.len(), 1);
    }

    #[test]
    fn distinct_content_creates_revisions_and_blobs() {
        let (mut store, _sid, fid) = setup();
        store
            .transaction(|c| {
                revisions::insert(c, &rev(fid, b"v1", 10, EventKind::Create))?;
                revisions::insert(c, &rev(fid, b"v2", 11, EventKind::Modify))?;
                revisions::insert(c, &rev(fid, b"v1", 12, EventKind::Modify))?; // back to v1
                Ok(())
            })
            .unwrap();
        let revs = revisions::list_for_file(store.conn(), fid).unwrap();
        assert_eq!(revs.len(), 3);
        // Two distinct blobs (v1, v2); v1 referenced twice.
        let blob_count: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(blob_count, 2);
        let v1_hash = blobs::hash(b"v1");
        let refc: i64 = store
            .conn()
            .query_row(
                "SELECT refcount FROM blobs WHERE hash = ?1",
                [v1_hash.as_bytes().as_slice()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(refc, 2);
    }

    #[test]
    fn content_roundtrips() {
        let (mut store, _sid, fid) = setup();
        let id = store
            .transaction(|c| {
                match revisions::insert(c, &rev(fid, b"payload!", 10, EventKind::Create))? {
                    Outcome::Inserted(id) => Ok(id),
                    Outcome::Skipped => panic!("expected insert"),
                }
            })
            .unwrap();
        let got = revisions::content(store.conn(), id).unwrap();
        assert_eq!(got.as_deref(), Some(&b"payload!"[..]));
    }

    #[test]
    fn deletion_marker_and_skip() {
        let (mut store, _sid, fid) = setup();
        store
            .transaction(|c| {
                revisions::insert(c, &rev(fid, b"data", 10, EventKind::Create))?;
                assert!(matches!(
                    revisions::insert(c, &delete_rev(fid, 11))?,
                    Outcome::Inserted(_)
                ));
                // Second delete in a row is skipped.
                assert_eq!(
                    revisions::insert(c, &delete_rev(fid, 12))?,
                    Outcome::Skipped
                );
                Ok(())
            })
            .unwrap();
        let latest = revisions::list_for_file(store.conn(), fid).unwrap();
        assert!(latest[0].is_deletion());
        let file = files::get(store.conn(), fid).unwrap().unwrap();
        assert!(file.deleted);
        // Restoring identical-to-before content after a delete inserts again.
        store
            .transaction(|c| {
                assert!(matches!(
                    revisions::insert(c, &rev(fid, b"data", 13, EventKind::Create))?,
                    Outcome::Inserted(_)
                ));
                Ok(())
            })
            .unwrap();
        let file = files::get(store.conn(), fid).unwrap().unwrap();
        assert!(!file.deleted);
    }
}
