//! Adapt a core [`DiffDoc`] into ratatui [`Text`] for the TUI diff pane.
//!
//! ANSI 16-palette colors map to ratatui's named colors so the user's terminal
//! theme still applies (difftastic's own coloring is preserved); indexed and
//! true colors pass through unchanged.

use allwatch_core::diff::{Color as DColor, DiffDoc, DiffLine, SpanStyle};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};

pub fn to_text(doc: &DiffDoc) -> Text<'static> {
    let lines: Vec<Line<'static>> = doc.lines.iter().map(line_to_ratatui).collect();
    Text::from(lines)
}

fn line_to_ratatui(line: &DiffLine) -> Line<'static> {
    let spans: Vec<Span<'static>> = line
        .spans
        .iter()
        .map(|s| Span::styled(s.text.clone(), to_style(s.style)))
        .collect();
    Line::from(spans)
}

fn to_style(s: SpanStyle) -> Style {
    let mut style = Style::default();
    if let Some(c) = s.fg {
        style = style.fg(to_color(c));
    }
    if let Some(c) = s.bg {
        style = style.bg(to_color(c));
    }
    let mut m = Modifier::empty();
    if s.bold {
        m |= Modifier::BOLD;
    }
    if s.italic {
        m |= Modifier::ITALIC;
    }
    if s.underline {
        m |= Modifier::UNDERLINED;
    }
    if s.dim {
        m |= Modifier::DIM;
    }
    if !m.is_empty() {
        style = style.add_modifier(m);
    }
    style
}

fn to_color(c: DColor) -> Color {
    match c {
        DColor::Ansi16(n) => ansi16(n),
        DColor::Indexed(n) => Color::Indexed(n),
        DColor::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

fn ansi16(n: u8) -> Color {
    match n {
        0 => Color::Black,
        1 => Color::Red,
        2 => Color::Green,
        3 => Color::Yellow,
        4 => Color::Blue,
        5 => Color::Magenta,
        6 => Color::Cyan,
        7 => Color::Gray,
        8 => Color::DarkGray,
        9 => Color::LightRed,
        10 => Color::LightGreen,
        11 => Color::LightYellow,
        12 => Color::LightBlue,
        13 => Color::LightMagenta,
        14 => Color::LightCyan,
        15 => Color::White,
        other => Color::Indexed(other),
    }
}
