//! The time boundary: the clock every rule reads the current time through,
//! so staleness and last-use recording stay deterministic under test, and
//! the RFC 3339 form times take in tool answers.

use std::time::{SystemTime, UNIX_EPOCH};

use ag_sync_types::calendar;

/// Milliseconds in one second.
const MILLISECONDS_PER_SECOND: u64 = 1_000;

/// Milliseconds in one UTC day.
const MILLISECONDS_PER_DAY: u64 = 24 * 60 * 60 * MILLISECONDS_PER_SECOND;

/// Source of the current time.
pub trait Clock: Send + Sync {
    /// Returns the current time in milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;
}

/// The operating system's wall clock. A time before the Unix epoch reads as
/// the epoch.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            })
    }
}

/// Returns `timestamp_ms` as an RFC 3339 UTC time to the second, such as
/// `2026-11-24T10:00:00Z`.
pub fn rfc3339(timestamp_ms: u64) -> String {
    let seconds_of_day = (timestamp_ms % MILLISECONDS_PER_DAY) / MILLISECONDS_PER_SECOND;

    format!(
        "{}T{:02}:{:02}:{:02}Z",
        calendar::date(timestamp_ms),
        seconds_of_day / 3_600,
        seconds_of_day / 60 % 60,
        seconds_of_day % 60
    )
}

#[cfg(test)]
#[path = "clock_test_support_test.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "clock_test.rs"]
mod tests;
