//! Event filtering: decide whether a path should be snapshotted.
//!
//! Rejects git internals, editor temp files, directories, symlinks, oversized
//! files, and gitignored paths — unless a track-override re-includes them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use globset::GlobSet;
use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use allwatch_core::discover;

/// Why a path was rejected (for logging/tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    GitInternal,
    EditorTemp,
    Directory,
    Symlink,
    TooLarge,
    Gitignored,
    NotUnderRoot,
    /// A build/cache directory (`node_modules`, `target`, …) under the root.
    NoiseDir,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Keep,
    Reject(Reject),
}

impl Decision {
    pub fn is_keep(self) -> bool {
        matches!(self, Decision::Keep)
    }
}

/// Per-root filter. Gitignore matchers are built lazily per directory so that
/// nested `.gitignore` files are correctly scoped.
pub struct RepoFilter {
    root: PathBuf,
    respect_gitignore: bool,
    max_file_size: u64,
    overrides: GlobSet,
    cache: Mutex<HashMap<PathBuf, Option<Arc<Gitignore>>>>,
}

impl RepoFilter {
    pub fn new(
        root: PathBuf,
        respect_gitignore: bool,
        max_file_size: u64,
        override_globs: &[String],
    ) -> Result<Self> {
        let overrides = discover::build_globset(override_globs)?;
        // Canonicalize so per-directory gitignore matchers (which canonicalize
        // their root) agree with the paths we test against them.
        let root = dunce::canonicalize(&root).unwrap_or(root);
        Ok(Self {
            root,
            respect_gitignore,
            max_file_size,
            overrides,
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Drop all cached gitignore matchers. Called when a `.gitignore` under
    /// this root changes (edits — and creations, which are cached as `None` —
    /// would otherwise be ignored until the daemon restarts).
    pub fn invalidate_gitignore_cache(&self) {
        self.cache.lock().unwrap().clear();
    }

    /// Relative (slash-normalized) path of `abs` under this root, if any.
    pub fn rel_path(&self, abs: &Path) -> Option<String> {
        abs.strip_prefix(&self.root).ok().map(|r| {
            r.components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        })
    }

    pub fn decide(&self, abs: &Path) -> Decision {
        // 1. git internals — never tracked.
        if abs.components().any(|c| c.as_os_str() == ".git") {
            return Decision::Reject(Reject::GitInternal);
        }
        // 2. editor temp files.
        if let Some(name) = abs.file_name().and_then(|n| n.to_str()) {
            if is_editor_temp(name) {
                return Decision::Reject(Reject::EditorTemp);
            }
        }
        let rel = match self.rel_path(abs) {
            Some(r) => r,
            None => return Decision::Reject(Reject::NotUnderRoot),
        };
        let meta = std::fs::symlink_metadata(abs).ok();
        // 3. build/cache noise (node_modules, target, …) anywhere under the root.
        // Always skipped — even with respect_gitignore = false — so the live
        // filter agrees with the startup scan's pruning. Only *directory*
        // components count: a regular file named `build` or `dist` is fine.
        // (A directory with a noise name is itself rejected in step 6.)
        let leaf_is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let components: Vec<&str> = rel.split('/').collect();
        let dir_components = if leaf_is_dir {
            &components[..]
        } else {
            &components[..components.len().saturating_sub(1)]
        };
        if dir_components
            .iter()
            .any(|c| discover::is_noise_dir_name(c))
        {
            return Decision::Reject(Reject::NoiseDir);
        }
        // 4. explicit track-override re-includes (win over gitignore).
        let overridden = self.overrides.is_match(&rel) || self.overrides.is_match(abs);
        // 5. gitignore.
        if !overridden && self.respect_gitignore && self.is_gitignored(abs) {
            return Decision::Reject(Reject::Gitignored);
        }
        // 6. on-disk shape checks (only when the path currently exists).
        if let Some(meta) = meta {
            let ft = meta.file_type();
            if ft.is_symlink() {
                return Decision::Reject(Reject::Symlink);
            }
            if ft.is_dir() {
                return Decision::Reject(Reject::Directory);
            }
            if meta.len() > self.max_file_size {
                return Decision::Reject(Reject::TooLarge);
            }
        }
        // Missing file (deletion) reaches here as Keep so ingest records it.
        Decision::Keep
    }

    fn is_gitignored(&self, abs: &Path) -> bool {
        // Ancestor dirs from the file's parent up to (and including) the root,
        // deepest first so deeper rules take precedence.
        let mut dir = abs.parent();
        while let Some(d) = dir {
            if !d.starts_with(&self.root) {
                break;
            }
            if let Some(ig) = self.matcher_for(d) {
                if abs.starts_with(ig.path()) {
                    match ig.matched_path_or_any_parents(abs, false) {
                        Match::Ignore(_) => return true,
                        Match::Whitelist(_) => return false,
                        Match::None => {}
                    }
                }
            }
            if d == self.root {
                break;
            }
            dir = d.parent();
        }
        false
    }

    fn matcher_for(&self, dir: &Path) -> Option<Arc<Gitignore>> {
        let mut cache = self.cache.lock().unwrap();
        if let Some(entry) = cache.get(dir) {
            return entry.clone();
        }
        let gi_path = dir.join(".gitignore");
        let built = if gi_path.is_file() {
            let mut b = GitignoreBuilder::new(dir);
            let _ = b.add(&gi_path);
            b.build().ok().map(Arc::new)
        } else {
            None
        };
        cache.insert(dir.to_path_buf(), built.clone());
        built
    }
}

fn is_editor_temp(name: &str) -> bool {
    name.ends_with('~')
        || name.ends_with(".swp")
        || name.ends_with(".swx")
        || name.ends_with(".swo")
        || name.ends_with(".tmp")
        || name.starts_with(".#")
        || name == "4913"
        || name.starts_with(".goutputstream")
        || (name.starts_with('#') && name.ends_with('#') && name.len() > 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(path: &Path, body: &str) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(path, body).unwrap();
    }

    fn filter(root: &Path, respect: bool, overrides: &[String]) -> RepoFilter {
        RepoFilter::new(root.to_path_buf(), respect, 1024 * 1024, overrides).unwrap()
    }

    #[test]
    fn rejects_git_and_temp() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &dunce::canonicalize(tmp.path()).unwrap();
        let f = filter(root, true, &[]);
        assert_eq!(
            f.decide(&root.join(".git/config")),
            Decision::Reject(Reject::GitInternal)
        );
        write(&root.join("file.txt~"), "x");
        assert_eq!(
            f.decide(&root.join("file.txt~")),
            Decision::Reject(Reject::EditorTemp)
        );
    }

    #[test]
    fn rejects_oversized_and_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &dunce::canonicalize(tmp.path()).unwrap();
        let f = RepoFilter::new(root.to_path_buf(), true, 4, &[]).unwrap();
        write(&root.join("big.txt"), "way too long");
        assert_eq!(
            f.decide(&root.join("big.txt")),
            Decision::Reject(Reject::TooLarge)
        );
        fs::create_dir_all(root.join("sub")).unwrap();
        assert_eq!(
            f.decide(&root.join("sub")),
            Decision::Reject(Reject::Directory)
        );
    }

    #[test]
    fn gitignore_and_override() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &dunce::canonicalize(tmp.path()).unwrap();
        write(&root.join(".gitignore"), "*.log\nsecret.txt\n");
        write(&root.join("app.log"), "log");
        write(&root.join("secret.txt"), "shh");
        write(&root.join("keep.rs"), "code");

        let f = filter(root, true, &[]);
        assert_eq!(
            f.decide(&root.join("app.log")),
            Decision::Reject(Reject::Gitignored)
        );
        assert_eq!(
            f.decide(&root.join("secret.txt")),
            Decision::Reject(Reject::Gitignored)
        );
        assert!(f.decide(&root.join("keep.rs")).is_keep());

        // Override re-includes secret.txt.
        let f2 = filter(root, true, &["**/secret.txt".to_string()]);
        assert!(f2.decide(&root.join("secret.txt")).is_keep());

        // respect_gitignore = false indexes everything.
        let f3 = filter(root, false, &[]);
        assert!(f3.decide(&root.join("app.log")).is_keep());
    }

