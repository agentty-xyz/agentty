//! Rate-limit reset tests: each header form providers send, their
//! precedence, values that read as absent, and headers echoed in a JSON
//! error body.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use super::{reset, retry_after, rfc3339};

/// Unix seconds of [`now`].
const NOW_UNIX_SECONDS: u64 = 1_792_567_680;

/// Fixed wall-clock time resets are read against: 21 Oct 2026 07:28:00 GMT.
fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOW_UNIX_SECONDS)
}

/// Returns headers carrying each `(name, value)` of `pairs`.
fn headers(pairs: &[(&str, &[u8])]) -> HeaderMap {
    pairs
        .iter()
        .map(|(name, value)| {
            (
                HeaderName::from_bytes(name.as_bytes()).expect("valid header name"),
                HeaderValue::from_bytes(value).expect("valid header bytes"),
            )
        })
        .collect()
}

#[test]
fn reads_each_reset_header_form_relative_to_now() {
    // Arrange
    let cases: [(&str, &[u8], Duration); 17] = [
        ("retry-after", b"7", Duration::from_secs(7)),
        (
            "retry-after",
            b"Wed, 21 Oct 2026 07:28:45 GMT",
            Duration::from_secs(45),
        ),
        (
            "retry-after",
            b"Wed, 21 Oct 2015 07:28:00 GMT",
            Duration::ZERO,
        ),
        ("x-ratelimit-reset-requests", b"1s", Duration::from_secs(1)),
        ("x-ratelimit-reset-tokens", b"6m0s", Duration::from_mins(6)),
        (
            "x-ratelimit-reset-tokens",
            b" 7.66s ",
            Duration::from_millis(7_660),
        ),
        (
            "x-ratelimit-reset-requests",
            b"20ms",
            Duration::from_millis(20),
        ),
        (
            "x-ratelimit-reset-requests",
            b"1h2m3s",
            Duration::from_secs(3_723),
        ),
        ("x-ratelimit-reset", b"30", Duration::from_secs(30)),
        ("x-ratelimit-reset", b"1792567703", Duration::from_secs(23)),
        (
            "x-ratelimit-reset",
            b"1792567703000",
            Duration::from_secs(23),
        ),
        (
            "x-ratelimit-reset",
            b"1792567703.5",
            Duration::from_millis(23_500),
        ),
        ("x-ratelimit-reset", b"1792567000000", Duration::ZERO),
        (
            "anthropic-ratelimit-requests-reset",
            b"2026-10-21T07:28:23Z",
            Duration::from_secs(23),
        ),
        (
            "anthropic-ratelimit-tokens-reset",
            b"2026-10-21T09:28:30+02:00",
            Duration::from_secs(30),
        ),
        (
            "anthropic-ratelimit-input-tokens-reset",
            b"2026-10-21 02:58:10.5-04:30",
            Duration::from_secs(10),
        ),
        (
            "anthropic-ratelimit-output-tokens-reset",
            b"2026-10-21t07:27:00z",
            Duration::ZERO,
        ),
    ];

    for (name, value, expected) in cases {
        // Act
        let delay = reset(&headers(&[(name, value)]), "", now());

        // Assert
        assert_eq!(delay, Some(expected), "{name}: {value:?}");
    }
}

