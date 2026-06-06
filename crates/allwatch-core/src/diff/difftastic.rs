//! Structural diffs via the `difft` (difftastic) CLI.

use std::process::Command;

use anyhow::{Result, anyhow};

use super::ansi;
use super::doc::{Color, DiffDoc, LineKind};

/// Whether the `difft` binary is available on PATH.
pub fn available() -> bool {
    Command::new("difft")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Diff two byte buffers with difftastic, parsing its ANSI output into a
/// [`DiffDoc`]. `ext` (without the dot) drives language detection.
pub fn diff(a: &[u8], b: &[u8], ext: Option<&str>, width: u16, display: &str) -> Result<DiffDoc> {
    let dir = tempfile::tempdir()?;
    let suffix = match ext {
        Some(e) if !e.is_empty() => format!(".{e}"),
        _ => String::new(),
    };
    let path_a = dir.path().join(format!("a{suffix}"));
    let path_b = dir.path().join(format!("b{suffix}"));
    std::fs::write(&path_a, a)?;
    std::fs::write(&path_b, b)?;

    let output = Command::new("difft")
        .arg("--color")
        .arg("always")
        .arg("--display")
        .arg(display)
        .arg("--width")
        .arg(width.to_string())
        .arg(&path_a)
        .arg(&path_b)
        .output()?;

    if !output.status.success() && output.stdout.is_empty() {
        return Err(anyhow!(
            "difft failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    Ok(classify(ansi::parse(&output.stdout)))
}

/// Infer a [`LineKind`] for each line of difftastic's output from its span
/// colors, so the backend-agnostic compaction pass can keep changed lines.
/// difftastic colors removed content red and added content green; line numbers
/// and unchanged context use dim/default colors. In side-by-side mode a single
/// line can hold both an old (red) and new (green) column — it is reported as
/// `Added`, which still counts as "changed" for compaction.
fn classify(mut doc: DiffDoc) -> DiffDoc {
    for line in &mut doc.lines {
        if line.kind == LineKind::Meta {
            continue;
        }
        let mut green = false;
        let mut red = false;
        for span in &line.spans {
            if span.text.trim().is_empty() {
                continue;
            }
            match span.style.fg {
                Some(c) if is_greenish(c) => green = true,
                Some(c) if is_reddish(c) => red = true,
                _ => {}
            }
        }
        line.kind = if green {
            LineKind::Added
        } else if red {
            LineKind::Removed
        } else {
            LineKind::Context
        };
    }
    doc
}

fn is_greenish(c: Color) -> bool {
    match c {
        Color::Ansi16(2) | Color::Ansi16(10) => true,
        Color::Rgb(r, g, b) => g > r && g >= b,
        _ => false,
    }
}

fn is_reddish(c: Color) -> bool {
    match c {
        Color::Ansi16(1) | Color::Ansi16(9) => true,
        Color::Rgb(r, g, b) => r > g && r >= b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_when_available() {
        if !available() {
            return; // difft not installed in this environment
        }
        let doc = diff(
            b"fn main() {}\n",
            b"fn main() { let x = 1; }\n",
            Some("rs"),
            80,
            "side-by-side",
        )
        .unwrap();
        assert!(!doc.lines.is_empty());
    }
}
