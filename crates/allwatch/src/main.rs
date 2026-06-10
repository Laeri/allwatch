mod agent_setup;
mod cli;
mod diff_text;
mod install;
mod output;
mod tui;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Parser;

use allwatch_core::client::Client;
use allwatch_core::diff::DiffEngine;
use allwatch_core::store::files::FileRow;
use allwatch_core::store::sources::SourceRow;
use allwatch_core::util::size::format_bytes;
use allwatch_core::{config, discover, paths, store, util};
use allwatch_daemon as daemon;

use cli::{Cli, Commands, ConfigAction, DiffFormat};

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg_path = config::resolve_path(cli.config.as_deref())?;

    // The daemon logs to a rolling file; everything else logs to stderr.
    if let Some(Commands::Daemon { foreground }) = &cli.command {
        let log_dir = paths::log_dir()?;
        let _guard = util::logging::init_daemon(cli.log, &log_dir, *foreground)?;
        let cfg = config::load(&cfg_path)?;
        return daemon::run(&cfg, &cfg_path, *foreground);
    }

    util::logging::init_cli(cli.log);
    let json = cli.json;
    match &cli.command {
        None => run_tui(&cfg_path),
        Some(Commands::Config { action }) => run_config(action, &cfg_path),
        Some(Commands::Init { exclude }) => run_init(&cfg_path, exclude),
        Some(Commands::Daemon { .. }) => unreachable!("handled above"),
        Some(Commands::Add {
            path,
            label,
            no_gitignore_respect,
        }) => run_add(&cfg_path, path, label, *no_gitignore_respect),
        Some(Commands::Discover {
            root,
            add,
            except,
            dry_run,
        }) => run_discover(&cfg_path, root, *add, except, *dry_run),
        Some(Commands::Track { files }) => run_track(&cfg_path, files, true),
        Some(Commands::Untrack { files }) => run_track(&cfg_path, files, false),
        Some(Commands::Install { now, .. }) => install::install(*now),
        Some(Commands::Uninstall) => install::uninstall(),
        Some(Commands::Status) => run_status(&cfg_path, json),
        Some(Commands::Gc { .. }) => run_gc(&cfg_path),
        Some(Commands::Restore {
            file,
            revision,
            yes,
        }) => run_restore(&cfg_path, file, *revision, *yes, json),
        Some(Commands::Label { name }) => run_label(&cfg_path, name, json),
        Some(Commands::Labels { all }) => run_labels(&cfg_path, *all, json),
        Some(Commands::Revert { changeset, yes }) => run_revert(&cfg_path, *changeset, *yes, json),
        Some(Commands::Sources) => run_sources(&cfg_path, json),
        Some(Commands::Overview { source, all }) => {
            run_overview(&cfg_path, source.as_deref(), *all, json)
        }
        Some(Commands::Files { source }) => run_files(&cfg_path, source, json),
        Some(Commands::Revisions { file }) => run_revisions(&cfg_path, file, json),
        Some(Commands::Diff {
            file,
            rev,
            working,
            diff_format,
        }) => run_diff(&cfg_path, file, rev, *working, *diff_format, json),
        Some(Commands::Cat { file, revision }) => run_cat(&cfg_path, file, *revision),
        Some(Commands::Show { changeset }) => run_show(&cfg_path, *changeset, json),
        Some(Commands::AgentSetup {
            claude_only,
            generic_only,
            dir,
            print,
        }) => agent_setup::run(*claude_only, *generic_only, dir.as_deref(), *print),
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
        println!(
            "found {} git repo(s) under {}",
            repos.len(),
            canon.display()
        );
        for r in repos.iter().take(10) {
            println!("  {}", r.display());
        }
        if repos.len() > 10 {
            println!("  … and {} more", repos.len() - 10);
        }
        if matches!(
            prompt("Watch these repos? [Y/n]: ")?.as_str(),
            "n" | "N" | "no"
        ) {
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
    let respect = if no_gitignore_respect {
        Some(false)
    } else {
        None
    };
    if !config::doc_add_watch(&mut doc, &p, label.as_deref(), respect) {
        println!("{p} is already watched");
        return Ok(());
    }
    config::save_doc(cfg_path, &doc)?;
    println!("added watch: {p}");
    println!("a running daemon picks this up at its next rescan; restart it to apply now.");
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
    println!(
        "found {} git repo(s) under {}:",
        repos.len(),
        canon.display()
    );
    for r in &repos {
        println!("  {}", r.display());
    }
    if add && !dry_run {
        let s = canon.to_string_lossy().into_owned();
        let mut doc = config::load_doc(cfg_path)?;
        if config::doc_add_to_array(&mut doc, "discover", "roots", &s) {
            config::save_doc(cfg_path, &doc)?;
            println!(
                "added discover root; a running daemon picks it up at its next rescan \
                 (restart it to apply now)."
            );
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

fn run_status(cfg_path: &Path, json: bool) -> Result<()> {
    let cfg = config::load(cfg_path)?;
    let db = config::db_path(&cfg)?;

    let pid = std::fs::read_to_string(paths::pid_path()?)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    let running = matches!(pid, Some(p) if pid_alive(p));
    let daemon_state = match pid {
        Some(p) if running => format!("running (pid {p})"),
        Some(p) => format!("not running (stale pidfile, pid {p})"),
        None => "not running".to_string(),
    };

    let stats = if db.exists() {
        Some(open_client(&cfg, &db)?.stats()?)
    } else {
        None
    };

    if json {
        let store = stats.as_ref().map(|s| {
            serde_json::json!({
                "db_path": db.display().to_string(),
                "size_bytes": s.db_size_bytes,
                "active_sources": s.active_sources,
                "files": s.files,
                "revisions": s.revisions,
                "last_change_at": s.last_change_at,
            })
        });
        let value = serde_json::json!({
            "daemon": { "running": running, "pid": pid },
            "store": store,
        });
        return output::emit(true, &value, || {});
    }

    println!("daemon: {daemon_state}");
    let Some(s) = stats else {
        println!("store:  none yet at {}", db.display());
        return Ok(());
    };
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

fn run_restore(cfg_path: &Path, file: &Path, revision: i64, yes: bool, json: bool) -> Result<()> {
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
    // In JSON mode there is no terminal to confirm against, so require --yes.
    if !yes && !json {
        use std::io::Write;
        print!(
            "Restore {} to revision {revision}? [y/N] ",
            expected.display()
        );
        std::io::stdout().flush().ok();
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !matches!(line.trim(), "y" | "Y" | "yes") {
            println!("aborted");
            return Ok(());
        }
    } else if !yes && json {
        anyhow::bail!("refusing to restore without --yes in --json mode");
    }
    let target = open_client(&cfg, &db)?
        .restore_revision(revision, Some(&expected))
        .map_err(Client::busy_context)?;
    let value = serde_json::json!({
        "restored": target.display().to_string(),
        "revision": revision,
    });
    output::emit(json, &value, || {
        println!("restored {} from revision {revision}", target.display());
    })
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

fn run_label(cfg_path: &Path, name: &str, json: bool) -> Result<()> {
    let cfg = config::load(cfg_path)?;
    let db = config::db_path(&cfg)?;
    if !db.exists() {
        println!("no store at {} — start the daemon first", db.display());
        return Ok(());
    }
    let id = open_client(&cfg, &db)?
        .create_label(name)
        .map_err(Client::busy_context)?;
    let value = serde_json::json!({ "label": name, "change_set": id });
    output::emit(json, &value, || {
        println!("labeled current state as {name:?} (change set {id})");
    })
}

fn run_labels(cfg_path: &Path, all: bool, json: bool) -> Result<()> {
    let cfg = config::load(cfg_path)?;
    let db = config::db_path(&cfg)?;
    if !db.exists() {
        if json {
            return output::emit(true, &Vec::<()>::new(), || {});
        }
        println!("no store at {}", db.display());
        return Ok(());
    }
    let limit = if all { 200 } else { 100 };
    let list = open_client(&cfg, &db)?.list_changesets(!all, limit)?;
    output::emit(json, &list, || {
        if list.is_empty() {
            println!("no {} yet", if all { "change sets" } else { "labels" });
            return;
        }
        let now = util::now_unix();
        for cs in &list {
            let pin = if cs.pinned { "📌" } else { "  " };
            println!(
                "{pin} {:>6}  {:<24}  {:>4} file(s)  {}",
                cs.id,
                cs.display_label(),
                cs.file_count,
                ago(now - cs.captured_at),
            );
        }
    })
}

fn run_revert(cfg_path: &Path, changeset: i64, yes: bool, json: bool) -> Result<()> {
    let cfg = config::load(cfg_path)?;
    let db = config::db_path(&cfg)?;
    if !db.exists() {
        println!("no store at {}", db.display());
        return Ok(());
    }
    let client = open_client(&cfg, &db)?;
    if !json {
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
    // In JSON mode there is no terminal to confirm against, so require --yes.
    if !yes && !json {
        let ans = prompt(&format!(
            "Roll the working tree back to change set {changeset}? [y/N] "
        ))?;
        if !matches!(ans.as_str(), "y" | "Y" | "yes") {
            println!("aborted");
            return Ok(());
        }
    } else if !yes && json {
        anyhow::bail!("refusing to revert without --yes in --json mode");
    }
    let report = client
        .revert_changeset(changeset)
        .map_err(Client::busy_context)?;
    output::emit(json, &report, || {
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
    })
}

// --- non-interactive browse commands ---------------------------------------

/// Load config, ensure the store exists, and open a read-only client.
fn open_store_client(cfg_path: &Path) -> Result<Client> {
    let cfg = config::load(cfg_path)?;
    let db = config::db_path(&cfg)?;
    if !db.exists() {
        anyhow::bail!("no store at {} — start the daemon first", db.display());
    }
    open_client(&cfg, &db)
}

/// Resolve a source argument: a numeric id, a watched path, or a label.
fn resolve_source(client: &Client, arg: &str) -> Result<SourceRow> {
    let sources = client.sources()?;
    if let Ok(id) = arg.parse::<i64>() {
        if let Some(s) = sources.iter().find(|s| s.id == id) {
            return Ok(s.clone());
        }
    }
    let expanded = paths::expand(arg);
    let canon = dunce::canonicalize(&expanded).unwrap_or(expanded);
    let canon = canon.to_string_lossy();
    sources
        .into_iter()
        .find(|s| s.path == canon || s.label == arg)
        .ok_or_else(|| anyhow::anyhow!("no source matching {arg:?} (try `allwatch sources`)"))
}

/// Resolve a file argument: a numeric file id or a working-file path.
fn resolve_file(client: &Client, arg: &str) -> Result<FileRow> {
    if let Ok(id) = arg.parse::<i64>() {
        if let Some(f) = client.file(id)? {
            return Ok(f);
        }
        anyhow::bail!("no file with id {id}");
    }
    let expanded = paths::expand(arg);
    let canon = dunce::canonicalize(&expanded).unwrap_or(expanded);
    client
        .file_by_path(&canon.to_string_lossy())?
        .ok_or_else(|| anyhow::anyhow!("no tracked file at {}", canon.display()))
}

fn run_sources(cfg_path: &Path, json: bool) -> Result<()> {
    let client = open_store_client(cfg_path)?;
    let sources = client.sources()?;
    output::emit(json, &sources, || {
        if sources.is_empty() {
            println!("no sources yet");
            return;
        }
        for s in &sources {
            let git = if s.is_git_repo { "git" } else { "dir" };
            println!("{:>4}  {:<24}  {:<4}  {}", s.id, s.label, git, s.path);
        }
    })
}

fn run_overview(cfg_path: &Path, source: Option<&str>, all: bool, json: bool) -> Result<()> {
    use std::collections::HashMap;

    let client = open_store_client(cfg_path)?;
    let sources = client.sources()?;
    let stats: HashMap<i64, _> = client
        .source_stats()?
        .into_iter()
        .map(|s| (s.source_id, s))
        .collect();

    // Which source to break down per-file: an explicit arg, else the source
    // containing the current directory (unless `--all` suppresses the breakdown).
    let target = match source {
        Some(arg) => Some(resolve_source(&client, arg)?),
        None if !all => source_for_cwd(&sources),
        None => None,
    };
    let target_id = target.as_ref().map(|s| s.id);

    let now = util::now_unix();
    let files = match &target {
        Some(s) => client.file_overview(s.id)?,
        None => Vec::new(),
    };

    if json {
        let sources_json: Vec<_> = sources
            .iter()
            .map(|s| {
                let st = stats.get(&s.id);
                serde_json::json!({
                    "id": s.id,
                    "label": s.label,
                    "path": s.path,
                    "is_git_repo": s.is_git_repo,
                    "current": Some(s.id) == target_id,
                    "files": st.map(|x| x.files).unwrap_or(0),
                    "revisions": st.map(|x| x.revisions).unwrap_or(0),
                    "last_change_at": st.and_then(|x| x.last_change_at),
                })
            })
            .collect();
        let files_json: Vec<_> = files
            .iter()
            .map(|f| {
                serde_json::json!({
                    "id": f.id,
                    "rel_path": f.rel_path,
                    "status": file_status(f),
                    "revisions": f.revisions,
                    "last_change_at": f.last_change_at,
                })
            })
            .collect();
        let value = serde_json::json!({
            "sources": sources_json,
            "scope": target.as_ref().map(|s| serde_json::json!({ "id": s.id, "label": s.label })),
            "files": files_json,
        });
        return output::emit(true, &value, || {});
    }

    if sources.is_empty() {
        println!("no sources yet");
        return Ok(());
    }
    println!("sources:");
    for s in &sources {
        let st = stats.get(&s.id);
        let mark = if Some(s.id) == target_id { "*" } else { " " };
        let last = match st.and_then(|x| x.last_change_at) {
            Some(ts) => ago(now - ts),
            None => "—".to_string(),
        };
        println!(
            "{mark} {:>4}  {:<24}  {:>5} files  {:>6} revs  {}",
            s.id,
            s.label,
            st.map(|x| x.files).unwrap_or(0),
            st.map(|x| x.revisions).unwrap_or(0),
            last,
        );
    }

    if let Some(s) = &target {
        println!();
        println!("{} — {} file(s):", s.label, files.len());
        if files.is_empty() {
            println!("  no files tracked yet");
        }
        for f in &files {
            let last = match f.last_change_at {
                Some(ts) => ago(now - ts),
                None => "—".to_string(),
            };
            println!(
                "  {} {:<40} {:>4} revs  {}",
                file_status(f),
                f.rel_path,
                f.revisions,
                last,
            );
        }
    }
    Ok(())
}

/// The deepest active source whose path is an ancestor of the current directory.
fn source_for_cwd(sources: &[SourceRow]) -> Option<SourceRow> {
    let cwd = std::env::current_dir().ok()?;
    let cwd = dunce::canonicalize(&cwd).unwrap_or(cwd);
    sources
        .iter()
        .filter(|s| cwd.starts_with(&s.path))
        .max_by_key(|s| s.path.len())
        .cloned()
}

/// A one-character git-status-style marker for a tracked file's working copy:
/// `D` deleted, `?` missing on disk, `M` differs from the latest revision,
/// ` ` clean (matches the latest revision). A size mismatch settles `M`
/// without reading the file; content is only hashed when the sizes agree.
fn file_status(f: &allwatch_core::store::files::FileOverview) -> &'static str {
    let meta = std::fs::metadata(&f.abs_path).ok().filter(|m| m.is_file());
    match (f.deleted, meta) {
        (true, None) => "D",
        (false, None) => "?",
        (_, Some(meta)) => match (&f.last_blob_hash, f.last_size_orig) {
            (Some(h), Some(size)) if meta.len() == size as u64 => {
                match std::fs::read(&f.abs_path) {
                    Ok(bytes)
                        if allwatch_core::store::blobs::hash(&bytes)
                            .as_bytes()
                            .as_slice()
                            == h.as_slice() =>
                    {
                        " "
                    }
                    _ => "M",
                }
            }
            _ => "M",
        },
    }
}

fn run_files(cfg_path: &Path, source: &str, json: bool) -> Result<()> {
    let client = open_store_client(cfg_path)?;
    let src = resolve_source(&client, source)?;
    let files = client.files(src.id)?;
    output::emit(json, &files, || {
        if files.is_empty() {
            println!("no files in {}", src.label);
            return;
        }
        for f in &files {
            let mark = if f.deleted { "D" } else { " " };
            println!("{:>6} {} {}", f.id, mark, f.rel_path);
        }
    })
}

fn run_revisions(cfg_path: &Path, file: &str, json: bool) -> Result<()> {
    let client = open_store_client(cfg_path)?;
    let f = resolve_file(&client, file)?;
    let revs = client.revisions(f.id)?;
    let now = util::now_unix();
    output::emit(json, &revs, || {
        if revs.is_empty() {
            println!("no revisions for {}", f.rel_path);
            return;
        }
        for r in &revs {
            println!(
                "{:>8}  {:<7}  {:>10}  {}",
                r.id,
                r.event_kind,
                format_bytes(r.size_orig.max(0) as u64),
                ago(now - r.captured_at),
            );
        }
    })
}

fn run_diff(
    cfg_path: &Path,
    file: &str,
    rev: &[i64],
    working: bool,
    diff_format: DiffFormat,
    json: bool,
) -> Result<()> {
    use std::io::IsTerminal;

    if rev.len() > 2 {
        anyhow::bail!("pass --rev at most twice (got {})", rev.len());
    }
    if rev.len() == 2 && working {
        anyhow::bail!("--working cannot be combined with two --rev values");
    }
    let client = open_store_client(cfg_path)?;
    let f = resolve_file(&client, file)?;

    // Content of a revision, or empty bytes for a deletion marker.
    let content =
        |id: i64| -> Result<Vec<u8>> { Ok(client.revision_content(id)?.unwrap_or_default()) };

    let (a, b, caption) = if rev.len() == 2 {
        (
            content(rev[0])?,
            content(rev[1])?,
            format!("revision {} → {}", rev[0], rev[1]),
        )
    } else {
        // One or zero revisions: diff against the current working file.
        let rev_a = match rev.first() {
            Some(&id) => id,
            None => client
                .revisions(f.id)?
                .first()
                .map(|r| r.id)
                .ok_or_else(|| anyhow::anyhow!("no revisions for {}", f.rel_path))?,
        };
        let working_bytes = std::fs::read(&f.abs_path).unwrap_or_default();
        (
            content(rev_a)?,
            working_bytes,
            format!("revision {rev_a} → working file"),
        )
    };

    let ext = Path::new(&f.rel_path).extension().and_then(|e| e.to_str());
    let width = crossterm::terminal::size().map(|(w, _)| w).unwrap_or(120);
    let doc = client.diff(&a, &b, ext, width);

    if json {
        match diff_format {
            DiffFormat::Text => {
                let value = serde_json::json!({
                    "tool": client.diff_engine_label(),
                    "caption": caption,
                    "text": diff_text::to_plain(&doc),
                });
                output::emit(true, &value, || {})
            }
            DiffFormat::Structured => output::emit(true, &doc, || {}),
        }
    } else {
        if std::io::stdout().is_terminal() {
            println!("{}", diff_text::to_ansi(&doc));
        } else {
            println!("{}", diff_text::to_plain(&doc));
        }
        Ok(())
    }
}

fn run_cat(cfg_path: &Path, file: &str, revision: i64) -> Result<()> {
    use std::io::Write;
    let client = open_store_client(cfg_path)?;
    let f = resolve_file(&client, file)?;
    // Guard: the revision must belong to the named file (mirrors `restore`).
    if !client.revisions(f.id)?.iter().any(|r| r.id == revision) {
        anyhow::bail!("revision {revision} does not belong to {}", f.rel_path);
    }
    let bytes = client
        .revision_content(revision)?
        .ok_or_else(|| anyhow::anyhow!("revision {revision} has no content (deletion marker)"))?;
    std::io::stdout().write_all(&bytes)?;
    Ok(())
}

fn run_show(cfg_path: &Path, changeset: i64, json: bool) -> Result<()> {
    let client = open_store_client(cfg_path)?;
    let (cs, members) = client
        .changeset_detail(changeset)?
        .ok_or_else(|| anyhow::anyhow!("change set {changeset} not found"))?;
    let value = serde_json::json!({ "change_set": cs, "members": members });
    output::emit(json, &value, || {
        let now = util::now_unix();
        println!(
            "change set {} ({}) — {} file(s), {}",
            cs.id,
            cs.display_label(),
            cs.file_count,
            ago(now - cs.captured_at),
        );
        for m in &members {
            println!(
                "  {:>8}  {:<7}  {}",
                m.revision_id, m.event_kind, m.rel_path
            );
        }
    })
}
