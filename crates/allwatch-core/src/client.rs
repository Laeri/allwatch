//! The shared history-store client used by every front-end.
//!
//! [`Client`] owns one long-lived **read-only** [`Store`] connection (for queries
//! and the `change_seq` refresh poll) plus the bits needed to run a diff and to
//! mutate the store. The mutating verbs ([`Client::restore_revision`],
//! [`Client::create_label`], [`Client::revert_changeset`],
//! [`Client::add_track_override`]) open their own brief read/write connection,
//! relying on WAL + the busy timeout to serialize against the daemon.
//!
//! [`Session`](crate::session::Session) is the interactive browser layered on top
//! of a `Client`: it keeps selection/diff state and turns the client's `Result`s
//! into UI status strings. One-shot CLI commands construct a `Client` directly and
//! address revisions/change sets by id/path. Both go through the same surface, so
//! the store-operation logic lives in exactly one place.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::diff::{DiffDoc, DiffEngine};
use crate::restore::{self, RollbackReport};
use crate::store::change_sets::{self, ChangeSetMember, ChangeSetRow};
use crate::store::files::{self, FileRow};
use crate::store::revisions::{self, RevisionRow};
use crate::store::sources::{self, SourceRow};
use crate::store::{Connection, Store, meta, overrides};
use crate::util;

/// Aggregate store counts for `allwatch status` and any front-end summary.
#[derive(serde::Serialize)]
pub struct Stats {
    pub db_size_bytes: u64,
    pub active_sources: i64,
    pub files: i64,
    pub revisions: i64,
    /// `MAX(captured_at)` over revisions; `None` if the store is empty.
    pub last_change_at: Option<i64>,
}

/// The shared, mostly-stateless history-store client.
pub struct Client {
    /// Long-lived read-only connection used for reads + the `change_seq` poll.
    store: Store,
    db_path: PathBuf,
    engine: DiffEngine,
    diff_max_bytes: u64,
}

impl Client {
    /// Open a read-only client. The database must already exist.
    pub fn open_readonly(
        db_path: PathBuf,
        engine: DiffEngine,
        diff_max_bytes: u64,
    ) -> Result<Client> {
        let store = Store::open_readonly(&db_path)?;
        Ok(Client {
            store,
            db_path,
            engine,
            diff_max_bytes,
        })
    }

    // --- accessors --------------------------------------------------------

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn diff_max_bytes(&self) -> u64 {
        self.diff_max_bytes
    }

