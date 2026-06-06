//! The gpui browser: bootstrap, window, and the root view.

mod app;
mod diff_view;
mod keymap;
mod theme;

use anyhow::{anyhow, Result};
use gpui::{px, size, App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions};
use gpui_platform::application;

use allwatch_core::{config, paths};

use app::AllwatchApp;

/// Launch the GUI against the store referenced by the config.
pub fn run() -> Result<()> {
    let cfg_path = config::resolve_path(None)?;
    let cfg = config::load(&cfg_path)?;
    let db = config::db_path(&cfg)?;
    if !db.exists() {
        return Err(anyhow!(
            "no history yet at {} — start the watcher with `allwatch daemon` first",
            db.display()
        ));
    }

    // Capture only Send-safe values; the (!Send) Client/Session are constructed
    // on the UI thread inside the window builder below.
    let diff_tool = cfg.ui.diff_tool.clone();
    let diff_display = cfg.ui.diff_display.clone();
    let diff_max_bytes = cfg.storage.max_file_bytes().unwrap_or(5 * 1024 * 1024);
    let theme_path = cfg.ui.theme_path.as_ref().map(|p| paths::expand(p));
    let _ = theme_path; // reserved for future custom-theme loading

    application().run(move |cx: &mut App| {
        keymap::bind(cx);
        let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("allwatch".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                let view = cx.new(|cx| {
                    AllwatchApp::new(&db, &diff_tool, &diff_display, diff_max_bytes, cx)
                        .expect("open history store")
                });
                // Focus the root so key bindings route immediately.
                let handle = view.read(cx).focus_handle();
                window.focus(&handle, cx);
                view
            },
        )
        .unwrap();
        cx.activate(true);
    });
    Ok(())
}
