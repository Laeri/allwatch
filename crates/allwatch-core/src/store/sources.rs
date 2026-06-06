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
