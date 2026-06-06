//! `meta` key/value table and DB size helpers.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

pub const CHANGE_SEQ: &str = "change_seq";
pub const LAST_GC_AT: &str = "last_gc_at";
pub const LAST_VACUUM_AT: &str = "last_vacuum_at";

pub fn get(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?)
}

pub fn set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = ?2",
        params![key, value],
    )?;
    Ok(())
}

pub fn get_i64(conn: &Connection, key: &str) -> Result<i64> {
    Ok(get(conn, key)?.and_then(|v| v.parse().ok()).unwrap_or(0))
}

pub fn set_i64(conn: &Connection, key: &str, value: i64) -> Result<()> {
    set(conn, key, &value.to_string())
}

/// Increment and return the global change sequence (TUI refresh signal).
pub fn bump_change_seq(conn: &Connection) -> Result<i64> {
    let next = get_i64(conn, CHANGE_SEQ)? + 1;
    set_i64(conn, CHANGE_SEQ, next)?;
    Ok(next)
}

pub fn change_seq(conn: &Connection) -> Result<i64> {
    get_i64(conn, CHANGE_SEQ)
}

/// Current on-disk size of the database in bytes (`page_count * page_size`).
pub fn db_size_bytes(conn: &Connection) -> Result<u64> {
    let page_count: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    Ok((page_count.max(0) * page_size.max(0)) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn string_values_roundtrip_and_missing_is_none() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(get(store.conn(), "k").unwrap(), None);
        set(store.conn(), "k", "v1").unwrap();
        assert_eq!(get(store.conn(), "k").unwrap().as_deref(), Some("v1"));
        // set upserts.
        set(store.conn(), "k", "v2").unwrap();
        assert_eq!(get(store.conn(), "k").unwrap().as_deref(), Some("v2"));
    }

    #[test]
    fn i64_helpers_default_to_zero() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(get_i64(store.conn(), "n").unwrap(), 0);
        set_i64(store.conn(), "n", 42).unwrap();
        assert_eq!(get_i64(store.conn(), "n").unwrap(), 42);
    }

    #[test]
    fn change_seq_starts_at_zero_and_bumps_monotonically() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(change_seq(store.conn()).unwrap(), 0);
        assert_eq!(bump_change_seq(store.conn()).unwrap(), 1);
        assert_eq!(bump_change_seq(store.conn()).unwrap(), 2);
        assert_eq!(change_seq(store.conn()).unwrap(), 2);
    }

    #[test]
    fn db_size_is_positive() {
        let store = Store::open_in_memory().unwrap();
        assert!(db_size_bytes(store.conn()).unwrap() > 0);
    }
}
