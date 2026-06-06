//! Tiny helper that keeps the `--json`-vs-human branching out of the handlers.
//!
//! Handlers compute a serializable value and pass a closure that prints the
//! human form; [`emit`] picks one based on the global `--json` flag.

use anyhow::{Context, Result};
use serde::Serialize;

/// Emit `value` as pretty JSON when `json`, otherwise run `human`.
pub fn emit<T: Serialize>(json: bool, value: &T, human: impl FnOnce()) -> Result<()> {
    if json {
        let s = serde_json::to_string_pretty(value).context("serializing JSON output")?;
        println!("{s}");
    } else {
        human();
    }
    Ok(())
}
