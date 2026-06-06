//! Serialize an optional blob hash as a lowercase hex string (or `null`).
//!
//! Raw `Vec<u8>` would serialize as a JSON array of integers; hex keeps the
//! machine-readable output (`--json`) readable and matches how hashes are shown
//! elsewhere. Used via `#[serde(serialize_with = "...")]` on `Option<Vec<u8>>`
//! row fields.

use serde::Serializer;

/// Render `Option<Vec<u8>>` as `Option<String>` of lowercase hex.
pub fn serialize_opt<S>(bytes: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match bytes {
        Some(b) => {
            let mut out = String::with_capacity(b.len() * 2);
            for byte in b {
                out.push_str(&format!("{byte:02x}"));
            }
            s.serialize_some(&out)
        }
        None => s.serialize_none(),
    }
}
