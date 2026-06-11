//! CLI integration tests: drive the real `allwatch` binary with `assert_cmd`
//! against a temp config and a seeded store, hermetically (HOME/XDG point into
//! a temp dir, the config comes from `--config`).
//!
//! The daemon pipeline is covered by `allwatch-daemon`'s tests; here the store
//! is seeded directly so each test exercises exactly one command surface:
//! status / sources / files / revisions / cat / diff / restore / label /
//! revert / config, plus the error paths users actually hit.

use std::fs;
use std::path::PathBuf;

use assert_cmd::Command;
use predicates::prelude::*;

use allwatch_core::store::revisions::{EventKind, NewRevision, Outcome};
use allwatch_core::store::{Connection, Store, blobs, files, revisions, sources};

struct TestEnv {
    /// Keeps HOME and the config/db alive for the test's duration.
    _home: tempfile::TempDir,
    /// Keeps the watched folder alive.
    _work: tempfile::TempDir,
    cfg: PathBuf,
    file: PathBuf,
    rev_v1: i64,
    rev_v2: i64,
}

fn insert_content(c: &Connection, fid: i64, body: &[u8], at: i64) -> anyhow::Result<i64> {
    let rev = NewRevision::content(
        fid,
        blobs::hash(body),
        blobs::compress(body, 3)?,
        body.len() as u64,
        3,
        at,
        None,
        EventKind::Modify,
    );
    match revisions::insert(c, &rev)? {
        Outcome::Inserted(id) => Ok(id),
        Outcome::Skipped => anyhow::bail!("unexpected dedupe while seeding"),
    }
}

/// A store with one source ("work"), one file `a.txt` with revisions v1 and
/// v2, and the working file on disk at v2.
fn seed() -> TestEnv {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let workdir = dunce::canonicalize(work.path()).unwrap();
    let file = workdir.join("a.txt");
    fs::write(&file, "v2\n").unwrap();

    let db = home.path().join("history.db");
    let (rev_v1, rev_v2) = {
        let mut store = Store::open(&db).unwrap();
        store
            .transaction(|c| {
                let sid = sources::upsert(
                    c,
                    workdir.to_str().unwrap(),
                    "work",
                    "explicit",
                    false,
                    true,
                    1,
                )?;
                let fid = files::upsert(c, sid, "a.txt", file.to_str().unwrap(), 1)?;
                let r1 = insert_content(c, fid, b"v1\n", 10)?;
                let r2 = insert_content(c, fid, b"v2\n", 20)?;
                Ok((r1, r2))
            })
            .unwrap()
    };

    let cfg = home.path().join("config.toml");
    fs::write(
        &cfg,
        format!(
            "[storage]\ndb_path = {:?}\n\n[ui]\ndiff_tool = \"similar\"\n",
            db.to_str().unwrap()
        ),
    )
    .unwrap();

    TestEnv {
        _home: home,
        _work: work,
        cfg,
        file,
        rev_v1,
        rev_v2,
    }
}

/// The binary with a hermetic environment and `--config` pre-set.
fn cli(env: &TestEnv) -> Command {
    let home = env._home.path();
    let mut c = Command::cargo_bin("allwatch").unwrap();
    c.env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_RUNTIME_DIR", home)
        .arg("--config")
        .arg(&env.cfg);
    c
}

fn json_stdout(assert: assert_cmd::assert::Assert) -> serde_json::Value {
    let out = assert.get_output().stdout.clone();
    serde_json::from_slice(&out).expect("stdout is valid JSON")
}

#[test]
fn status_reports_store_counts_and_daemon_not_running() {
    let env = seed();
    let v = json_stdout(cli(&env).args(["--json", "status"]).assert().success());
    assert_eq!(v["daemon"]["running"], false);
    assert_eq!(v["store"]["active_sources"], 1);
    assert_eq!(v["store"]["files"], 1);
    assert_eq!(v["store"]["revisions"], 2);
}

#[test]
fn status_without_a_store_reports_none() {
    let env = seed();
    // Point the config at a db that does not exist.
    fs::write(
        &env.cfg,
        "[storage]\ndb_path = \"/nonexistent/nowhere.db\"\n",
    )
    .unwrap();
    let v = json_stdout(cli(&env).args(["--json", "status"]).assert().success());
    assert!(v["store"].is_null());

    // Read commands fail with a pointer to the daemon instead of a panic.
    cli(&env)
        .arg("sources")
        .assert()
        .failure()
        .stderr(predicate::str::contains("no store"));
}

