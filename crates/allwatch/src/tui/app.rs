//! TUI application state — a thin wrapper over the shared
//! [`allwatch_core::session::Session`], adding terminal rendering (ratatui
//! `Text`), diff scrolling + debounce, keyboard input, and modal state.

use std::ops::{Deref, DerefMut};
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::text::Text;
use time::macros::format_description;
use time::{OffsetDateTime, UtcOffset};

use allwatch_core::client::Client;
use allwatch_core::session::{DiffMode, RestoreTarget, Session, TimelineScope};

use super::diff_render;
use super::keymap::{Action, Keymap};
use super::theme::Theme;

// Re-export the browse enums so existing `super::app::{Focus, Mark}` imports keep
// working; they now live in core so the GUI shares them.
pub use allwatch_core::session::{Focus, Mark};

/// Only recompute a diff after the selection has settled this long, so holding
/// j/k doesn't spawn a difft process per keypress.
const DIFF_DEBOUNCE: Duration = Duration::from_millis(80);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Browse,
    Search,
    Help,
    ConfirmRestore(i64),
    /// Typing a name for a new label (buffer lives in `App::label_buf`).
    LabelInput,
    /// Confirming a roll-back to the given change set.
    ConfirmRevert(i64),
}

pub struct App {
    pub session: Session,
    pub theme: Theme,
    keymap: Keymap,
    local_offset: UtcOffset,
    date_format: String,
    pub show_help_bar: bool,

    pub diff_text: Text<'static>,
    pub diff_scroll: u16,
    diff_viewport: u16,
    diff_dirty_since: Option<Instant>,

    pub mode: Mode,
    /// In-progress label name while in [`Mode::LabelInput`].
    pub label_buf: String,
    pub status: String,
    pub should_quit: bool,
}

impl Deref for App {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.session
    }
}
impl DerefMut for App {
    fn deref_mut(&mut self) -> &mut Session {
        &mut self.session
    }
}

impl App {
    pub fn new(
        client: Client,
        theme: Theme,
        keymap: Keymap,
        local_offset: UtcOffset,
        date_format: String,
        show_help_bar: bool,
    ) -> Result<App> {
        let mut session = Session::new(client)?;
        // Launching inside a tracked folder opens on that folder's source.
        if let Ok(cwd) = std::env::current_dir() {
            let cwd = dunce::canonicalize(&cwd).unwrap_or(cwd);
            if session.focus_path(&cwd) {
                session.regenerate_diff();
            }
        }
        let diff_text = diff_render::to_text(&session.diff_doc);
        Ok(App {
            session,
            theme,
            keymap,
            local_offset,
            date_format,
            show_help_bar,
            diff_text,
            diff_scroll: 0,
            diff_viewport: 20,
            diff_dirty_since: None,
            mode: Mode::Browse,
            label_buf: String::new(),
            status: String::new(),
            should_quit: false,
        })
    }

    // --- diff rendering / debounce ---------------------------------------

    fn refresh_diff_text(&mut self) {
        self.diff_text = diff_render::to_text(&self.session.diff_doc);
    }

    pub fn diff_pending(&self) -> bool {
        self.session.is_diff_dirty()
    }

    /// Recompute the diff if it is stale and the selection has settled. The
    /// previous diff stays visible meanwhile, so rapid j/k never blocks on `difft`.
    pub fn tick_diff(&mut self) {
        if !self.session.is_diff_dirty() {
            self.diff_dirty_since = None;
            return;
        }
        let since = *self.diff_dirty_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= DIFF_DEBOUNCE {
            self.session.regenerate_diff();
            self.diff_dirty_since = None;
            self.diff_scroll = 0;
            self.refresh_diff_text();
        }
    }

    /// Update the diff pane geometry (called from render); restage on width change.
    pub fn ensure_diff_geometry(&mut self, width: u16, height: u16) {
        self.diff_viewport = height.max(1);
        self.session.set_diff_width(width);
    }

