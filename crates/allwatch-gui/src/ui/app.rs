//! The root gpui view: a full graphical history browser (sources / files /
//! timeline panes + a diff pane) over the shared [`Session`].
//!
//! NOTE: this targets the gpui API at the pinned rev (see Cargo.toml) and is not
//! compile-checked in toolchains older than gpui's (Zed pins Rust 1.95+). A few
//! layout/scroll method names are the most likely to need adjustment against
//! `cargo doc -p gpui` at the pinned rev; they are flagged inline.

use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use gpui::{
    div, prelude::*, px, rgba, AnyElement, Context, FocusHandle, KeyDownEvent, MouseButton,
    ScrollStrategy, UniformListScrollHandle, Window,
};

use allwatch_core::client::Client;
use allwatch_core::diff::DiffEngine;
use allwatch_core::session::{DiffMode, Focus, RestoreTarget, Session};

use super::diff_view;
use super::keymap::{
    self, Bottom, Cancel, CompareFolders, ConfirmNo, ConfirmYes, DecContext, DiffMarked,
    DiffVsCurrent, Down, FocusNext, FocusPrev, Help, IncContext, MarkA, MarkB, MarkFolderA,
    MarkFolderB, Quit, Refresh, Restore, ScrollDiffDown, ScrollDiffUp, Search, ToggleCompact, Top,
    Up,
};
use super::theme::Theme;

const DIFF_PAGE: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Browse,
    /// Incrementally filtering the focused list (sources or files) by typed text.
    Search,
    Help,
    ConfirmRestore(i64),
}

pub struct AllwatchApp {
    session: Session,
    theme: Theme,
    focus_handle: FocusHandle,
    mode: Mode,
    status: String,
    diff_top: usize,
    files_scroll: UniformListScrollHandle,
    timeline_scroll: UniformListScrollHandle,
    diff_scroll: UniformListScrollHandle,
}

