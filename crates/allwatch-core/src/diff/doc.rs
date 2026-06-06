//! UI-agnostic diff representation.
//!
//! Both diff backends (difftastic via ANSI, and the `similar` fallback) emit a
//! [`DiffDoc`]: a list of lines, each a list of styled text spans. Front-ends map
//! it to their own primitives — the TUI to `ratatui::Text`, the GUI to gpui
//! `StyledText` — so no rendering framework leaks into core.

/// A rendered diff: an ordered list of lines.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct DiffDoc {
    pub lines: Vec<DiffLine>,
}

/// One visual line of a diff, as a run of styled spans (no trailing newline).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct DiffLine {
    pub spans: Vec<DiffSpan>,
}

/// A contiguous run of text sharing one style.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DiffSpan {
    pub text: String,
    pub style: SpanStyle,
}

/// Visual attributes for a span. `None` colors mean "use the front-end's default
/// foreground/background", letting each UI theme unset spans itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct SpanStyle {
    pub fg: Option<Color>,
    pub bg: Option<Color>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub dim: bool,
}

/// A color, preserving ANSI semantics so the terminal UI can keep using the
/// user's palette while the GUI maps everything to concrete RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Color {
    /// One of the 16 standard ANSI colors (0..=15; 8..=15 are the bright set).
    Ansi16(u8),
    /// A 256-color palette index (0..=255).
    Indexed(u8),
    /// A 24-bit true color.
    Rgb(u8, u8, u8),
}

impl DiffDoc {
    /// A single unstyled line — used for status text ("— no changes —", errors).
    pub fn message(text: impl Into<String>) -> DiffDoc {
        DiffDoc {
            lines: vec![DiffLine {
                spans: vec![DiffSpan {
                    text: text.into(),
                    style: SpanStyle::default(),
                }],
            }],
        }
    }

    /// Split plain text into unstyled lines (newline-delimited).
    pub fn plain(text: &str) -> DiffDoc {
        let lines = text
            .split('\n')
            .map(|l| DiffLine {
                spans: vec![DiffSpan {
                    text: l.to_string(),
                    style: SpanStyle::default(),
                }],
            })
            .collect();
        DiffDoc { lines }
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

impl DiffLine {
    /// The concatenated plain text of this line (styling dropped).
    pub fn text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_is_a_single_unstyled_line() {
        let doc = DiffDoc::message("hello");
        assert_eq!(doc.lines.len(), 1);
        assert_eq!(doc.lines[0].text(), "hello");
        assert_eq!(doc.lines[0].spans[0].style, SpanStyle::default());
        assert!(!doc.is_empty());
    }

    #[test]
    fn plain_splits_on_newlines() {
        let doc = DiffDoc::plain("a\nb\nc");
        assert_eq!(doc.lines.len(), 3);
        assert_eq!(doc.lines[1].text(), "b");
    }

    #[test]
    fn line_text_concatenates_spans_dropping_style() {
        let line = DiffLine {
            spans: vec![
                DiffSpan {
                    text: "foo".into(),
                    style: SpanStyle {
                        bold: true,
                        ..Default::default()
                    },
                },
                DiffSpan {
                    text: "bar".into(),
                    style: SpanStyle::default(),
                },
            ],
        };
        assert_eq!(line.text(), "foobar");
    }

    #[test]
    fn default_doc_is_empty() {
        assert!(DiffDoc::default().is_empty());
    }
}