    /// Maximum useful diff scroll offset given the current viewport.
    fn max_diff_scroll(&self) -> u16 {
        self.diff_text
            .lines
            .len()
            .saturating_sub(self.diff_viewport as usize) as u16
    }

    // --- time formatting --------------------------------------------------

    pub fn abs_time(&self, ts: i64) -> String {
        let dt = match OffsetDateTime::from_unix_timestamp(ts) {
            Ok(dt) => dt.to_offset(self.local_offset),
            Err(_) => return ts.to_string(),
        };
        // Honor the configured `time`-crate format, falling back to the built-in
        // one if the user's format string fails to parse.
        if let Ok(fmt) = time::format_description::parse(&self.date_format) {
            if let Ok(s) = dt.format(&fmt) {
                return s;
            }
        }
        let fallback = format_description!("[year]-[month]-[day] [hour]:[minute]");
        dt.format(&fallback).unwrap_or_else(|_| ts.to_string())
    }

    // --- input ------------------------------------------------------------

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    pub fn on_action(&mut self, action: Action) {
        match self.mode {
            Mode::ConfirmRestore(_)
            | Mode::ConfirmRevert(_)
            | Mode::Help
            | Mode::Search
            | Mode::LabelInput => {
                if matches!(action, Action::Cancel) {
                    self.mode = Mode::Browse;
                }
            }
            Mode::Browse => self.on_browse_action(action),
        }
        // Re-stamp the debounce clock whenever input leaves the diff stale, so
        // continuous navigation keeps deferring the recompute until it settles.
        if self.session.is_diff_dirty() {
            self.diff_dirty_since = Some(Instant::now());
        }
    }

    fn on_browse_action(&mut self, action: Action) {
        match action {
            Action::Quit => self.should_quit = true,
            Action::FocusNext => self.session.cycle_focus(true),
            Action::FocusPrev => self.session.cycle_focus(false),
            Action::Up => self.session.move_selection(-1),
            Action::Down => self.session.move_selection(1),
            Action::Top => self.session.jump_selection(true),
            Action::Bottom => self.session.jump_selection(false),
            Action::MarkA => {
                if let Some(msg) = self.session.set_mark(true) {
                    self.status = msg;
                }
            }
            Action::MarkB => {
                if let Some(msg) = self.session.set_mark(false) {
                    self.status = msg;
                }
            }
            Action::MarkFolderA => {
                if let Some(msg) = self.session.set_folder_mark(true) {
                    self.status = msg;
                }
            }
            Action::MarkFolderB => {
                if let Some(msg) = self.session.set_folder_mark(false) {
                    self.status = msg;
                }
            }
            Action::CompareFolders => {
                if let Some(msg) = self.session.compare_folders() {
                    self.status = msg;
                } else {
                    self.status = "comparing folder versions…".into();
                }
            }
            Action::DiffMarked => self.session.set_diff_mode(DiffMode::Marked),
            Action::DiffVsCurrent => self.session.set_diff_mode(DiffMode::SelectedVsWorking),
            Action::ScrollDiffUp => self.diff_scroll = self.diff_scroll.saturating_sub(8),
            Action::ScrollDiffDown => {
                self.diff_scroll = (self.diff_scroll + 8).min(self.max_diff_scroll());
            }
            // Compaction toggling is instant (recompacts the cached full diff),
            // so refresh the rendered text directly rather than via the debounce.
            Action::ToggleCompact => {
                self.session.toggle_compact();
                self.diff_scroll = 0;
                self.refresh_diff_text();
                self.status = if self.session.diff_compact() {
                    format!(
                        "compact diff · {} context lines",
                        self.session.diff_context()
                    )
                } else {
                    "full diff".into()
                };
            }
            Action::IncContext => {
                self.session.adjust_context(1);
                self.refresh_diff_text();
                self.status = format!("{} context lines", self.session.diff_context());
            }
            Action::DecContext => {
                self.session.adjust_context(-1);
                self.refresh_diff_text();
                self.status = format!("{} context lines", self.session.diff_context());
            }
            // In the project view, `r` rolls back the selected change set; in the
            // file view it restores the selected revision.
            Action::Restore => {
                if self.session.scope == TimelineScope::Project {
                    self.begin_revert();
                } else {
                    self.begin_restore();
                }
            }
            Action::ToggleTrack => {
                if let Some(msg) = self.session.toggle_track() {
                    self.status = msg;
                }
            }
            Action::ToggleScope => {
                self.session.toggle_scope();
                self.status = match self.session.scope {
                    TimelineScope::Project => "project timeline (cross-file change sets)".into(),
                    TimelineScope::File => "file timeline".into(),
                };
            }
            Action::CreateLabel => {
                self.label_buf.clear();
                self.mode = Mode::LabelInput;
                self.status = "label: type a name, Enter to pin, Esc to cancel".into();
            }
            Action::Refresh => {
                self.session.force_refresh();
                self.status = "refreshed".into();
            }
            Action::Help => self.mode = Mode::Help,
            Action::Search => {
                self.mode = Mode::Search;
                self.status = "search: type to filter, Enter/Esc to finish".into();
            }
            Action::Cancel => {}
        }
    }

