//! Restoring a past revision's content to its working file.
//!
//! Shared by the CLI `restore` command and the TUI. Opens its own read/write
//! store (the TUI's store is read-only), snapshots the current on-disk state
//! first so a restore is itself undoable, then writes the file atomically.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};

use crate::store::revisions::{self, EventKind, NewRevision};
use crate::store::{Store, blobs, change_sets, files, meta, sources};
use crate::util;

const RESTORE_ZSTD_LEVEL: i32 = 9;

/// Paths are stored as UTF-8 via lossy conversion; a stored path containing the
/// replacement character means the original was non-UTF-8 and writing to the
/// stored string would create a *different* file.
fn check_path_roundtrips(abs_path: &str) -> Result<()> {
    if abs_path.contains('\u{FFFD}') {
        return Err(anyhow!(
            "recorded path {abs_path:?} contains characters lost in a non-UTF-8 \
             conversion; restoring would write to the wrong path"
        ));
    }
    Ok(())
}

fn atomic_write(target: &Path, data: &[u8], mode: Option<u32>) -> Result<()> {
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    std::fs::create_dir_all(&dir)?;
    let fname = target
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| "restored".to_string());
    // The `.tmp` suffix matters: the daemon's editor-temp filter excludes it,
    // so the temp file is never recorded even when the write and the rename
    // land in different debounce windows.
    let tmp = dir.join(format!(".{fname}.allwatch.tmp"));
    std::fs::write(&tmp, data)?;
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(m));
    }
    #[cfg(not(unix))]
    let _ = mode;
    std::fs::rename(&tmp, target)?;
    Ok(())
}

fn content_revision(
    file_id: i64,
    data: &[u8],
    mode: Option<u32>,
    at: i64,
    change_set_id: Option<i64>,
) -> NewRevision {
    NewRevision {
        file_id,
        hash: Some(blobs::hash(data)),
        compressed: blobs::compress(data, RESTORE_ZSTD_LEVEL).ok(),
        size_orig: data.len() as u64,
        zstd_level: RESTORE_ZSTD_LEVEL,
        captured_at: at,
        mode_bits: mode,
        event_kind: EventKind::Modify,
        change_set_id,
        old_rel_path: None,
        is_binary: false,
    }
}

fn deletion_revision(file_id: i64, at: i64, change_set_id: Option<i64>) -> NewRevision {
    NewRevision {
        file_id,
        hash: None,
        compressed: None,
        size_orig: 0,
        zstd_level: RESTORE_ZSTD_LEVEL,
        captured_at: at,
        mode_bits: None,
        event_kind: EventKind::Delete,
        change_set_id,
        old_rel_path: None,
        is_binary: false,
    }
}

/// Restore `revision_id` to its file's recorded path. Returns the written path.
///
/// When `expected_abs_path` is `Some`, the revision must belong to that file or
/// the restore is refused — this guards the CLI's `restore <file> --revision <id>`
/// against silently rewriting a *different* file when the id belongs elsewhere.
pub fn restore_revision(
    db_path: &Path,
    revision_id: i64,
    expected_abs_path: Option<&Path>,
) -> Result<PathBuf> {
    let mut store = Store::open(db_path)?;

    let rev = revisions::get(store.conn(), revision_id)?
        .ok_or_else(|| anyhow!("revision {revision_id} not found"))?;
    let content = revisions::content(store.conn(), revision_id)?.ok_or_else(|| {
        anyhow!("revision {revision_id} is a deletion marker; nothing to restore")
    })?;
    let file = files::get(store.conn(), rev.file_id)?
        .ok_or_else(|| anyhow!("file for revision {revision_id} no longer tracked"))?;
    check_path_roundtrips(&file.abs_path)?;

    let target = PathBuf::from(&file.abs_path);

    if let Some(expected) = expected_abs_path {
        let canon = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        if canon(expected) != canon(&target) {
            return Err(anyhow!(
                "revision {revision_id} belongs to {}, not {} — pass the right --revision for this file",
                target.display(),
                expected.display()
            ));
        }
    }
    let current = std::fs::read(&target).ok();

    atomic_write(&target, &content, rev.mode_bits)?;

    let now = util::now_unix();
    let file_id = rev.file_id;
    let mode = rev.mode_bits;
    store.transaction(move |c| {
        let cs = change_sets::insert_system(c, "restore", "restore", now)?;
        // 1. Capture the pre-restore state so the restore can be undone.
        match &current {
            Some(old) => {
                revisions::insert(c, &content_revision(file_id, old, None, now, Some(cs)))?;
            }
            None => {
                revisions::insert(c, &deletion_revision(file_id, now, Some(cs)))?;
            }
        }
        // 2. Record the restored content as the new current state.
        revisions::insert(c, &content_revision(file_id, &content, mode, now, Some(cs)))?;
        meta::bump_change_seq(c)?;
        Ok(())
    })?;

    Ok(target)
}

