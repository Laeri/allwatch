//! Human-friendly size and duration parsing/formatting.

use anyhow::{Result, anyhow, bail};

/// Parse a size string like `"2 GiB"`, `"5 MiB"`, or `"1024"` into bytes.
/// Binary units (1 KiB = 1024 bytes) are used.
pub fn parse_bytes(s: &str) -> Result<u64> {
    parse_size::Config::new()
        .with_binary()
        .parse_size(s.trim())
        .map_err(|e| anyhow!("invalid size {s:?}: {e}"))
}

/// Format a byte count using binary units (e.g. `2 GiB`).
pub fn format_bytes(n: u64) -> String {
    humansize::format_size(n, humansize::BINARY)
}

/// Parse a duration string like `"24h"`, `"30m"`, `"45s"`, `"2d"`, `"1w"` into seconds.
/// A bare number is interpreted as seconds.
pub fn parse_duration_secs(s: &str) -> Result<u64> {
    let s = s.trim();
    if s.is_empty() {
        bail!("empty duration");
    }
    let split = s
        .find(|c: char| !c.is_ascii_digit() && !c.is_whitespace())
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: u64 = num
        .trim()
        .parse()
        .map_err(|_| anyhow!("invalid duration {s:?}"))?;
    let mult = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
        "d" | "day" | "days" => 86_400,
        "w" | "wk" | "wks" | "week" | "weeks" => 604_800,
        other => bail!("unknown duration unit {other:?} in {s:?}"),
    };
    n.checked_mul(mult)
        .ok_or_else(|| anyhow!("duration {s:?} overflows"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_binary_sizes() {
        assert_eq!(parse_bytes("2 GiB").unwrap(), 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_bytes("5 MiB").unwrap(), 5 * 1024 * 1024);
        assert_eq!(parse_bytes("1024").unwrap(), 1024);
        assert_eq!(parse_bytes("512 KiB").unwrap(), 512 * 1024);
    }

    #[test]
    fn rejects_garbage_size() {
        assert!(parse_bytes("not-a-size").is_err());
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration_secs("24h").unwrap(), 86_400);
        assert_eq!(parse_duration_secs("30m").unwrap(), 1_800);
        assert_eq!(parse_duration_secs("45s").unwrap(), 45);
        assert_eq!(parse_duration_secs("2d").unwrap(), 172_800);
        assert_eq!(parse_duration_secs("1w").unwrap(), 604_800);
        assert_eq!(parse_duration_secs("90").unwrap(), 90);
    }

    #[test]
    fn rejects_unknown_unit() {
        assert!(parse_duration_secs("5 lightyears").is_err());
    }

    #[test]
    fn formats_binary() {
        assert!(format_bytes(1024).contains("KiB"));
    }
}
