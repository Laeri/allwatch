//! Watch-source resolution: turns the config into the concrete set of roots to
//! watch.

use std::path::{Path, PathBuf};

use anyhow::Result;
use tracing::warn;

use crate::config::schema::Config;
use crate::{discover, paths};

/// How a resolved root entered the watch set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// An explicit `[[watch]]` entry.
    ExplicitWatch,
    /// A git repo found under a `[discover].roots` entry.
    DiscoveredRepo,
    /// A `[discover].additional` folder.
    Additional,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceKind::ExplicitWatch => "explicit",
            SourceKind::DiscoveredRepo => "discovered",
            SourceKind::Additional => "additional",
        }
    }
}

/// A concrete directory the daemon will watch recursively.
#[derive(Debug, Clone)]
pub struct ResolvedRoot {
    pub path: PathBuf,
    pub label: String,
    pub is_git_repo: bool,
    pub respect_gitignore: bool,
    pub kind: SourceKind,
}

/// Expand and canonicalize a configured path. `None` (with a warning) if it does
/// not exist.
fn canon(input: &str) -> Option<PathBuf> {
    let expanded = paths::expand(input);
    match dunce::canonicalize(&expanded) {
        Ok(p) => Some(p),
        Err(e) => {
            warn!("skipping path {}: {e}", expanded.display());
            None
        }
    }
}

fn default_label(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

fn is_git_repo(path: &Path) -> bool {
    path.join(".git").exists()
}

/// Resolve the configuration into the concrete set of roots to watch.
///
/// Combines explicit `[[watch]]` folders, git repos discovered under
/// `[discover].roots` (minus `except`), and `[discover].additional` folders,
/// then collapses nested roots into their outermost ancestor.
pub fn resolve(cfg: &Config) -> Result<Vec<ResolvedRoot>> {
    let mut roots: Vec<ResolvedRoot> = Vec::new();

    // 1. Explicit watch entries.
    for w in &cfg.watch {
        let Some(path) = canon(&w.path) else { continue };
        let is_git = is_git_repo(&path);
        let respect = w.respect_gitignore.unwrap_or(cfg.gitignore.respect);
        let label = w.label.clone().unwrap_or_else(|| default_label(&path));
        roots.push(ResolvedRoot {
            path,
            label,
            is_git_repo: is_git,
            respect_gitignore: respect,
            kind: SourceKind::ExplicitWatch,
        });
    }

    // 2. Discover git repos under each root.
    for root_s in &cfg.discover.roots {
        let Some(root) = canon(root_s) else { continue };
        let found = discover::find_git_repos(&root, cfg.discover.max_depth, &cfg.discover.except)?;
        for repo in found {
            let Some(repo) = canon(&repo.to_string_lossy()) else {
                continue;
            };
            roots.push(ResolvedRoot {
                label: default_label(&repo),
                path: repo,
                is_git_repo: true,
                respect_gitignore: cfg.gitignore.respect,
                kind: SourceKind::DiscoveredRepo,
            });
        }
    }

    // 3. Additional folders (need not be git repos).
    for a in &cfg.discover.additional {
        let Some(path) = canon(a) else { continue };
        let is_git = is_git_repo(&path);
        let respect = if is_git { cfg.gitignore.respect } else { false };
        roots.push(ResolvedRoot {
            label: default_label(&path),
            path,
            is_git_repo: is_git,
            respect_gitignore: respect,
            kind: SourceKind::Additional,
        });
    }

    Ok(collapse_nested(roots))
}

/// Drop exact duplicates and collapse nested roots into their outermost ancestor
/// (recursive watching already covers children).
fn collapse_nested(mut roots: Vec<ResolvedRoot>) -> Vec<ResolvedRoot> {
    // Stable sort by path depth so ancestors are considered before descendants.
    roots.sort_by_key(|r| r.path.components().count());
    let mut accepted: Vec<ResolvedRoot> = Vec::new();
    'outer: for r in roots {
        for acc in accepted.iter() {
            // An ancestor (or exact duplicate) already covers this root.
            if r.path.starts_with(&acc.path) {
                continue 'outer;
            }
        }
        accepted.push(r);
    }
    accepted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::schema::{Config, WatchEntry};
    use std::fs;

    fn mkrepo(dir: &Path) {
        fs::create_dir_all(dir.join(".git")).unwrap();
    }

    #[test]
    fn discovers_and_collapses_nested() {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        mkrepo(&root.join("repo_a"));
        mkrepo(&root.join("repo_b"));
        mkrepo(&root.join("repo_a/nested")); // nested -> collapsed into repo_a

        let mut cfg = Config::default();
        cfg.discover.roots = vec![root.to_string_lossy().into_owned()];

        let resolved = resolve(&cfg).unwrap();
        let paths: Vec<_> = resolved.iter().map(|r| r.path.clone()).collect();
        assert!(paths.contains(&root.join("repo_a")));
        assert!(paths.contains(&root.join("repo_b")));
        assert!(!paths.contains(&root.join("repo_a/nested")));
    }

    #[test]
    fn explicit_watch_respects_override() {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(root.join("notes")).unwrap();

        let mut cfg = Config::default();
        cfg.gitignore.respect = true;
        cfg.watch = vec![WatchEntry {
            path: root.join("notes").to_string_lossy().into_owned(),
            label: Some("Notes".into()),
            respect_gitignore: Some(false),
        }];

        let resolved = resolve(&cfg).unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].label, "Notes");
        assert!(!resolved[0].respect_gitignore);
        assert_eq!(resolved[0].kind, SourceKind::ExplicitWatch);
    }

    #[test]
    fn additional_folder_added() {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(root.join("loose")).unwrap();

        let mut cfg = Config::default();
        cfg.discover.additional = vec![root.join("loose").to_string_lossy().into_owned()];

        let resolved = resolve(&cfg).unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].kind, SourceKind::Additional);
        assert!(!resolved[0].is_git_repo);
    }
}
