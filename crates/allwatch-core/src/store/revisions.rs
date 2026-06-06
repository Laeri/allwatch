//! `revisions` table operations and the dedupe-on-hash write path.

use anyhow::{Result, anyhow};
use rusqlite::{Connection, OptionalExtension, params};

/// The kind of change a revision records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Initial,
    Create,
    Modify,
    Delete,
    Rename,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Initial => "initial",
            EventKind::Create => "create",
            EventKind::Modify => "modify",
            EventKind::Delete => "delete",
            EventKind::Rename => "rename",
        }
    }
}

/// A revision to insert. `hash`/`compressed` are `None` for a deletion marker.
#[derive(Debug, Clone)]
pub struct NewRevision {
    pub file_id: i64,
    pub hash: Option<blake3::Hash>,
    /// zstd-compressed content; required when `hash` is `Some`.
    pub compressed: Option<Vec<u8>>,
    pub size_orig: u64,
    pub zstd_level: i32,
    pub captured_at: i64,
    pub mode_bits: Option<u32>,
    pub event_kind: EventKind,
    /// Change set this revision belongs to (`None` = ungrouped).
    pub change_set_id: Option<i64>,
    /// Previous relative path; set only when `event_kind` is `Rename`.
    pub old_rel_path: Option<String>,
    /// Whether the content sniffed as binary (recorded on the blob).
    pub is_binary: bool,
}

