//! Compact view of a rendered diff: keep changed lines plus a few lines of
//! surrounding context, and collapse longer unchanged runs into a single
//! "… N unchanged lines …" marker.
//!
//! This operates purely on a [`DiffDoc`]'s per-line [`LineKind`], so it is
//! backend-agnostic: the `similar` fallback tags each line directly, and the
//! difftastic path infers tags from span colors. Front-ends call it at render
//! time, so toggling compact/full or changing the context width never re-runs
//! the diff engine.

use super::doc::{DiffDoc, DiffLine, LineKind};

/// Return a compacted copy of `doc`: every [`LineKind::Added`] / `Removed` line
/// is kept, along with up to `context` unchanged lines on each side; [`LineKind::Meta`]
/// lines are always kept; runs of dropped context become one elision marker.
///
/// If the doc has no added/removed lines (a status message, or an all-context
/// doc) it is returned unchanged.
pub fn compact(doc: &DiffDoc, context: usize) -> DiffDoc {
    let n = doc.lines.len();
    let has_change = doc
        .lines
        .iter()
        .any(|l| matches!(l.kind, LineKind::Added | LineKind::Removed));
    if !has_change {
        return doc.clone();
    }

    // Decide which lines to keep: changed and Meta lines, plus `context`
    // neighbors around each changed line.
    let mut keep = vec![false; n];
    for (i, line) in doc.lines.iter().enumerate() {
        match line.kind {
            LineKind::Added | LineKind::Removed => {
                keep[i] = true;
                let lo = i.saturating_sub(context);
                let hi = (i + context).min(n - 1);
                for k in keep.iter_mut().take(hi + 1).skip(lo) {
                    *k = true;
                }
            }
            LineKind::Meta => keep[i] = true,
            LineKind::Context => {}
        }
    }

    let mut out: Vec<DiffLine> = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        if keep[i] {
            out.push(doc.lines[i].clone());
            i += 1;
            continue;
        }
        // A maximal run of dropped (unchanged) lines.
        let start = i;
        while i < n && !keep[i] {
            i += 1;
        }
        let count = i - start;
        if count == 1 {
            // Not worth a marker — show the single line as-is.
            out.push(doc.lines[start].clone());
        } else {
            out.push(elision_marker(count));
        }
    }
    DiffDoc { lines: out }
}

fn elision_marker(count: usize) -> DiffLine {
    let plural = if count == 1 { "" } else { "s" };
    DiffLine::meta(format!("⋯ {count} unchanged line{plural} ⋯"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::doc::{DiffSpan, SpanStyle};

    fn line(text: &str, kind: LineKind) -> DiffLine {
        DiffLine {
            spans: vec![DiffSpan {
                text: text.to_string(),
                style: SpanStyle::default(),
            }],
            kind,
        }
    }

    fn doc(lines: Vec<DiffLine>) -> DiffDoc {
        DiffDoc { lines }
    }

    #[test]
    fn keeps_changed_lines_and_context_elides_the_rest() {
        // 10 context lines, one changed line in the middle.
        let mut lines: Vec<DiffLine> = (0..5)
            .map(|i| line(&format!("c{i}"), LineKind::Context))
            .collect();
        lines.push(line("changed", LineKind::Added));
        lines.extend((5..10).map(|i| line(&format!("c{i}"), LineKind::Context)));
        let out = compact(&doc(lines), 2);
        let texts: Vec<String> = out.lines.iter().map(|l| l.text()).collect();
        // 2 context before, the change, 2 context after, with elision markers.
        assert!(texts.iter().any(|t| t == "changed"));
        assert!(texts.iter().any(|t| t.contains("unchanged line")));
        assert!(texts.iter().any(|t| t == "c4")); // immediate context kept
        assert!(!texts.iter().any(|t| t == "c0")); // far context dropped
    }

    #[test]
    fn no_changes_returns_doc_unchanged() {
        let d = doc(vec![
            line("a", LineKind::Context),
            line("b", LineKind::Context),
        ]);
        assert_eq!(compact(&d, 3), d);
    }

    #[test]
    fn meta_lines_are_never_dropped() {
        let d = doc(vec![
            DiffLine::meta("▸ header"),
            line("x", LineKind::Added),
            line("ctx", LineKind::Context),
        ]);
        let out = compact(&d, 0);
        assert_eq!(out.lines[0].text(), "▸ header");
    }

    #[test]
    fn single_dropped_line_is_shown_not_marked() {
        // change, one context, change → the lone context line stays as-is.
        let d = doc(vec![
            line("a", LineKind::Added),
            line("mid", LineKind::Context),
            line("b", LineKind::Added),
        ]);
        let out = compact(&d, 0);
        let texts: Vec<String> = out.lines.iter().map(|l| l.text()).collect();
        assert_eq!(texts, vec!["a", "mid", "b"]);
    }
}
