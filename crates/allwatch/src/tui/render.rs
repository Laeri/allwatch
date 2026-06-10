//! Drawing the three-pane layout + diff pane, status bar, and modals.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph};

use allwatch_core::session::TimelineScope;
use allwatch_core::util::size::format_bytes;

use super::app::{App, Focus, Mark, Mode};
use super::theme::Theme;

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();

    // Theme background.
    f.render_widget(Block::new().style(Style::default().bg(app.theme.bg)), area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .split(area);
    let (header, body, status) = (rows[0], rows[1], rows[2]);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(26),
            Constraint::Length(34),
            Constraint::Min(24),
        ])
        .split(body);
    let (left, mid, right) = (cols[0], cols[1], cols[2]);

    let mid_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(mid);

    // Keep the diff sized to the pane (restages on width change; one row is the title).
    app.ensure_diff_geometry(
        right.width.saturating_sub(1),
        right.height.saturating_sub(1),
    );

    render_header(f, header, app);
    match app.session.scope {
        TimelineScope::File => {
            render_sources(f, left, app);
            render_files(f, mid_rows[0], app);
            render_timeline(f, mid_rows[1], app);
        }
        TimelineScope::Project => {
            render_changesets(f, left, app);
            render_members(f, mid_rows[0], app);
            render_changeset_detail(f, mid_rows[1], app);
        }
    }
    render_diff(f, right, app);
    render_status(f, status, app);

    match app.mode {
        Mode::Help => render_help(f, area, &app.theme),
        Mode::ConfirmRestore(_) => render_confirm(f, area, app),
        Mode::ConfirmRevert(_) => render_confirm_revert(f, area, app),
        _ => {}
    }
}

fn pane_block<'a>(title: &'a str, focused: bool, theme: &Theme, right_border: bool) -> Block<'a> {
    let title_style = if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted)
    };
    let mut block = Block::new().title(Span::styled(title, title_style));
    if right_border {
        block = block
            .borders(Borders::RIGHT)
            .border_style(Style::default().fg(theme.separator));
    }
    block
}

fn list_state(selected: usize, len: usize) -> ListState {
    let mut s = ListState::default();
    if len > 0 {
        s.select(Some(selected.min(len - 1)));
    }
    s
}

pub(crate) fn highlight(theme: &Theme, focused: bool) -> (Style, &'static str) {
    if focused {
        (
            Style::default()
                .fg(theme.selection_bar)
                .bg(theme.status_bg)
                .add_modifier(Modifier::BOLD),
            "▎ ",
        )
    } else {
        (Style::default().fg(theme.muted), "  ")
    }
}

fn render_header(f: &mut Frame, area: Rect, app: &App) {
    let src = app
        .current_source()
        .map(|s| s.path.clone())
        .unwrap_or_else(|| "no sources".into());
    let mut left_spans = vec![
        Span::styled(
            " allwatch",
            Style::default()
                .fg(app.theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ·  ", Style::default().fg(app.theme.muted)),
        Span::styled(src, Style::default().fg(app.theme.fg)),
    ];
    if app.session.scope == TimelineScope::Project {
        left_spans.push(Span::styled(
            "  ·  project timeline",
            Style::default().fg(app.theme.accent),
        ));
    }
    let left = Line::from(left_spans);
    let right = Line::from(Span::styled(
        format!(
            "{} sources · {} files  [{}] ",
            app.session.sources.len(),
            app.session.files.len(),
            app.diff_engine_label()
        ),
        Style::default().fg(app.theme.muted),
    ));
    let halves = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(0), Constraint::Length(34)])
        .split(area);
    f.render_widget(Paragraph::new(left), halves[0]);
    f.render_widget(
        Paragraph::new(right).alignment(ratatui::layout::Alignment::Right),
        halves[1],
    );
}

fn render_sources(f: &mut Frame, area: Rect, app: &App) {
    let focused = app.session.focus == Focus::Sources;
    let items: Vec<ListItem> = app
        .session
        .visible_sources
        .iter()
        .filter_map(|&i| app.session.sources.get(i))
        .map(|s| {
            let marker = if s.is_git_repo { "" } else { "◇ " };
            let line = Line::from(vec![
                Span::styled(marker, Style::default().fg(app.theme.muted)),
                Span::styled(s.label.clone(), Style::default().fg(app.theme.fg)),
            ]);
            ListItem::new(line)
        })
        .collect();
    let (hl, sym) = highlight(&app.theme, focused);
    let title = if app.session.source_filter.is_empty() {
        "Sources".to_string()
    } else {
        format!("Sources  /{}", app.session.source_filter)
    };
    let list = List::new(items)
        .block(pane_block(&title, focused, &app.theme, true))
        .highlight_style(hl)
        .highlight_symbol(sym);
    f.render_stateful_widget(
        list,
        area,
        &mut list_state(
            app.session.sel_source_pos(),
            app.session.visible_sources.len(),
        ),
    );
}

