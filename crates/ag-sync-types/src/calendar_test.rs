use crate::calendar::date;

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

        // Assert
        assert_eq!(text, expected, "{ms}");
    }
}
