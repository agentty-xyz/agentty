//! Retry policy tests for retried kinds, budgets, backoff, jitter, and
//! `Retry-After` parsing.

use std::time::{Duration, SystemTime};

use reqwest::StatusCode;
use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};

use super::{Jitter, RetryKind, RetryPolicy};

/// Fixed wall-clock time HTTP dates are read against.
fn now() -> SystemTime {
    httpdate::parse_http_date("Wed, 21 Oct 2026 07:28:00 GMT").expect("fixture date parses")
}

/// Returns headers carrying `Retry-After: value`.
fn retry_after_headers(value: &[u8]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        RETRY_AFTER,
        HeaderValue::from_bytes(value).expect("valid header bytes"),
    );

    headers
}

#[test]
fn classifies_retryable_statuses() {
    // Arrange
    let cases = [
        (429, Some(RetryKind::RateLimited)),
        (500, Some(RetryKind::ServerError)),
        (502, Some(RetryKind::ServerError)),
        (503, Some(RetryKind::ServerError)),
        (504, Some(RetryKind::ServerError)),
        (529, Some(RetryKind::Overloaded)),
        (400, None),
        (401, None),
        (402, None),
        (501, None),
    ];

    for (status, expected) in cases {
        // Act
        let kind = RetryKind::of_status(StatusCode::from_u16(status).expect("valid status"));

        // Assert
        assert_eq!(kind, expected, "{status}");
    }
}

#[test]
fn default_policy_retries_every_transient_status_and_two_connection_failures() {
    // Arrange
    let policy = RetryPolicy::default();

    // Act / Assert
    for kind in [RetryKind::ServerError, RetryKind::Overloaded] {
        assert!(policy.allows(kind, 4, 0), "{kind:?}");
        assert!(!policy.allows(kind, 5, 0), "{kind:?}");
    }
    assert!(policy.allows(RetryKind::RateLimited, 5, 2));
    assert!(policy.allows(RetryKind::Connection, 5, 1));
    assert!(!policy.allows(RetryKind::Connection, 0, 2));
}

#[test]
fn rate_limit_delay_waits_until_the_reset_plus_a_jittered_margin() {
    // Arrange
    let default = RetryPolicy::default();
    let exact = default.with_jitter(Jitter::None);
    let full = default.with_jitter(Jitter::Full);
    let reset = Some(Duration::from_secs(23));
    let cases = [
        (default, 0, reset, 0.5, Duration::from_millis(23_750)),
        (exact, 0, reset, 0.5, Duration::from_secs(24)),
        (full, 0, reset, 0.0, Duration::from_secs(23)),
        (
            default,
            0,
            Some(Duration::from_mins(10)),
            1.0,
            Duration::from_secs(601),
        ),
        // A reset already past still waits the doubling backoff.
        (exact, 3, Some(Duration::ZERO), 0.5, Duration::from_secs(8)),
    ];

    for (policy, retry, reset, sample, expected) in cases {
        // Act
        let delay =
            policy.rate_limit_delay(retry, Duration::ZERO, Duration::from_mins(4), reset, sample);

        // Assert
        assert_eq!(delay, Some(expected), "{retry} {reset:?} {sample}");
    }
}

#[test]
fn rate_limit_backoff_past_a_stale_reset_spends_the_backoff_share() {
    // Arrange
    let policy = RetryPolicy::default().with_jitter(Jitter::None);
    let stale = Some(Duration::ZERO);
    let ahead = Some(Duration::from_secs(23));
    let spent = Duration::from_mins(5);
    let nearly_spent = Duration::from_secs(297);

    // Act / Assert
    assert!(policy.is_rate_limit_backoff(0, None, 0.0));
    assert!(policy.is_rate_limit_backoff(3, stale, 0.0));
    // The first backoff is no longer than the reset's margin.
    assert!(!policy.is_rate_limit_backoff(0, stale, 0.0));
    assert!(!policy.is_rate_limit_backoff(3, ahead, 0.0));
    assert_eq!(policy.rate_limit_delay(3, spent, spent, stale, 0.0), None);
    assert_eq!(
        policy.rate_limit_delay(3, nearly_spent, nearly_spent, stale, 0.0),
        Some(Duration::from_secs(3))
    );
    // A reset still ahead is waited out whatever the backoff spent.
    assert_eq!(
        policy.rate_limit_delay(3, spent, spent, ahead, 0.0),
        Some(Duration::from_secs(24))
    );
}

