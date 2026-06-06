//! Colors and fonts for the GUI, including the ANSI → RGB palette used to map
//! core's [`allwatch_core::diff::Color`] into gpui's `Hsla`.

use allwatch_core::diff::Color as DColor;
use gpui::{rgb, Hsla, Rgba, SharedString};

#[derive(Clone)]
pub struct Theme {
    pub bg: Hsla,
    pub panel_bg: Hsla,
    pub status_bg: Hsla,
    pub fg: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub selection_bg: Hsla,
    pub selection_inactive_bg: Hsla,
    pub border: Hsla,
    /// Monospace family used for the diff pane.
    pub mono: SharedString,
    /// The 16 standard ANSI colors (themeable).
    ansi16: [Rgba; 16],
}

impl Default for Theme {
    fn default() -> Self {
        Theme::rose_pine()
    }
}

impl Theme {
    /// A Rosé Pine-flavored dark theme, matching the TUI's default mood.
    pub fn rose_pine() -> Theme {
        let h = |x: u32| -> Hsla { rgb(x).into() };
        Theme {
            bg: h(0x191724),
            panel_bg: h(0x1f1d2e),
            status_bg: h(0x21202e),
            fg: h(0xe0def4),
            muted: h(0x6e6a86),
            accent: h(0xc4a7e7),
            selection_bg: h(0x403d52),
            selection_inactive_bg: h(0x2a2837),
            border: h(0x26233a),
            mono: "Menlo".into(),
            ansi16: [
                rgb(0x26233a), // 0 black
                rgb(0xeb6f92), // 1 red
                rgb(0x9ece6a), // 2 green
                rgb(0xf6c177), // 3 yellow
                rgb(0x9ccfd8), // 4 blue
                rgb(0xc4a7e7), // 5 magenta
                rgb(0x31748f), // 6 cyan
                rgb(0x908caa), // 7 white (gray)
                rgb(0x6e6a86), // 8 bright black
                rgb(0xeb6f92), // 9 bright red
                rgb(0x9ece6a), // 10 bright green
                rgb(0xf6c177), // 11 bright yellow
                rgb(0x9ccfd8), // 12 bright blue
                rgb(0xc4a7e7), // 13 bright magenta
                rgb(0x31748f), // 14 bright cyan
                rgb(0xe0def4), // 15 bright white
            ],
        }
    }

    /// Map a core diff [`Color`](DColor) to a gpui `Hsla`.
    pub fn diff_color(&self, c: DColor) -> Hsla {
        match c {
            DColor::Ansi16(n) => self.ansi16[(n & 0x0f) as usize].into(),
            DColor::Indexed(n) => ansi256(n).into(),
            DColor::Rgb(r, g, b) => rgba_u8(r, g, b).into(),
        }
    }
}

fn rgba_u8(r: u8, g: u8, b: u8) -> Rgba {
    Rgba {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}

/// Resolve a 256-color palette index to RGB: 0–15 standard, 16–231 the 6×6×6
/// cube, 232–255 the grayscale ramp.
fn ansi256(i: u8) -> Rgba {
    const BASIC: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (205, 49, 49),
        (13, 188, 121),
        (229, 229, 16),
        (36, 114, 200),
        (188, 63, 188),
        (17, 168, 205),
        (229, 229, 229),
        (102, 102, 102),
        (241, 76, 76),
        (35, 209, 139),
        (245, 245, 67),
        (59, 142, 234),
        (214, 112, 214),
        (41, 184, 219),
        (255, 255, 255),
    ];
    let (r, g, b) = if i < 16 {
        BASIC[i as usize]
    } else if i < 232 {
        let i = i - 16;
        let cube = |n: u8| -> u8 {
            if n == 0 {
                0
            } else {
                n * 40 + 55
            }
        };
        (cube(i / 36), cube((i % 36) / 6), cube(i % 6))
    } else {
        let v = 8u8.saturating_add((i - 232).saturating_mul(10));
        (v, v, v)
    };
    rgba_u8(r, g, b)
}
