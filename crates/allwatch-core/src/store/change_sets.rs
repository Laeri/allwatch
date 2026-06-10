//! `change_sets` table: grouping revisions into logical changes, user labels,
//! and system markers. A revision belongs to at most one change set.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

use super::revisions::EventKind;
use super::{files, revisions, sources};

pub const KIND_AUTO: &str = "auto";
pub const KIND_USER_LABEL: &str = "user-label";
pub const KIND_SYSTEM: &str = "system";

/// A change set to insert.
#[derive(Debug, Clone)]
pub struct NewChangeSet {
    pub captured_at: i64,
    pub kind: &'static str,
    pub label: Option<String>,
    pub note: Option<String>,
    pub origin: &'static str,
    pub pinned: bool,
}

/// A change set row with member counts.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChangeSetRow {
    pub id: i64,
    pub captured_at: i64,
    pub kind: String,
    pub label: Option<String>,
    pub note: Option<String>,
    pub origin: String,
    pub pinned: bool,
    pub rev_count: i64,
    pub file_count: i64,
}

impl ChangeSetRow {
    pub fn is_label(&self) -> bool {
        self.kind == KIND_USER_LABEL
    }

    /// A display name: the label, or a synthesized one for auto/system sets.
    pub fn display_label(&self) -> String {
        match &self.label {
            Some(l) => l.clone(),
            None if self.kind == KIND_AUTO => "changes".to_string(),
            None => self.kind.clone(),
        }
    }
}

/// A revision belonging to a change set, joined with its file for display.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChangeSetMember {
    pub revision_id: i64,
    pub file_id: i64,
    pub rel_path: String,
    pub abs_path: String,
    pub event_kind: String,
    #[serde(serialize_with = "crate::util::serde_hex::serialize_opt")]
    pub blob_hash: Option<Vec<u8>>,
    pub mode_bits: Option<u32>,
    pub size_orig: i64,
    pub is_binary: bool,
}

impl ChangeSetMember {
    pub fn is_deletion(&self) -> bool {
        self.blob_hash.is_none()
    }
}

