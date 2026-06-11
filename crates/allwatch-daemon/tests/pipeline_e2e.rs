//! End-to-end pipeline tests beyond the in-module ones: the initial scan of a
//! folder that already has content when the daemon starts, and a restore →
//! changeset-rollback round trip while the pipeline is still watching.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use allwatch_core::config::Config;
use allwatch_core::config::resolve::resolve;
use allwatch_core::config::schema::WatchEntry;
use allwatch_core::restore;
use allwatch_core::store::{Store, files, revisions, sources};
use allwatch_daemon::daemon::pipeline;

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

const BUDGET: Duration = Duration::from_secs(20);

fn revs_of(db: &Path, root: &str, rel: &str) -> Option<Vec<revisions::RevisionRow>> {
    let s = Store::open_readonly(db).ok()?;
    let src = sources::find_by_path(s.conn(), root).ok()??;
    let fid = files::find_id(s.conn(), src.id, rel).ok()??;
    revisions::list_for_file(s.conn(), fid).ok()
}

fn wait_recorded(db: &Path, root: &str, rel: &str) {
    let ok = poll(BUDGET, || {
        revs_of(db, root, rel).filter(|r| !r.is_empty()).map(|_| ())
    });
    assert!(ok.is_some(), "{rel} should be recorded");
}

fn recorded_rel_paths(db: &Path, root: &str) -> Vec<String> {
    let s = Store::open_readonly(db).unwrap();
    let src = sources::find_by_path(s.conn(), root).unwrap().unwrap();
    files::list_for_source(s.conn(), src.id)
        .unwrap()
        .into_iter()
        .map(|f| f.rel_path)
        .collect()
}

/// Spawn a pipeline watching `root` with gitignore respected.
fn spawn_on(root: &Path) -> (PathBuf, tempfile::TempDir, pipeline::Pipeline) {
    let dbdir = tempfile::tempdir().unwrap();
    let db = dbdir.path().join("history.db");
    let mut cfg = Config::default();
    cfg.daemon.debounce_ms = 100;
    cfg.daemon.flush_interval_ms = 100;
    cfg.daemon.batch_max_events = 16;
    cfg.storage.db_path = Some(db.to_string_lossy().into_owned());
    cfg.watch = vec![WatchEntry {
        path: root.to_string_lossy().into_owned(),
        label: Some("repo".into()),
        respect_gitignore: Some(true),
    }];
    let roots = resolve(&cfg).unwrap();
    let pipeline = pipeline::spawn(&cfg, None, &db, roots).unwrap();
    (db, dbdir, pipeline)
}

#[test]
fn initial_scan_records_preexisting_files_respecting_gitignore_and_git_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let root_str = root.to_string_lossy().to_string();

    // Tracked, ignored, and .git content all exist *before* the daemon starts,
    // so everything below is seen by the initial scan, not the watcher.
    fs::write(root.join(".gitignore"), "target/\n*.log\n").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::create_dir_all(root.join("target")).unwrap();
    fs::write(root.join("target/out.txt"), "build artifact").unwrap();
    fs::write(root.join("notes.log"), "scratch").unwrap();
    fs::create_dir_all(root.join(".git/refs/heads")).unwrap();
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(root.join(".git/index"), "fake index").unwrap();

    let (db, _dbdir, pipeline) = spawn_on(&root);

    // The initial scan records the tracked files…
    wait_recorded(&db, &root_str, "src/main.rs");
    wait_recorded(&db, &root_str, ".gitignore");
    // …but not the gitignored ones or anything under .git/.
    assert!(revs_of(&db, &root_str, "target/out.txt").is_none());
    assert!(revs_of(&db, &root_str, "notes.log").is_none());
    let recorded = recorded_rel_paths(&db, &root_str);
    assert!(
        !recorded
            .iter()
            .any(|p| p == ".git" || p.starts_with(".git/")),
        "no .git internals may be recorded, got: {recorded:?}"
    );

    // Live changes after the scan obey the same rules: ignored files first,
    // then a tracked file to act as a barrier — once it lands, the earlier
    // events have been processed too.
    fs::write(root.join("build.log"), "noise").unwrap();
    fs::write(root.join("target/more.txt"), "noise").unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn lib() {}\n").unwrap();
    wait_recorded(&db, &root_str, "src/lib.rs");
    std::thread::sleep(Duration::from_millis(300));
    assert!(revs_of(&db, &root_str, "build.log").is_none());
    assert!(revs_of(&db, &root_str, "target/more.txt").is_none());

    pipeline.shutdown();
}

#[test]
fn restore_and_changeset_rollback_round_trip_with_the_daemon_live() {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let root_str = root.to_string_lossy().to_string();

    let (db, _dbdir, pipeline) = spawn_on(&root);
    let file = root.join("a.txt");

    fs::write(&file, "v1\n").unwrap();
    poll(BUDGET, || {
        let revs = revs_of(&db, &root_str, "a.txt")?;
        (!revs.is_empty()).then_some(())
    })
    .expect("v1 recorded");

    std::thread::sleep(Duration::from_millis(250));
    fs::write(&file, "v2\n").unwrap();
    let revs = poll(BUDGET, || {
        let revs = revs_of(&db, &root_str, "a.txt")?;
        (revs.len() >= 2).then_some(revs)
    })
    .expect("v2 recorded");

    // Newest first: revs[0] is v2, the last one is v1.
    let v1_rev = revs.last().unwrap().id;
    let v2_rev = revs.first().unwrap().clone();
    {
        let s = Store::open_readonly(&db).unwrap();
        assert_eq!(
            revisions::content(s.conn(), v1_rev).unwrap().unwrap(),
            b"v1\n"
        );
    }

    // Restore v1 while the daemon is still watching. The atomic-write temp
    // file must not be recorded, and the daemon's view of the event must not
    // produce a duplicate revision (same hash → dedupe).
    restore::restore_revision(&db, v1_rev, None).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"v1\n");
    let newest_is_v1 = poll(BUDGET, || {
        let s = Store::open_readonly(&db).ok()?;
        let src = sources::find_by_path(s.conn(), &root_str).ok()??;
        let fid = files::find_id(s.conn(), src.id, "a.txt").ok()??;
        let head = revisions::latest(s.conn(), fid).ok()??;
        let content = revisions::content(s.conn(), head.id).ok()??;
        (content == b"v1\n").then_some(())
    });
    assert!(newest_is_v1.is_some(), "the restore is the newest revision");

    // Roll the file back to the change set that captured v2: the rollback
    // applies each file's newest member revision.
    let cs = v2_rev
        .change_set_id
        .expect("daemon groups into change sets");
    let report = restore::restore_changeset(&db, cs).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"v2\n");
    assert_eq!(report.restored.len(), 1);
    assert!(report.skipped.is_empty(), "skipped: {:?}", report.skipped);

    // And the rollback itself is undoable, back to v1.
    restore::restore_changeset(&db, report.undo_change_set_id).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"v1\n");

    // No temp files from the atomic restores ever entered the store.
    std::thread::sleep(Duration::from_millis(300));
    let recorded = recorded_rel_paths(&db, &root_str);
    assert!(
        !recorded.iter().any(|p| p.contains(".allwatch")),
        "restore temp files must be filtered, got: {recorded:?}"
    );

    pipeline.shutdown();
}
