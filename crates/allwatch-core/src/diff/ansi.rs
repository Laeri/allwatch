//! A small ANSI parser that turns colored terminal output (difftastic's
//! `--color always`) into a [`DiffDoc`].
//!
//! It understands SGR sequences (`ESC [ … m`) for colors and the bold / dim /
//! italic / underline attributes, treats `\n` as a line break, and skips any
//! other escape sequence (other CSI finals, OSC) gracefully. Text between
//! escapes is accumulated as raw bytes and decoded as UTF-8 (lossily) when a
//! span is flushed, so multi-byte content is preserved.

use super::doc::{Color, DiffDoc, DiffLine, DiffSpan, SpanStyle};

/// Parse colored terminal bytes into a [`DiffDoc`].
pub fn parse(bytes: &[u8]) -> DiffDoc {
    let mut lines: Vec<DiffLine> = Vec::new();
    let mut line: Vec<DiffSpan> = Vec::new();
    let mut buf: Vec<u8> = Vec::new();
    let mut style = SpanStyle::default();

    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            0x1b => {
                // A style or other escape boundary: the text so far used the
                // current style, so flush it before anything changes.
                flush(&mut buf, style, &mut line);
                i = consume_escape(bytes, i, &mut style);
            }
            b'\n' => {
                flush(&mut buf, style, &mut line);
                lines.push(DiffLine {
                    spans: std::mem::take(&mut line),
                    ..Default::default()
                });
                i += 1;
            }
            b'\r' => i += 1,
            b => {
                buf.push(b);
                i += 1;
            }
        }
    }
    flush(&mut buf, style, &mut line);
    if !line.is_empty() {
        lines.push(DiffLine {
            spans: line,
            ..Default::default()
        });
    }
    DiffDoc { lines }
}

fn flush(buf: &mut Vec<u8>, style: SpanStyle, line: &mut Vec<DiffSpan>) {
    if !buf.is_empty() {
        line.push(DiffSpan {
            text: String::from_utf8_lossy(buf).into_owned(),
            style,
        });
        buf.clear();
    }
}

/// Consume the escape sequence starting at `i` (where `bytes[i] == 0x1b`),
/// applying SGR effects to `style`, and return the index just past it.
fn consume_escape(bytes: &[u8], i: usize, style: &mut SpanStyle) -> usize {
    let n = bytes.len();
    match bytes.get(i + 1) {
        Some(b'[') => {
            // CSI: parameter/intermediate bytes, then a final byte 0x40..=0x7e.
            let mut j = i + 2;
            while j < n && !(0x40..=0x7e).contains(&bytes[j]) {
                j += 1;
            }
            if j >= n {
                return n;
            }
            if bytes[j] == b'm' {
                apply_sgr(style, &bytes[i + 2..j]);
            }
            j + 1
        }
        Some(b']') => {
            // OSC: skip until BEL or ST (ESC \).
            let mut j = i + 2;
            while j < n
                && bytes[j] != 0x07
                && !(bytes[j] == 0x1b && bytes.get(j + 1) == Some(&b'\\'))
            {
                j += 1;
            }
            if j >= n {
                n
            } else if bytes[j] == 0x07 {
                j + 1
            } else {
                j + 2
            }
        }
        // Some other escape (e.g. `ESC X`): skip ESC and one following byte.
        Some(_) => i + 2,
        None => n,
    }
}

