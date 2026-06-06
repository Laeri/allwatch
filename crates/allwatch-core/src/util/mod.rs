//! Small shared utilities.

pub mod logging;
pub mod size;

/// Current wall-clock time as unix seconds.
pub fn now_unix() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}
