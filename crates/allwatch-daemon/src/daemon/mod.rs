//! Background watcher daemon: watches resolved roots and records revisions.
//!
//! Pipeline: notify → debounce → filter → ingest (hash/compress) → writer.

pub mod filter;
pub mod ingest;
pub mod pipeline;
pub mod rescan;
pub mod watcher;
pub mod writer;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use allwatch_core::config::{self, Config, resolve::resolve};
use allwatch_core::paths;

/// Best-effort pidfile: removed on drop.
struct PidGuard {
    path: PathBuf,
}

impl Drop for PidGuard {
    fn drop(&mut self) {
        // Only unlink our own pidfile: a racing daemon may have replaced it
        // with its pid after taking over a file we left behind as stale.
        let mine = std::process::id().to_string();
        let is_ours = std::fs::read_to_string(&self.path)
            .map(|s| s.trim() == mine)
            .unwrap_or(false);
        if is_ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Is a process with `pid` currently alive?
#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(windows)]
fn pid_is_alive(pid: u32) -> bool {
    // `tasklist` echoes the pid in CSV when the process exists; otherwise it
    // prints an INFO: message. If we cannot tell, assume alive so we don't
    // stomp another instance.
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&format!("\"{pid}\"")))
        .unwrap_or(true)
}

#[cfg(not(any(unix, windows)))]
fn pid_is_alive(_pid: u32) -> bool {
    true // best effort: assume alive so we don't stomp another instance
}

/// Atomically create the pidfile, writing this process's pid.
fn write_pidfile(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    write!(f, "{}", std::process::id())
}

/// Acquire the single-instance pidfile. Refuses to start if another live daemon
/// holds it; takes over only a confirmed-stale pidfile.
fn acquire_pidfile() -> Result<PidGuard> {
    let path = paths::pid_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match write_pidfile(&path) {
        Ok(()) => return Ok(PidGuard { path }),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(anyhow::Error::from(e).context("creating pidfile")),
    }

    // The pidfile exists — is its owner still running?
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    if let Ok(pid) = existing.trim().parse::<u32>() {
        if pid != std::process::id() && pid_is_alive(pid) {
            bail!(
                "another allwatch daemon is already running (pid {pid}); refusing to start. \
                 Stop it first, or remove {} if it is stale.",
                path.display()
            );
        }
    }
    warn!(
        "removing stale pidfile {} (pid {:?})",
        path.display(),
        existing.trim()
    );
    // Remove only if the content is still the stale pid we inspected — another
    // daemon racing this takeover may have already claimed the file. The
    // `create_new` write below then fails cleanly for whichever daemon lost.
    let unchanged = std::fs::read_to_string(&path)
        .map(|s| s == existing)
        .unwrap_or(false);
    if unchanged {
        let _ = std::fs::remove_file(&path);
    }
    write_pidfile(&path).context(
        "recreating pidfile after removing a stale one (another daemon may have just started)",
    )?;
    Ok(PidGuard { path })
}