    pub fn diff_engine_label(&self) -> &'static str {
        self.engine.label()
    }

    /// Borrow the long-lived read connection. Crate-visible so `Session`'s read
    /// paths can share it without leaking the connection to other crates.
    pub(crate) fn conn(&self) -> &Connection {
        self.store.conn()
    }

    // --- reads (long-lived connection) ------------------------------------

    pub fn sources(&self) -> Result<Vec<SourceRow>> {
        sources::list_active(self.conn())
    }

    pub fn files(&self, source_id: i64) -> Result<Vec<FileRow>> {
        files::list_for_source(self.conn(), source_id)
    }

    /// Per-source rollup counts (files, revisions, last change) for `overview`.
    pub fn source_stats(&self) -> Result<Vec<sources::SourceStats>> {
        sources::stats(self.conn())
    }

    /// Per-file revision rollup for a source, most-recently-changed first.
    pub fn file_overview(&self, source_id: i64) -> Result<Vec<files::FileOverview>> {
        files::overview_for_source(self.conn(), source_id)
    }

    /// Look up a file by its canonical absolute path. Lets non-interactive
    /// commands address a file by path instead of a numeric id.
    pub fn file_by_path(&self, abs_path: &str) -> Result<Option<FileRow>> {
        files::find_by_abs_path(self.conn(), abs_path)
    }

    /// Fetch a single file row by id.
    pub fn file(&self, id: i64) -> Result<Option<FileRow>> {
        files::get(self.conn(), id)
    }

    /// Decompressed content of a revision (`None` for a deletion marker).
    pub fn revision_content(&self, revision_id: i64) -> Result<Option<Vec<u8>>> {
        revisions::content(self.conn(), revision_id)
    }

    pub fn revisions(&self, file_id: i64) -> Result<Vec<RevisionRow>> {
        revisions::list_for_file(self.conn(), file_id)
    }

    pub fn list_changesets(&self, labels_only: bool, limit: i64) -> Result<Vec<ChangeSetRow>> {
        change_sets::list(self.conn(), labels_only, limit)
    }

    /// The change set and the files it touched — the revert preview and the
    /// project pane both need both halves.
    pub fn changeset_detail(
        &self,
        id: i64,
    ) -> Result<Option<(ChangeSetRow, Vec<ChangeSetMember>)>> {
        match change_sets::get(self.conn(), id)? {
            Some(cs) => {
                let members = change_sets::revisions_in(self.conn(), id)?;
                Ok(Some((cs, members)))
            }
            None => Ok(None),
        }
    }

    pub fn stats(&self) -> Result<Stats> {
        let c = self.conn();
        let revisions: i64 = c.query_row("SELECT COUNT(*) FROM revisions", [], |r| r.get(0))?;
        let files: i64 = c.query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))?;
        let active_sources: i64 = c.query_row(
            "SELECT COUNT(*) FROM watch_sources WHERE active=1",
            [],
            |r| r.get(0),
        )?;
        let last_change_at: Option<i64> =
            c.query_row("SELECT MAX(captured_at) FROM revisions", [], |r| r.get(0))?;
        let db_size_bytes = meta::db_size_bytes(c)?;
        Ok(Stats {
            db_size_bytes,
            active_sources,
            files,
            revisions,
            last_change_at,
        })
    }

    /// The daemon's change sequence (the front-end refresh signal). Polling
    /// should never hard-error a client, so a read failure reads as 0.
    pub fn change_seq(&self) -> i64 {
        meta::change_seq(self.conn()).unwrap_or(0)
    }

    // --- diff primitive ---------------------------------------------------

    /// Run the engine on two byte slices. The only caller of `engine.diff`;
    /// `Session` keeps its own side-resolution + cache on top of this.
    pub fn diff(&self, a: &[u8], b: &[u8], ext: Option<&str>, width: u16) -> DiffDoc {
        self.engine.diff(a, b, ext, width)
    }

    // --- mutating verbs (own brief read/write connection) -----------------

    /// Restore `rev_id` to its file's recorded path. `expected` is the CLI
    /// path-guard (pass `None` when the id came from the file's own timeline).
    pub fn restore_revision(&self, rev_id: i64, expected: Option<&Path>) -> Result<PathBuf> {
        restore::restore_revision(&self.db_path, rev_id, expected)
    }

    /// Pin the current state of every tracked file as a named label. Returns the
    /// new change set id.
    pub fn create_label(&self, name: &str) -> Result<i64> {
        let mut store = Store::open(&self.db_path)?;
        store.transaction(|c| {
            let id = change_sets::insert_label(c, name, util::now_unix())?;
            meta::bump_change_seq(c)?;
            Ok(id)
        })
    }

    /// Roll the working tree back to `change_set_id` (itself undoable).
    pub fn revert_changeset(&self, change_set_id: i64) -> Result<RollbackReport> {
        restore::restore_changeset(&self.db_path, change_set_id)
    }

    /// Add a gitignore track-override into the store's `overrides` table.
    pub fn add_track_override(&self, source_id: Option<i64>, rel_path: &str) -> Result<()> {
        let store = Store::open(&self.db_path)?;
        overrides::add(store.conn(), source_id, rel_path, util::now_unix())
    }

    // --- busy-error hints -------------------------------------------------
    //
    // A brief read/write open can race the daemon's writes (e.g. during a
    // VACUUM). These turn the raw SQLite error into a friendly hint for either
    // caller style: a status `String` (TUI/GUI) or an `anyhow::Error` (CLI).

    /// Whether the error indicates a busy/locked database.
    pub fn is_busy_error(e: &anyhow::Error) -> bool {
        let m = format!("{e:#}").to_lowercase();
        m.contains("locked") || m.contains("busy")
    }

    /// String-status form for the TUI/GUI: `"<action> failed: …"`.
    pub fn busy_status(action: &str, e: &anyhow::Error) -> String {
        if Self::is_busy_error(e) {
            format!("{action} failed: database is busy (daemon may be writing); try again shortly")
        } else {
            format!("{action} failed: {e}")
        }
    }

    /// `Result` form for the CLI: adds a busy-hint context, else passes through.
    pub fn busy_context(e: anyhow::Error) -> anyhow::Error {
        if Self::is_busy_error(&e) {
            e.context(
                "database is busy (a running daemon may be writing or VACUUMing); try again shortly",
            )
        } else {
            e
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::DiffEngine;
    use crate::store::revisions::{EventKind, NewRevision, Outcome};

    fn engine() -> DiffEngine {
        DiffEngine::from_config("similar", "")
    }

    fn content_rev(file_id: i64, data: &[u8], at: i64) -> NewRevision {
        NewRevision {
            file_id,
            hash: Some(crate::store::blobs::hash(data)),
            compressed: crate::store::blobs::compress(data, 9).ok(),
            size_orig: data.len() as u64,
            zstd_level: 9,
            captured_at: at,
            mode_bits: Some(0o644),
            event_kind: EventKind::Create,
            change_set_id: None,
            old_rel_path: None,
            is_binary: false,
        }
    }

    /// Seed a temp store with one source + one file revision; return (dir, db).
    fn seed() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("history.db");
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "hello").unwrap();
        let mut store = Store::open(&db).unwrap();
        store
            .transaction(|c| {
                let sid = sources::upsert(
                    c,
                    dir.path().to_str().unwrap(),
                    "r",
                    "explicit",
                    false,
                    true,
                    1,
                )?;
                let fid = files::upsert(c, sid, "a.txt", &file.to_string_lossy(), 1)?;
                match revisions::insert(c, &content_rev(fid, b"hello", 10))? {
                    Outcome::Inserted(_) => Ok(()),
                    Outcome::Skipped => panic!("expected insert"),
                }
            })
            .unwrap();
        (dir, db)
    }

    #[test]
    fn stats_counts_seeded_store() {
        let (_dir, db) = seed();
        let client = Client::open_readonly(db, engine(), 5 * 1024 * 1024).unwrap();
        let s = client.stats().unwrap();
        assert_eq!(s.active_sources, 1);
        assert_eq!(s.files, 1);
        assert_eq!(s.revisions, 1);
        assert_eq!(s.last_change_at, Some(10));
        assert!(s.db_size_bytes > 0);
    }

    #[test]
    fn create_label_bumps_change_seq_and_lists() {
        let (_dir, db) = seed();
        let client = Client::open_readonly(db, engine(), 5 * 1024 * 1024).unwrap();
        let before = client.change_seq();
        let id = client.create_label("snap").unwrap();
        assert!(id > 0);
        assert!(client.change_seq() > before);
        let labels = client.list_changesets(true, 100).unwrap();
        assert!(labels.iter().any(|c| c.id == id));
    }

    #[test]
    fn restore_revision_rejects_mismatched_path() {
        let (_dir, db) = seed();
        let client = Client::open_readonly(db, engine(), 5 * 1024 * 1024).unwrap();
        let src = &client.sources().unwrap()[0];
        let file = &client.files(src.id).unwrap()[0];
        let revs = client.revisions(file.id).unwrap();
        let rev_id = revs[0].id;
        // Mismatched expected path is refused; matching path (None guard) works.
        assert!(
            client
                .restore_revision(rev_id, Some(Path::new("/nope/other.txt")))
                .is_err()
        );
        assert!(client.restore_revision(rev_id, None).is_ok());
    }
}