impl NewRevision {
    /// A revision carrying content, with the new optional fields defaulted.
    #[allow(clippy::too_many_arguments)]
    pub fn content(
        file_id: i64,
        hash: blake3::Hash,
        compressed: Vec<u8>,
        size_orig: u64,
        zstd_level: i32,
        captured_at: i64,
        mode_bits: Option<u32>,
        event_kind: EventKind,
    ) -> NewRevision {
        NewRevision {
            file_id,
            hash: Some(hash),
            compressed: Some(compressed),
            size_orig,
            zstd_level,
            captured_at,
            mode_bits,
            event_kind,
            change_set_id: None,
            old_rel_path: None,
            is_binary: false,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RevisionRow {
    pub id: i64,
    pub file_id: i64,
    #[serde(serialize_with = "crate::util::serde_hex::serialize_opt")]
    pub blob_hash: Option<Vec<u8>>,
    pub captured_at: i64,
    pub mode_bits: Option<u32>,
    pub event_kind: String,
    pub size_orig: i64,
    pub change_set_id: Option<i64>,
    pub old_rel_path: Option<String>,
}

impl RevisionRow {
    pub fn is_deletion(&self) -> bool {
        self.blob_hash.is_none()
    }
}

/// Result of [`insert`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Content was identical to the latest revision; nothing inserted.
    Skipped,
    /// A new revision was inserted with this id.
    Inserted(i64),
}

/// The latest revision's `blob_hash` for a file.
/// Outer `Option`: whether any revision exists. Inner: `None` = delete marker.
fn latest_blob_hash(conn: &Connection, file_id: i64) -> Result<Option<Option<Vec<u8>>>> {
    Ok(conn
        .query_row(
            "SELECT blob_hash FROM revisions
             WHERE file_id = ?1 ORDER BY captured_at DESC, id DESC LIMIT 1",
            params![file_id],
            |r| r.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()?)
}

fn ensure_blob(conn: &Connection, hash: &[u8], rev: &NewRevision) -> Result<()> {
    let content = rev
        .compressed
        .as_ref()
        .ok_or_else(|| anyhow!("compressed content required to store a blob"))?;
    conn.execute(
        "INSERT OR IGNORE INTO blobs(hash, size_orig, size_stored, zstd_level, content, refcount, is_binary, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7)",
        params![
            hash,
            rev.size_orig as i64,
            content.len() as i64,
            rev.zstd_level,
            content,
            rev.is_binary as i64,
            rev.captured_at
        ],
    )?;
    // A new revision will reference this blob; keep refcount == #referencing revisions.
    conn.execute(
        "UPDATE blobs SET refcount = refcount + 1 WHERE hash = ?1",
        params![hash],
    )?;
    Ok(())
}

/// Insert a revision, deduping against the file's latest stored content.
/// Should be called inside a transaction.
pub fn insert(conn: &Connection, rev: &NewRevision) -> Result<Outcome> {
    let now = rev.captured_at;
    match &rev.hash {
        Some(h) => {
            let hb = h.as_bytes().to_vec();
            // A rename always records a revision even when content is unchanged:
            // the path moved, which is exactly what the rename revision captures.
            if rev.event_kind != EventKind::Rename {
                if let Some(latest) = latest_blob_hash(conn, rev.file_id)? {
                    if latest.as_deref() == Some(hb.as_slice()) {
                        // Identical content — collapse the no-op.
                        conn.execute(
                            "UPDATE files SET last_seen_at = ?2, deleted = 0 WHERE id = ?1",
                            params![rev.file_id, now],
                        )?;
                        return Ok(Outcome::Skipped);
                    }
                }
            }
            ensure_blob(conn, &hb, rev)?;
            conn.execute(
                "INSERT INTO revisions(file_id, blob_hash, captured_at, mode_bits, event_kind, size_orig, change_set_id, old_rel_path)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    rev.file_id,
                    hb,
                    now,
                    rev.mode_bits,
                    rev.event_kind.as_str(),
                    rev.size_orig as i64,
                    rev.change_set_id,
                    rev.old_rel_path
                ],
            )?;
            conn.execute(
                "UPDATE files SET last_seen_at = ?2, deleted = 0 WHERE id = ?1",
                params![rev.file_id, now],
            )?;
            Ok(Outcome::Inserted(conn.last_insert_rowid()))
        }
        None => {
            // Deletion marker. Skip if there is no history or it is already deleted.
            match latest_blob_hash(conn, rev.file_id)? {
                None => Ok(Outcome::Skipped),
                Some(None) => Ok(Outcome::Skipped),
                Some(Some(_)) => {
                    conn.execute(
                        "INSERT INTO revisions(file_id, blob_hash, captured_at, mode_bits, event_kind, size_orig, change_set_id, old_rel_path)
                         VALUES (?1, NULL, ?2, NULL, 'delete', 0, ?3, NULL)",
                        params![rev.file_id, now, rev.change_set_id],
                    )?;
                    conn.execute(
                        "UPDATE files SET last_seen_at = ?2, deleted = 1 WHERE id = ?1",
                        params![rev.file_id, now],
                    )?;
                    Ok(Outcome::Inserted(conn.last_insert_rowid()))
                }
            }
        }
    }
}

/// Force-insert a revision referencing an existing blob (or a deletion marker),
/// bypassing the dedupe-skip. Used to snapshot a file's current state into a
/// label change set without recompressing — the blob, if any, must already exist.
#[allow(clippy::too_many_arguments)]
pub fn insert_ref(
    conn: &Connection,
    file_id: i64,
    blob_hash: Option<&[u8]>,
    mode_bits: Option<u32>,
    size_orig: i64,
    captured_at: i64,
    event_kind: EventKind,
    change_set_id: Option<i64>,
) -> Result<i64> {
    match blob_hash {
        Some(h) => {
            conn.execute(
                "UPDATE blobs SET refcount = refcount + 1 WHERE hash = ?1",
                params![h],
            )?;
            conn.execute(
                "INSERT INTO revisions(file_id, blob_hash, captured_at, mode_bits, event_kind, size_orig, change_set_id, old_rel_path)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)",
                params![file_id, h, captured_at, mode_bits, event_kind.as_str(), size_orig, change_set_id],
            )?;
        }
        None => {
            conn.execute(
                "INSERT INTO revisions(file_id, blob_hash, captured_at, mode_bits, event_kind, size_orig, change_set_id, old_rel_path)
                 VALUES (?1, NULL, ?2, NULL, ?3, 0, ?4, NULL)",
                params![file_id, captured_at, event_kind.as_str(), change_set_id],
            )?;
        }
    }
    Ok(conn.last_insert_rowid())
}

/// Insert a revision unconditionally (no dedupe-skip). Used to snapshot the
/// current state into a change set even when the content matches the file's
/// latest revision — e.g. the undo snapshot of a roll-back, which must record
/// every affected file so the roll-back is fully reversible.
pub fn insert_forced(conn: &Connection, rev: &NewRevision) -> Result<i64> {
    let now = rev.captured_at;
    match &rev.hash {
        Some(h) => {
            let hb = h.as_bytes().to_vec();
            ensure_blob(conn, &hb, rev)?;
            conn.execute(
                "INSERT INTO revisions(file_id, blob_hash, captured_at, mode_bits, event_kind, size_orig, change_set_id, old_rel_path)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![rev.file_id, hb, now, rev.mode_bits, rev.event_kind.as_str(), rev.size_orig as i64, rev.change_set_id, rev.old_rel_path],
            )?;
            conn.execute(
                "UPDATE files SET last_seen_at = ?2, deleted = 0 WHERE id = ?1",
                params![rev.file_id, now],
            )?;
        }
        None => {
            conn.execute(
                "INSERT INTO revisions(file_id, blob_hash, captured_at, mode_bits, event_kind, size_orig, change_set_id, old_rel_path)
                 VALUES (?1, NULL, ?2, NULL, 'delete', 0, ?3, NULL)",
                params![rev.file_id, now, rev.change_set_id],
            )?;
            conn.execute(
                "UPDATE files SET last_seen_at = ?2, deleted = 1 WHERE id = ?1",
                params![rev.file_id, now],
            )?;
        }
    }
    Ok(conn.last_insert_rowid())
}

/// The newest revision for a file (content or deletion marker).
pub fn latest(conn: &Connection, file_id: i64) -> Result<Option<RevisionRow>> {
    Ok(conn
        .query_row(
            "SELECT id, file_id, blob_hash, captured_at, mode_bits, event_kind, size_orig, change_set_id, old_rel_path
             FROM revisions WHERE file_id = ?1 ORDER BY captured_at DESC, id DESC LIMIT 1",
            params![file_id],
            row_to_revision,
        )
        .optional()?)
}

/// The newest revision of `file_id` strictly older than `rev_id` (by capture
/// time then id). Used to show what a change set did to a file.
pub fn predecessor(conn: &Connection, file_id: i64, rev_id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM revisions
             WHERE file_id = ?1
               AND (captured_at, id) < (SELECT captured_at, id FROM revisions WHERE id = ?2)
             ORDER BY captured_at DESC, id DESC LIMIT 1",
            params![file_id, rev_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// Reconstruct a source's tracked contents as of `at`: for every file, the
/// newest revision captured at or before `at`, skipping files whose newest such
/// revision is a deletion marker (the file did not exist in the folder then).
/// Returns `(file_id, rel_path, revision_id)` ordered by `rel_path`.
pub fn snapshot_at(conn: &Connection, source_id: i64, at: i64) -> Result<Vec<(i64, String, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT f.id, f.rel_path, r.id
         FROM files f
         JOIN revisions r ON r.id = (
             SELECT r2.id FROM revisions r2
             WHERE r2.file_id = f.id AND r2.captured_at <= ?2
             ORDER BY r2.captured_at DESC, r2.id DESC LIMIT 1)
         WHERE f.source_id = ?1 AND r.blob_hash IS NOT NULL
         ORDER BY f.rel_path",
    )?;
    let rows = stmt
        .query_map(params![source_id, at], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Whether the file has any revision at all.
pub fn has_any(conn: &Connection, file_id: i64) -> Result<bool> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM revisions WHERE file_id = ?1)",
        params![file_id],
        |r| r.get(0),
    )?;
    Ok(exists != 0)
}

/// List a file's revisions, newest first.
pub fn list_for_file(conn: &Connection, file_id: i64) -> Result<Vec<RevisionRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, file_id, blob_hash, captured_at, mode_bits, event_kind, size_orig, change_set_id, old_rel_path
         FROM revisions WHERE file_id = ?1 ORDER BY captured_at DESC, id DESC",
    )?;
    let rows = stmt
        .query_map(params![file_id], row_to_revision)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Fetch a single revision by id.
pub fn get(conn: &Connection, id: i64) -> Result<Option<RevisionRow>> {
    Ok(conn
        .query_row(
            "SELECT id, file_id, blob_hash, captured_at, mode_bits, event_kind, size_orig, change_set_id, old_rel_path
             FROM revisions WHERE id = ?1",
            params![id],
            row_to_revision,
        )
        .optional()?)
}

/// Decompressed content of a revision. `None` for a deletion marker.
pub fn content(conn: &Connection, revision_id: i64) -> Result<Option<Vec<u8>>> {
    let hash: Option<Vec<u8>> = match conn
        .query_row(
            "SELECT blob_hash FROM revisions WHERE id = ?1",
            params![revision_id],
            |r| r.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()?
    {
        Some(h) => h,
        None => return Ok(None),
    };
    match hash {
        Some(h) => super::blobs::read(conn, &h),
        None => Ok(None),
    }
}

fn row_to_revision(r: &rusqlite::Row<'_>) -> rusqlite::Result<RevisionRow> {
    Ok(RevisionRow {
        id: r.get(0)?,
        file_id: r.get(1)?,
        blob_hash: r.get(2)?,
        captured_at: r.get(3)?,
        mode_bits: r.get(4)?,
        event_kind: r.get(5)?,
        size_orig: r.get(6)?,
        change_set_id: r.get(7)?,
        old_rel_path: r.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, blobs, files, sources};

    fn rev(file_id: i64, content: &[u8], at: i64, kind: EventKind) -> NewRevision {
        NewRevision::content(
            file_id,
            blobs::hash(content),
            blobs::compress(content, 9).unwrap(),
            content.len() as u64,
            9,
            at,
            Some(0o644),
            kind,
        )
    }

    fn deletion(file_id: i64, at: i64) -> NewRevision {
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

    fn setup() -> (Store, i64) {
        let mut store = Store::open_in_memory().unwrap();
        let fid = store
            .transaction(|c| {
                let sid = sources::upsert(c, "/tmp/repo", "repo", "explicit", true, true, 1)?;
                files::upsert(c, sid, "a.txt", "/tmp/repo/a.txt", 1)
            })
            .unwrap();
        (store, fid)
    }

    fn inserted_id(outcome: Outcome) -> i64 {
        match outcome {
            Outcome::Inserted(id) => id,
            Outcome::Skipped => panic!("expected an insert, got Skipped"),
        }
    }

    #[test]
    fn rename_event_is_never_deduped() {
        let (mut store, fid) = setup();
        store
            .transaction(|c| {
                insert(c, &rev(fid, b"body", 10, EventKind::Create))?;
                // Identical content, but the path moved: a rename must still record.
                let mut r = rev(fid, b"body", 11, EventKind::Rename);
                r.old_rel_path = Some("a.txt".into());
                assert!(matches!(insert(c, &r)?, Outcome::Inserted(_)));
                Ok(())
            })
            .unwrap();
        let revs = list_for_file(store.conn(), fid).unwrap();
        assert_eq!(revs.len(), 2);
        assert_eq!(revs[0].event_kind, "rename");
        assert_eq!(revs[0].old_rel_path.as_deref(), Some("a.txt"));
    }

    #[test]
    fn insert_forced_bypasses_the_dedupe_skip() {
        let (mut store, fid) = setup();
        store
            .transaction(|c| {
                insert(c, &rev(fid, b"x", 10, EventKind::Create))?;
                // Identical content normally collapses to a skip...
                assert_eq!(
                    insert(c, &rev(fid, b"x", 11, EventKind::Modify))?,
                    Outcome::Skipped
                );
                // ...but a forced insert (undo snapshots) always records.
                insert_forced(c, &rev(fid, b"x", 12, EventKind::Modify))?;
                Ok(())
            })
            .unwrap();
        assert_eq!(list_for_file(store.conn(), fid).unwrap().len(), 2);
    }

    #[test]
    fn insert_ref_reuses_blob_and_bumps_refcount() {
        let (mut store, fid) = setup();
        let h = blobs::hash(b"x");
        store
            .transaction(|c| {
                insert(c, &rev(fid, b"x", 10, EventKind::Create))?;
                // Reference the existing blob without recompressing (the label path).
                insert_ref(
                    c,
                    fid,
                    Some(h.as_bytes()),
                    Some(0o644),
                    1,
                    11,
                    EventKind::Modify,
                    None,
                )?;
                Ok(())
            })
            .unwrap();
        let blob_count: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(blob_count, 1, "no new blob is created");
        let refc: i64 = store
            .conn()
            .query_row(
                "SELECT refcount FROM blobs WHERE hash = ?1",
                [h.as_bytes().as_slice()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(refc, 2, "both revisions reference the one blob");
    }

    #[test]
    fn predecessor_returns_the_newest_strictly_older_revision() {
        let (mut store, fid) = setup();
        let (r1, r2, r3) = store
            .transaction(|c| {
                let r1 = inserted_id(insert(c, &rev(fid, b"v1", 10, EventKind::Create))?);
                let r2 = inserted_id(insert(c, &rev(fid, b"v2", 11, EventKind::Modify))?);
                let r3 = inserted_id(insert(c, &rev(fid, b"v3", 12, EventKind::Modify))?);
                Ok((r1, r2, r3))
            })
            .unwrap();
        assert_eq!(predecessor(store.conn(), fid, r3).unwrap(), Some(r2));
        assert_eq!(predecessor(store.conn(), fid, r1).unwrap(), None);
    }

    #[test]
    fn latest_breaks_capture_time_ties_by_id() {
        let (mut store, fid) = setup();
        // Two revisions with the same captured_at: the newest is the higher id.
        let second = store
            .transaction(|c| {
                insert(c, &rev(fid, b"a", 10, EventKind::Create))?;
                Ok(inserted_id(insert(
                    c,
                    &rev(fid, b"b", 10, EventKind::Modify),
                )?))
            })
            .unwrap();
        assert_eq!(latest(store.conn(), fid).unwrap().unwrap().id, second);
    }

    #[test]
    fn content_is_none_for_a_deletion_marker() {
        let (mut store, fid) = setup();
        let del = store
            .transaction(|c| {
                insert(c, &rev(fid, b"data", 10, EventKind::Create))?;
                Ok(inserted_id(insert(c, &deletion(fid, 11))?))
            })
            .unwrap();
        assert!(content(store.conn(), del).unwrap().is_none());
        assert!(get(store.conn(), del).unwrap().unwrap().is_deletion());
    }

    #[test]
    fn snapshot_at_reconstructs_the_folder_at_a_time() {
        let mut store = Store::open_in_memory().unwrap();
        let sid = store
            .transaction(|c| {
                let sid = sources::upsert(c, "/tmp/r", "r", "explicit", true, true, 1)?;
                let a = files::upsert(c, sid, "a.txt", "/tmp/r/a.txt", 1)?;
                let b = files::upsert(c, sid, "b.txt", "/tmp/r/b.txt", 1)?;
                insert(c, &rev(a, b"a1", 10, EventKind::Create))?;
                insert(c, &rev(a, b"a2", 20, EventKind::Modify))?;
                insert(c, &rev(b, b"b1", 15, EventKind::Create))?;
                insert(c, &deletion(b, 25))?;
                Ok(sid)
            })
            .unwrap();
        let paths = |at| {
            snapshot_at(store.conn(), sid, at)
                .unwrap()
                .into_iter()
                .map(|(_, p, _)| p)
                .collect::<Vec<_>>()
        };
        // Before b.txt was created: only a.txt (its first revision).
        assert_eq!(paths(12), vec!["a.txt"]);
        // Both files present.
        assert_eq!(paths(18), vec!["a.txt", "b.txt"]);
        // b.txt deleted at t=25: gone from the snapshot afterwards.
        assert_eq!(paths(30), vec!["a.txt"]);
    }

    #[test]
    fn has_any_reflects_history_presence() {
        let (mut store, fid) = setup();
        assert!(!has_any(store.conn(), fid).unwrap());
        store
            .transaction(|c| {
                insert(c, &rev(fid, b"x", 10, EventKind::Create))?;
                Ok(())
            })
            .unwrap();
        assert!(has_any(store.conn(), fid).unwrap());
    }
}
