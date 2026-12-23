use crate::claim::stale_at_ms;

#[test]
fn a_claim_goes_stale_at_the_later_of_its_quiets_end_and_its_held_until_time() {
    // Arrange
    let cases = [
        (100, None, 10, 111),
        (100, Some(50), 10, 111),
        (100, Some(111), 10, 111),
        (100, Some(112), 10, 112),
        (u64::MAX, None, 10, u64::MAX),
        (100, None, u64::MAX, u64::MAX),
    ];

    for (last_activity, held_until, stale_after, expected) in cases {
        // Act
        let stale_at = stale_at_ms(last_activity, held_until, stale_after);

        // Assert
        assert_eq!(
            stale_at, expected,
            "{last_activity} {held_until:?} {stale_after}"
        );
    }
}