#[test]
fn rate_limit_delay_without_a_reset_doubles_to_thirty_seconds_within_its_share() {
    // Arrange
    let policy = RetryPolicy::default().with_jitter(Jitter::None);
    let mut waited = Duration::ZERO;
    let mut delays = Vec::new();

    // Act
    while let Some(delay) = policy.rate_limit_delay(
        u32::try_from(delays.len()).expect("few retries"),
        waited,
        waited,
        None,
        0.5,
    ) {
        waited += delay;
        delays.push(delay.as_secs());
    }

    // Assert
    assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30, 30, 30, 30, 30, 30, 30, 29]);
    assert_eq!(waited, Duration::from_mins(5));
}

#[test]
fn rate_limit_delay_fails_past_its_total_wait_backoff_share_or_retries() {
    // Arrange
    let none = Duration::ZERO;
    let policy = RetryPolicy::default().with_jitter(Jitter::None);
    let raised = policy.with_max_backoff(Duration::from_hours(1));
    let short = policy.with_max_rate_limit_wait(Duration::from_secs(10));
    let patient = policy.with_max_rate_limit_backoff_wait(Duration::from_mins(10));
    let waited = Duration::from_secs(850);
    let seconds = |seconds| Some(Duration::from_secs(seconds));

    // Act / Assert
    // A reported reset is waited out up to the fifteen-minute total.
    assert_eq!(
        policy.rate_limit_delay(0, none, none, seconds(900), 0.0),
        seconds(900)
    );
    assert_eq!(
        policy.rate_limit_delay(0, none, none, seconds(901), 0.0),
        None
    );
    assert_eq!(
        policy.rate_limit_delay(0, waited, none, seconds(51), 0.0),
        None
    );
    // The margin never carries a wait past the total.
    assert_eq!(
        policy.rate_limit_delay(0, waited, none, seconds(50), 0.0),
        seconds(50)
    );
    assert_eq!(
        policy.rate_limit_delay(0, Duration::from_mins(15), none, seconds(0), 0.0),
        None
    );
    // The backoff has its own share, which waits on reported resets leave
    // unspent and which never passes what is left of the total.
    assert_eq!(
        policy.rate_limit_delay(0, Duration::from_mins(5), Duration::from_mins(5), None, 0.0),
        None
    );
    assert_eq!(
        policy.rate_limit_delay(0, Duration::from_mins(5), none, None, 0.0),
        seconds(1)
    );
    assert_eq!(
        policy.rate_limit_delay(9, waited, none, None, 0.0),
        seconds(30)
    );
    assert_eq!(
        policy.rate_limit_delay(9, Duration::from_secs(890), none, None, 0.0),
        seconds(10)
    );
    assert_eq!(
        patient.rate_limit_delay(12, none, Duration::from_mins(9), None, 0.0),
        seconds(30)
    );
    assert_eq!(
        policy.rate_limit_delay(29, none, none, None, 0.0),
        seconds(30)
    );
    assert_eq!(policy.rate_limit_delay(30, none, none, None, 0.0), None);
    assert_eq!(
        raised.rate_limit_delay(12, none, none, None, 0.0),
        seconds(300)
    );
    assert_eq!(
        short.rate_limit_delay(0, none, none, seconds(11), 0.0),
        None
    );
    assert_eq!(
        policy
            .with_max_rate_limit_backoff_wait(none)
            .rate_limit_delay(0, none, none, None, 0.0),
        None
    );
}

#[test]
fn default_policy_spreads_its_backoff_by_equal_jitter() {
    // Arrange
    let policy = RetryPolicy::default();

    // Act / Assert
    assert_eq!(
        policy.status_delay(0, None, 0.0),
        Duration::from_millis(500)
    );
    assert_eq!(
        policy.status_delay(1, None, 0.5),
        Duration::from_millis(1_500)
    );
    assert_eq!(
        policy.status_delay(0, Some(Duration::from_secs(1)), 0.0),
        Duration::from_secs(1)
    );
    assert_eq!(policy.connection_delay(1.0), Duration::from_secs(1));
}

