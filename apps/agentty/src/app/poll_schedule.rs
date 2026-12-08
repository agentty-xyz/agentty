//! Poll scheduling shared by the kinds of targets the sync orchestrator polls.
//!
//! A [`PollSchedule`] decides, per target key and pass index, whether a target
//! is skipped because its last polls failed ([`FailureBackoff`]) or because
//! its result stopped changing (the idle cadence). It only counts passes; the
//! orchestrator owns what a pass polls and what a result means.

use std::collections::HashMap;
use std::hash::Hash;

/// Pass counts that shape one kind of target's schedule.
pub(crate) struct PollPolicy {
    /// Consecutive passes whose result matched the one before that move a
    /// target to the idle cadence.
    pub(crate) idle_after_unchanged: u32,
    /// Passes between two polls of an idle target.
    pub(crate) idle_interval: u64,
    /// Upper bound of passes one failing target is skipped between retries.
    pub(crate) max_backoff: u64,
}

/// What one poll of a target observed.
pub(crate) enum PollOutcome<Fingerprint> {
    /// The poll failed.
    Failed,
    /// The poll succeeded.
    Succeeded {
        /// What a later successful poll repeats while nothing changed.
        fingerprint: Fingerprint,
        /// Whether the result is about to change, which keeps the target on
        /// the full cadence even while it repeats.
        has_imminent_change: bool,
    },
}

/// Failure backoff and idle cadence of the targets of one kind, keyed by
/// `Key`.
///
/// `Fingerprint` is what a target's successful polls repeat while it is
/// unchanged. A pass index only has to grow by one per pass of the kind.
pub(crate) struct PollSchedule<Key, Fingerprint> {
    /// Idle-cadence tracking of targets whose last poll succeeded.
    cadences: HashMap<Key, Cadence<Fingerprint>>,
    /// Backoff of targets whose last poll failed.
    failures: HashMap<Key, FailureBackoff>,
    /// Pass counts of this kind of target.
    policy: PollPolicy,
}

impl<Key: Clone + Eq + Hash, Fingerprint: PartialEq> PollSchedule<Key, Fingerprint> {
    /// Creates an empty schedule that follows `policy`.
    pub(crate) fn new(policy: PollPolicy) -> Self {
        Self {
            cadences: HashMap::new(),
            failures: HashMap::new(),
            policy,
        }
    }

    /// Returns whether one failing target is still inside its backoff window
    /// at `pass_index`.
    pub(crate) fn is_backed_off(&self, key: &Key, pass_index: u64) -> bool {
        self.failures
            .get(key)
            .is_some_and(|backoff| backoff.is_backed_off(pass_index))
    }

    /// Returns whether one unchanged target waits for its next idle poll at
    /// `pass_index`.
    ///
    /// `is_same_target` tells whether the fingerprint last recorded for the
    /// target still describes the target as it is polled now. A target that
    /// changed is polled at once.
    pub(crate) fn is_idle(
        &self,
        key: &Key,
        pass_index: u64,
        is_same_target: impl FnOnce(&Fingerprint) -> bool,
    ) -> bool {
        self.cadences.get(key).is_some_and(|cadence| {
            pass_index < cadence.next_poll_pass && is_same_target(&cadence.fingerprint)
        })
    }

    /// Records the outcome of polling `key` during `pass_index` and returns
    /// the target's consecutive failure count, which is zero after a success.
    ///
    /// A success clears the failure state. A fingerprint equal to the
    /// previous one extends the unchanged run, and once the run reaches
    /// [`PollPolicy::idle_after_unchanged`] the target is polled once
    /// every [`PollPolicy::idle_interval`] passes, unless its result
    /// has an imminent change. A failure restarts the cadence and extends the
    /// backoff window exponentially.
    pub(crate) fn record(
        &mut self,
        key: &Key,
        pass_index: u64,
        outcome: PollOutcome<Fingerprint>,
    ) -> u32 {
        match outcome {
            PollOutcome::Succeeded {
                fingerprint,
                has_imminent_change,
            } => {
                self.failures.remove(key);
                self.record_cadence(key, pass_index, fingerprint, has_imminent_change);

                0
            }
            PollOutcome::Failed => {
                self.cadences.remove(key);
                let max_backoff = self.policy.max_backoff;
                let backoff = self.failures.entry(key.clone()).or_default();
                backoff.record_failure(pass_index, max_backoff);

                backoff.consecutive_failures
            }
        }
    }

    /// Drops the failure and cadence state of every key `is_active` rejects.
    pub(crate) fn retain(&mut self, is_active: impl Fn(&Key) -> bool) {
        self.cadences.retain(|key, _| is_active(key));
        self.failures.retain(|key, _| is_active(key));
    }

    /// Updates the idle cadence of one target after a successful poll.
    fn record_cadence(
        &mut self,
        key: &Key,
        pass_index: u64,
        fingerprint: Fingerprint,
        has_imminent_change: bool,
    ) {
        let unchanged_passes = self
            .cadences
            .get(key)
            .filter(|cadence| cadence.fingerprint == fingerprint)
            .map_or(0, |cadence| cadence.unchanged_passes.saturating_add(1));
        let skipped_passes =
            if unchanged_passes >= self.policy.idle_after_unchanged && !has_imminent_change {
                self.policy.idle_interval.saturating_sub(1)
            } else {
                0
            };

        self.cadences.insert(
            key.clone(),
            Cadence {
                fingerprint,
                next_poll_pass: pass_index.saturating_add(1).saturating_add(skipped_passes),
                unchanged_passes,
            },
        );
    }
}

/// Unchanged-result tracking of one target, used for the idle cadence.
struct Cadence<Fingerprint> {
    /// Latest successful result, compared with the next one.
    fingerprint: Fingerprint,
    /// Pass index from which the target is polled again.
    next_poll_pass: u64,
    /// Consecutive passes whose fingerprint matched the one before.
    unchanged_passes: u32,
}

/// Consecutive-failure tracking for one polled target, used to skip passes
/// between retries.
///
/// Review-request targets count review passes and project fetches count
/// fetch passes.
#[derive(Default)]
pub(crate) struct FailureBackoff {
    /// Number of failures since the last success.
    pub(crate) consecutive_failures: u32,
    /// Pass index at which the target may be retried.
    pub(crate) retry_after_pass: u64,
}

impl FailureBackoff {
    /// Returns whether `pass_index` is still inside the backoff window.
    pub(crate) fn is_backed_off(&self, pass_index: u64) -> bool {
        pass_index < self.retry_after_pass
    }

    /// Records one failure during `pass_index` and extends the backoff
    /// window by [`Self::skipped_passes`].
    pub(crate) fn record_failure(&mut self, pass_index: u64, max_skipped_passes: u64) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.retry_after_pass = pass_index
            .saturating_add(1)
            .saturating_add(Self::skipped_passes(
                self.consecutive_failures,
                max_skipped_passes,
            ));
    }

    /// Returns how many passes a failing target is skipped before retry.
    ///
    /// Grows exponentially (`0, 1, 3, 7, ...`) with the consecutive failure
    /// count and is capped at `max_skipped_passes`.
    pub(crate) fn skipped_passes(consecutive_failures: u32, max_skipped_passes: u64) -> u64 {
        let exponent = consecutive_failures.saturating_sub(1).min(u64::BITS - 1);

        ((1_u64 << exponent) - 1).min(max_skipped_passes)
    }
}

#[cfg(test)]
#[path = "poll_schedule_test.rs"]
mod tests;
