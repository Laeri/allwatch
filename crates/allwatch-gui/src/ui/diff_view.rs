//! Render a core [`DiffLine`] into a gpui element: one horizontal row of
//! per-span colored text. Using a flex row of styled `div`s (rather than
//! `StyledText`/`TextRun`) keeps this to the element APIs exercised by the gpui
//! examples; the diff pane sets a monospace family on the container so the
//! space-padded difftastic columns line up.

use allwatch_core::diff::DiffLine;
use gpui::{div, prelude::*, AnyElement, FontWeight};

use super::theme::Theme;

pub fn line_element(line: &DiffLine, theme: &Theme) -> AnyElement {
    let mut row = div().flex().flex_row().whitespace_nowrap();
    if line.spans.is_empty() {
        // Preserve blank-line height.
        return row.child(" ").into_any_element();
    }
    for span in &line.spans {
        let color = span.style.fg.map(|c| theme.diff_color(c)).unwrap_or(theme.fg);
        let mut el = div().text_color(color);
        if span.style.bold {
            el = el.font_weight(FontWeight::BOLD);
        }
        if let Some(bg) = span.style.bg {
            el = el.bg(theme.diff_color(bg));
        }
        row = row.child(el.child(span.text.clone()));
    }
    row.into_any_element()
}
