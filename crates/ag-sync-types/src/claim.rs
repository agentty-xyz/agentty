//! When a claim goes stale, which a store, a roadmap, and every other reader
//! of a claim compute alike.

/// Returns the first moment, in Unix epoch milliseconds, at which a claim
/// reads as stale if nothing touches it first: the end of the quiet after
/// `last_activity_at_ms` that exceeds `stale_after_ms`, or the time its holder
/// marked it held until, whichever is later.
pub fn stale_at_ms(
    last_activity_at_ms: u64,
    held_until_ms: Option<u64>,
    stale_after_ms: u64,
) -> u64 {
    last_activity_at_ms
        .saturating_add(stale_after_ms)
        .saturating_add(1)
        .max(held_until_ms.unwrap_or(0))
}

#[cfg(test)]
#[path = "claim_test.rs"]
mod tests;
