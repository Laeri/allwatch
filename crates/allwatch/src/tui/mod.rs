//! Terminal UI: sets up the terminal, runs the event loop, restores on exit.

pub mod app;
pub mod diff_render;
pub mod init_screen;
pub mod keymap;
pub mod render;
pub mod theme;

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use crossbeam_channel::{select, unbounded};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use time::UtcOffset;

use crate::{config, paths};
use allwatch_core::client::Client;
use allwatch_core::diff::DiffEngine;

use app::{App, Mode};
use keymap::{Action, Keymap};
use theme::Theme;

/// Launch the TUI against the store referenced by the config.
pub fn run(cfg_path: &Path) -> Result<()> {
    let cfg = config::load(cfg_path)?;
    let db = config::db_path(&cfg)?;
    if !db.exists() {
        println!(
            "No history yet at {}.\nStart the watcher with `allwatch daemon` (or run `allwatch init`).",
            db.display()
        );
        return Ok(());
    }

    let theme_path = cfg.ui.theme_path.as_ref().map(|p| paths::expand(p));
    let theme = Theme::load(&cfg.ui.theme, theme_path.as_deref());
    let keymap = Keymap::from_config(&cfg.keys);
    let engine = DiffEngine::from_config(&cfg.ui.diff_tool, &cfg.ui.diff_display);
    // Capture the local offset on the main thread before spawning the input thread.
    let local_offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    let diff_max_bytes = cfg.storage.max_file_bytes().unwrap_or(5 * 1024 * 1024);
    let client = Client::open_readonly(db, engine, diff_max_bytes)?;

    let mut app = App::new(
        client,
        theme,
        keymap,
        local_offset,
        cfg.ui.date_format.clone(),
        cfg.ui.show_help_bar,
    )?;

    let mut terminal = ratatui::init();
    let result = run_loop(&mut terminal, &mut app);
    ratatui::restore();
    result
}

fn run_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let (tx, rx) = unbounded::<Event>();
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if tx.send(ev).is_err() {
                break;
            }
        }
    });
    loop {
        // Recompute a settled diff (if any) before drawing.
        app.tick_diff();
        terminal.draw(|f| render::draw(f, app))?;
        if app.should_quit {
            break;
        }
        // Poll faster while a diff is pending so it appears shortly after the
        // selection settles, otherwise idle at a calm cadence.
        let timeout = if app.diff_pending() {
            Duration::from_millis(90)
        } else {
            Duration::from_millis(250)
        };
        select! {
            recv(rx) -> ev => match ev {
                Ok(ev) => handle_event(app, ev),
                Err(_) => break,
            },
            default(timeout) => app.maybe_refresh(),
        }
    }
    Ok(())
}

fn handle_event(app: &mut App, ev: Event) {
    if let Event::Key(key) = ev {
        if key.kind == KeyEventKind::Release {
            return;
        }
        handle_key(app, key);
    }
}

fn handle_key(app: &mut App, key: crossterm::event::KeyEvent) {
    match app.mode {
        Mode::Search => match key.code {
            KeyCode::Esc => app.on_action(Action::Cancel),
            KeyCode::Enter => app.on_enter(),
            KeyCode::Backspace => app.on_backspace(),
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                app.on_char(c)
            }
            _ => {}
        },
        Mode::LabelInput => match key.code {
            KeyCode::Esc => app.on_action(Action::Cancel),
            KeyCode::Enter => app.on_enter(),
            KeyCode::Backspace => app.on_backspace(),
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                app.on_char(c)
            }
            _ => {}
        },
        Mode::ConfirmRestore(_) | Mode::ConfirmRevert(_) => match key.code {
            KeyCode::Enter => app.on_enter(),
            KeyCode::Esc => app.on_action(Action::Cancel),
            KeyCode::Char(c) => {
                app.on_confirm_key(c);
            }
            _ => {}
        },
        Mode::Help => match app.keymap().resolve(key) {
            Some(Action::Quit) => app.should_quit = true,
            _ => app.mode = Mode::Browse,
        },
        Mode::Browse => {
            if let Some(action) = app.keymap().resolve(key) {
                app.on_action(action);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use allwatch_core::store::revisions::{EventKind, NewRevision};
    use allwatch_core::store::{Store, blobs, files, revisions, sources};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn rev(file_id: i64, body: &[u8], at: i64) -> NewRevision {
        NewRevision::content(
            file_id,
            blobs::hash(body),
            blobs::compress(body, 9).unwrap(),
            body.len() as u64,
            9,
            at,
            Some(0o644),
            EventKind::Modify,
        )
    }

    #[test]
    fn renders_panes_without_panic() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("h.db");
        {
            let mut store = Store::open(&db).unwrap();
            store
                .transaction(|c| {
                    let sid = sources::upsert(c, "/repo", "myrepo", "discovered", true, true, 1)?;
                    let fid = files::upsert(c, sid, "src/main.rs", "/repo/src/main.rs", 1)?;
                    revisions::insert(c, &rev(fid, b"fn main() {}\n", 10))?;
                    revisions::insert(c, &rev(fid, b"fn main() { x(); }\n", 20))?;
                    Ok(())
                })
                .unwrap();
        }

        let client = Client::open_readonly(
            db,
            DiffEngine::from_config("similar", "side-by-side"),
            5 * 1024 * 1024,
        )
        .unwrap();
        let mut app = App::new(
            client,
            Theme::rose_pine(),
            Keymap::default(),
            UtcOffset::UTC,
            "[year]-[month]-[day] [hour]:[minute]".to_string(),
            true,
        )
        .unwrap();

        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|f| render::draw(f, &mut app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();

        assert!(text.contains("allwatch"), "header present");
        assert!(text.contains("myrepo"), "source label present");
        assert!(text.contains("main.rs"), "file path present");
    }
}
