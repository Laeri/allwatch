//! Serde-backed configuration model. See `default_config.toml` for the
//! documented template written by `allwatch config init`.

use std::collections::BTreeMap;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::util::size;

/// Top-level configuration, deserialized from `config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub storage: StorageConfig,
    pub daemon: DaemonConfig,
    /// Explicit folders to watch (need not be git repos).
    #[serde(rename = "watch")]
    pub watch: Vec<WatchEntry>,
    pub discover: DiscoverConfig,
    pub gitignore: GitignoreConfig,
    pub ui: UiConfig,
    pub keys: KeyConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// Explicit DB path; `None` means the platform data dir.
    pub db_path: Option<String>,
    pub retention_days: u32,
    pub max_total_size: String,
    pub max_file_size: String,
    pub zstd_level: i32,
    pub vacuum_every: String,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            db_path: None,
            retention_days: 14,
            max_total_size: "2 GiB".to_string(),
            max_file_size: "5 MiB".to_string(),
            zstd_level: 9,
            vacuum_every: "24h".to_string(),
        }
    }
}

impl StorageConfig {
    pub fn max_total_bytes(&self) -> Result<u64> {
        size::parse_bytes(&self.max_total_size)
    }
    pub fn max_file_bytes(&self) -> Result<u64> {
        size::parse_bytes(&self.max_file_size)
    }
    pub fn vacuum_every_secs(&self) -> Result<u64> {
        size::parse_duration_secs(&self.vacuum_every)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonConfig {
    pub debounce_ms: u64,
    pub batch_max_events: usize,
    pub flush_interval_ms: u64,
    /// Idle gap (ms) below which consecutive flushes are coalesced into one
    /// change set — so a multi-file save burst or `git checkout` records as a
    /// single logical change rather than several.
    pub changeset_gap_ms: u64,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            debounce_ms: 400,
            batch_max_events: 256,
            flush_interval_ms: 750,
            changeset_gap_ms: 3000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WatchEntry {
    pub path: String,
    pub label: Option<String>,
    /// Override the global `[gitignore].respect` for this folder.
    pub respect_gitignore: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscoverConfig {
    pub roots: Vec<String>,
    pub max_depth: usize,
    pub except: Vec<String>,
    pub additional: Vec<String>,
    /// Periodically re-scan while the daemon runs, picking up new git repos
    /// (and config additions) without a restart. When `false`, sources change
    /// only at daemon startup / via the CLI.
    pub rescan: bool,
    /// Interval between re-scans (e.g. `"30m"`, `"1h"`); `"0"` disables.
    pub rescan_every: String,
}

impl Default for DiscoverConfig {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            max_depth: 6,
            except: vec!["**/node_modules/**".to_string(), "**/target/**".to_string()],
            additional: Vec::new(),
            rescan: true,
            rescan_every: "30m".to_string(),
        }
    }
}

impl DiscoverConfig {
    pub fn rescan_every_secs(&self) -> Result<u64> {
        size::parse_duration_secs(&self.rescan_every)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GitignoreConfig {
    pub respect: bool,
    pub track_overrides: Vec<String>,
}

impl Default for GitignoreConfig {
    fn default() -> Self {
        Self {
            respect: true,
            track_overrides: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub theme: String,
    pub theme_path: Option<String>,
    pub diff_tool: String,
    pub diff_display: String,
    /// `time`-crate format description (e.g. `[year]-[month]-[day] [hour]:[minute]`).
    pub date_format: String,
    pub show_help_bar: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: "rose-pine".to_string(),
            theme_path: None,
            diff_tool: "difftastic".to_string(),
            diff_display: "side-by-side".to_string(),
            date_format: "[year]-[month]-[day] [hour]:[minute]".to_string(),
            show_help_bar: true,
        }
    }
}

/// Action name -> key binding. Values may be a single key or a list.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct KeyConfig(pub BTreeMap<String, KeyBinding>);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum KeyBinding {
    One(String),
    Many(Vec<String>),
}

impl KeyBinding {
    pub fn keys(&self) -> Vec<&str> {
        match self {
            KeyBinding::One(s) => vec![s.as_str()],
            KeyBinding::Many(v) => v.iter().map(String::as_str).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rescan_defaults_on_at_30m_and_is_overridable() {
        let cfg: Config = toml::from_str("").unwrap();
        assert!(cfg.discover.rescan);
        assert_eq!(cfg.discover.rescan_every_secs().unwrap(), 1800);

        let cfg: Config =
            toml::from_str("[discover]\nrescan = false\nrescan_every = \"1h\"").unwrap();
        assert!(!cfg.discover.rescan);
        assert_eq!(cfg.discover.rescan_every_secs().unwrap(), 3600);
    }
}
