mod cli;
mod install;
mod tui;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Parser;

use allwatch_core::client::Client;
use allwatch_core::diff::DiffEngine;
use allwatch_core::util::size::format_bytes;
use allwatch_core::{config, discover, paths, store, util};
use allwatch_daemon as daemon;

use cli::{Cli, Commands, ConfigAction};

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg_path = config::resolve_path(cli.config.as_deref())?;

    // The daemon logs to a rolling file; everything else logs to stderr.
    if let Some(Commands::Daemon { foreground }) = &cli.command {
        let log_dir = paths::log_dir()?;
        let _guard = util::logging::init_daemon(cli.log, &log_dir, *foreground)?;
        let cfg = config::load(&cfg_path)?;
        return daemon::run(&cfg, *foreground);
    }

    util::logging::init_cli(cli.log);
    match &cli.command {
        None => run_tui(&cfg_path),
        Some(Commands::Config { action }) => run_config(action, &cfg_path),
        Some(Commands::Init { exclude }) => run_init(&cfg_path, exclude),
        Some(Commands::Daemon { .. }) => unreachable!("handled above"),
        Some(Commands::Add { path, label, no_gitignore_respect }) => {
            run_add(&cfg_path, path, label, *no_gitignore_respect)
        }
        Some(Commands::Discover { root, add, except, dry_run }) => {
            run_discover(&cfg_path, root, *add, except, *dry_run)
        }
        Some(Commands::Track { files }) => run_track(&cfg_path, files, true),
        Some(Commands::Untrack { files }) => run_track(&cfg_path, files, false),
        Some(Commands::Install { now, .. }) => install::install(*now),
        Some(Commands::Uninstall) => install::uninstall(),
        Some(Commands::Status) => run_status(&cfg_path),
        Some(Commands::Gc { .. }) => run_gc(&cfg_path),
        Some(Commands::Restore { file, revision, yes }) => {
            run_restore(&cfg_path, file, *revision, *yes)
        }
        Some(Commands::Label { name }) => run_label(&cfg_path, name),
        Some(Commands::Labels { all }) => run_labels(&cfg_path, *all),
        Some(Commands::Revert { changeset, yes }) => run_revert(&cfg_path, *changeset, *yes),
    }
}

fn run_tui(cfg_path: &Path) -> Result<()> {
    tui::run(cfg_path)
}

fn run_config(action: &ConfigAction, cfg_path: &Path) -> Result<()> {
    match action {
        ConfigAction::Path => {
            println!("{}", cfg_path.display());
        }
        ConfigAction::Init => {
            if config::init_file(cfg_path)? {
                println!("wrote default config to {}", cfg_path.display());
            } else {
                println!("config already exists at {}", cfg_path.display());
            }
        }
        ConfigAction::Show => {
            let cfg = config::load(cfg_path)?;
            let db = match &cfg.storage.db_path {
                Some(p) => paths::expand(p),
                None => paths::default_db_path()?,
            };
            println!("# config: {}", cfg_path.display());
            println!("# effective db_path: {}", db.display());
            print!("{}", toml::to_string(&cfg).context("serializing config")?);
        }
        ConfigAction::Edit => {
            config::init_file(cfg_path)?;
            let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".to_string());
            let status = std::process::Command::new(&editor)
                .arg(cfg_path)
                .status()
                .with_context(|| format!("launching editor {editor:?}"))?;
            if !status.success() {
                anyhow::bail!("editor exited with status {status}");
            }
        }
    }
    Ok(())
}