    /// Character input while in Search or LabelInput mode. Search targets the
    /// sources list when the sources pane is focused, otherwise the files list.
    pub fn on_char(&mut self, c: char) {
        match self.mode {
            Mode::Search => {
                if self.session.focus == Focus::Sources {
                    self.session.push_source_filter(c);
                } else {
                    self.session.push_filter(c);
                }
                self.diff_dirty_since = Some(Instant::now());
            }
            Mode::LabelInput => self.label_buf.push(c),
            _ => {}
        }
    }

    pub fn on_backspace(&mut self) {
        match self.mode {
            Mode::Search => {
                if self.session.focus == Focus::Sources {
                    self.session.pop_source_filter();
                } else {
                    self.session.pop_filter();
                }
                self.diff_dirty_since = Some(Instant::now());
            }
            Mode::LabelInput => {
                self.label_buf.pop();
            }
            _ => {}
        }
    }

    pub fn on_enter(&mut self) {
        match self.mode {
            Mode::Search => self.mode = Mode::Browse,
            Mode::ConfirmRestore(id) => {
                self.status = self.session.restore(id);
                self.mode = Mode::Browse;
            }
            Mode::ConfirmRevert(id) => {
                self.status = self.session.revert_changeset(id);
                self.mode = Mode::Browse;
            }
            Mode::LabelInput => {
                let name = std::mem::take(&mut self.label_buf);
                self.status = self.session.create_label(&name);
                self.mode = Mode::Browse;
            }
            _ => {}
        }
    }

    /// Confirm/deny answer for modal prompts. Returns true if it was consumed.
    pub fn on_confirm_key(&mut self, c: char) -> bool {
        match self.mode {
            Mode::ConfirmRestore(id) => {
                match c {
                    'y' | 'Y' => {
                        self.status = self.session.restore(id);
                        self.mode = Mode::Browse;
                    }
                    'n' | 'N' => self.mode = Mode::Browse,
                    _ => {}
                }
                true
            }
            Mode::ConfirmRevert(id) => {
                match c {
                    'y' | 'Y' => {
                        self.status = self.session.revert_changeset(id);
                        self.mode = Mode::Browse;
                    }
                    'n' | 'N' => self.mode = Mode::Browse,
                    _ => {}
                }
                true
            }
            _ => false,
        }
    }

    fn begin_restore(&mut self) {
        match self.session.restore_target() {
            RestoreTarget::Ready(id) => self.mode = Mode::ConfirmRestore(id),
            RestoreTarget::Rejected(msg) => self.status = msg.to_string(),
        }
    }

    fn begin_revert(&mut self) {
        match self.session.revert_target() {
            Some(id) => self.mode = Mode::ConfirmRevert(id),
            None => self.status = "no change set selected".to_string(),
        }
    }

    /// Called on the periodic tick: reload if the daemon committed new data.
    pub fn maybe_refresh(&mut self) {
        self.session.maybe_refresh();
    }
}
