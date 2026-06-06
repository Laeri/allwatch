//! Log verbosity level, shared by the CLI/TUI binary and the daemon.
//!
//! The `clap::ValueEnum` derive is gated behind the `clap` feature so that
//! library consumers (the GUI, the daemon) don't pull in clap; the CLI binary
//! enables the feature to parse `--log`.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
            LogLevel::Trace => "trace",
        }
    }
}
