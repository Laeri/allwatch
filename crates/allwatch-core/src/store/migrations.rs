//! Schema versioning via `PRAGMA user_version`.

use anyhow::Result;
use rusqlite::Connection;

const SCHEMA: &str = include_str!("schema.sql");
const CURRENT_VERSION: i64 = 2;

/// v1 → v2: change sets, rename tracking, and the binary flag. Applied only to
/// existing v1 databases; fresh databases get these from `schema.sql` directly,
/// so the non-idempotent `ADD COLUMN`s here run at most once per database.
const MIGRATION_V2: &str = "\
CREATE TABLE IF NOT EXISTS change_sets (
    id          INTEGER PRIMARY KEY,
    captured_at INTEGER NOT NULL,
    kind        TEXT NOT NULL,
    label       TEXT,
    note        TEXT,
    origin      TEXT NOT NULL DEFAULT 'external',
    pinned      INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_cs_time ON change_sets(captured_at);
ALTER TABLE revisions ADD COLUMN change_set_id INTEGER REFERENCES change_sets(id) ON DELETE SET NULL;
ALTER TABLE revisions ADD COLUMN old_rel_path TEXT;
CREATE INDEX IF NOT EXISTS idx_rev_changeset ON revisions(change_set_id);
ALTER TABLE blobs ADD COLUMN is_binary INTEGER NOT NULL DEFAULT 0;
";

/// Apply migrations to bring `conn` up to [`CURRENT_VERSION`].
///
/// To evolve the schema later, do NOT just edit `schema.sql` (it only runs on a
/// fresh DB). Instead bump `CURRENT_VERSION` and add a stepwise migration, e.g.:
/// ```ignore
/// if version < 2 { conn.execute_batch("ALTER TABLE blobs ADD COLUMN ...;")?; }
/// ```
/// so existing databases are upgraded in order.
pub fn migrate(conn: &Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < 1 {
        // Fresh database: born at the current schema (includes v2 columns).
        conn.execute_batch(SCHEMA)?;
    } else if version < 2 {
        // Existing v1 database: upgrade in place.
        conn.execute_batch(MIGRATION_V2)?;
    }
    // Future stepwise migrations go here, guarded by `else if version < N`.
    if version != CURRENT_VERSION {
        conn.pragma_update(None, "user_version", CURRENT_VERSION)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_column(conn: &Connection, table: &str, col: &str) -> bool {
        let sql = format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1");
        conn.query_row(&sql, [col], |r| r.get::<_, i64>(0)).unwrap() == 1
    }

    #[test]
    fn upgrades_v1_database_to_v2() {
        let conn = Connection::open_in_memory().unwrap();
        // A v1 database: the original core tables without the v2 additions.
        conn.execute_batch(
            "CREATE TABLE blobs(hash BLOB PRIMARY KEY, size_orig INTEGER, size_stored INTEGER,
                 zstd_level INTEGER, content BLOB, refcount INTEGER, created_at INTEGER);
             CREATE TABLE files(id INTEGER PRIMARY KEY, source_id INTEGER, rel_path TEXT,
                 abs_path TEXT, first_seen_at INTEGER, last_seen_at INTEGER, deleted INTEGER);
             CREATE TABLE revisions(id INTEGER PRIMARY KEY, file_id INTEGER, blob_hash BLOB,
                 captured_at INTEGER, mode_bits INTEGER, event_kind TEXT, size_orig INTEGER);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();

        migrate(&conn).unwrap();

        let v: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, 2);
        // The v2 additions are present and the existing tables/data are intact.
        conn.query_row("SELECT COUNT(*) FROM change_sets", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap();
        assert!(has_column(&conn, "revisions", "change_set_id"));
        assert!(has_column(&conn, "revisions", "old_rel_path"));
        assert!(has_column(&conn, "blobs", "is_binary"));

        // Idempotent: re-running migrate on a v2 database does nothing harmful.
        migrate(&conn).unwrap();
    }

    #[test]
    fn fresh_database_is_born_at_v2() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        let v: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, 2);
        assert!(has_column(&conn, "revisions", "change_set_id"));
        assert!(has_column(&conn, "blobs", "is_binary"));
    }
}