#[test]
fn reads_values_of_another_shape_as_absent() {
    // Arrange
    let cases: [(&str, &[u8]); 19] = [
        ("retry-after", b"soon"),
        ("retry-after", b"\xff"),
        ("x-ratelimit-reset-requests", b"5"),
        ("x-ratelimit-reset-requests", b"5x"),
        ("x-ratelimit-reset-requests", b"s"),
        ("x-ratelimit-reset-tokens", b"-1s"),
        ("x-ratelimit-reset", b"soon"),
        ("x-ratelimit-reset", b"-5"),
        ("x-ratelimit-reset", b"NaN"),
        ("x-ratelimit-reset", b"1e400"),
        ("anthropic-ratelimit-requests-reset", b"2026-10-21"),
        ("anthropic-ratelimit-requests-reset", b"2026-10-21T07:28:23"),
        ("anthropic-ratelimit-requests-reset", b"2026-10-21T07:28Z"),
        ("anthropic-ratelimit-requests-reset", b"2026-10T07:28:23Z"),
        (
            "anthropic-ratelimit-requests-reset",
            b"2026-10-21T07:28:23+02",
        ),
        (
            "anthropic-ratelimit-requests-reset",
            b"2026-10-21T07:28:23+aa:00",
        ),
        (
            "anthropic-ratelimit-requests-reset",
            b"2026-13-21T07:28:23Z",
        ),
        (
            "anthropic-ratelimit-requests-reset",
            b"1969-10-21T07:28:23Z",
        ),
        (
            "anthropic-ratelimit-requests-reset",
            b"1970-01-01T00:00:00+01:00",
        ),
    ];

    for (name, value) in cases {
        // Act
        let delay = reset(&headers(&[(name, value)]), "", now());

        // Assert
        assert_eq!(delay, None, "{name}: {value:?}");
    }
    assert_eq!(reset(&HeaderMap::new(), "", now()), None);
    assert_eq!(retry_after(&HeaderMap::new(), now()), None);
}

#[test]
fn prefers_retry_after_then_the_soonest_reset() {
    // Arrange
    let with_retry_after = headers(&[
        ("retry-after", b"40"),
        ("x-ratelimit-reset", b"5"),
        ("x-ratelimit-reset-requests", b"1s"),
    ]);
    let without_retry_after = headers(&[
        ("x-ratelimit-reset-requests", b"8m38s"),
        ("x-ratelimit-reset-tokens", b"2s"),
        (
            "anthropic-ratelimit-requests-reset",
            b"2026-10-21T07:28:23Z",
        ),
        ("x-ratelimit-reset", b"1792567703000"),
    ]);

    // Act
    let declared = reset(&with_retry_after, "", now());
    let soonest = reset(&without_retry_after, "", now());

    // Assert
    assert_eq!(declared, Some(Duration::from_secs(40)));
    assert_eq!(soonest, Some(Duration::from_secs(2)));
}

#[test]
fn reads_rfc3339_dates_across_leap_days() {
    // Arrange
    let cases = [
        ("1970-01-01T00:00:00Z", 0),
        ("2026-10-21T07:28:00Z", NOW_UNIX_SECONDS),
        ("2028-02-29T23:59:59Z", 1_835_481_599),
        ("2028-03-01T00:00:00Z", 1_835_481_600),
    ];

    for (value, unix_seconds) in cases {
        // Act
        let time = rfc3339(value);

        // Assert
        assert_eq!(
            time,
            Some(UNIX_EPOCH + Duration::from_secs(unix_seconds)),
            "{value}"
        );
    }
}

#[test]
fn reads_headers_echoed_in_a_json_error_body() {
    // Arrange
    let gateway = r#"{"error":{"message":"Rate limit exceeded: limited to 20 requests per minute for this model. Please retry shortly.","code":429,"metadata":{"headers":{"X-RateLimit-Limit":"20","X-RateLimit-Remaining":"0","X-RateLimit-Reset":"1792567703000"},"provider_name":null}}}"#;
    let cases = [
        (gateway, Some(Duration::from_secs(23))),
        (
            r#"{"error":{"details":[1],"upstream":{"bad name":"1","flag":true,"x-ratelimit-reset":1792567690}}}"#,
            Some(Duration::from_secs(10)),
        ),
        (r#"{"Retry-After":"12"}"#, Some(Duration::from_secs(12))),
        (r#"{"error":{"message":"Rate limit exceeded"}}"#, None),
        (r#"["x-ratelimit-reset", "30"]"#, None),
        ("Rate limit exceeded ...", None),
    ];

    for (body, expected) in cases {
        // Act
        let delay = reset(&HeaderMap::new(), body, now());

        // Assert
        assert_eq!(delay, expected, "{body}");
    }
}

#[test]
fn prefers_the_response_headers_over_the_body() {
    // Arrange
    let headers = headers(&[("x-ratelimit-reset-requests", b"3s")]);

    // Act
    let delay = reset(&headers, r#"{"retry-after":"50"}"#, now());

    // Assert
    assert_eq!(delay, Some(Duration::from_secs(3)));
}
