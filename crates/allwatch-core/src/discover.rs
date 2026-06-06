//! Discovering git repositories beneath a root directory.

use std::path::{Path, PathBuf};

use anyhow::Result;
use globset::{Glob, GlobSet, GlobSetBuilder};
use tracing::debug;

use crate::paths;

/// Directory names that neither discovery nor the watcher ever descends into or
/// records. Shared by `discover`, the daemon's startup scan, and the live filter
/// so all three agree on what counts as build/cache/VCS noise.
pub const NOISE_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".cache",
    ".cargo",
    ".rustup",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    "dist",
    "build",
    ".idea",
    ".gradle",
];

/// Whether `name` is a build/cache/VCS directory we never track or descend into.
pub fn is_noise_dir_name(name: &str) -> bool {
    NOISE_DIRS.contains(&name)
}

/// Build a [`GlobSet`] from glob/path patterns, expanding `~` and `$ENV` first.
pub fn build_globset(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let expanded = paths::expand(pat);
        let s = expanded.to_string_lossy();
        match Glob::new(&s) {
            Ok(g) => {
                builder.add(g);
            }
            Err(e) => debug!("ignoring invalid glob {pat:?}: {e}"),
        }
    }
    Ok(builder.build()?)
}

fn is_noise_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(is_noise_dir_name)
        .unwrap_or(false)
}

/// Whether a directory entry name is "hidden" (starts with a dot), e.g.
/// `.config` or `.github`. Discovery never descends into these.
fn is_hidden_dir(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|n| n.starts_with('.'))
}

fn is_git_repo(dir: &Path) -> bool {
    // `.git` is a directory in a normal repo, a file in a worktree/submodule.
    dir.join(".git").exists()
}

/// Progress emitted while [`find_git_repos_with_progress`] walks the tree.
/// `current` borrows the directory being read; copy it if it must outlive the
/// callback (e.g. to send across a channel).
pub struct ScanProgress<'a> {
    pub dirs_scanned: usize,
    pub repos_found: usize,
    pub current: &'a Path,
}

/// Find git repository roots under `root`, pruning `except` globs and known
/// noise directories, and not descending into a repo once found.
pub fn find_git_repos(root: &Path, max_depth: usize, except: &[String]) -> Result<Vec<PathBuf>> {
    find_git_repos_with_progress(root, max_depth, except, |_| {})
}

/// Like [`find_git_repos`] but invokes `on_progress` for each directory visited.
/// The callback runs on the scanning thread, so it must not block for long.
pub fn find_git_repos_with_progress<F>(
    root: &Path,
    max_depth: usize,
    except: &[String],
    mut on_progress: F,
) -> Result<Vec<PathBuf>>
where
    F: FnMut(ScanProgress<'_>),
{
    let excluded = build_globset(except)?;
    let mut repos = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut dirs_scanned = 0usize;

    while let Some((dir, depth)) = stack.pop() {
        if is_noise_dir(&dir) || excluded.is_match(&dir) {
            continue;
        }
        dirs_scanned += 1;
        on_progress(ScanProgress {
            dirs_scanned,
            repos_found: repos.len(),
            current: &dir,
        });
        if is_git_repo(&dir) {
            repos.push(dir);
            continue; // do not descend into a repo
        }
        if depth >= max_depth {
            continue;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) => {
                debug!("cannot read {}: {e}", dir.display());
                continue;
            }
        };
        for entry in entries.flatten() {
            let file_type = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if !file_type.is_dir() || file_type.is_symlink() {
                // Skip files, and symlinks (which could form cycles or cause
                // double-watching).
                continue;
            }
            // Skip hidden directories: dotfolders (`.config`, `.github`, ...)
            // rarely contain tracked repos and make scans much slower. The scan
            // root itself is exempt because we only filter child entries here.
            if is_hidden_dir(&entry.file_name()) {
                continue;
            }
            stack.push((entry.path(), depth + 1));
        }
    }

    repos.sort();
    Ok(repos)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn mkrepo(dir: &Path) {
        fs::create_dir_all(dir.join(".git")).unwrap();
    }

    #[test]
    fn finds_nested_repos_and_prunes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        mkrepo(&root.join("a"));
        mkrepo(&root.join("b/c"));
        // A repo nested inside another should NOT be discovered separately.
        mkrepo(&root.join("a/inner"));
        // Noise dir holding a "repo" must be skipped.
        fs::create_dir_all(root.join("node_modules/pkg/.git")).unwrap();

        let repos = find_git_repos(root, 6, &[]).unwrap();
        assert!(repos.contains(&root.join("a")));
        assert!(repos.contains(&root.join("b/c")));
        assert!(!repos.contains(&root.join("a/inner")));
        assert!(
            !repos
                .iter()
                .any(|p| p.starts_with(root.join("node_modules")))
        );
    }

    #[test]
    fn except_glob_excludes_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        mkrepo(&root.join("keep"));
        mkrepo(&root.join("skip"));
        let except = vec![root.join("skip").to_string_lossy().into_owned()];
        let repos = find_git_repos(root, 6, &except).unwrap();
        assert!(repos.contains(&root.join("keep")));
        assert!(!repos.contains(&root.join("skip")));
    }

    #[test]
    fn progress_callback_reports_dirs_and_repos() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        mkrepo(&root.join("a"));
        mkrepo(&root.join("b/c"));

        let mut max_dirs = 0usize;
        let mut max_repos = 0usize;
        let repos = find_git_repos_with_progress(root, 6, &[], |p| {
            max_dirs = max_dirs.max(p.dirs_scanned);
            max_repos = max_repos.max(p.repos_found);
            assert!(
                p.current.exists(),
                "current dir should exist while scanning"
            );
        })
        .unwrap();
        assert_eq!(repos.len(), 2);
        assert!(max_dirs >= 2, "should have visited several directories");
        // repos_found is reported before pushing, so it reaches len-1 mid-scan.
        assert!(max_repos >= 1, "should observe a repo found mid-scan");
    }

    #[test]
    fn skips_hidden_dirs_but_not_hidden_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // A repo inside a dotfolder must NOT be discovered.
        mkrepo(&root.join(".config/app"));
        mkrepo(&root.join("visible"));
        let repos = find_git_repos(root, 6, &[]).unwrap();
        assert!(repos.contains(&root.join("visible")));
        assert!(!repos.iter().any(|p| p.starts_with(root.join(".config"))));

        // But a repo passed *as* the hidden root is still discovered.
        let hidden_root = root.join(".dotroot");
        mkrepo(&hidden_root);
        assert_eq!(
            find_git_repos(&hidden_root, 6, &[]).unwrap(),
            vec![hidden_root]
        );
    }

    #[test]
    fn respects_max_depth() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        mkrepo(&root.join("x/y/z/repo"));
        assert!(find_git_repos(root, 2, &[]).unwrap().is_empty());
        assert!(
            find_git_repos(root, 5, &[])
                .unwrap()
                .contains(&root.join("x/y/z/repo"))
        );
    }
}
