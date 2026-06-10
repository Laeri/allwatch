//! Command-line interface definition.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use allwatch_core::log::LogLevel;

#[derive(Parser, Debug)]
#[command(
    name = "allwatch",
    version,
    about = "Local file history daemon + TUI (à la IntelliJ Local History)"
)]
pub struct Cli {
    /// Path to the config file (defaults to the platform config dir).
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Log verbosity.
    #[arg(long, global = true, value_enum, default_value_t = LogLevel::Info)]
    pub log: LogLevel,

    /// Emit machine-readable JSON instead of human-formatted output.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// Shape of `diff --json` output.
#[derive(Clone, Copy, Debug, Default, clap::ValueEnum)]
pub enum DiffFormat {
    /// `{ "tool": …, "text": "<plain unified diff>" }`.
    #[default]
    Text,
    /// The full structured `DiffDoc` (lines → styled spans).
    Structured,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// First-run wizard: choose a root (default $HOME) and discover git repos.
    Init {
        /// Folder(s)/glob(s) to exclude from watching. Also applied
        /// non-interactively when stdout is not a terminal.
        #[arg(long)]
        exclude: Vec<String>,
    },

    /// Run the background watcher daemon.
    Daemon {
        /// Run in the foreground (log to stderr) instead of detaching.
        #[arg(long)]
        foreground: bool,
    },

    /// Register a folder to watch.
    Add {
        path: PathBuf,
        /// Display label for the source.
        #[arg(long)]
        label: Option<String>,
        /// Index gitignored files in this folder too.
        #[arg(long)]
        no_gitignore_respect: bool,
    },

    /// Discover git repositories under a root directory.
    Discover {
        root: PathBuf,
        /// Persist discovered roots into the config.
        #[arg(long)]
        add: bool,
        /// Glob(s) to exclude from discovery.
        #[arg(long)]
        except: Vec<String>,
        /// Print what would be discovered without changing anything.
        #[arg(long)]
        dry_run: bool,
    },

    /// Re-include specific gitignored files (allowlist).
    Track { files: Vec<PathBuf> },

    /// Remove files from the re-include allowlist.
    Untrack { files: Vec<PathBuf> },

    /// Install OS autostart for the daemon.
    Install {
        /// Install for the current user (default).
        #[arg(long)]
        user: bool,
        /// Start the daemon immediately after installing.
        #[arg(long)]
        now: bool,
    },

    /// Remove OS autostart.
    Uninstall,

    /// Show daemon status and store statistics.
    Status,

    /// Configuration helpers.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },

    /// Run garbage collection (retention + size cap) now.
    Gc {
        #[arg(long)]
        now: bool,
    },

    /// Restore a past revision to the working file.
    Restore {
        file: PathBuf,
        #[arg(long)]
        revision: i64,
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },

    /// Pin the current state of all tracked files as a named label.
    Label { name: String },

    /// List labels (and, with --all, recent change sets).
    Labels {
        #[arg(long)]
        all: bool,
    },

    /// Roll the working tree back to a change set or label (undoable).
    Revert {
        #[arg(long)]
        changeset: i64,
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },

    /// List watched sources (id, label, path).
    Sources,

    /// Overview of tracked sources, plus a per-file status for the current folder.
    ///
    /// Summarizes every source (files, revisions, last change) and, unless
    /// `--all` is given, breaks down the files of the source containing the
    /// current directory (or the one named by `source`), git-status style.
    Overview {
        /// Source id, path, or label to break down (defaults to the current folder's source).
        source: Option<String>,
        /// Only show the per-source summary; skip the per-file breakdown.
        #[arg(long)]
        all: bool,
    },

    /// List files in a source (given by source id, path, or label).
    Files {
        /// Source id, watched path, or label.
        source: String,
    },

    /// List a file's revisions, newest first.
    #[command(alias = "log")]
    Revisions {
        /// File id or working-file path.
        file: String,
    },

    /// Diff two revisions of a file, or a revision against the working file.
    ///
    /// With no `--rev`, diffs the latest revision against the working file.
    /// One `--rev A` diffs that revision against the working file; two
    /// (`--rev A --rev B`) diff A against B.
    Diff {
        /// File id or working-file path.
        file: String,
        /// Revision id(s). Pass once or twice; see the command help.
        #[arg(long)]
        rev: Vec<i64>,
        /// Force diffing against the current working file (the default with 0–1 `--rev`).
        #[arg(long)]
        working: bool,
        /// JSON diff shape (only meaningful with `--json`).
        #[arg(long, value_enum, default_value_t = DiffFormat::Text)]
        diff_format: DiffFormat,
    },

    /// Print a past revision's content to stdout (raw bytes; for recovery/piping).
    Cat {
        /// File id or working-file path.
        file: String,
        #[arg(long)]
        revision: i64,
    },

    /// Show a change set and the files it touched.
    Show {
        /// Change set id.
        changeset: i64,
    },

    /// Install the allwatch agent skill (Claude Code skill + a portable doc).
    AgentSetup {
        /// Only write the Claude Code skill (~/.claude/skills/allwatch/SKILL.md).
        #[arg(long, conflicts_with = "generic_only")]
        claude_only: bool,
        /// Only write the portable ALLWATCH_AGENTS.md doc.
        #[arg(long, conflicts_with = "claude_only")]
        generic_only: bool,
        /// Directory to write the portable doc into (default: current directory).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Print the docs to stdout instead of writing any files.
        #[arg(long)]
        print: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// Print the effective config file path.
    Path,
    /// Open the config in $EDITOR.
    Edit,
    /// Print the loaded configuration.
    Show,
    /// Write the default config template (if none exists).
    Init,
}