    #[test]
    fn rejects_noise_dirs_even_without_gitignore() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &dunce::canonicalize(tmp.path()).unwrap();
        write(&root.join("node_modules/pkg/index.js"), "x");
        write(&root.join("target/debug/app"), "y");
        write(&root.join("src/main.rs"), "code");
        // respect_gitignore = false must still skip build/cache noise.
        let f = filter(root, false, &[]);
        assert_eq!(
            f.decide(&root.join("node_modules/pkg/index.js")),
            Decision::Reject(Reject::NoiseDir)
        );
        assert_eq!(
            f.decide(&root.join("target/debug/app")),
            Decision::Reject(Reject::NoiseDir)
        );
        assert!(f.decide(&root.join("src/main.rs")).is_keep());
    }

    #[test]
    fn a_regular_file_named_like_a_noise_dir_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &dunce::canonicalize(tmp.path()).unwrap();
        write(&root.join("build"), "#!/bin/sh\nmake\n"); // a file, not a dir
        write(&root.join("sub/dist"), "also a file");
        let f = filter(root, false, &[]);
        assert!(f.decide(&root.join("build")).is_keep());
        assert!(f.decide(&root.join("sub/dist")).is_keep());

        // The same names as directories still reject (and their contents).
        write(&root.join("target/debug/app"), "bin");
        assert_eq!(
            f.decide(&root.join("target")),
            Decision::Reject(Reject::NoiseDir)
        );
        assert_eq!(
            f.decide(&root.join("target/debug/app")),
            Decision::Reject(Reject::NoiseDir)
        );
    }

    #[test]
    fn gitignore_cache_invalidation_picks_up_new_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &dunce::canonicalize(tmp.path()).unwrap();
        write(&root.join("app.log"), "x");
        let f = filter(root, true, &[]);

        // No .gitignore yet: kept, and the (empty) matcher result is cached.
        assert!(f.decide(&root.join("app.log")).is_keep());

        // A .gitignore appears; the stale cache still keeps the file...
        write(&root.join(".gitignore"), "*.log\n");
        assert!(f.decide(&root.join("app.log")).is_keep());

        // ...until the cache is invalidated.
        f.invalidate_gitignore_cache();
        assert_eq!(
            f.decide(&root.join("app.log")),
            Decision::Reject(Reject::Gitignored)
        );
    }

    #[test]
    fn nested_gitignore_scoped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &dunce::canonicalize(tmp.path()).unwrap();
        write(&root.join("sub/.gitignore"), "ignored.txt\n");
        write(&root.join("sub/ignored.txt"), "x");
        write(&root.join("ignored.txt"), "y"); // not ignored at root level
        let f = filter(root, true, &[]);
        assert_eq!(
            f.decide(&root.join("sub/ignored.txt")),
            Decision::Reject(Reject::Gitignored)
        );
        assert!(f.decide(&root.join("ignored.txt")).is_keep());
    }
}