#[test]
fn opt_ins_and_budgets_select_what_is_retried() {
    // Arrange
    let policy = RetryPolicy::default()
        .with_retried(RetryKind::ServerError, true)
        .with_retried(RetryKind::Overloaded, true)
        .with_max_attempts(3)
        .with_max_connection_retries(2);
    let none = RetryPolicy::none();
    let single = RetryPolicy::default().with_max_attempts(0);
    let without_rate_limits = RetryPolicy::default().with_retried(RetryKind::RateLimited, false);

    // Act / Assert
    assert!(policy.allows(RetryKind::ServerError, 1, 0));
    assert!(policy.allows(RetryKind::Overloaded, 1, 0));
    assert!(!policy.allows(RetryKind::Overloaded, 2, 0));
    assert!(policy.allows(RetryKind::Connection, 0, 1));
    assert!(!policy.allows(RetryKind::Connection, 0, 2));
    for kind in [
        RetryKind::RateLimited,
        RetryKind::ServerError,
        RetryKind::Overloaded,
        RetryKind::Connection,
    ] {
        assert!(!none.allows(kind, 0, 0), "{kind:?}");
    }
    assert!(!single.allows(RetryKind::ServerError, 0, 0));
    assert!(single.allows(RetryKind::RateLimited, 0, 0));
    assert!(!without_rate_limits.allows(RetryKind::RateLimited, 0, 0));
    assert!(without_rate_limits.allows(RetryKind::Connection, 0, 0));
}

#[test]
fn status_delay_doubles_to_its_cap_or_waits_the_longer_retry_after() {
    // Arrange
    let policy = RetryPolicy::default().with_jitter(Jitter::None);
    let cases = [
        (0, None, Duration::from_secs(1)),
        (1, None, Duration::from_secs(2)),
        (2, Some(Duration::from_secs(1)), Duration::from_secs(4)),
        (0, Some(Duration::from_secs(30)), Duration::from_secs(30)),
        (9, None, Duration::from_secs(5)),
        (40, None, Duration::from_secs(5)),
    ];

    for (retry, retry_after, expected) in cases {
        // Act
        let delay = policy.status_delay(retry, retry_after, 0.5);

        // Assert
        assert_eq!(delay, expected, "{retry} {retry_after:?}");
    }
}

#[test]
fn jitter_spreads_the_backoff_but_never_a_retry_after() {
    // Arrange
    let full = RetryPolicy::default()
        .with_base_delay(Duration::from_secs(4))
        .with_max_backoff(Duration::from_secs(8))
        .with_jitter(Jitter::Full);
    let equal = full.with_jitter(Jitter::Equal);

    // Act / Assert
    assert_eq!(full.status_delay(0, None, 0.25), Duration::from_secs(1));
    assert_eq!(full.status_delay(1, None, 0.0), Duration::ZERO);
    assert_eq!(
        full.status_delay(0, Some(Duration::from_secs(3)), 0.0),
        Duration::from_secs(3)
    );
    assert_eq!(equal.status_delay(0, None, 0.5), Duration::from_secs(3));
    assert_eq!(equal.status_delay(0, None, 2.0), Duration::from_secs(4));
    assert_eq!(full.connection_delay(0.5), Duration::from_secs(2));
    assert_eq!(
        RetryPolicy::default()
            .with_jitter(Jitter::None)
            .connection_delay(0.9),
        Duration::from_secs(1)
    );
}

#[test]
fn retry_after_reads_capped_delta_seconds_and_http_dates() {
    // Arrange
    let policy = RetryPolicy::default();
    let cases: [(&[u8], Option<Duration>); 9] = [
        (b"7", Some(Duration::from_secs(7))),
        (b" 0 ", Some(Duration::ZERO)),
        (b"18446744073709551615", Some(Duration::from_mins(1))),
        (
            b"Wed, 21 Oct 2026 07:28:45 GMT",
            Some(Duration::from_secs(45)),
        ),
        (
            b"Wednesday, 21-Oct-26 07:28:30 GMT",
            Some(Duration::from_secs(30)),
        ),
        (
            b"Wed, 21 Oct 2026 09:00:00 GMT",
            Some(Duration::from_mins(1)),
        ),
        (b"Wed, 21 Oct 2015 07:28:00 GMT", Some(Duration::ZERO)),
        (b"soon", None),
        (b"\xff", None),
    ];

    for (value, expected) in cases {
        // Act
        let delay = policy.retry_after(&retry_after_headers(value), now());

        // Assert
        assert_eq!(delay, expected, "{value:?}");
    }
    assert_eq!(policy.retry_after(&HeaderMap::new(), now()), None);
    assert_eq!(
        policy
            .with_max_retry_after(Duration::from_secs(10))
            .retry_after(&retry_after_headers(b"30"), now()),
        Some(Duration::from_secs(10))
    );
}