fn render_files(f: &mut Frame, area: Rect, app: &App) {
    let focused = app.session.focus == Focus::Files;
    let items: Vec<ListItem> = app
        .visible_files
        .iter()
        .filter_map(|&i| app.session.files.get(i))
        .map(|file| {
            let style = if file.deleted {
                Style::default()
                    .fg(app.theme.muted)
                    .add_modifier(Modifier::DIM)
            } else {
                Style::default().fg(app.theme.fg)
            };
            ListItem::new(Line::from(Span::styled(file.rel_path.clone(), style)))
        })
        .collect();
    let (hl, sym) = highlight(&app.theme, focused);
    let title = if app.session.file_filter.is_empty() {
        "Files".to_string()
    } else {
        format!("Files  /{}", app.session.file_filter)
    };
    let list = List::new(items)
        .block(pane_block(&title, focused, &app.theme, true))
        .highlight_style(hl)
        .highlight_symbol(sym);
    f.render_stateful_widget(
        list,
        area,
        &mut list_state(app.session.sel_file, app.session.visible_files.len()),
    );
}

fn mark_badge(app: &App, rev_id: i64) -> Option<Span<'static>> {
    let is = |m: &Option<Mark>| matches!(m, Some(Mark::Rev(id)) if *id == rev_id);
    if is(&app.session.mark_a) {
        Some(Span::styled(
            " A",
            Style::default()
                .fg(app.theme.marked_a)
                .add_modifier(Modifier::BOLD),
        ))
    } else if is(&app.session.mark_b) {
        Some(Span::styled(
            " B",
            Style::default()
                .fg(app.theme.marked_b)
                .add_modifier(Modifier::BOLD),
        ))
    } else {
        None
    }
}

