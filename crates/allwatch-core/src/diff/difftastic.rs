//! Structural diffs via the `difft` (difftastic) CLI.

use std::process::Command;

use anyhow::{Result, anyhow};

use super::ansi;
use super::doc::DiffDoc;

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

    Ok(ansi::parse(&output.stdout))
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
