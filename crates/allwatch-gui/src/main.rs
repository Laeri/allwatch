//! allwatch-gui: a gpui-based graphical history browser and diff viewer — a
//! full alternative to the ratatui TUI (sources / files / timeline + a rich
//! diff pane), sharing all browse/diff logic with `allwatch_core::session`.
//!
//! The gpui dependency is git-only and needs a recent Rust toolchain (Zed pins
//! 1.95+), so the real UI is behind the `gpui` feature. Without it this binary
//! builds as a stub that reports what it would browse — which keeps the default
//! workspace build green on any toolchain.
//!
//!   cargo build -p allwatch-gui --features gpui      # the real GUI

#[cfg(feature = "gpui")]
mod ui;

use anyhow::Result;

#[cfg(feature = "gpui")]
fn main() -> Result<()> {
    ui::run()
}

#[cfg(not(feature = "gpui"))]
fn main() -> Result<()> {
    use allwatch_core::{config, store};

    let cfg_path = config::resolve_path(None)?;
    let cfg = config::load(&cfg_path)?;
    let db = config::db_path(&cfg)?;
    if !db.exists() {
        println!(
            "No history yet at {}.\nStart the watcher with `allwatch daemon` (or run `allwatch init`).",
            db.display()
        );
        return Ok(());
    }
    let store = store::Store::open_readonly(&db)?;
    let sources = store::sources::list_active(store.conn())?;
    println!(
        "allwatch-gui was built without the `gpui` feature ({} source(s) in {}).\n\
         Rebuild with `cargo build -p allwatch-gui --features gpui` (needs Rust 1.95+ and full Xcode on macOS).",
        sources.len(),
        db.display()
    );
    Ok(())
}