fn render_timeline(f: &mut Frame, area: Rect, app: &App) {
    let focused = app.session.focus == Focus::Timeline;
    let items: Vec<ListItem> = app
        .revisions
        .iter()
        .map(|rev| {
            let kind_style = match rev.event_kind.as_str() {
                "delete" => Style::default().fg(app.theme.diff_del),
                "create" | "initial" => Style::default().fg(app.theme.diff_add),
                _ => Style::default().fg(app.theme.fg),
            };
            let size = if rev.is_deletion() {
                "deleted".to_string()
            } else {
                format_bytes(rev.size_orig as u64)
            };
            let mut spans = vec![
                Span::styled(
                    format!("{:<9}", app.rel_time(rev.captured_at)),
                    Style::default().fg(app.theme.fg),
                ),
                Span::styled(format!("{:<7}", rev.event_kind), kind_style),
                Span::styled(size, Style::default().fg(app.theme.muted)),
            ];
            if let Some(badge) = mark_badge(app, rev.id) {
                spans.push(badge);
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let (hl, sym) = highlight(&app.theme, focused);
    let list = List::new(items)
        .block(pane_block("Timeline", focused, &app.theme, true))
        .highlight_style(hl)
        .highlight_symbol(sym);
    f.render_stateful_widget(
        list,
        area,
        &mut list_state(app.session.sel_rev, app.session.revisions.len()),
    );
}

fn render_changesets(f: &mut Frame, area: Rect, app: &App) {
    let focused = app.session.focus == Focus::Sources;
    let items: Vec<ListItem> = app
        .session
        .changesets
        .iter()
        .map(|cs| {
            let label_style = if cs.is_label() {
                Style::default()
                    .fg(app.theme.label)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(app.theme.fg)
            };
            let marker = if cs.is_label() { "● " } else { "  " };
            let spans = vec![
                Span::styled(
                    format!("{:<9}", app.rel_time(cs.captured_at)),
                    Style::default().fg(app.theme.muted),
                ),
                Span::styled(marker, Style::default().fg(app.theme.label)),
                Span::styled(cs.display_label(), label_style),
                Span::styled(
                    format!("  {}f", cs.file_count),
                    Style::default().fg(app.theme.muted),
                ),
            ];
            ListItem::new(Line::from(spans))
        })
        .collect();
    let (hl, sym) = highlight(&app.theme, focused);
    let list = List::new(items)
        .block(pane_block("Changesets", focused, &app.theme, true))
        .highlight_style(hl)
        .highlight_symbol(sym);
    f.render_stateful_widget(
        list,
        area,
        &mut list_state(app.session.sel_changeset, app.session.changesets.len()),
    );
}

fn render_members(f: &mut Frame, area: Rect, app: &App) {
    let focused = app.session.focus == Focus::Files;
    let items: Vec<ListItem> = app
        .session
        .changeset_members
        .iter()
        .map(|m| {
            let kind_style = match m.event_kind.as_str() {
                "delete" => Style::default().fg(app.theme.diff_del),
                "create" | "initial" => Style::default().fg(app.theme.diff_add),
                "rename" => Style::default().fg(app.theme.accent),
                _ => Style::default().fg(app.theme.fg),
            };
            let spans = vec![
                Span::styled(format!("{:<7}", m.event_kind), kind_style),
                Span::styled(m.rel_path.clone(), Style::default().fg(app.theme.fg)),
            ];
            ListItem::new(Line::from(spans))
        })
        .collect();
    let (hl, sym) = highlight(&app.theme, focused);
    let list = List::new(items)
        .block(pane_block("Changed files", focused, &app.theme, true))
        .highlight_style(hl)
        .highlight_symbol(sym);
    f.render_stateful_widget(
        list,
        area,
        &mut list_state(app.session.sel_member, app.session.changeset_members.len()),
    );
}

fn render_changeset_detail(f: &mut Frame, area: Rect, app: &App) {
    let block = pane_block("Change set", false, &app.theme, true);
    let muted = Style::default().fg(app.theme.muted);
    let fg = Style::default().fg(app.theme.fg);
    let lines = match app.session.selected_changeset() {
        Some(cs) => {
            let mut v = vec![
                Line::from(vec![
                    Span::styled("when  ", muted),
                    Span::styled(app.abs_time(cs.captured_at), fg),
                ]),
                Line::from(vec![
                    Span::styled("what  ", muted),
                    Span::styled(cs.display_label(), fg),
                ]),
                Line::from(vec![
                    Span::styled("kind  ", muted),
                    Span::styled(cs.kind.clone(), fg),
                ]),
                Line::from(vec![
                    Span::styled("files ", muted),
                    Span::styled(format!("{} ({} rev)", cs.file_count, cs.rev_count), fg),
                ]),
            ];
            if cs.pinned {
                v.push(Line::from(Span::styled(
                    "pinned — kept by retention",
                    Style::default().fg(app.theme.label),
                )));
            }
            v.push(Line::from(""));
            v.push(Line::from(Span::styled("  r  roll back to here", muted)));
            v
        }
        None => vec![Line::from(Span::styled("no change sets", muted))],
    };
    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn render_diff(f: &mut Frame, area: Rect, app: &App) {
    let mode = if app.session.diff_compact() {
        format!("  [compact ±{}]", app.session.diff_context())
    } else {
        "  [full]".to_string()
    };
    let title = if app.session.diff_caption.is_empty() {
        format!("Diff{mode}")
    } else {
        format!("Diff  {}{mode}", app.session.diff_caption)
    };
    let block = Block::new().title(Span::styled(
        title,
        Style::default()
            .fg(app.theme.accent)
            .add_modifier(Modifier::BOLD),
    ));
    let para = Paragraph::new(app.diff_text.clone())
        .block(block)
        .scroll((app.diff_scroll, 0));
    f.render_widget(para, area);
}

fn render_status(f: &mut Frame, area: Rect, app: &App) {
    let line = match app.mode {
        Mode::Search => {
            let (label, query) = if app.session.focus == Focus::Sources {
                (" filter sources: ", app.session.source_filter.clone())
            } else {
                (" filter files: ", app.session.file_filter.clone())
            };
            Line::from(vec![
                Span::styled(label, Style::default().fg(app.theme.accent)),
                Span::styled(query, Style::default().fg(app.theme.fg)),
                Span::styled("▏", Style::default().fg(app.theme.accent)),
            ])
        }
        Mode::LabelInput => Line::from(vec![
            Span::styled(" label: ", Style::default().fg(app.theme.label)),
            Span::styled(app.label_buf.clone(), Style::default().fg(app.theme.fg)),
            Span::styled("▏", Style::default().fg(app.theme.label)),
        ]),
        _ => {
            let hints = match app.session.scope {
                TimelineScope::Project => {
                    " q quit · p file view · Tab pane · j/k move · r roll back · L label · ? help"
                }
                TimelineScope::File => {
                    " q quit · p project · Tab focus · j/k move · a/b mark · d diff · r restore · L label · / search · ? help"
                }
            };
            let mut spans = Vec::new();
            if app.show_help_bar {
                spans.push(Span::styled(hints, Style::default().fg(app.theme.muted)));
            }
            if !app.status.is_empty() {
                if app.show_help_bar {
                    spans.push(Span::styled(
                        "  —  ",
                        Style::default().fg(app.theme.separator),
                    ));
                }
                spans.push(Span::styled(
                    app.status.clone(),
                    Style::default().fg(app.theme.fg),
                ));
            }
            Line::from(spans)
        }
    };
    f.render_widget(
        Paragraph::new(line).style(Style::default().bg(app.theme.status_bg)),
        area,
    );
}

pub(crate) fn centered(width: u16, height: u16, area: Rect) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    Rect {
        x,
        y,
        width: w,
        height: h,
    }
}

fn render_help(f: &mut Frame, area: Rect, theme: &Theme) {
    let rect = centered(60, 20, area);
    f.render_widget(Clear, rect);
    let lines = vec![
        Line::from(Span::styled(
            "allwatch — keys",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from("  Tab / Shift-Tab   cycle panes"),
        Line::from("  j / k, ↑ / ↓      move selection"),
        Line::from("  g / G             top / bottom"),
        Line::from("  a / b             mark revision A / B"),
        Line::from("  d                 diff marked A ↔ B"),
        Line::from("  D                 diff selected ↔ working file"),
        Line::from("  A / B , f         mark folder version A / B, compare"),
        Line::from("  Ctrl-d / Ctrl-u   scroll diff"),
        Line::from("  c                 compact / full diff"),
        Line::from("  + / -             more / less diff context"),
        Line::from("  r                 restore revision / roll back change set"),
        Line::from("  p                 toggle project (cross-file) timeline"),
        Line::from("  L                 label (pin) the current state"),
        Line::from("  t                 track (re-include) selected file"),
        Line::from("  / , R              search sources/files, refresh"),
        Line::from("  ? , Esc            toggle help, cancel"),
        Line::from("  q                 quit"),
    ];
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .style(Style::default().bg(theme.status_bg));
    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(theme.fg)),
        rect,
    );
}

fn render_confirm(f: &mut Frame, area: Rect, app: &App) {
    // Describe the revision captured when the prompt opened, not the (possibly
    // refreshed) current selection.
    let rev = match app.mode {
        Mode::ConfirmRestore(id) => {
            match app.revision_by_id(id).or_else(|| app.selected_revision()) {
                Some(r) => r,
                None => return,
            }
        }
        _ => return,
    };
    let target = app
        .selected_file()
        .map(|file| file.rel_path.clone())
        .unwrap_or_default();
    let rect = centered(60, 7, area);
    f.render_widget(Clear, rect);
    let lines = vec![
        Line::from(Span::styled(
            "Restore revision?",
            Style::default()
                .fg(app.theme.accent)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(format!(
            "  {}  @  {}",
            target,
            app.abs_time(rev.captured_at)
        )),
        Line::from(""),
        Line::from(Span::styled(
            "  y = restore    n / Esc = cancel",
            Style::default().fg(app.theme.muted),
        )),
    ];
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.marked_a))
        .style(Style::default().bg(app.theme.status_bg));
    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(app.theme.fg)),
        rect,
    );
}

fn render_confirm_revert(f: &mut Frame, area: Rect, app: &App) {
    let cs = match app.mode {
        Mode::ConfirmRevert(id) => match app
            .session
            .changesets
            .iter()
            .find(|c| c.id == id)
            .or_else(|| app.selected_changeset())
        {
            Some(c) => c,
            None => return,
        },
        _ => return,
    };
    let rect = centered(64, 8, area);
    f.render_widget(Clear, rect);
    let lines = vec![
        Line::from(Span::styled(
            "Roll back to this change set?",
            Style::default()
                .fg(app.theme.accent)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(format!(
            "  {}  ·  {}  ·  {} file(s)",
            cs.display_label(),
            app.abs_time(cs.captured_at),
            cs.file_count
        )),
        Line::from(Span::styled(
            "  every changed file is restored to its state then (undoable)",
            Style::default().fg(app.theme.muted),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "  y = roll back    n / Esc = cancel",
            Style::default().fg(app.theme.muted),
        )),
    ];
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.marked_b))
        .style(Style::default().bg(app.theme.status_bg));
    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(app.theme.fg)),
        rect,
    );
}