/// Apply an SGR parameter list (the bytes between `ESC [` and `m`) to `style`.
fn apply_sgr(style: &mut SpanStyle, params: &[u8]) {
    let text = std::str::from_utf8(params).unwrap_or("");
    let codes: Vec<u16> = if text.is_empty() {
        vec![0] // bare `ESC [ m` resets
    } else {
        text.split([';', ':'])
            .map(|s| s.parse::<u16>().unwrap_or(0))
            .collect()
    };

    let mut i = 0;
    while i < codes.len() {
        match codes[i] {
            0 => *style = SpanStyle::default(),
            1 => style.bold = true,
            2 => style.dim = true,
            3 => style.italic = true,
            4 => style.underline = true,
            22 => {
                style.bold = false;
                style.dim = false;
            }
            23 => style.italic = false,
            24 => style.underline = false,
            30..=37 => style.fg = Some(Color::Ansi16((codes[i] - 30) as u8)),
            90..=97 => style.fg = Some(Color::Ansi16((codes[i] - 90 + 8) as u8)),
            40..=47 => style.bg = Some(Color::Ansi16((codes[i] - 40) as u8)),
            100..=107 => style.bg = Some(Color::Ansi16((codes[i] - 100 + 8) as u8)),
            39 => style.fg = None,
            49 => style.bg = None,
            38 => {
                if let Some((c, adv)) = parse_extended(&codes[i + 1..]) {
                    style.fg = Some(c);
                    i += adv;
                }
            }
            48 => {
                if let Some((c, adv)) = parse_extended(&codes[i + 1..]) {
                    style.bg = Some(c);
                    i += adv;
                }
            }
            _ => {}
        }
        i += 1;
    }
}

/// Parse the tail of a `38`/`48` extended-color code. Returns the color and how
/// many extra codes it consumed.
fn parse_extended(rest: &[u16]) -> Option<(Color, usize)> {
    match *rest.first()? {
        5 => Some((Color::Indexed(*rest.get(1)? as u8), 2)),
        2 => {
            let r = *rest.get(1)? as u8;
            let g = *rest.get(2)? as u8;
            let b = *rest.get(3)? as u8;
            Some((Color::Rgb(r, g, b), 4))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn plain_text_splits_into_lines() {
        let doc = parse(b"alpha\nbeta\n");
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.lines[0].text(), "alpha");
        assert_eq!(doc.lines[1].text(), "beta");
        assert_eq!(doc.lines[0].spans[0].style, SpanStyle::default());
    }

    #[test]
    fn sgr_colors_and_attrs() {
        // bold red "hi", reset, then "x"
        let doc = parse(b"\x1b[1;31mhi\x1b[0mx");
        assert_eq!(doc.lines.len(), 1);
        let spans = &doc.lines[0].spans;
        assert_eq!(spans[0].text, "hi");
        assert_eq!(spans[0].style.fg, Some(Color::Ansi16(1)));
        assert!(spans[0].style.bold);
        assert_eq!(spans[1].text, "x");
        assert_eq!(spans[1].style, SpanStyle::default());
    }

    #[test]
    fn truecolor_and_256() {
        let doc = parse(b"\x1b[38;2;10;20;30mrgb\x1b[38;5;213midx");
        let spans = &doc.lines[0].spans;
        assert_eq!(spans[0].style.fg, Some(Color::Rgb(10, 20, 30)));
        assert_eq!(spans[1].style.fg, Some(Color::Indexed(213)));
    }

    #[test]
    fn skips_unknown_escapes_and_utf8_survives() {
        // An OSC hyperlink wrapper around UTF-8 text must not corrupt content.
        let doc = parse("\x1b]8;;http://x\x07café\x1b]8;;\x07".as_bytes());
        assert_eq!(doc.lines[0].text(), "café");
    }

    proptest! {
        /// For any escape-free UTF-8 text (built as newline-joined non-empty
        /// lines), parsing then concatenating each line back reproduces the input
        /// exactly — pinning the byte-accumulation / UTF-8 reassembly path across
        /// multi-byte boundaries that the hand-written cases only spot-check.
        #[test]
        fn parse_preserves_escape_free_utf8_text(
            lines in proptest::collection::vec(
                proptest::string::string_regex("[^\n\r\u{1b}]{1,24}").unwrap(),
                0..6,
            ),
        ) {
            let input = lines.join("\n");
            let doc = parse(input.as_bytes());
            let rebuilt: Vec<String> = doc.lines.iter().map(|l| l.text()).collect();
            prop_assert_eq!(rebuilt.join("\n"), input);
        }
    }
}
