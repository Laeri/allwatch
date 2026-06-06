//! Built-in line diff used when difftastic is unavailable.

use similar::{ChangeTag, TextDiff};

use super::doc::{Color, DiffDoc, DiffLine, DiffSpan, LineKind, SpanStyle};

/// Produce a unified line diff of two byte buffers as a [`DiffDoc`].
///
/// Colors are emitted as ANSI 16-palette indices (red/green/gray) so each
/// front-end can theme them; the gutter (`+`/`-`/` `) is bold.
pub fn diff(a: &[u8], b: &[u8]) -> DiffDoc {
    let a = String::from_utf8_lossy(a).into_owned();
    let b = String::from_utf8_lossy(b).into_owned();
    let diff = TextDiff::from_lines(&a, &b);

    let mut lines: Vec<DiffLine> = Vec::new();
    for change in diff.iter_all_changes() {
        let (sign, color, kind) = match change.tag() {
            ChangeTag::Delete => ("-", Color::Ansi16(1), LineKind::Removed), // red
            ChangeTag::Insert => ("+", Color::Ansi16(2), LineKind::Added),   // green
            ChangeTag::Equal => (" ", Color::Ansi16(7), LineKind::Context),  // gray
        };
        let style = SpanStyle {
            fg: Some(color),
            ..SpanStyle::default()
        };
        let mut value = change.value().to_string();
        // Trim a single trailing newline so each change is one line.
        if value.ends_with('\n') {
            value.pop();
            if value.ends_with('\r') {
                value.pop();
            }
        }
        lines.push(DiffLine {
            spans: vec![
                DiffSpan {
                    text: format!("{sign} "),
                    style: SpanStyle {
                        bold: true,
                        ..style
                    },
                },
                DiffSpan { text: value, style },
            ],
            kind,
        });
    }

    if lines.is_empty() {
        return DiffDoc::message("— no changes —");
    }
    DiffDoc { lines }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_insertions_and_deletions() {
        let doc = diff(b"one\ntwo\n", b"one\ntwo changed\n");
        let rendered: Vec<String> = doc.lines.iter().map(|l| l.text()).collect();
        assert!(
            rendered
                .iter()
                .any(|l| l.starts_with("- ") && l.contains("two"))
        );
        assert!(
            rendered
                .iter()
                .any(|l| l.starts_with("+ ") && l.contains("two changed"))
        );
        assert!(
            rendered
                .iter()
                .any(|l| l.starts_with("  ") && l.contains("one"))
        );
        // Deletion gutter is red and bold.
        let del = doc
            .lines
            .iter()
            .find(|l| l.text().starts_with("- "))
            .unwrap();
        assert_eq!(del.spans[0].style.fg, Some(Color::Ansi16(1)));
        assert!(del.spans[0].style.bold);
    }
}
