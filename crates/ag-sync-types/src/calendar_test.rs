use crate::calendar::{date, instant};

/// 2026-12-24T00:00:00Z.
const CHRISTMAS_EVE_MS: u64 = 1_798_070_400_000;

/// One hour, in milliseconds.
const HOUR_MS: u64 = 3_600_000;

#[test]
fn a_time_reads_as_its_utc_calendar_date() {
    // Arrange
    let cases = [
        (0, "1970-01-01"),
        (86_399_999, "1970-01-01"),
        (86_400_000, "1970-01-02"),
        (951_782_400_000, "2000-02-29"),
        (951_868_800_000, "2000-03-01"),
        (1_709_164_800_000, "2024-02-29"),
        (1_798_675_200_000, "2026-12-31"),
        (1_798_761_600_000, "2027-01-01"),
        (4_102_444_800_000, "2100-01-01"),
    ];

    for (ms, expected) in cases {
        // Act
        let text = date(ms);
        let day = instant(expected);

        // Assert
        assert_eq!(text, expected, "{ms}");
        assert_eq!(day, Some(ms - ms % 86_400_000), "{expected}");
    }
}

#[test]
fn a_date_is_the_start_of_its_day_in_utc_and_a_time_counts_its_zone() {
    // Arrange
    let nine = CHRISTMAS_EVE_MS + 9 * HOUR_MS;
    let cases = [
        ("2026-12-24", CHRISTMAS_EVE_MS),
        (" 2026-12-24\n", CHRISTMAS_EVE_MS),
        ("2026-12-24T09:00:00Z", nine),
        ("2026-12-24t09:00:00z", nine),
        ("2026-12-24 09:00:00Z", nine),
        ("2026-12-24T09:00:00.123456Z", nine),
        ("2026-12-24T11:30:00+02:30", nine),
        ("2026-12-24T01:00:00-08:00", nine),
        ("2026-12-24T09:00:00.5+00:00", nine),
        (
            "2026-12-24T23:59:59Z",
            CHRISTMAS_EVE_MS + 24 * HOUR_MS - 1_000,
        ),
        ("1970-01-01T00:00:00Z", 0),
    ];

    for (text, expected) in cases {
        // Act
        let read = instant(text);

        // Assert
        assert_eq!(read, Some(expected), "{text}");
    }
}

#[test]
fn a_text_that_names_no_time_reads_as_none() {
    // Arrange
    let cases = [
        "",
        "tomorrow",
        "2026-12",
        "24-12-2026",
        "2026/12/24",
        "2026-12-24T",
        "2026-12-24X09:00:00Z",
        "2026-12-24T09:00Z",
        "2026-12-24T09:00:00",
        "2026-12-24T09.00.00Z",
        "2026-12-24T24:00:00Z",
        "2026-12-24T09:60:00Z",
        "2026-12-24T09:00:60Z",
        "2026-12-24T+9:00:00Z",
        "2026-12-24T09:00:00.Z",
        "2026-12-24T09:00:00 UTC",
        "2026-12-24T09:00:00+0200",
        "2026-12-24T09:00:00+24:00",
        "2026-12-24T09:00:00-2:00",
        "2026-00-24",
        "2026-13-24",
        "2026-12-00",
        "2026-12-32",
        "2026-02-29",
        "0000-01-01",
        "1969-12-31",
        "1970-01-01T00:00:00+01:00",
        "2026-12-2\u{e9}",
        "2026-1\u{e9}-24",
    ];

    for text in cases {
        // Act
        let read = instant(text);

        // Assert
        assert_eq!(read, None, "{text}");
    }
}
