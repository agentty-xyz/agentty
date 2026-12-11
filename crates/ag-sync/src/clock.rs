//! The time boundary: the clock every rule reads the current time through,
//! so staleness and last-use recording stay deterministic under test, and
//! the RFC 3339 form times take in tool answers.

use std::time::{SystemTime, UNIX_EPOCH};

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
    let (year, month, day) = civil_date(timestamp_ms / MILLISECONDS_PER_DAY);
    let seconds_of_day = (timestamp_ms % MILLISECONDS_PER_DAY) / MILLISECONDS_PER_SECOND;

    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds_of_day / 3_600,
        seconds_of_day / 60 % 60,
        seconds_of_day % 60
    )
}

/// Returns the proleptic Gregorian year, month, and day of the day `days`
/// after 1970-01-01, by Howard Hinnant's `civil_from_days` algorithm.
fn civil_date(days: u64) -> (u64, u64, u64) {
    // Shift the epoch to 0000-03-01, so leap days end each 400-year era.
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);

    (year, month, day)
}

#[cfg(test)]
#[path = "clock_test_support_test.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "clock_test.rs"]
mod tests;
