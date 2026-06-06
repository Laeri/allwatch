//! Configuration loading, saving, and the default template.

pub mod resolve;
pub mod schema;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, value};

pub use schema::Config;

use crate::paths;

/// The documented default config, preserving comments.
pub const DEFAULT_CONFIG_TOML: &str = include_str!("default_config.toml");

/// Resolve the effective config path: an explicit `--config` or the platform default.
pub fn resolve_path(explicit: Option<&Path>) -> Result<PathBuf> {
    match explicit {
        Some(p) => Ok(p.to_path_buf()),
        None => paths::config_path(),
    }
}

/// The effective SQLite store path for this config.
pub fn db_path(cfg: &Config) -> Result<PathBuf> {
    match &cfg.storage.db_path {
        Some(p) => Ok(paths::expand(p)),
        None => paths::default_db_path(),
    }
}

/// Load config from `path`. A missing file yields the built-in defaults.
pub fn load(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let raw =
        fs::read_to_string(path).with_context(|| format!("reading config {}", path.display()))?;
    let cfg: Config =
        toml::from_str(&raw).with_context(|| format!("parsing config {}", path.display()))?;
    Ok(cfg)
}

/// Load the config file as an editable TOML document, preserving comments and
/// formatting. A missing file starts from the documented default template.
pub fn load_doc(path: &Path) -> Result<DocumentMut> {
    let content = if path.exists() {
        fs::read_to_string(path).with_context(|| format!("reading config {}", path.display()))?
    } else {
        DEFAULT_CONFIG_TOML.to_string()
    };
    content
        .parse::<DocumentMut>()
        .with_context(|| format!("parsing config {}", path.display()))
}

/// Write an edited document back, creating parent directories.
pub fn save_doc(path: &Path, doc: &DocumentMut) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(path, doc.to_string()).with_context(|| format!("writing config {}", path.display()))
}

fn ensure_table<'a>(doc: &'a mut DocumentMut, name: &str) -> &'a mut Table {
    if !doc.contains_key(name) {
        doc.insert(name, Item::Table(Table::new()));
    }
    doc[name].as_table_mut().expect("inserted a table")
}

/// Add `val` to the string array `[table].key` (creating it). Returns `false` if
/// the value was already present.
pub fn doc_add_to_array(doc: &mut DocumentMut, table: &str, key: &str, val: &str) -> bool {
    let tbl = ensure_table(doc, table);
    if !tbl.contains_key(key) {
        tbl.insert(key, value(Array::new()));
    }
    match tbl[key].as_array_mut() {
        Some(arr) => {
            if arr.iter().any(|v| v.as_str() == Some(val)) {
                return false;
            }
            arr.push(val);
            true
        }
        None => false,
    }
}

/// Remove `val` from the string array `[table].key`. Returns whether anything changed.
pub fn doc_remove_from_array(doc: &mut DocumentMut, table: &str, key: &str, val: &str) -> bool {
    let tbl = ensure_table(doc, table);
    match tbl.get_mut(key).and_then(|i| i.as_array_mut()) {
        Some(arr) => {
            let before = arr.len();
            arr.retain(|v| v.as_str() != Some(val));
            before != arr.len()
        }
        None => false,
    }
}

/// Append a `[[watch]]` entry. Returns `false` if `path` is already watched.
pub fn doc_add_watch(
    doc: &mut DocumentMut,
    path: &str,
    label: Option<&str>,
    respect_gitignore: Option<bool>,
) -> bool {
    if !doc.contains_key("watch") {
        doc.insert("watch", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    let Some(aot) = doc["watch"].as_array_of_tables_mut() else {
        return false;
    };
    if aot
        .iter()
        .any(|t| t.get("path").and_then(|v| v.as_str()) == Some(path))
    {
        return false;
    }
    let mut t = Table::new();
    t["path"] = value(path);
    if let Some(l) = label {
        t["label"] = value(l);
    }
    if let Some(r) = respect_gitignore {
        t["respect_gitignore"] = value(r);
    }
    aot.push(t);
    true
}

/// Write the documented default template to `path` if it does not yet exist.
/// Returns `true` if a new file was written, `false` if one already existed.
pub fn init_file(path: &Path) -> Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(path, DEFAULT_CONFIG_TOML)
        .with_context(|| format!("writing config {}", path.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doc_edits_preserve_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "# keep me\n[discover]\nroots = [\"~\"]\n").unwrap();

        let mut doc = load_doc(&path).unwrap();
        assert!(doc_add_to_array(&mut doc, "discover", "roots", "/x"));
        assert!(!doc_add_to_array(&mut doc, "discover", "roots", "/x")); // idempotent
        assert!(doc_add_watch(&mut doc, "/w", Some("W"), Some(false)));
        save_doc(&path, &doc).unwrap();

        let out = fs::read_to_string(&path).unwrap();
        assert!(out.contains("# keep me"), "comment must survive the edit");
        assert!(out.contains("\"/x\""));
        assert!(out.contains("[[watch]]") && out.contains("path = \"/w\""));
        // The result must still deserialize as a Config.
        toml::from_str::<Config>(&out).unwrap();

        assert!(doc_remove_from_array(&mut doc, "discover", "roots", "/x"));
        assert!(!doc_remove_from_array(&mut doc, "discover", "roots", "/x"));
    }

    #[test]
    fn load_returns_defaults_when_file_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = load(&dir.path().join("nope.toml")).unwrap();
        assert_eq!(cfg.storage.retention_days, 14);
    }

    #[test]
    fn init_file_writes_once_then_is_a_noop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert!(init_file(&path).unwrap(), "first call creates the file");
        assert!(path.exists());
        assert!(
            !init_file(&path).unwrap(),
            "an existing file is left untouched"
        );
        // What it wrote must parse back as a Config.
        load(&path).unwrap();
    }

    #[test]
    fn doc_add_watch_is_deduped_by_path() {
        let mut doc = DEFAULT_CONFIG_TOML.parse::<DocumentMut>().unwrap();
        assert!(doc_add_watch(&mut doc, "/w", None, None));
        assert!(!doc_add_watch(&mut doc, "/w", Some("again"), None));
    }

    #[test]
    fn storage_defaults_parse_to_bytes_and_seconds() {
        let s = Config::default().storage;
        assert_eq!(s.max_total_bytes().unwrap(), 2 * 1024 * 1024 * 1024); // "2 GiB"
        assert_eq!(s.max_file_bytes().unwrap(), 5 * 1024 * 1024); // "5 MiB"
        assert_eq!(s.vacuum_every_secs().unwrap(), 24 * 3600); // "24h"
    }
}
