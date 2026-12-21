//! The time box of a task: the whole hours its work may take once first
//! claimed, which Sync's stores and its readers both compute alike.

/// One hour, in milliseconds.
const HOUR_MS: u64 = 60 * 60 * 1_000;

/// Returns when a time box of `hours` ends, in milliseconds since the Unix
/// epoch: `hours` after `first_claimed_at_ms`, the time the task was first
/// claimed, saturating at the largest time.
pub fn ends_at(first_claimed_at_ms: u64, hours: u64) -> u64 {
    first_claimed_at_ms.saturating_add(hours.saturating_mul(HOUR_MS))
}

#[cfg(test)]
#[path = "time_box_test.rs"]
mod tests;