/// The outcome of rolling back to a change set.
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct RollbackReport {
    pub restored: Vec<PathBuf>,
    pub deleted: Vec<PathBuf>,
    pub skipped: Vec<(PathBuf, String)>,
    pub undo_change_set_id: i64,
}

enum Action {
    Write(Vec<u8>, Option<u32>),
    Remove,
}

/// Roll the working tree back to the state captured by `change_set_id`.
///
/// Every file the change set touched is restored to its recorded state at that
/// moment (deletion markers remove the file). For a user **label** — a full
/// project snapshot — any currently-present tracked file that is *not* a member
/// (i.e. created after the label) is also removed, for a true rollback.
///
/// The current on-disk state of every affected file is first snapshotted into a
/// single system change set, so the whole rollback is itself undoable via
/// `restore_changeset(undo_change_set_id)`. DB recording is transactional;
/// disk writes are atomic per file and best-effort overall (failures are
/// reported in `skipped`, not rolled back).
pub fn restore_changeset(db_path: &Path, change_set_id: i64) -> Result<RollbackReport> {
    let mut store = Store::open(db_path)?;

    let cs = change_sets::get(store.conn(), change_set_id)?
        .ok_or_else(|| anyhow!("change set {change_set_id} not found"))?;
    let mut members = change_sets::revisions_in(store.conn(), change_set_id)?;

    // A change set can hold several revisions of one file (the coalescer reuses
    // an auto set for up to a minute of edits). The state "at" the change set
    // is each file's newest member revision; keep only that one so the apply
    // order is well-defined and the undo set holds no duplicates.
    let newest: HashMap<i64, i64> = members.iter().fold(HashMap::new(), |mut acc, m| {
        let e = acc.entry(m.file_id).or_insert(m.revision_id);
        *e = (*e).max(m.revision_id);
        acc
    });
    members.retain(|m| newest[&m.file_id] == m.revision_id);

    // Phase 1: plan every file's target state (read-only).
    let mut plan: Vec<(i64, PathBuf, Action)> = Vec::new();
    let mut skipped: Vec<(PathBuf, String)> = Vec::new();
    for m in &members {
        let abs = PathBuf::from(&m.abs_path);
        if let Err(e) = check_path_roundtrips(&m.abs_path) {
            skipped.push((abs, e.to_string()));
            continue;
        }
        match m.blob_hash.as_deref() {
            None => plan.push((m.file_id, abs, Action::Remove)),
            Some(hash) => match blobs::read(store.conn(), hash)? {
                Some(bytes) => plan.push((m.file_id, abs, Action::Write(bytes, m.mode_bits))),
                None => skipped.push((abs, "content evicted by retention".to_string())),
            },
        }
    }

    // A label is a whole-project snapshot: remove files created since the label.
    if cs.is_label() {
        let member_files: HashSet<i64> = members.iter().map(|m| m.file_id).collect();
        for src in sources::list_active(store.conn())? {
            for f in files::list_for_source(store.conn(), src.id)? {
                if f.deleted || member_files.contains(&f.id) {
                    continue;
                }
                let abs = PathBuf::from(&f.abs_path);
                if abs.exists() {
                    plan.push((f.id, abs, Action::Remove));
                }
            }
        }
    }

    // Phase 2: snapshot current state into one undo change set (transactional).
    let now = util::now_unix();
    let undo_id = store.transaction(|c| {
        let undo = change_sets::insert_system(
            c,
            &format!("revert of change set {change_set_id}"),
            "restore",
            now,
        )?;
        for (file_id, abs, _) in &plan {
            // Force-record so the undo set is complete even when current content
            // matches the file's latest revision (the steady-state case).
            match std::fs::read(abs).ok() {
                Some(bytes) => {
                    revisions::insert_forced(
                        c,
                        &content_revision(*file_id, &bytes, None, now, Some(undo)),
                    )?;
                }
                None => {
                    revisions::insert_forced(c, &deletion_revision(*file_id, now, Some(undo)))?;
                }
            }
        }
        Ok(undo)
    })?;

    // Phase 3: apply to disk (atomic per file, best-effort overall).
    let mut restored = Vec::new();
    let mut deleted = Vec::new();
    for (_, abs, action) in &plan {
        match action {
            Action::Write(bytes, mode) => match atomic_write(abs, bytes, *mode) {
                Ok(()) => restored.push(abs.clone()),
                Err(e) => skipped.push((abs.clone(), format!("write failed: {e}"))),
            },
            Action::Remove => match std::fs::remove_file(abs) {
                Ok(()) => deleted.push(abs.clone()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => skipped.push((abs.clone(), format!("remove failed: {e}"))),
            },
        }
    }

    // Phase 4: record the reverted state as the new current, and signal the TUI.
    store.transaction(|c| {
        for (file_id, _, action) in &plan {
            match action {
                Action::Write(bytes, mode) => {
                    revisions::insert(c, &content_revision(*file_id, bytes, *mode, now, None))?;
                }
                Action::Remove => {
                    revisions::insert(c, &deletion_revision(*file_id, now, None))?;
                }
            }
        }
        meta::bump_change_seq(c)?;
        Ok(())
    })?;

    Ok(RollbackReport {
        restored,
        deleted,
        skipped,
        undo_change_set_id: undo_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::revisions::{EventKind, Outcome};
    use crate::store::sources;

    #[test]
    fn restores_old_content_and_records_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "new").unwrap();
        let db = dir.path().join("history.db");

        let old_id = {
            let mut store = Store::open(&db).unwrap();
            store
                .transaction(|c| {
                    let sid = sources::upsert(c, "/r", "r", "explicit", false, true, 1)?;
                    let fid = files::upsert(c, sid, "a.txt", &file.to_string_lossy(), 1)?;
                    let old =
                        match revisions::insert(c, &content_revision(fid, b"old", None, 10, None))?
                        {
                            Outcome::Inserted(id) => id,
                            Outcome::Skipped => panic!("expected insert"),
                        };
                    revisions::insert(c, &content_revision(fid, b"new", None, 20, None))?;
                    Ok(old)
                })
                .unwrap()
        };

        let target = restore_revision(&db, old_id, None).unwrap();
        assert_eq!(target, file);
        assert_eq!(std::fs::read(&file).unwrap(), b"old");

        // Restoring with a mismatched expected path is refused.
        assert!(restore_revision(&db, old_id, Some(Path::new("/nope/other.txt"))).is_err());

        // The restore is recorded as the newest revision.
        let store = Store::open_readonly(&db).unwrap();
        let fid = files::find_id(store.conn(), 1, "a.txt").unwrap().unwrap();
        let revs = revisions::list_for_file(store.conn(), fid).unwrap();
        assert_eq!(revs[0].event_kind, EventKind::Modify.as_str());
        let latest = revisions::content(store.conn(), revs[0].id)
            .unwrap()
            .unwrap();
        assert_eq!(latest, b"old");
    }

    #[test]
    fn rolls_back_changeset_and_is_undoable() {
        use crate::store::change_sets;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        let db = dir.path().join("history.db");
        std::fs::write(&file, "v1").unwrap();

        let cs = {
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
                    let cs = change_sets::open_auto(c, 10)?;
                    revisions::insert(c, &content_revision(fid, b"v1", None, 10, Some(cs)))?;
                    Ok(cs)
                })
                .unwrap()
        };

        // The file moves on after the change set.
        std::fs::write(&file, "v2-modified").unwrap();

        let report = restore_changeset(&db, cs).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"v1");
        assert_eq!(report.restored.len(), 1);
        assert!(report.undo_change_set_id > 0);

        // The undo set captured the pre-rollback state, so the revert is reversible.
        restore_changeset(&db, report.undo_change_set_id).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"v2-modified");
    }

    #[test]
    fn rollback_uses_the_newest_member_revision_per_file() {
        use crate::store::change_sets;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        let db = dir.path().join("history.db");
        std::fs::write(&file, "later").unwrap();

        // One change set holding two revisions of the same file (a coalesced
        // burst of edits): the rollback target is the newest of the two.
        let cs = {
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
                    let cs = change_sets::open_auto(c, 10)?;
                    revisions::insert(c, &content_revision(fid, b"v1", None, 10, Some(cs)))?;
                    revisions::insert(c, &content_revision(fid, b"v2", None, 11, Some(cs)))?;
                    Ok(cs)
                })
                .unwrap()
        };

        let report = restore_changeset(&db, cs).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"v2", "newest member wins");
        assert_eq!(report.restored.len(), 1, "the file is written exactly once");
    }

    #[test]
    fn label_rollback_removes_files_created_after() {
        use crate::store::change_sets;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("history.db");
        let a = dir.path().join("a.txt");
        std::fs::write(&a, "A").unwrap();

        let label = {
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
                    let fid = files::upsert(c, sid, "a.txt", &a.to_string_lossy(), 1)?;
                    revisions::insert(c, &content_revision(fid, b"A", None, 10, None))?;
                    change_sets::insert_label(c, "snap", 11)
                })
                .unwrap()
        };

        // A new tracked file appears after the label.
        let b = dir.path().join("b.txt");
        std::fs::write(&b, "B").unwrap();
        {
            let mut store = Store::open(&db).unwrap();
            store
                .transaction(|c| {
                    let sid = sources::find_by_path(c, dir.path().to_str().unwrap())?
                        .unwrap()
                        .id;
                    let fid = files::upsert(c, sid, "b.txt", &b.to_string_lossy(), 12)?;
                    revisions::insert(c, &content_revision(fid, b"B", None, 12, None))?;
                    Ok(())
                })
                .unwrap();
        }

        let report = restore_changeset(&db, label).unwrap();
        assert_eq!(std::fs::read(&a).unwrap(), b"A");
        assert!(
            !b.exists(),
            "file created after the label is removed on rollback"
        );
        assert!(report.deleted.iter().any(|p| p == &b));

        // And recreated when the rollback is undone.
        restore_changeset(&db, report.undo_change_set_id).unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), b"B");
    }
}