#[test]
fn sources_and_files_listing_by_id_label_and_path() {
    let env = seed();

    let v = json_stdout(cli(&env).args(["--json", "sources"]).assert().success());
    let list = v.as_array().expect("sources is an array");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["label"], "work");
    let source_id = list[0]["id"].as_i64().unwrap();

    // The source argument resolves as id, as label, and as path.
    for arg in [
        source_id.to_string(),
        "work".to_string(),
        env.file.parent().unwrap().to_string_lossy().into_owned(),
    ] {
        let v = json_stdout(cli(&env).args(["--json", "files", &arg]).assert().success());
        let files = v.as_array().expect("files is an array");
        assert_eq!(files.len(), 1, "files for source arg {arg:?}");
        assert_eq!(files[0]["rel_path"], "a.txt");
    }

    cli(&env)
        .args(["files", "no-such-source"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no source matching"));
}

#[test]
fn revisions_lists_newest_first_for_a_path_argument() {
    let env = seed();
    let v = json_stdout(
        cli(&env)
            .args(["--json", "revisions"])
            .arg(&env.file)
            .assert()
            .success(),
    );
    let revs = v.as_array().expect("revisions is an array");
    assert_eq!(revs.len(), 2);
    assert_eq!(revs[0]["id"].as_i64(), Some(env.rev_v2));
    assert_eq!(revs[1]["id"].as_i64(), Some(env.rev_v1));

    cli(&env)
        .args(["revisions", "/no/such/file.txt"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no tracked file"));
}

#[test]
fn cat_prints_exact_revision_bytes_and_guards_foreign_ids() {
    let env = seed();
    cli(&env)
        .arg("cat")
        .arg(&env.file)
        .args(["--revision", &env.rev_v1.to_string()])
        .assert()
        .success()
        .stdout("v1\n");

    // A revision id that does not belong to the named file is refused.
    cli(&env)
        .arg("cat")
        .arg(&env.file)
        .args(["--revision", "9999"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not belong"));
}

#[test]
fn diff_between_two_revisions_shows_both_sides() {
    let env = seed();
    let v = json_stdout(
        cli(&env)
            .args(["--json", "diff"])
            .arg(&env.file)
            .args(["--rev", &env.rev_v1.to_string()])
            .args(["--rev", &env.rev_v2.to_string()])
            .assert()
            .success(),
    );
    let text = v["text"].as_str().expect("diff text");
    assert!(text.contains("v1"), "old side present: {text}");
    assert!(text.contains("v2"), "new side present: {text}");
}

#[test]
fn restore_rewrites_the_working_file_and_records_the_restore() {
    let env = seed();
    cli(&env)
        .arg("restore")
        .arg(&env.file)
        .args(["--revision", &env.rev_v1.to_string(), "--yes"])
        .assert()
        .success();
    assert_eq!(fs::read(&env.file).unwrap(), b"v1\n");

    // The restore added history: the newest revision is now v1 again.
    let v = json_stdout(
        cli(&env)
            .args(["--json", "revisions"])
            .arg(&env.file)
            .assert()
            .success(),
    );
    let revs = v.as_array().unwrap();
    assert!(revs.len() > 2, "restore is itself recorded");
    let newest = revs[0]["id"].as_i64().unwrap();
    cli(&env)
        .arg("cat")
        .arg(&env.file)
        .args(["--revision", &newest.to_string()])
        .assert()
        .success()
        .stdout("v1\n");
}

#[test]
fn restore_refuses_a_revision_of_a_different_file() {
    let env = seed();
    cli(&env)
        .arg("restore")
        .arg("/some/other/file.txt")
        .args(["--revision", &env.rev_v1.to_string(), "--yes"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("belongs to"));
    // The working file is untouched.
    assert_eq!(fs::read(&env.file).unwrap(), b"v2\n");
}

#[test]
fn label_then_revert_rolls_the_file_back_to_the_labeled_state() {
    let env = seed();

    let v = json_stdout(
        cli(&env)
            .args(["--json", "label", "before-refactor"])
            .assert()
            .success(),
    );
    let cs = v["change_set"].as_i64().expect("label returns its id");

    let v = json_stdout(cli(&env).args(["--json", "labels"]).assert().success());
    let labels = v.as_array().unwrap();
    assert!(
        labels.iter().any(|l| l["label"] == "before-refactor"),
        "labels lists the new label: {labels:?}"
    );

    // The file moves on after the label…
    fs::write(&env.file, "v3 experimental\n").unwrap();

    // …and revert brings back the labeled state (v2), itself undoable.
    let v = json_stdout(
        cli(&env)
            .args(["--json", "revert", "--changeset", &cs.to_string(), "--yes"])
            .assert()
            .success(),
    );
    assert_eq!(fs::read(&env.file).unwrap(), b"v2\n");
    let undo = v["undo_change_set_id"]
        .as_i64()
        .expect("revert reports its undo set");

    cli(&env)
        .args([
            "--json",
            "revert",
            "--changeset",
            &undo.to_string(),
            "--yes",
        ])
        .assert()
        .success();
    assert_eq!(fs::read(&env.file).unwrap(), b"v3 experimental\n");
}

#[test]
fn config_init_writes_a_template_and_path_echoes_the_location() {
    let env = seed();
    let home = env._home.path();
    let fresh = home.join("fresh-config.toml");

    let fresh_cli = || {
        let mut c = Command::cargo_bin("allwatch").unwrap();
        c.env("HOME", home).arg("--config").arg(&fresh);
        c
    };

    fresh_cli().args(["config", "init"]).assert().success();
    assert!(fresh.exists(), "config init writes the template");

    fresh_cli()
        .args(["config", "path"])
        .assert()
        .success()
        .stdout(predicate::str::contains("fresh-config.toml"));

    fresh_cli().args(["config", "show"]).assert().success();
}