impl AllwatchApp {
    pub fn new(
        db: &Path,
        diff_tool: &str,
        diff_display: &str,
        diff_max_bytes: u64,
        cx: &mut Context<Self>,
    ) -> Result<Self> {
        let engine = DiffEngine::from_config(diff_tool, diff_display);
        let client = Client::open_readonly(db.to_path_buf(), engine, diff_max_bytes)?;
        let mut session = Session::new(client)?;
        session.set_diff_width(160);
        session.regenerate_diff();

        // Poll the daemon's change counter and refresh when it advances.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(750))
                    .await;
                let alive = this
                    .update(cx, |this, cx| {
                        if this.session.maybe_refresh() {
                            this.session.regenerate_diff();
                            this.clamp_diff_top();
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();

        Ok(Self {
            session,
            theme: Theme::rose_pine(),
            focus_handle: cx.focus_handle(),
            mode: Mode::Browse,
            status: String::new(),
            diff_top: 0,
            files_scroll: UniformListScrollHandle::new(),
            timeline_scroll: UniformListScrollHandle::new(),
            diff_scroll: UniformListScrollHandle::new(),
        })
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    // --- helpers ----------------------------------------------------------

    fn clamp_diff_top(&mut self) {
        let max = self.session.diff_doc.lines.len().saturating_sub(1);
        self.diff_top = self.diff_top.min(max);
    }

    /// Recompute the diff after a navigation change and keep the selected item
    /// and the diff top in view.
    fn after_nav(&mut self, cx: &mut Context<Self>) {
        self.session.regenerate_diff();
        self.diff_top = 0;
        self.diff_scroll.scroll_to_item(0, ScrollStrategy::Top);
        match self.session.focus {
            Focus::Files => self
                .files_scroll
                .scroll_to_item(self.session.sel_file, ScrollStrategy::Center),
            Focus::Timeline => self
                .timeline_scroll
                .scroll_to_item(self.session.sel_rev, ScrollStrategy::Center),
            Focus::Sources => {}
        }
        cx.notify();
    }

    /// Recompute the diff after a mouse selection. Unlike [`Self::after_nav`] this
    /// does not recenter the clicked list (the row the user clicked is already in
    /// view), it only resets the diff pane to the top.
    fn after_click(&mut self, cx: &mut Context<Self>) {
        self.session.regenerate_diff();
        self.diff_top = 0;
        self.diff_scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    // --- action handlers --------------------------------------------------

    fn act_up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::Browse {
            return;
        }
        self.session.move_selection(-1);
        self.after_nav(cx);
    }

    fn act_down(&mut self, _: &Down, _: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::Browse {
            return;
        }
        self.session.move_selection(1);
        self.after_nav(cx);
    }

    fn act_top(&mut self, _: &Top, _: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::Browse {
            return;
        }
        self.session.jump_selection(true);
        self.after_nav(cx);
    }

    fn act_bottom(&mut self, _: &Bottom, _: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::Browse {
            return;
        }
        self.session.jump_selection(false);
        self.after_nav(cx);
    }

    fn act_focus_next(&mut self, _: &FocusNext, _: &mut Window, cx: &mut Context<Self>) {
        self.session.cycle_focus(true);
        cx.notify();
    }

    fn act_focus_prev(&mut self, _: &FocusPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.session.cycle_focus(false);
        cx.notify();
    }

    fn act_mark_a(&mut self, _: &MarkA, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(msg) = self.session.set_mark(true) {
            self.status = msg;
        }
        self.session.regenerate_diff();
        cx.notify();
    }

    fn act_mark_b(&mut self, _: &MarkB, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(msg) = self.session.set_mark(false) {
            self.status = msg;
        }
        self.session.regenerate_diff();
        cx.notify();
    }

    fn act_mark_folder_a(&mut self, _: &MarkFolderA, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(msg) = self.session.set_folder_mark(true) {
            self.status = msg;
        }
        cx.notify();
    }

    fn act_mark_folder_b(&mut self, _: &MarkFolderB, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(msg) = self.session.set_folder_mark(false) {
            self.status = msg;
        }
        cx.notify();
    }

    fn act_compare_folders(&mut self, _: &CompareFolders, _: &mut Window, cx: &mut Context<Self>) {
        match self.session.compare_folders() {
            Some(msg) => self.status = msg,
            None => {
                self.session.regenerate_diff();
                self.diff_top = 0;
                self.diff_scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
        }
        cx.notify();
    }

    fn act_diff_marked(&mut self, _: &DiffMarked, _: &mut Window, cx: &mut Context<Self>) {
        self.session.set_diff_mode(DiffMode::Marked);
        self.session.regenerate_diff();
        self.diff_top = 0;
        cx.notify();
    }

    fn act_diff_vs_current(&mut self, _: &DiffVsCurrent, _: &mut Window, cx: &mut Context<Self>) {
        self.session.set_diff_mode(DiffMode::SelectedVsWorking);
        self.session.regenerate_diff();
        self.diff_top = 0;
        cx.notify();
    }

    fn act_scroll_diff_up(&mut self, _: &ScrollDiffUp, _: &mut Window, cx: &mut Context<Self>) {
        self.diff_top = self.diff_top.saturating_sub(DIFF_PAGE);
        self.diff_scroll
            .scroll_to_item(self.diff_top, ScrollStrategy::Top);
        cx.notify();
    }

    fn act_scroll_diff_down(&mut self, _: &ScrollDiffDown, _: &mut Window, cx: &mut Context<Self>) {
        let max = self.session.diff_doc.lines.len().saturating_sub(1);
        self.diff_top = (self.diff_top + DIFF_PAGE).min(max);
        self.diff_scroll
            .scroll_to_item(self.diff_top, ScrollStrategy::Top);
        cx.notify();
    }

    // Compaction toggling recompacts the cached full diff — no engine call —
    // so it is instant and just resets the diff scroll to the top.
    fn act_toggle_compact(&mut self, _: &ToggleCompact, _: &mut Window, cx: &mut Context<Self>) {
        self.session.toggle_compact();
        self.diff_top = 0;
        self.diff_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.status = if self.session.diff_compact() {
            format!("compact diff · {} context lines", self.session.diff_context())
        } else {
            "full diff".into()
        };
        cx.notify();
    }

    fn act_inc_context(&mut self, _: &IncContext, _: &mut Window, cx: &mut Context<Self>) {
        self.session.adjust_context(1);
        self.clamp_diff_top();
        self.status = format!("{} context lines", self.session.diff_context());
        cx.notify();
    }

    fn act_dec_context(&mut self, _: &DecContext, _: &mut Window, cx: &mut Context<Self>) {
        self.session.adjust_context(-1);
        self.clamp_diff_top();
        self.status = format!("{} context lines", self.session.diff_context());
        cx.notify();
    }

    fn act_restore(&mut self, _: &Restore, _: &mut Window, cx: &mut Context<Self>) {
        match self.session.restore_target() {
            RestoreTarget::Ready(id) => self.mode = Mode::ConfirmRestore(id),
            RestoreTarget::Rejected(msg) => self.status = msg.to_string(),
        }
        cx.notify();
    }

    fn act_refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.session.force_refresh();
        self.session.regenerate_diff();
        self.status = "refreshed".into();
        cx.notify();
    }

    fn act_search(&mut self, _: &Search, _: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::Browse {
            return;
        }
        self.mode = Mode::Search;
        self.status = if self.session.focus == Focus::Sources {
            "search sources: type to filter, Enter/Esc to finish".into()
        } else {
            "search files: type to filter, Enter/Esc to finish".into()
        };
        cx.notify();
    }

    /// While in [`Mode::Search`], capture every keystroke so typed characters
    /// edit the active filter instead of triggering navigation actions. Runs in
    /// the capture phase and stops propagation, pre-empting the key bindings.
    fn on_search_key(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::Search {
            return;
        }
        let ks = &ev.keystroke;
        let on_sources = self.session.focus == Focus::Sources;
        match ks.key.as_str() {
            "escape" | "enter" => self.mode = Mode::Browse,
            "backspace" => {
                if on_sources {
                    self.session.pop_source_filter();
                } else {
                    self.session.pop_filter();
                }
                self.session.regenerate_diff();
                self.diff_top = 0;
            }
            _ => {
                let typed = (!ks.modifiers.control && !ks.modifiers.platform && !ks.modifiers.function)
                    .then(|| ks.key_char.as_deref())
                    .flatten()
                    .and_then(|s| {
                        let mut it = s.chars();
                        match (it.next(), it.next()) {
                            (Some(c), None) if !c.is_control() => Some(c),
                            _ => None,
                        }
                    });
                if let Some(c) = typed {
                    if on_sources {
                        self.session.push_source_filter(c);
                    } else {
                        self.session.push_filter(c);
                    }
                    self.session.regenerate_diff();
                    self.diff_top = 0;
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn act_help(&mut self, _: &Help, _: &mut Window, cx: &mut Context<Self>) {
        self.mode = if self.mode == Mode::Help {
            Mode::Browse
        } else {
            Mode::Help
        };
        cx.notify();
    }

    fn act_cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        self.mode = Mode::Browse;
        cx.notify();
    }

    fn act_quit(&mut self, _: &Quit, _: &mut Window, cx: &mut Context<Self>) {
        cx.quit();
    }

    fn act_confirm_yes(&mut self, _: &ConfirmYes, _: &mut Window, cx: &mut Context<Self>) {
        if let Mode::ConfirmRestore(id) = self.mode {
            self.status = self.session.restore(id);
            self.mode = Mode::Browse;
            self.session.regenerate_diff();
            cx.notify();
        }
    }

    fn act_confirm_no(&mut self, _: &ConfirmNo, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.mode, Mode::ConfirmRestore(_)) {
            self.mode = Mode::Browse;
            cx.notify();
        }
    }

    // --- panes ------------------------------------------------------------

    fn sources_pane(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.session.focus == Focus::Sources;
        let list = gpui::uniform_list(
            "sources",
            self.session.visible_sources.len(),
            cx.processor(|this, range: Range<usize>, _w, cx| {
                let active = this.session.focus == Focus::Sources;
                range
                    .filter_map(|ix| {
                        let &abs = this.session.visible_sources.get(ix)?;
                        let s = &this.session.sources[abs];
                        let row = nav_row(
                            s.label.clone(),
                            abs == this.session.sel_source,
                            active,
                            &this.theme,
                        );
                        Some(row.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                if this.mode != Mode::Browse {
                                    return;
                                }
                                this.session.select_source(ix);
                                this.after_click(cx);
                            }),
                        ))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .h_full();
        let title = if self.session.source_filter.is_empty() {
            "sources".to_string()
        } else {
            format!("sources  /{}", self.session.source_filter)
        };
        pane_box(&title, active, theme, list)
    }

    fn files_pane(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.session.focus == Focus::Files;
        let list = gpui::uniform_list(
            "files",
            self.session.visible_files.len(),
            cx.processor(|this, range: Range<usize>, _w, cx| {
                let active = this.session.focus == Focus::Files;
                range
                    .map(|ix| {
                        let label = this
                            .session
                            .visible_files
                            .get(ix)
                            .and_then(|&i| this.session.files.get(i))
                            .map(|f| f.rel_path.clone())
                            .unwrap_or_default();
                        let row = nav_row(label, ix == this.session.sel_file, active, &this.theme);
                        row.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                if this.mode != Mode::Browse {
                                    return;
                                }
                                this.session.select_file(ix);
                                this.after_click(cx);
                            }),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.files_scroll)
        .h_full();
        let title = if self.session.file_filter.is_empty() {
            "files".to_string()
        } else {
            format!("files  /{}", self.session.file_filter)
        };
        pane_box(&title, active, theme, list)
    }

    fn timeline_pane(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.session.focus == Focus::Timeline;
        let list = gpui::uniform_list(
            "timeline",
            self.session.revisions.len(),
            cx.processor(|this, range: Range<usize>, _w, cx| {
                let active = this.session.focus == Focus::Timeline;
                range
                    .map(|ix| {
                        let rev = &this.session.revisions[ix];
                        let mark = match (this.session.mark_a, this.session.mark_b) {
                            (Some(allwatch_core::session::Mark::Rev(a)), _) if a == rev.id => " A",
                            (_, Some(allwatch_core::session::Mark::Rev(b))) if b == rev.id => " B",
                            _ => "",
                        };
                        let label = format!(
                            "{}  {}{}",
                            this.session.rel_time(rev.captured_at),
                            rev.event_kind,
                            mark
                        );
                        let row = nav_row(label, ix == this.session.sel_rev, active, &this.theme);
                        row.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                if this.mode != Mode::Browse {
                                    return;
                                }
                                this.session.select_rev(ix);
                                this.after_click(cx);
                            }),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.timeline_scroll)
        .h_full();
        pane_box("timeline", active, theme, list)
    }

    fn diff_pane(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = if self.session.diff_compact() {
            format!("compact ±{}", self.session.diff_context())
        } else {
            "full".to_string()
        };
        let title = if self.session.diff_caption.is_empty() {
            format!("diff · {} · {}", mode, self.session.diff_engine_label())
        } else {
            format!(
                "diff · {} · {} · {}",
                self.session.diff_caption,
                mode,
                self.session.diff_engine_label()
            )
        };
        let list = gpui::uniform_list(
            "diff",
            self.session.diff_doc.lines.len(),
            cx.processor(|this, range: Range<usize>, _w, _c| {
                range
                    .map(|ix| diff_view::line_element(&this.session.diff_doc.lines[ix], &this.theme))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.diff_scroll)
        .h_full();

        div()
            .flex()
            .flex_col()
            .flex_1()
            .p_1()
            .child(pane_title(&title, true, theme))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .font_family(theme.mono.clone())
                    .border_1()
                    .border_color(theme.border)
                    .rounded_md()
                    .child(list),
            )
    }

    fn header(&self, theme: &Theme) -> impl IntoElement {
        let src = self
            .session
            .current_source()
            .map(|s| s.path.clone())
            .unwrap_or_default();
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px_2()
            .py_1()
            .bg(theme.panel_bg)
            .child(div().text_color(theme.accent).child("allwatch"))
            .child(
                div()
                    .text_color(theme.muted)
                    .child(format!("{} sources · {}", self.session.sources.len(), src)),
            )
    }

    fn status_bar(&self, theme: &Theme) -> impl IntoElement {
        let hint = "j/k move · Tab pane · a/b mark · d diff A↔B · D diff·working · Ctrl-d/u scroll · c compact · r restore · / search · ? help · q quit";
        let text = if self.status.is_empty() {
            hint.to_string()
        } else {
            self.status.clone()
        };
        div()
            .px_2()
            .py_1()
            .bg(theme.status_bg)
            .text_color(theme.muted)
            .child(text)
    }

    fn overlay(&self, theme: &Theme) -> Option<AnyElement> {
        match self.mode {
            Mode::Browse | Mode::Search => None,
            Mode::Help => Some(modal(theme, help_body(theme)).into_any_element()),
            Mode::ConfirmRestore(_) => Some(
                modal(
                    theme,
                    div().child("Restore this revision to disk?  [y] yes   [n] no"),
                )
                .into_any_element(),
            ),
        }
    }
}

impl gpui::Render for AllwatchApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg)
            .text_color(theme.fg)
            .text_size(px(13.))
            .key_context(keymap::CONTEXT)
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::on_search_key))
            .on_action(cx.listener(Self::act_search))
            .on_action(cx.listener(Self::act_up))
            .on_action(cx.listener(Self::act_down))
            .on_action(cx.listener(Self::act_top))
            .on_action(cx.listener(Self::act_bottom))
            .on_action(cx.listener(Self::act_focus_next))
            .on_action(cx.listener(Self::act_focus_prev))
            .on_action(cx.listener(Self::act_mark_a))
            .on_action(cx.listener(Self::act_mark_b))
            .on_action(cx.listener(Self::act_mark_folder_a))
            .on_action(cx.listener(Self::act_mark_folder_b))
            .on_action(cx.listener(Self::act_compare_folders))
            .on_action(cx.listener(Self::act_diff_marked))
            .on_action(cx.listener(Self::act_diff_vs_current))
            .on_action(cx.listener(Self::act_scroll_diff_up))
            .on_action(cx.listener(Self::act_scroll_diff_down))
            .on_action(cx.listener(Self::act_toggle_compact))
            .on_action(cx.listener(Self::act_inc_context))
            .on_action(cx.listener(Self::act_dec_context))
            .on_action(cx.listener(Self::act_restore))
            .on_action(cx.listener(Self::act_refresh))
            .on_action(cx.listener(Self::act_help))
            .on_action(cx.listener(Self::act_cancel))
            .on_action(cx.listener(Self::act_quit))
            .on_action(cx.listener(Self::act_confirm_yes))
            .on_action(cx.listener(Self::act_confirm_no))
            .child(self.header(&theme))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(px(360.))
                            .gap_3()
                            .p_2()
                            .child(div().h(px(140.)).child(self.sources_pane(&theme, cx)))
                            .child(div().flex_1().overflow_hidden().child(self.files_pane(&theme, cx)))
                            .child(
                                div()
                                    .flex_1()
                                    .overflow_hidden()
                                    .child(self.timeline_pane(&theme, cx)),
                            ),
                    )
                    .child(self.diff_pane(&theme, cx)),
            )
            .child(self.status_bar(&theme))
            .children(self.overlay(&theme))
    }
}

// --- free element builders ------------------------------------------------

fn nav_row(text: String, selected: bool, active_pane: bool, theme: &Theme) -> gpui::Div {
    let mut d = div().px_2().py_1().whitespace_nowrap().overflow_hidden();
    if selected {
        d = d.bg(if active_pane {
            theme.selection_bg
        } else {
            theme.selection_inactive_bg
        });
    }
    d.child(text)
}

fn pane_title(title: &str, active: bool, theme: &Theme) -> gpui::Div {
    div()
        .px_2()
        .py_1()
        // A touch larger and heavier than body text so pane headers stand out.
        .text_size(px(15.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(if active { theme.accent } else { theme.muted })
        .child(title.to_string())
}

fn pane_box(title: &str, active: bool, theme: &Theme, body: impl IntoElement) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .size_full()
        .border_1()
        .border_color(theme.border)
        .rounded_md()
        .overflow_hidden()
        .child(pane_title(title, active, theme))
        .child(div().flex_1().overflow_hidden().child(body))
}

fn modal(theme: &Theme, body: impl IntoElement) -> gpui::Div {
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(0x000000aa))
        .child(
            div()
                .min_w(px(360.))
                .p_4()
                .bg(theme.panel_bg)
                .border_1()
                .border_color(theme.border)
                .rounded_md()
                .text_color(theme.fg)
                .child(body),
        )
}

fn help_body(theme: &Theme) -> gpui::Div {
    let lines = [
        "allwatch — keys",
        "",
        "j / k        move selection",
        "g / G        top / bottom",
        "Tab          cycle pane",
        "a / b        mark A / B",
        "d            diff A ↔ B",
        "D            diff selected ↔ working",
        "A / B, f     mark folder version A / B, compare",
        "Ctrl-d / u   scroll diff",
        "c            compact / full diff",
        "+ / -        more / less diff context",
        "r            restore selected revision",
        "/            search sources / files",
        "R            refresh",
        "? / Esc      close this help",
        "q            quit",
    ];
    div()
        .flex()
        .flex_col()
        .gap_1()
        .text_color(theme.fg)
        .children(lines.iter().map(|l| div().child(l.to_string())))
}
