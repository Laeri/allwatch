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

    #[command(subcommand)]
    pub command: Option<Commands>,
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
