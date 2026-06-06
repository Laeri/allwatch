//! Color themes (truecolor). Built-in palettes plus optional TOML override.

use std::collections::BTreeMap;
use std::path::Path;

use ratatui::style::Color;

#[derive(Debug, Clone)]
pub struct Theme {
    pub bg: Color,
    pub fg: Color,
    pub muted: Color,
    pub selection_bar: Color,
    pub separator: Color,
    pub accent: Color,
    pub diff_add: Color,
    pub diff_del: Color,
    pub status_bg: Color,
    pub marked_a: Color,
    pub marked_b: Color,
    pub label: Color,
}

fn rgb(hex: &str) -> Color {
    let h = hex.trim_start_matches('#');
    if h.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&h[0..2], 16),
            u8::from_str_radix(&h[2..4], 16),
            u8::from_str_radix(&h[4..6], 16),
        ) {
            return Color::Rgb(r, g, b);
        }
    }
    Color::Reset
}

impl Theme {
    pub fn rose_pine() -> Theme {
        Theme {
            bg: rgb("#191724"),
            fg: rgb("#e0def4"),
            muted: rgb("#6e6a86"),
            selection_bar: rgb("#eb6f92"),
            separator: rgb("#26233a"),
            accent: rgb("#9ccfd8"),
            diff_add: rgb("#31748f"),
            diff_del: rgb("#eb6f92"),
            status_bg: rgb("#1f1d2e"),
            marked_a: rgb("#f6c177"),
            marked_b: rgb("#c4a7e7"),
            label: rgb("#ebbcba"),
        }
    }

    pub fn tokyo_night() -> Theme {
        Theme {
            bg: rgb("#1a1b26"),
            fg: rgb("#c0caf5"),
            muted: rgb("#565f89"),
            selection_bar: rgb("#7aa2f7"),
            separator: rgb("#292e42"),
            accent: rgb("#7dcfff"),
            diff_add: rgb("#9ece6a"),
            diff_del: rgb("#f7768e"),
            status_bg: rgb("#16161e"),
            marked_a: rgb("#e0af68"),
            marked_b: rgb("#bb9af7"),
            label: rgb("#ff9e64"),
        }
    }

    fn by_name(name: &str) -> Theme {
        match name {
            "tokyo-night" | "tokyonight" => Theme::tokyo_night(),
            _ => Theme::rose_pine(),
        }
    }

    /// Apply hex overrides from a `[colors]` map onto this theme.
    fn apply_overrides(mut self, colors: &BTreeMap<String, String>) -> Theme {
        let set = |key: &str, slot: &mut Color| {
            if let Some(v) = colors.get(key) {
                *slot = rgb(v);
            }
        };
        set("bg", &mut self.bg);
        set("fg", &mut self.fg);
        set("muted", &mut self.muted);
        set("selection_bar", &mut self.selection_bar);
        set("separator", &mut self.separator);
        set("accent", &mut self.accent);
        set("diff_add", &mut self.diff_add);
        set("diff_del", &mut self.diff_del);
        set("status_bg", &mut self.status_bg);
        set("marked_a", &mut self.marked_a);
        set("marked_b", &mut self.marked_b);
        set("label", &mut self.label);
        self
    }

    /// Load a theme by builtin `name`, optionally overridden by a TOML file at
    /// `theme_path` containing a `[colors]` table of `name = "#rrggbb"`.
    pub fn load(name: &str, theme_path: Option<&Path>) -> Theme {
        let base = Theme::by_name(name);
        if let Some(path) = theme_path {
            if let Ok(raw) = std::fs::read_to_string(path) {
                #[derive(serde::Deserialize)]
                struct ThemeFile {
                    #[serde(default)]
                    name: Option<String>,
                    #[serde(default)]
                    colors: BTreeMap<String, String>,
                }
                if let Ok(tf) = toml::from_str::<ThemeFile>(&raw) {
                    let base = tf
                        .name
                        .as_deref()
                        .map(Theme::by_name)
                        .unwrap_or(base);
                    return base.apply_overrides(&tf.colors);
                }
            }
        }
        base
    }
}