/// Insert a change set, returning its id.
pub fn insert(conn: &Connection, cs: &NewChangeSet) -> Result<i64> {
    conn.execute(
        "INSERT INTO change_sets(captured_at, kind, label, note, origin, pinned)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            cs.captured_at,
            cs.kind,
            cs.label,
            cs.note,
            cs.origin,
            cs.pinned as i64
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Open an anonymous `auto` change set for grouping live edits.
pub fn open_auto(conn: &Connection, at: i64) -> Result<i64> {
    insert(
        conn,
        &NewChangeSet {
            captured_at: at,
            kind: KIND_AUTO,
            label: None,
            note: None,
            origin: "external",
            pinned: false,
        },
    )
}

/// Create a system change set (e.g. the initial scan or a restore snapshot).
pub fn insert_system(conn: &Connection, label: &str, origin: &'static str, at: i64) -> Result<i64> {
    insert(
        conn,
        &NewChangeSet {
            captured_at: at,
            kind: KIND_SYSTEM,
            label: Some(label.to_string()),
            note: None,
            origin,
            pinned: false,
        },
    )
}

/// Create a user label pinning the current state of every tracked file.
///
/// Each non-deleted file gets a forced snapshot revision referencing its current
/// content blob, tagged to the (pinned) label change set so retention/GC never
/// evicts it — giving a durable point to roll back to.
pub fn insert_label(conn: &Connection, name: &str, at: i64) -> Result<i64> {
    let cs_id = insert(
        conn,
        &NewChangeSet {
            captured_at: at,
            kind: KIND_USER_LABEL,
            label: Some(name.to_string()),
            note: None,
            origin: "external",
            pinned: true,
        },
    )?;
    for src in sources::list_active(conn)? {
        for file in files::list_for_source(conn, src.id)? {
            if file.deleted {
                continue;
            }
            let Some(head) = revisions::latest(conn, file.id)? else {
                continue;
            };
            let Some(hash) = head.blob_hash.as_deref() else {
                continue; // currently deleted on disk — nothing to pin
            };
            revisions::insert_ref(
                conn,
                file.id,
                Some(hash),
                head.mode_bits,
                head.size_orig,
                at,
                EventKind::Modify,
                Some(cs_id),
            )?;
        }
    }
    Ok(cs_id)
}

const LIST_SELECT: &str = "\
SELECT cs.id, cs.captured_at, cs.kind, cs.label, cs.note, cs.origin, cs.pinned,
       COUNT(r.id), COUNT(DISTINCT r.file_id)
FROM change_sets cs
LEFT JOIN revisions r ON r.change_set_id = cs.id";

fn row_to_changeset(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChangeSetRow> {
    Ok(ChangeSetRow {
        id: r.get(0)?,
        captured_at: r.get(1)?,
        kind: r.get(2)?,
        label: r.get(3)?,
        note: r.get(4)?,
        origin: r.get(5)?,
        pinned: r.get::<_, i64>(6)? != 0,
        rev_count: r.get(7)?,
        file_count: r.get(8)?,
    })
}

/// List change sets newest-first with revision/file counts. When `labeled_only`,
/// only user labels are returned.
pub fn list(conn: &Connection, labeled_only: bool, limit: i64) -> Result<Vec<ChangeSetRow>> {
    let where_clause = if labeled_only {
        "WHERE cs.kind = 'user-label'"
    } else {
        ""
    };
    let sql = format!(
        "{LIST_SELECT} {where_clause} GROUP BY cs.id ORDER BY cs.captured_at DESC, cs.id DESC LIMIT ?1"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params![limit], row_to_changeset)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Fetch a single change set with its counts.
pub fn get(conn: &Connection, id: i64) -> Result<Option<ChangeSetRow>> {
    let sql = format!("{LIST_SELECT} WHERE cs.id = ?1 GROUP BY cs.id");
    Ok(conn
        .query_row(&sql, params![id], row_to_changeset)
        .optional()?)
}

/// The revisions in a change set, joined with file paths, ordered by path.
pub fn revisions_in(conn: &Connection, change_set_id: i64) -> Result<Vec<ChangeSetMember>> {
    let mut stmt = conn.prepare(
        "SELECT r.id, r.file_id, f.rel_path, f.abs_path, r.event_kind, r.blob_hash, r.mode_bits, r.size_orig,
                COALESCE(b.is_binary, 0)
         FROM revisions r
         JOIN files f ON f.id = r.file_id
         LEFT JOIN blobs b ON b.hash = r.blob_hash
         WHERE r.change_set_id = ?1
         ORDER BY f.rel_path, r.id",
    )?;
    let rows = stmt
        .query_map(params![change_set_id], |r| {
            Ok(ChangeSetMember {
                revision_id: r.get(0)?,
                file_id: r.get(1)?,
                rel_path: r.get(2)?,
                abs_path: r.get(3)?,
                event_kind: r.get(4)?,
                blob_hash: r.get(5)?,
                mode_bits: r.get(6)?,
                size_orig: r.get(7)?,
                is_binary: r.get::<_, i64>(8)? != 0,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Delete change sets that have no member revisions left (pinned ones are kept).
/// Returns the number removed.
pub fn delete_orphans(conn: &Connection) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM change_sets
         WHERE pinned = 0
           AND id NOT IN (SELECT DISTINCT change_set_id FROM revisions WHERE change_set_id IS NOT NULL)",
        [],
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::revisions::NewRevision;
    use crate::store::{Store, blobs};

    fn content_rev(file_id: i64, body: &[u8], at: i64, cs: Option<i64>) -> NewRevision {
        let mut r = NewRevision::content(
            file_id,
            blobs::hash(body),
            blobs::compress(body, 9).unwrap(),
            body.len() as u64,
            9,
            at,
            Some(0o644),
            EventKind::Create,
        );
        r.change_set_id = cs;
        r
    }

    /// A source with `files`, each given one content revision.
    fn store_with_files(files_in: &[(&str, &[u8])]) -> (Store, i64) {
        let mut store = Store::open_in_memory().unwrap();
        let sid = store
            .transaction(|c| {
                let sid = sources::upsert(c, "/tmp/repo", "repo", "explicit", true, true, 1)?;
                for (rel, body) in files_in {
                    let abs = format!("/tmp/repo/{rel}");
                    let fid = files::upsert(c, sid, rel, &abs, 1)?;
                    revisions::insert(c, &content_rev(fid, body, 1, None))?;
                }
                Ok(sid)
            })
            .unwrap();
        (store, sid)
    }

    #[test]
    fn insert_label_pins_a_snapshot_of_every_tracked_file() {
        let (mut store, _sid) = store_with_files(&[("a.txt", b"alpha"), ("b.txt", b"beta")]);
        let cs = store
            .transaction(|c| insert_label(c, "before refactor", 100))
            .unwrap();

        let row = get(store.conn(), cs).unwrap().unwrap();
        assert!(row.is_label());
        assert!(row.pinned, "label revisions must survive GC");
        assert_eq!(row.rev_count, 2);
        assert_eq!(row.file_count, 2);

        // Members are joined with file paths, ordered by path.
        let members = revisions_in(store.conn(), cs).unwrap();
        let paths: Vec<&str> = members.iter().map(|m| m.rel_path.as_str()).collect();
        assert_eq!(paths, ["a.txt", "b.txt"]);

        // Only this user label is returned by the labeled-only listing.
        let labels = list(store.conn(), true, 10).unwrap();
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[0].id, cs);
    }

    #[test]
    fn insert_label_skips_deleted_files() {
        let (mut store, sid) = store_with_files(&[("a.txt", b"alpha"), ("gone.txt", b"x")]);
        // Delete gone.txt: it should not be pinned by the label.
        store
            .transaction(|c| {
                let fid = files::find_id(c, sid, "gone.txt")?.unwrap();
                revisions::insert(
                    c,
                    &NewRevision {
                        file_id: fid,
                        hash: None,
                        compressed: None,
                        size_orig: 0,
                        zstd_level: 9,
                        captured_at: 2,
                        mode_bits: None,
                        event_kind: EventKind::Delete,
                        change_set_id: None,
                        old_rel_path: None,
                        is_binary: false,
                    },
                )?;
                Ok(())
            })
            .unwrap();
        let cs = store.transaction(|c| insert_label(c, "snap", 100)).unwrap();
        let members = revisions_in(store.conn(), cs).unwrap();
        let paths: Vec<&str> = members.iter().map(|m| m.rel_path.as_str()).collect();
        assert_eq!(paths, ["a.txt"]);
    }

    #[test]
    fn delete_orphans_removes_memberless_sets_but_keeps_pinned() {
        let (mut store, sid) = store_with_files(&[("a.txt", b"alpha")]);
        let (empty_auto, pinned_empty, used_auto) = store
            .transaction(|c| {
                let empty_auto = open_auto(c, 10)?; // no members -> orphan
                let pinned_empty = insert(
                    c,
                    &NewChangeSet {
                        captured_at: 10,
                        kind: KIND_USER_LABEL,
                        label: Some("keep me".into()),
                        note: None,
                        origin: "external",
                        pinned: true,
                    },
                )?; // pinned, no members -> must survive
                let used_auto = open_auto(c, 20)?;
                let fid = files::find_id(c, sid, "a.txt")?.unwrap();
                revisions::insert(c, &content_rev(fid, b"changed", 21, Some(used_auto)))?;
                Ok((empty_auto, pinned_empty, used_auto))
            })
            .unwrap();

        let removed = store.transaction(delete_orphans).unwrap();
        assert_eq!(removed, 1);
        assert!(get(store.conn(), empty_auto).unwrap().is_none());
        assert!(get(store.conn(), pinned_empty).unwrap().is_some());
        assert!(get(store.conn(), used_auto).unwrap().is_some());
    }

    #[test]
    fn display_label_synthesizes_names_per_kind() {
        let base = ChangeSetRow {
            id: 1,
            captured_at: 0,
            kind: KIND_AUTO.to_string(),
            label: None,
            note: None,
            origin: "external".to_string(),
            pinned: false,
            rev_count: 0,
            file_count: 0,
        };
        assert_eq!(base.display_label(), "changes");
        assert!(!base.is_label());

        let labeled = ChangeSetRow {
            kind: KIND_USER_LABEL.to_string(),
            label: Some("v1.0".to_string()),
            ..base.clone()
        };
        assert_eq!(labeled.display_label(), "v1.0");
        assert!(labeled.is_label());

        let system = ChangeSetRow {
            kind: KIND_SYSTEM.to_string(),
            label: None,
            ..base
        };
        assert_eq!(system.display_label(), "system");
        assert!(!system.is_label());
    }
}
