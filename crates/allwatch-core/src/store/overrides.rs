//! `track_overrides` table operations (gitignore re-include allowlist).

use anyhow::Result;
use rusqlite::{params, Connection};

/// Add a glob override. `source_id == None` makes it global.
pub fn add(conn: &Connection, source_id: Option<i64>, glob: &str, now: i64) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO track_overrides(source_id, glob, created_at)
         VALUES (?1, ?2, ?3)",
        params![source_id, glob, now],
    )?;
    Ok(())
}

/// List globs that apply to a source: its own plus all global overrides.
pub fn list_effective(conn: &Connection, source_id: i64) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT glob FROM track_overrides WHERE source_id IS NULL OR source_id = ?1",
    )?;
    let rows = stmt
        .query_map(params![source_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{sources, Store};

    fn two_sources() -> (Store, i64, i64) {
        let mut store = Store::open_in_memory().unwrap();
        let (a, b) = store
            .transaction(|c| {
                let a = sources::upsert(c, "/tmp/a", "a", "explicit", true, true, 1)?;
                let b = sources::upsert(c, "/tmp/b", "b", "explicit", true, true, 1)?;
                Ok((a, b))
            })
            .unwrap();
        (store, a, b)
    }

    #[test]
    fn list_effective_merges_global_and_source_specific() {
        let (store, a, b) = two_sources();
        add(store.conn(), None, "**/*.global", 1).unwrap(); // global
        add(store.conn(), Some(a), "**/a-only.txt", 1).unwrap(); // source a only
        add(store.conn(), Some(b), "**/b-only.txt", 1).unwrap(); // source b only

        let mut for_a = list_effective(store.conn(), a).unwrap();
        for_a.sort();
        assert_eq!(for_a, ["**/*.global", "**/a-only.txt"]);

        let mut for_b = list_effective(store.conn(), b).unwrap();
        for_b.sort();
        assert_eq!(for_b, ["**/*.global", "**/b-only.txt"]);
    }

    #[test]
    fn add_is_idempotent() {
        let (store, a, _b) = two_sources();
        add(store.conn(), Some(a), "**/dup.txt", 1).unwrap();
        add(store.conn(), Some(a), "**/dup.txt", 2).unwrap(); // INSERT OR IGNORE
        add(store.conn(), None, "**/g.txt", 1).unwrap();
        add(store.conn(), None, "**/g.txt", 2).unwrap();
        assert_eq!(list_effective(store.conn(), a).unwrap().len(), 2);
    }
}
