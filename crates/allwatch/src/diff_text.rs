//! Render a UI-agnostic [`DiffDoc`] to stdout: ANSI for a terminal, plain text
//! otherwise. The TUI maps `DiffDoc` to ratatui; this is the simpler stdout
//! analogue used by the non-interactive `diff` command.

use allwatch_core::diff::{Color, DiffDoc, SpanStyle};

/// The diff as plain text, styling dropped (one line per `DiffLine`).
pub fn to_plain(doc: &DiffDoc) -> String {
    doc.lines
        .iter()
        .map(|l| l.text())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The diff as ANSI-colored text, mapping each span's [`SpanStyle`] to SGR codes.
pub fn to_ansi(doc: &DiffDoc) -> String {
    let mut out = String::new();
    for (i, line) in doc.lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        for span in &line.spans {
            let codes = sgr_codes(&span.style);
            if codes.is_empty() {
                out.push_str(&span.text);
            } else {
                out.push_str("\x1b[");
                out.push_str(&codes.join(";"));
                out.push('m');
                out.push_str(&span.text);
                out.push_str("\x1b[0m");
            }
        }
    }
    out
}

fn sgr_codes(style: &SpanStyle) -> Vec<String> {
    let mut codes = Vec::new();
    if style.bold {
        codes.push("1".to_string());
    }
    if style.dim {
        codes.push("2".to_string());
    }
    if style.italic {
        codes.push("3".to_string());
    }
    if style.underline {
        codes.push("4".to_string());
    }
    if let Some(fg) = style.fg {
        codes.extend(color_codes(fg, false));
    }
    if let Some(bg) = style.bg {
        codes.extend(color_codes(bg, true));
    }
    codes
}

/// SGR codes for a color in either the foreground (base 30/90/38) or
/// background (base 40/100/48) plane.
fn color_codes(color: Color, background: bool) -> Vec<String> {
    match color {
        Color::Ansi16(n) => {
            let code = if n < 8 {
                (if background { 40 } else { 30 }) + n as u16
            } else {
                (if background { 100 } else { 90 }) + (n as u16 - 8)
            };
            vec![code.to_string()]
        }
        Color::Indexed(n) => vec![
            if background { "48" } else { "38" }.to_string(),
            "5".to_string(),
            n.to_string(),
        ],
        Color::Rgb(r, g, b) => vec![
            if background { "48" } else { "38" }.to_string(),
            "2".to_string(),
            r.to_string(),
            g.to_string(),
            b.to_string(),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use allwatch_core::diff::{DiffLine, DiffSpan};

    fn styled(text: &str, style: SpanStyle) -> DiffDoc {
        DiffDoc {
            lines: vec![DiffLine {
                spans: vec![DiffSpan {
                    text: text.into(),
                    style,
                }],
                ..Default::default()
            }],
        }
    }

    #[test]
    fn plain_drops_styling_and_joins_lines() {
        let doc = DiffDoc::plain("a\nb");
        assert_eq!(to_plain(&doc), "a\nb");
    }

    #[test]
    fn unstyled_span_emits_no_escapes() {
        let doc = styled("hi", SpanStyle::default());
        assert_eq!(to_ansi(&doc), "hi");
    }

    #[test]
    fn styled_span_wraps_in_sgr() {
        let doc = styled(
            "+",
            SpanStyle {
                fg: Some(Color::Ansi16(2)),
                bold: true,
                ..Default::default()
            },
        );
        assert_eq!(to_ansi(&doc), "\x1b[1;32m+\x1b[0m");
    }

    #[test]
    fn rgb_background_uses_48_2() {
        let doc = styled(
            "x",
            SpanStyle {
                bg: Some(Color::Rgb(10, 20, 30)),
                ..Default::default()
            },
        );
        assert_eq!(to_ansi(&doc), "\x1b[48;2;10;20;30mx\x1b[0m");
    }
}