fn prompt(question: &str) -> Result<String> {
    use std::io::Write;
    print!("{question}");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

fn run_init(cfg_path: &Path, cli_exclude: &[String]) -> Result<()> {
    use std::io::IsTerminal;

    let default_root = paths::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let answer = prompt(&format!(
        "Root directory to scan for git repos [{}]: ",
        default_root.display()
    ))?;
    let root = if answer.is_empty() {
        default_root
    } else {
        paths::expand(&answer)
    };
    let canon = dunce::canonicalize(&root).unwrap_or(root);

    // Honor the config's discovery settings so init matches the daemon's scan,
    // plus any `--exclude` globs the user passed on the command line.
    let cfg = config::load(cfg_path)?;
    let max_depth = cfg.discover.max_depth;
    let mut scan_except = cfg.discover.except.clone();
    scan_except.extend(cli_exclude.iter().cloned());

    // Folders to write into `[discover].except`. The `--exclude` args always
    // apply; the interactive flow may add repos the user toggled off.
    let mut to_exclude: Vec<String> = cli_exclude.to_vec();

    let interactive = std::io::stdout().is_terminal() && std::io::stdin().is_terminal();
    if interactive {
        let theme_path = cfg.ui.theme_path.as_ref().map(|p| paths::expand(p));
        let theme = tui::theme::Theme::load(&cfg.ui.theme, theme_path.as_deref());
        match tui::init_screen::run(&canon, max_depth, &scan_except, &theme)? {
            tui::init_screen::InitOutcome::Cancelled => {
                println!("aborted");
                return Ok(());
            }
            tui::init_screen::InitOutcome::Confirmed { repos, ignored } => {
                println!(
                    "watching {} repo(s) under {} ({} ignored)",
                    repos.len() - ignored.len(),
                    canon.display(),
                    ignored.len()
                );
                to_exclude.extend(ignored.iter().map(|p| p.to_string_lossy().into_owned()));
            }
        }
    } else {
        // Non-interactive (piped/scripted): no TUI, just list and confirm.
        let repos = discover::find_git_repos(&canon, max_depth, &scan_except)?;
        println!("found {} git repo(s) under {}", repos.len(), canon.display());
        for r in repos.iter().take(10) {
            println!("  {}", r.display());
        }
        if repos.len() > 10 {
            println!("  … and {} more", repos.len() - 10);
        }
        if matches!(prompt("Watch these repos? [Y/n]: ")?.as_str(), "n" | "N" | "no") {
            println!("aborted");
            return Ok(());
        }
    }

    let mut doc = config::load_doc(cfg_path)?;
    config::doc_add_to_array(&mut doc, "discover", "roots", &canon.to_string_lossy());
    for ex in &to_exclude {
        config::doc_add_to_array(&mut doc, "discover", "except", ex);
    }
    config::save_doc(cfg_path, &doc)?;
    println!("updated {}", cfg_path.display());
    println!("Start watching with `allwatch daemon` (or `allwatch install --now` for autostart).");
    Ok(())
}

fn run_add(
    cfg_path: &Path,
    path: &Path,
    label: &Option<String>,
    no_gitignore_respect: bool,
) -> Result<()> {
    let expanded = paths::expand(&path.to_string_lossy());
    let canon = dunce::canonicalize(&expanded).unwrap_or(expanded);
    if !canon.exists() {
        println!("warning: {} does not exist yet", canon.display());
    }
    let mut doc = config::load_doc(cfg_path)?;
    let p = canon.to_string_lossy().into_owned();
    let respect = if no_gitignore_respect { Some(false) } else { None };
    if !config::doc_add_watch(&mut doc, &p, label.as_deref(), respect) {
        println!("{p} is already watched");
        return Ok(());
    }
    config::save_doc(cfg_path, &doc)?;
    println!("added watch: {p}");
    println!("restart the daemon to apply.");
    Ok(())
}

fn run_discover(
    cfg_path: &Path,
    root: &Path,
    add: bool,
    except: &[String],
    dry_run: bool,
) -> Result<()> {
    let cfg = config::load(cfg_path)?;
    let expanded = paths::expand(&root.to_string_lossy());
    let canon = dunce::canonicalize(&expanded).unwrap_or(expanded);
    let mut excepts = cfg.discover.except.clone();
    excepts.extend(except.iter().cloned());
    let repos = discover::find_git_repos(&canon, cfg.discover.max_depth, &excepts)?;
    println!("found {} git repo(s) under {}:", repos.len(), canon.display());
    for r in &repos {
        println!("  {}", r.display());
    }
    if add && !dry_run {
        let s = canon.to_string_lossy().into_owned();
        let mut doc = config::load_doc(cfg_path)?;
        if config::doc_add_to_array(&mut doc, "discover", "roots", &s) {
            config::save_doc(cfg_path, &doc)?;
            println!("added discover root; restart the daemon to apply.");
        } else {
            println!("{s} is already a discover root");
        }
    }
    Ok(())
}

fn run_track(cfg_path: &Path, files: &[PathBuf], add: bool) -> Result<()> {
    let mut doc = config::load_doc(cfg_path)?;
    for f in files {
        let g = f.to_string_lossy().into_owned();
        if add {
            config::doc_add_to_array(&mut doc, "gitignore", "track_overrides", &g);
            println!("track: {g}");
        } else if config::doc_remove_from_array(&mut doc, "gitignore", "track_overrides", &g) {
            println!("untrack: {g}");
        } else {
            println!("not tracked: {g}");
        }
    }
    config::save_doc(cfg_path, &doc)?;
    println!("restart the daemon to apply.");
    Ok(())
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn pid_alive(_pid: u32) -> bool {
    true // best effort on non-unix
}

/// Open a read-only [`Client`] against the configured store. The browse/diff path
/// uses the diff engine; the one-shot verbs (status/label/revert/restore) don't,
/// but every client carries one.
fn open_client(cfg: &config::Config, db: &Path) -> Result<Client> {
    let engine = DiffEngine::from_config(&cfg.ui.diff_tool, &cfg.ui.diff_display);
    let diff_max_bytes = cfg.storage.max_file_bytes().unwrap_or(5 * 1024 * 1024);
    Client::open_readonly(db.to_path_buf(), engine, diff_max_bytes)
}

fn run_status(cfg_path: &Path) -> Result<()> {
    let cfg = config::load(cfg_path)?;
    let db = config::db_path(&cfg)?;

    let pid = std::fs::read_to_string(paths::pid_path()?)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    let daemon_state = match pid {
        Some(p) if pid_alive(p) => format!("running (pid {p})"),
        Some(p) => format!("not running (stale pidfile, pid {p})"),
        None => "not running".to_string(),
    };
    println!("daemon: {daemon_state}");

    if !db.exists() {
        println!("store:  none yet at {}", db.display());
        return Ok(());
    }
    let s = open_client(&cfg, &db)?.stats()?;

    println!("store:  {}", db.display());
    println!("  size:      {}", format_bytes(s.db_size_bytes));
    println!("  sources:   {} active", s.active_sources);
    println!("  files:     {}", s.files);
    println!("  revisions: {}", s.revisions);
    if let Some(ts) = s.last_change_at {
        let ago = util::now_unix() - ts;
        println!("  last change: {ago}s ago");
    }
    Ok(())
}

fn run_gc(cfg_path: &Path) -> Result<()> {
    let cfg = config::load(cfg_path)?;
    let db = config::db_path(&cfg)?;
    if !db.exists() {
        println!("no store at {}", db.display());
        return Ok(());
    }
    let mut store = store::Store::open(&db)?;
    let opts = store::gc::GcOptions::from_config(&cfg, util::now_unix())?;
    let stats = store::gc::run(&mut store, &opts).map_err(Client::busy_context)?;
    println!(
        "gc: removed {} revisions, {} blobs; size {} -> {}{}",
        stats.revisions_deleted,
        stats.blobs_deleted,
        util::size::format_bytes(stats.size_before),
        util::size::format_bytes(stats.size_after),
        if stats.vacuumed { " (vacuumed)" } else { "" }
    );
    Ok(())
}

fn run_restore(cfg_path: &Path, file: &Path, revision: i64, yes: bool) -> Result<()> {
    let cfg = config::load(cfg_path)?;
    let db = config::db_path(&cfg)?;
    if !db.exists() {
        println!("no store at {}", db.display());
        return Ok(());
    }
    // Resolve the named file so the revision is checked against it (the revision
    // is restored to its own recorded path; this guards against a mismatched id).
    let expanded = paths::expand(&file.to_string_lossy());
    let expected = dunce::canonicalize(&expanded).unwrap_or(expanded);
    if !yes {
        use std::io::Write;
        print!("Restore {} to revision {revision}? [y/N] ", expected.display());
        std::io::stdout().flush().ok();
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !matches!(line.trim(), "y" | "Y" | "yes") {
            println!("aborted");
            return Ok(());
        }
    }
    let target = open_client(&cfg, &db)?
        .restore_revision(revision, Some(&expected))
        .map_err(Client::busy_context)?;
    println!("restored {} from revision {revision}", target.display());
    Ok(())
}

/// Human-readable "time ago" for a unix timestamp delta.
fn ago(secs: i64) -> String {
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

fn run_label(cfg_path: &Path, name: &str) -> Result<()> {
    let cfg = config::load(cfg_path)?;
    let db = config::db_path(&cfg)?;
    if !db.exists() {
        println!("no store at {} — start the daemon first", db.display());
        return Ok(());
    }
    let id = open_client(&cfg, &db)?
        .create_label(name)
        .map_err(Client::busy_context)?;
    println!("labeled current state as {name:?} (change set {id})");
    Ok(())
}

fn run_labels(cfg_path: &Path, all: bool) -> Result<()> {
    let cfg = config::load(cfg_path)?;
    let db = config::db_path(&cfg)?;
    if !db.exists() {
        println!("no store at {}", db.display());
        return Ok(());
    }
    let limit = if all { 200 } else { 100 };
    let list = open_client(&cfg, &db)?.list_changesets(!all, limit)?;
    if list.is_empty() {
        println!("no {} yet", if all { "change sets" } else { "labels" });
        return Ok(());
    }
    let now = util::now_unix();
    for cs in list {
        let pin = if cs.pinned { "📌" } else { "  " };
        println!(
            "{pin} {:>6}  {:<24}  {:>4} file(s)  {}",
            cs.id,
            cs.display_label(),
            cs.file_count,
            ago(now - cs.captured_at),
        );
    }
    Ok(())
}

fn run_revert(cfg_path: &Path, changeset: i64, yes: bool) -> Result<()> {
    let cfg = config::load(cfg_path)?;
    let db = config::db_path(&cfg)?;
    if !db.exists() {
        println!("no store at {}", db.display());
        return Ok(());
    }
    let client = open_client(&cfg, &db)?;
    {
        let (cs, members) = client
            .changeset_detail(changeset)?
            .ok_or_else(|| anyhow::anyhow!("change set {changeset} not found"))?;
        println!(
            "change set {} ({}) touches {} file(s):",
            cs.id,
            cs.display_label(),
            members.len()
        );
        for m in members.iter().take(20) {
            println!("  {:<7} {}", m.event_kind, m.rel_path);
        }
        if members.len() > 20 {
            println!("  … and {} more", members.len() - 20);
        }
    }
    if !yes {
        let ans = prompt(&format!(
            "Roll the working tree back to change set {changeset}? [y/N] "
        ))?;
        if !matches!(ans.as_str(), "y" | "Y" | "yes") {
            println!("aborted");
            return Ok(());
        }
    }
    let report = client.revert_changeset(changeset).map_err(Client::busy_context)?;
    println!(
        "rolled back: {} restored, {} removed, {} skipped",
        report.restored.len(),
        report.deleted.len(),
        report.skipped.len()
    );
    for (p, why) in &report.skipped {
        println!("  skipped {}: {why}", p.display());
    }
    println!(
        "undo with: allwatch revert --changeset {}",
        report.undo_change_set_id
    );
    Ok(())
}

