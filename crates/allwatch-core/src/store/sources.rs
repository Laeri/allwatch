//! `watch_sources` table operations.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, Clone, serde::Serialize)]
#[allow(dead_code)] // mirrors the DB row; not every column is read yet
pub struct SourceRow {
    pub id: i64,
    pub path: String,
    pub label: String,
    pub kind: String,
    pub is_git_repo: bool,
    pub respect_gitignore: bool,
    pub active: bool,
}

/// Insert or update a watch source keyed by its canonical `path`. Reactivates a
/// previously deactivated source. Returns the source id.
#[allow(clippy::too_many_arguments)]
pub fn upsert(
    conn: &Connection,
    path: &str,
    label: &str,
    kind: &str,
    is_git_repo: bool,
    respect_gitignore: bool,
    now: i64,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO watch_sources(path, label, kind, is_git_repo, respect_gitignore, active, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)
         ON CONFLICT(path) DO UPDATE SET
            label = ?2, kind = ?3, is_git_repo = ?4, respect_gitignore = ?5, active = 1",
        params![path, label, kind, is_git_repo as i64, respect_gitignore as i64, now],
    )?;
    let id: i64 = conn.query_row(
        "SELECT id FROM watch_sources WHERE path = ?1",
        params![path],
        |r| r.get(0),
    )?;
    Ok(id)
}

/// List active sources, ordered by label.
pub fn list_active(conn: &Connection) -> Result<Vec<SourceRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, path, label, kind, is_git_repo, respect_gitignore, active
         FROM watch_sources WHERE active = 1 ORDER BY label, path",
    )?;
    let rows = stmt
        .query_map([], row_to_source)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Per-source rollup counts for the `overview` command.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SourceStats {
    pub source_id: i64,
    pub files: i64,
    pub revisions: i64,
    /// `MAX(captured_at)` over the source's revisions; `None` if it has none.
    pub last_change_at: Option<i64>,
}

/// File/revision counts and last-change time grouped by source. Sources with no
/// files are absent from the result (the caller defaults them to zero).
pub fn stats(conn: &Connection) -> Result<Vec<SourceStats>> {
    let mut stmt = conn.prepare(
        "SELECT f.source_id, COUNT(DISTINCT f.id), COUNT(r.id), MAX(r.captured_at)
         FROM files f LEFT JOIN revisions r ON r.file_id = f.id
         GROUP BY f.source_id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(SourceStats {
                source_id: r.get(0)?,
                files: r.get(1)?,
                revisions: r.get(2)?,
                last_change_at: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Look up a source by path.
#[allow(dead_code)] // used by the daemon integration test
pub fn find_by_path(conn: &Connection, path: &str) -> Result<Option<SourceRow>> {
    Ok(conn
        .query_row(
            "SELECT id, path, label, kind, is_git_repo, respect_gitignore, active
             FROM watch_sources WHERE path = ?1",
            params![path],
            row_to_source,
        )
        .optional()?)
}

/// Deactivate any active source whose path is not in `keep_paths` (history retained).
pub fn deactivate_missing(conn: &Connection, keep_paths: &[String]) -> Result<()> {
    let mut stmt = conn.prepare("SELECT id, path FROM watch_sources WHERE active = 1")?;
    let existing: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, path) in existing {
        if !keep_paths.iter().any(|p| p == &path) {
            conn.execute(
                "UPDATE watch_sources SET active = 0 WHERE id = ?1",
                params![id],
            )?;
        }
    }
    Ok(())
}

fn row_to_source(r: &rusqlite::Row<'_>) -> rusqlite::Result<SourceRow> {
    Ok(SourceRow {
        id: r.get(0)?,
        path: r.get(1)?,
        label: r.get(2)?,
        kind: r.get(3)?,
        is_git_repo: r.get::<_, i64>(4)? != 0,
        respect_gitignore: r.get::<_, i64>(5)? != 0,
        active: r.get::<_, i64>(6)? != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn upsert_reactivates_a_deactivated_source() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .transaction(|c| {
                let id = upsert(c, "/tmp/repo", "repo", "explicit", true, true, 1)?;
                // Drop it from the keep-set: deactivated, but the row (history) stays.
                deactivate_missing(c, &[])?;
                assert!(!find_by_path(c, "/tmp/repo")?.unwrap().active);
                assert!(list_active(c)?.is_empty());
                // Re-upserting the same path reactivates it and keeps the id.
                let again = upsert(c, "/tmp/repo", "repo", "explicit", true, true, 2)?;
                assert_eq!(id, again);
                assert!(find_by_path(c, "/tmp/repo")?.unwrap().active);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn deactivate_missing_keeps_listed_paths_active() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .transaction(|c| {
                upsert(c, "/tmp/a", "a", "explicit", true, true, 1)?;
                upsert(c, "/tmp/b", "b", "explicit", true, true, 1)?;
                deactivate_missing(c, &["/tmp/a".to_string()])?;
                let active: Vec<String> = list_active(c)?.into_iter().map(|s| s.path).collect();
                assert_eq!(active, ["/tmp/a"]);
                // The deactivated source is retained, just inactive.
                assert!(!find_by_path(c, "/tmp/b")?.unwrap().active);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn stats_rolls_up_files_and_revisions_per_source() {
        use crate::store::blobs;
        use crate::store::files;
        use crate::store::revisions::{self, EventKind, NewRevision};

        let mut store = Store::open_in_memory().unwrap();
        let (a_id, b_id) = store
            .transaction(|c| {
                let a = upsert(c, "/tmp/a", "a", "explicit", true, true, 1)?;
                let b = upsert(c, "/tmp/b", "b", "explicit", true, true, 1)?;
                // Source a: two files, three revisions total (newest at t=30).
                let f1 = files::upsert(c, a, "x.txt", "/tmp/a/x.txt", 1)?;
                let f2 = files::upsert(c, a, "y.txt", "/tmp/a/y.txt", 1)?;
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
                revisions::insert(c, &rev(f1, b"x1", 10))?;
                revisions::insert(c, &rev(f1, b"x2", 30))?;
                revisions::insert(c, &rev(f2, b"y1", 20))?;
                Ok((a, b))
            })
            .unwrap();

        let stats = stats(store.conn()).unwrap();
        let a = stats.iter().find(|s| s.source_id == a_id).unwrap();
        assert_eq!(a.files, 2);
        assert_eq!(a.revisions, 3);
        assert_eq!(a.last_change_at, Some(30));
        // Source b has no files, so it does not appear in the grouped result.
        assert!(stats.iter().all(|s| s.source_id != b_id));
    }

    #[test]
    fn list_active_is_ordered_by_label() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .transaction(|c| {
                upsert(c, "/tmp/z", "zebra", "explicit", true, true, 1)?;
                upsert(c, "/tmp/a", "apple", "explicit", true, true, 1)?;
                Ok(())
            })
            .unwrap();
        let labels: Vec<String> = list_active(store.conn())
            .unwrap()
            .into_iter()
            .map(|s| s.label)
            .collect();
        assert_eq!(labels, ["apple", "zebra"]);
    }
}
