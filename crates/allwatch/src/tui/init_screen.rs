//! First-run init screen: a live scan-progress spinner, then a multi-select
//! checklist letting the user ignore some discovered repos before the config is
//! written. Returns the user's decision to `main.rs`; it performs no config IO.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{Receiver, select, unbounded};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph};

use allwatch_core::discover::{self, ScanProgress};

use super::render::{centered, highlight};
use super::theme::Theme;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Outcome of the interactive init flow.
pub enum InitOutcome {
    /// User confirmed. `repos` is every discovered repo; `ignored` is the subset
    /// they toggled off (to be written to `discover.except`).
    Confirmed {
        repos: Vec<PathBuf>,
        ignored: Vec<PathBuf>,
    },
    /// User cancelled (esc/q/ctrl-c), or the scan found nothing.
    Cancelled,
}

/// Messages from the background scan thread to the UI loop.
enum ScanMsg {
    Progress {
        dirs_scanned: usize,
        repos_found: usize,
        current: String,
    },
    Done(Vec<PathBuf>),
    Failed(String),
}

/// Run the scan-progress screen then the multi-select checklist. Sets up the
/// terminal and always restores it before returning.
pub fn run(root: &Path, max_depth: usize, except: &[String], theme: &Theme) -> Result<InitOutcome> {
    let mut terminal = ratatui::init();
    let result = run_inner(&mut terminal, root, max_depth, except, theme);
    ratatui::restore();
    result
}

fn run_inner(
    terminal: &mut ratatui::DefaultTerminal,
    root: &Path,
    max_depth: usize,
    except: &[String],
    theme: &Theme,
) -> Result<InitOutcome> {
    // One input thread feeds both phases (mirrors tui::mod::run_loop).
    let (input_tx, input_rx) = unbounded::<Event>();
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if input_tx.send(ev).is_err() {
                break;
            }
        }
    });

    let repos = match scan_phase(terminal, &input_rx, root, max_depth, except, theme)? {
        Some(r) => r,
        None => return Ok(InitOutcome::Cancelled),
    };
    if repos.is_empty() {
        return Ok(InitOutcome::Cancelled);
    }
    select_phase(terminal, &input_rx, repos, theme)
}

/// Phase A: scan on a background thread, animate a spinner with live counts.
/// Returns `None` if the user cancelled mid-scan.
fn scan_phase(
    terminal: &mut ratatui::DefaultTerminal,
    input_rx: &Receiver<Event>,
    root: &Path,
    max_depth: usize,
    except: &[String],
    theme: &Theme,
) -> Result<Option<Vec<PathBuf>>> {
    let (scan_tx, scan_rx) = unbounded::<ScanMsg>();
    let root_buf = root.to_path_buf();
    let except = except.to_vec();
    std::thread::spawn(move || {
        let mut last_emit: Option<Instant> = None;
        let res = discover::find_git_repos_with_progress(
            &root_buf,
            max_depth,
            &except,
            |p: ScanProgress<'_>| {
                // Throttle to ~60ms so a large tree doesn't flood the channel;
                // the final count is always conveyed by `Done`.
                let now = Instant::now();
                let due =
                    last_emit.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(60));
                if due {
                    last_emit = Some(now);
                    let _ = scan_tx.send(ScanMsg::Progress {
                        dirs_scanned: p.dirs_scanned,
                        repos_found: p.repos_found,
                        current: p.current.display().to_string(),
                    });
                }
            },
        );
        let _ = match res {
            Ok(repos) => scan_tx.send(ScanMsg::Done(repos)),
            Err(e) => scan_tx.send(ScanMsg::Failed(e.to_string())),
        };
    });

    let root_label = root.display().to_string();
    let mut frame = 0usize;
    let mut dirs = 0usize;
    let mut repos = 0usize;
    let mut current = String::new();

    loop {
        terminal.draw(|f| draw_scan(f, theme, frame, dirs, repos, &current, &root_label))?;
        select! {
            recv(scan_rx) -> msg => match msg {
                Ok(ScanMsg::Progress { dirs_scanned, repos_found, current: c }) => {
                    dirs = dirs_scanned;
                    repos = repos_found;
                    current = c;
                }
                Ok(ScanMsg::Done(found)) => return Ok(Some(found)),
                Ok(ScanMsg::Failed(e)) => return Err(anyhow::anyhow!(e)),
                Err(_) => return Ok(None),
            },
            recv(input_rx) -> ev => {
                if let Ok(Event::Key(k)) = ev {
                    if k.kind != KeyEventKind::Release && is_cancel(&k) {
                        return Ok(None);
                    }
                }
            }
            default(Duration::from_millis(100)) => frame = frame.wrapping_add(1),
        }
    }
}

