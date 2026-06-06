//! Tracing initialization for the CLI/TUI and the daemon.

use std::path::Path;

use anyhow::Result;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

use crate::log::LogLevel;

fn filter(level: LogLevel) -> EnvFilter {
    EnvFilter::try_from_env("ALLWATCH_LOG")
        .unwrap_or_else(|_| EnvFilter::new(format!("allwatch={}", level.as_str())))
}

/// Initialize logging for short-lived CLI commands and the TUI: writes to stderr.
pub fn init_cli(level: LogLevel) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter(level))
        .with_target(false)
        .with_writer(std::io::stderr)
        .try_init();
}

/// Initialize logging for the daemon. In the foreground, logs go to stderr (and
/// no log file is created); otherwise to a rolling file in `log_dir`, returning a
/// [`WorkerGuard`] that must be kept alive to flush the non-blocking writer.
pub fn init_daemon(
    level: LogLevel,
    log_dir: &Path,
    foreground: bool,
) -> Result<Option<WorkerGuard>> {
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter(level))
        .with_ansi(foreground)
        .with_target(false);

    if foreground {
        let _ = builder.with_writer(std::io::stderr).try_init();
        return Ok(None);
    }

    std::fs::create_dir_all(log_dir)?;
    let file_appender = tracing_appender::rolling::daily(log_dir, "allwatch.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
    let _ = builder.with_writer(non_blocking).try_init();
    Ok(Some(guard))
}
