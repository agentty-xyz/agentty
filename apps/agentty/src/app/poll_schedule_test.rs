//! Poll schedule tests.

use super::{FailureBackoff, PollOutcome, PollPolicy, PollSchedule};
use crate::app::sync::{FETCH_MAX_BACKOFF_PASSES, REVIEW_SYNC_MAX_BACKOFF_PASSES};

#[test]
/// Backoff windows grow exponentially with consecutive failures and stay
/// capped so failing targets are retried within a bounded interval.
fn failure_backoff_skipped_passes_grows_exponentially_and_caps() {
    // Arrange
    let review_cap = REVIEW_SYNC_MAX_BACKOFF_PASSES;
    let fetch_cap = FETCH_MAX_BACKOFF_PASSES;

    // Act / Assert
    assert_eq!(FailureBackoff::skipped_passes(1, review_cap), 0);
    assert_eq!(FailureBackoff::skipped_passes(2, review_cap), 1);
    assert_eq!(FailureBackoff::skipped_passes(3, review_cap), 3);
    assert_eq!(FailureBackoff::skipped_passes(4, review_cap), 7);
    assert_eq!(FailureBackoff::skipped_passes(50, review_cap), 7);
    assert_eq!(FailureBackoff::skipped_passes(5, fetch_cap), 15);
    assert_eq!(FailureBackoff::skipped_passes(u32::MAX, fetch_cap), 15);
}

/// One keyed schedule scenario: the polls recorded from pass zero and what a
/// probe at one pass then sees.
struct PollCase {
    expected_backed_off: bool,
    expected_failures: u32,
    expected_idle: bool,
    /// Whether the probed target is still the one the last result described.
    is_same_target: bool,
    name: &'static str,
    polls: Vec<PollOutcome<&'static str>>,
    probe_pass: u64,
}

/// Builds a successful poll of a target whose result is `fingerprint`.
fn succeeded(fingerprint: &'static str, has_imminent_change: bool) -> PollOutcome<&'static str> {
    PollOutcome::Succeeded {
        fingerprint,
        has_imminent_change,
    }
}

/// Returns the scenarios, under a policy that idles a target after two
/// unchanged passes for three passes and skips a failing one for at most
/// two.
fn poll_cases() -> Vec<PollCase> {
    let repeated = || (0..3).map(|_| succeeded("a", false)).collect::<Vec<_>>();
    let case = |name, polls, probe_pass| PollCase {
        expected_backed_off: false,
        expected_failures: 0,
        expected_idle: false,
        is_same_target: true,
        name,
        polls,
        probe_pass,
    };
    let failed = || (0..3).map(|_| PollOutcome::Failed).collect::<Vec<_>>();

    vec![
        PollCase {
            expected_idle: true,
            ..case("repeated result goes idle", repeated(), 4)
        },
        case(
            "idle target is polled again after the interval",
            repeated(),
            5,
        ),
        case(
            "changed result keeps the full cadence",
            vec![
                succeeded("a", false),
                succeeded("a", false),
                succeeded("b", false),
            ],
            3,
        ),
        case(
            "imminent change keeps the full cadence",
            vec![
                succeeded("a", false),
                succeeded("a", false),
                succeeded("a", true),
            ],
            3,
        ),
        PollCase {
            is_same_target: false,
            ..case("changed target is polled at once", repeated(), 4)
        },
        PollCase {
            expected_backed_off: true,
            expected_failures: 3,
            ..case("failures back off up to the cap", failed(), 4)
        },
        PollCase {
            expected_failures: 3,
            ..case("backoff ends after the window", failed(), 5)
        },
        case(
            "success clears the backoff",
            vec![
                PollOutcome::Failed,
                PollOutcome::Failed,
                PollOutcome::Failed,
                succeeded("a", false),
            ],
            4,
        ),
        PollCase {
            expected_backed_off: true,
            expected_failures: 1,
            ..case(
                "failure ends the idle cadence",
                repeated()
                    .into_iter()
                    .chain([PollOutcome::Failed])
                    .collect(),
                3,
            )
        },
    ]
}

#[test]
/// A schedule keyed by something other than a session backs failing keys
/// off, idles unchanged ones, and returns both to the full cadence when the
/// key succeeds with a new result, fails, or changes.
fn poll_schedule_tracks_backoff_and_idle_cadence_for_any_key() {
    // Arrange
    let key = (7_u32, 9_u32);

    for case in poll_cases() {
        let mut schedule = PollSchedule::<(u32, u32), &str>::new(PollPolicy {
            idle_after_unchanged: 2,
            idle_interval: 3,
            max_backoff: 2,
        });

        // Act
        let failures = (0..)
            .zip(case.polls)
            .map(|(pass_index, outcome)| schedule.record(&key, pass_index, outcome))
            .last();
        let is_backed_off = schedule.is_backed_off(&key, case.probe_pass);
        let is_idle = schedule.is_idle(&key, case.probe_pass, |_| case.is_same_target);
        schedule.retain(|retained| retained != &key);

        // Assert
        assert_eq!(failures, Some(case.expected_failures), "{}", case.name);
        assert_eq!(is_backed_off, case.expected_backed_off, "{}", case.name);
        assert_eq!(is_idle, case.expected_idle, "{}", case.name);
        assert!(!schedule.is_backed_off(&key, 0), "{}", case.name);
        assert!(!schedule.is_idle(&key, 0, |_| true), "{}", case.name);
    }
}