/// Phase B: a checklist of discovered repos, all watched by default. Returns the
/// confirmed selection or `Cancelled`.
fn select_phase(
    terminal: &mut ratatui::DefaultTerminal,
    input_rx: &Receiver<Event>,
    repos: Vec<PathBuf>,
    theme: &Theme,
) -> Result<InitOutcome> {
    let mut rows: Vec<(PathBuf, bool)> = repos.into_iter().map(|p| (p, true)).collect();
    let mut selected = 0usize;

    loop {
        terminal.draw(|f| draw_select(f, theme, &rows, selected))?;
        // No animation in this phase: block until the next input event.
        let ev = match input_rx.recv() {
            Ok(ev) => ev,
            Err(_) => return Ok(InitOutcome::Cancelled),
        };
        let Event::Key(k) = ev else { continue };
        if k.kind == KeyEventKind::Release {
            continue;
        }
        if is_cancel(&k) {
            return Ok(InitOutcome::Cancelled);
        }
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                if selected + 1 < rows.len() {
                    selected += 1;
                }
            }
            KeyCode::Char(' ') => {
                if let Some(row) = rows.get_mut(selected) {
                    row.1 = !row.1;
                }
            }
            KeyCode::Char('a') => rows.iter_mut().for_each(|r| r.1 = true),
            KeyCode::Char('n') => rows.iter_mut().for_each(|r| r.1 = false),
            KeyCode::Enter => {
                let ignored = rows
                    .iter()
                    .filter(|(_, sel)| !*sel)
                    .map(|(p, _)| p.clone())
                    .collect();
                let repos = rows.into_iter().map(|(p, _)| p).collect();
                return Ok(InitOutcome::Confirmed { repos, ignored });
            }
            _ => {}
        }
    }
}

fn is_cancel(k: &KeyEvent) -> bool {
    matches!(k.code, KeyCode::Esc | KeyCode::Char('q'))
        || (matches!(k.code, KeyCode::Char('c')) && k.modifiers.contains(KeyModifiers::CONTROL))
}

fn draw_scan(
    f: &mut Frame,
    theme: &Theme,
    frame: usize,
    dirs: usize,
    repos: usize,
    current: &str,
    root: &str,
) {
    let area = f.area();
    f.render_widget(Block::new().style(Style::default().bg(theme.bg)), area);

    let box_area = centered(70, 8, area);
    f.render_widget(Clear, box_area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title(" allwatch init ");
    let inner = block.inner(box_area);
    f.render_widget(block, box_area);

    let spinner = SPINNER[frame % SPINNER.len()];
    let width = inner.width as usize;
    let lines = vec![
        Line::from(vec![
            Span::styled(format!("{spinner} "), Style::default().fg(theme.accent)),
            Span::styled(
                "Scanning for git repositories…",
                Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(Span::styled(
            truncate_tail(&format!("under {root}"), width),
            Style::default().fg(theme.muted),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(format!("{dirs} "), Style::default().fg(theme.fg)),
            Span::styled("dirs scanned · ", Style::default().fg(theme.muted)),
            Span::styled(format!("{repos} "), Style::default().fg(theme.accent)),
            Span::styled("repos found", Style::default().fg(theme.muted)),
        ]),
        Line::from(Span::styled(
            truncate_tail(current, width),
            Style::default().fg(theme.muted),
        )),
    ];
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_select(f: &mut Frame, theme: &Theme, rows: &[(PathBuf, bool)], selected: usize) {
    let area = f.area();
    f.render_widget(Block::new().style(Style::default().bg(theme.bg)), area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .split(area);
    let (header, body, footer) = (chunks[0], chunks[1], chunks[2]);

    let kept = rows.iter().filter(|(_, sel)| *sel).count();
    let header_lines = vec![
        Line::from(Span::styled(
            "  Select folders to watch",
            Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            format!(
                "  {kept} of {} watched · {} ignored",
                rows.len(),
                rows.len() - kept
            ),
            Style::default().fg(theme.muted),
        )),
    ];
    f.render_widget(Paragraph::new(header_lines), header);

    let (hl_style, hl_sym) = highlight(theme, true);
    let items: Vec<ListItem> = rows
        .iter()
        .map(|(path, sel)| {
            let (check, check_style) = if *sel {
                ("[x] ", Style::default().fg(theme.accent))
            } else {
                ("[ ] ", Style::default().fg(theme.muted))
            };
            let path_style = if *sel {
                Style::default().fg(theme.fg)
            } else {
                Style::default().fg(theme.muted).add_modifier(Modifier::DIM)
            };
            ListItem::new(Line::from(vec![
                Span::styled(check, check_style),
                Span::styled(path.display().to_string(), path_style),
            ]))
        })
        .collect();

    let mut state = ListState::default();
    if !rows.is_empty() {
        state.select(Some(selected.min(rows.len() - 1)));
    }
    let list = List::new(items)
        .highlight_style(hl_style)
        .highlight_symbol(hl_sym);
    f.render_stateful_widget(list, body, &mut state);

    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            " ↑↓ move · space toggle · a all · n none · enter confirm · esc cancel",
            Style::default().fg(theme.muted),
        ))),
        footer,
    );
}

/// Truncate `s` to `width` columns, keeping the tail (more informative for
/// paths) and prefixing an ellipsis when shortened.
fn truncate_tail(s: &str, width: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if width == 0 || chars.len() <= width {
        return s.to_string();
    }
    let keep = width.saturating_sub(1);
    let tail: String = chars[chars.len() - keep..].iter().collect();
    format!("…{tail}")
}
