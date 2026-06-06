//! Diff rendering: difftastic when available, a built-in line diff otherwise.
//!
//! Both backends produce a UI-agnostic [`DiffDoc`]; front-ends adapt it to their
//! own text primitives.

pub mod ansi;
pub mod compact;
pub mod difftastic;
pub mod doc;
pub mod similar_fallback;

pub use doc::{Color, DiffDoc, DiffLine, DiffSpan, LineKind, SpanStyle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffTool {
    Difftastic,
    Similar,
}

/// Renders diffs between two content buffers into a [`DiffDoc`].
pub struct DiffEngine {
    tool: DiffTool,
    display: String,
}

impl DiffEngine {
    /// Choose a tool from config: `"similar"` forces the fallback; anything else
    /// uses difftastic if it is installed, otherwise the fallback.
    pub fn from_config(diff_tool: &str, display: &str) -> Self {
        let tool = match diff_tool {
            "similar" => DiffTool::Similar,
            _ if difftastic::available() => DiffTool::Difftastic,
            _ => DiffTool::Similar,
        };
        DiffEngine {
            tool,
            display: display.to_string(),
        }
    }

    pub fn label(&self) -> &'static str {
        match self.tool {
            DiffTool::Difftastic => "difftastic",
            DiffTool::Similar => "similar",
        }
    }

    /// Render a diff of `a` vs `b`. `ext` (without dot) hints difftastic's parser.
    pub fn diff(&self, a: &[u8], b: &[u8], ext: Option<&str>, width: u16) -> DiffDoc {
        if a == b {
            return DiffDoc::message("— no changes —");
        }
        match self.tool {
            DiffTool::Difftastic => difftastic::diff(a, b, ext, width, &self.display)
                .unwrap_or_else(|_| similar_fallback::diff(a, b)),
            DiffTool::Similar => similar_fallback::diff(a, b),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similar_is_selected_by_name() {
        let e = DiffEngine::from_config("similar", "inline");
        assert_eq!(e.label(), "similar");
    }

    #[test]
    fn from_config_falls_back_to_similar_without_difft() {
        // Any tool name resolves to the fallback when difftastic is not installed.
        let e = DiffEngine::from_config("difftastic", "inline");
        if !difftastic::available() {
            assert_eq!(e.label(), "similar");
        }
    }

    #[test]
    fn identical_inputs_report_no_changes() {
        let e = DiffEngine::from_config("similar", "inline");
        let doc = e.diff(b"same", b"same", None, 80);
        assert_eq!(doc.lines[0].text(), "— no changes —");
    }

    #[test]
    fn differing_inputs_produce_a_nonempty_diff() {
        let e = DiffEngine::from_config("similar", "inline");
        let doc = e.diff(b"old\n", b"new\n", Some("txt"), 80);
        assert!(!doc.is_empty());
        assert_ne!(doc.lines[0].text(), "— no changes —");
    }
}
