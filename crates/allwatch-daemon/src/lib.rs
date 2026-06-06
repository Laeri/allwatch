//! allwatch-daemon: the background file-watching pipeline.
//!
//! It is the *primary* writer of the [`allwatch_core::store::Store`]:
//! `notify` → debounce → filter → ingest (hash + zstd) → batched DB writer,
//! plus periodic GC. The TUI and GUI never link this crate; they open the
//! database read-only and poll the change seq the writer bumps.
//!
//! A few short-lived operations open their own read/write connection rather than
//! routing through the daemon — the CLI `restore`/`gc` commands and the TUI's
//! `track`. WAL plus a 5s `busy_timeout` serializes them against the daemon;
//! the CLI surfaces a "database is busy" hint if one collides with a VACUUM.

pub mod daemon;

pub use daemon::run;
