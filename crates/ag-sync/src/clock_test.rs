use super::test_support::{ManualClock, TEST_NOW_MS};
use super::{Clock, SystemClock, rfc3339};

#[test]
fn system_clock_reads_a_time_after_the_test_epoch() {
    // Arrange
    let clock = SystemClock;

    // Act
    let now_ms = clock.now_ms();

    // Assert
    assert!(now_ms > 1_700_000_000_000, "{now_ms}");
}

#[test]
fn rfc3339_formats_utc_times_to_the_second() {
    // Arrange
    let cases = [
        (0, "1970-01-01T00:00:00Z"),
        (TEST_NOW_MS, "2026-11-24T10:00:00Z"),
        (951_782_400_999, "2000-02-29T00:00:00Z"),
        (1_709_251_199_000, "2024-02-29T23:59:59Z"),
        (1_735_689_599_000, "2024-12-31T23:59:59Z"),
    ];

    for (timestamp_ms, expected) in cases {
        // Act
        let formatted = rfc3339(timestamp_ms);

        // Assert
        assert_eq!(formatted, expected);
    }
}

#[test]
fn manual_clock_moves_only_when_advanced() {
    // Arrange
    let clock = ManualClock::new();

    // Act
    let before = clock.now_ms();
    clock.advance(1_500);

    // Assert
    assert_eq!(before, TEST_NOW_MS);
    assert_eq!(clock.now_ms(), TEST_NOW_MS + 1_500);
}
