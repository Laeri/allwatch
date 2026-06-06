//! allwatch-core: the UI-agnostic foundation shared by every allwatch front-end.
//!
//! It owns the SQLite-backed history [`store`], [`config`] loading, platform
//! [`paths`], repo [`discover`]y, [`restore`], and the [`diff`] engine. The daemon
//! opens a read/write [`store::Store`] (the only writer); the TUI and GUI open
//! read-only ones and refresh when the writer bumps [`store::meta`]'s change seq.

pub mod client;
pub mod config;
pub mod diff;
pub mod discover;
pub mod log;
pub mod paths;
pub mod restore;
pub mod session;
pub mod store;
pub mod util;
