use crate::time_box::ends_at;

const HOUR_MS: u64 = 3_600_000;

#[test]
fn a_time_box_ends_whole_hours_after_the_first_claim_and_saturates() {
    // Act
    let eight = ends_at(1_000, 8);
    let none = ends_at(1_000, 0);
    let overflow = ends_at(u64::MAX - 5, 1);
    let huge = ends_at(1, u64::MAX);

    // Assert
    assert_eq!(eight, 1_000 + 8 * HOUR_MS);
    assert_eq!(none, 1_000);
    assert_eq!(overflow, u64::MAX);
    assert_eq!(huge, u64::MAX);
}