/// Run the daemon until interrupted (Ctrl-C / SIGTERM).
pub fn run(cfg: &Config, cfg_path: &Path, _foreground: bool) -> Result<()> {
    let roots = resolve(cfg)?;
    let nothing_configured =
        cfg.watch.is_empty() && cfg.discover.roots.is_empty() && cfg.discover.additional.is_empty();
    if roots.is_empty() && nothing_configured {
        warn!("no watch sources configured — run `allwatch init` or `allwatch add <path>`");
        println!("No watch sources configured. Run `allwatch init` or `allwatch add <path>`.");
        return Ok(());
    }
    // Configured-but-empty (e.g. a discover root with no repos yet) keeps the
    // daemon alive: the periodic rescan picks repos up as they appear.

    let db_path = config::db_path(cfg)?;
    let _pid = acquire_pidfile()?;
    info!("allwatch daemon starting; db = {}", db_path.display());

    let pipeline = pipeline::spawn(cfg, Some(cfg_path), &db_path, roots)?;

    // Block until Ctrl-C / SIGTERM.
    let (tx, rx) = crossbeam_channel::bounded::<()>(1);
    if let Err(e) = ctrlc::set_handler(move || {
        let _ = tx.send(());
    }) {
        warn!("could not install signal handler: {e}");
    }
    let _ = rx.recv();

    info!("shutting down");
    pipeline.shutdown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, Instant};

    use allwatch_core::config::Config;
    use allwatch_core::config::resolve::resolve;
    use allwatch_core::config::schema::WatchEntry;
    use allwatch_core::store::{Store, files, revisions, sources};

    use super::pipeline;

    fn poll<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
        let start = Instant::now();
        loop {
            if let Some(v) = f() {
                return Some(v);
            }
            if start.elapsed() >= timeout {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn revs_of(db: &std::path::Path, root: &str, rel: &str) -> Option<Vec<revisions::RevisionRow>> {
        let s = Store::open_readonly(db).ok()?;
        let src = sources::find_by_path(s.conn(), root).ok()??;
        let fid = files::find_id(s.conn(), src.id, rel).ok()??;
        revisions::list_for_file(s.conn(), fid).ok()
    }

    #[test]
    fn records_create_modify_delete_and_atomic_save() {
        let watch = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(watch.path()).unwrap();
        let root_str = root.to_string_lossy().to_string();
        let dbdir = tempfile::tempdir().unwrap();
        let db = dbdir.path().join("history.db");

        let mut cfg = Config::default();
        cfg.daemon.debounce_ms = 100;
        cfg.daemon.flush_interval_ms = 100;
        cfg.daemon.batch_max_events = 16;
        cfg.storage.db_path = Some(db.to_string_lossy().into_owned());
        cfg.watch = vec![WatchEntry {
            path: root_str.clone(),
            label: Some("w".into()),
            respect_gitignore: Some(false),
        }];

        let roots = resolve(&cfg).unwrap();
        let pipeline = pipeline::spawn(&cfg, None, &db, roots).unwrap();

        let budget = Duration::from_secs(20);
        let file = root.join("a.txt");

        // Create.
        fs::write(&file, "v1").unwrap();
        let after_create = poll(budget, || {
            let revs = revs_of(&db, &root_str, "a.txt")?;
            (!revs.is_empty()).then_some(revs.len())
        });
        assert_eq!(after_create, Some(1), "create should yield one revision");

        // Modify (wait past the debounce window first).
        std::thread::sleep(Duration::from_millis(250));
        fs::write(&file, "v2").unwrap();
        let after_modify = poll(budget, || {
            let revs = revs_of(&db, &root_str, "a.txt")?;
            (revs.len() >= 2).then_some(revs.len())
        });
        assert_eq!(after_modify, Some(2), "modify should add a revision");

        // Delete.
        std::thread::sleep(Duration::from_millis(250));
        fs::remove_file(&file).unwrap();
        let deleted = poll(budget, || {
            let revs = revs_of(&db, &root_str, "a.txt")?;
            revs.first().filter(|r| r.is_deletion()).map(|_| ())
        });
        assert!(deleted.is_some(), "delete should add a deletion marker");

        // Atomic save: write temp then rename over the target.
        let tmp = root.join("b.txt.tmp");
        fs::write(&tmp, "atomic").unwrap();
        fs::rename(&tmp, root.join("b.txt")).unwrap();
        let b_revs = poll(budget, || {
            let revs = revs_of(&db, &root_str, "b.txt")?;
            (!revs.is_empty()).then_some(revs.len())
        });
        assert_eq!(
            b_revs,
            Some(1),
            "atomic save should yield exactly one revision"
        );
        // The temp file must not have been recorded.
        assert!(revs_of(&db, &root_str, "b.txt.tmp").is_none());

        // Rename: the new path must be recorded end-to-end. (Identity-preserving
        // history-follow given a paired rename is covered by the writer unit test;
        // platforms whose watcher does not pair renames fall back to delete+create.)
        std::thread::sleep(Duration::from_millis(250));
        fs::rename(root.join("b.txt"), root.join("c.txt")).unwrap();
        let c_recorded = poll(budget, || {
            let revs = revs_of(&db, &root_str, "c.txt")?;
            (!revs.is_empty()).then_some(())
        });
        assert!(
            c_recorded.is_some(),
            "rename should record the new path c.txt"
        );

        pipeline.shutdown();
    }

    /// Spawn a pipeline watching `root`. Returns the db path, the db tempdir
    /// (kept alive by the caller), and the running pipeline.
    fn start(
        root: &std::path::Path,
        respect_gitignore: bool,
        track_overrides: Vec<String>,
    ) -> (std::path::PathBuf, tempfile::TempDir, pipeline::Pipeline) {
        let dbdir = tempfile::tempdir().unwrap();
        let db = dbdir.path().join("history.db");
        let mut cfg = Config::default();
        cfg.daemon.debounce_ms = 100;
        cfg.daemon.flush_interval_ms = 100;
        cfg.daemon.batch_max_events = 16;
        cfg.storage.db_path = Some(db.to_string_lossy().into_owned());
        cfg.gitignore.track_overrides = track_overrides;
        cfg.watch = vec![WatchEntry {
            path: root.to_string_lossy().into_owned(),
            label: Some("w".into()),
            respect_gitignore: Some(respect_gitignore),
        }];
        let roots = resolve(&cfg).unwrap();
        let pipeline = pipeline::spawn(&cfg, None, &db, roots).unwrap();
        (db, dbdir, pipeline)
    }

    /// Wait until `rel` has at least one recorded revision.
    fn wait_recorded(db: &std::path::Path, root: &str, rel: &str) -> bool {
        poll(Duration::from_secs(20), || {
            revs_of(db, root, rel).filter(|r| !r.is_empty()).map(|_| ())
        })
        .is_some()
    }

    #[test]
    fn gitignore_excludes_unless_a_track_override_reincludes() {
        let watch = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(watch.path()).unwrap();
        let root_str = root.to_string_lossy().to_string();
        fs::write(root.join(".gitignore"), "*.log\nsecret.txt\n").unwrap();

        // Re-include secret.txt via a track override; *.log stays ignored.
        let (db, _dbdir, pipeline) = start(&root, true, vec!["**/secret.txt".to_string()]);

        fs::write(root.join("keep.rs"), "code").unwrap();
        fs::write(root.join("app.log"), "noise").unwrap();
        fs::write(root.join("secret.txt"), "shh").unwrap();

        assert!(wait_recorded(&db, &root_str, "keep.rs"));
        assert!(
            wait_recorded(&db, &root_str, "secret.txt"),
            "track override re-includes a gitignored file"
        );
        // Give the ignored file a chance to (wrongly) appear, then confirm it didn't.
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            revs_of(&db, &root_str, "app.log").is_none(),
            "*.log stays gitignored"
        );

        pipeline.shutdown();
    }

    #[test]
    fn binary_file_is_recorded_and_flagged() {
        let watch = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(watch.path()).unwrap();
        let root_str = root.to_string_lossy().to_string();
        let (db, _dbdir, pipeline) = start(&root, false, vec![]);

        fs::write(root.join("data.bin"), [0u8, 1, 2, 0, 255]).unwrap();
        let revs = poll(Duration::from_secs(20), || {
            revs_of(&db, &root_str, "data.bin").filter(|r| !r.is_empty())
        })
        .expect("binary file recorded");

        // The stored blob carries the binary flag.
        let s = Store::open_readonly(&db).unwrap();
        let hash = revs[0].blob_hash.clone().unwrap();
        assert!(allwatch_core::store::blobs::is_binary(s.conn(), &hash).unwrap());

        pipeline.shutdown();
    }

    #[test]
    fn files_in_nested_directories_are_captured() {
        let watch = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(watch.path()).unwrap();
        let root_str = root.to_string_lossy().to_string();
        let (db, _dbdir, pipeline) = start(&root, false, vec![]);

        fs::create_dir_all(root.join("sub/deep")).unwrap();
        fs::write(root.join("sub/deep/nested.txt"), "deep").unwrap();
        assert!(
            wait_recorded(&db, &root_str, "sub/deep/nested.txt"),
            "the recursive watch captures nested files"
        );

        pipeline.shutdown();
    }

    #[test]
    fn rescan_picks_up_a_repo_created_after_startup() {
        let base = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(base.path()).unwrap();
        let dbdir = tempfile::tempdir().unwrap();
        let db = dbdir.path().join("history.db");

        // One repo exists at startup; the discover root is watched for more.
        let repo1 = root.join("repo1");
        fs::create_dir_all(repo1.join(".git")).unwrap();
        fs::write(repo1.join("one.txt"), "v1").unwrap();

        let mut cfg = Config::default();
        cfg.daemon.debounce_ms = 100;
        cfg.daemon.flush_interval_ms = 100;
        cfg.storage.db_path = Some(db.to_string_lossy().into_owned());
        cfg.discover.roots = vec![root.to_string_lossy().into_owned()];
        cfg.discover.rescan_every = "1s".to_string();

        let roots = resolve(&cfg).unwrap();
        assert_eq!(roots.len(), 1);
        let pipeline = pipeline::spawn(&cfg, None, &db, roots).unwrap();

        let repo1_str = repo1.to_string_lossy().to_string();
        assert!(
            poll(Duration::from_secs(20), || {
                revs_of(&db, &repo1_str, "one.txt").filter(|r| !r.is_empty())
            })
            .is_some(),
            "startup scan records the existing repo"
        );

        // A new repo appears after startup; the rescan must start tracking it.
        let repo2 = root.join("repo2");
        fs::create_dir_all(repo2.join(".git")).unwrap();
        fs::write(repo2.join("two.txt"), "new").unwrap();
        let repo2_str = repo2.to_string_lossy().to_string();
        assert!(
            poll(Duration::from_secs(30), || {
                revs_of(&db, &repo2_str, "two.txt").filter(|r| !r.is_empty())
            })
            .is_some(),
            "rescan discovers and seeds the new repo"
        );

        // Live edits in the new repo are now watched too.
        std::thread::sleep(Duration::from_millis(250));
        fs::write(repo2.join("two.txt"), "edited").unwrap();
        assert!(
            poll(Duration::from_secs(20), || {
                let revs = revs_of(&db, &repo2_str, "two.txt")?;
                (revs.len() >= 2).then_some(())
            })
            .is_some(),
            "the new repo is live-watched after the rescan"
        );

        pipeline.shutdown();
    }

    #[test]
    fn noise_directories_are_ignored() {
        let watch = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(watch.path()).unwrap();
        let root_str = root.to_string_lossy().to_string();
        let (db, _dbdir, pipeline) = start(&root, false, vec![]);

        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "noise").unwrap();
        fs::write(root.join("real.rs"), "code").unwrap();

        assert!(wait_recorded(&db, &root_str, "real.rs"));
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            revs_of(&db, &root_str, "node_modules/pkg/index.js").is_none(),
            "build/cache noise dirs are never recorded"
        );

        pipeline.shutdown();
    }
}
