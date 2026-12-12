//! Cost cap tests covering admission at the cap, shared spend, saturation,
//! and equality of clones.

use std::num::NonZeroU64;

use crate::CostCap;

/// Returns a cap of `micro_usd`.
fn cap(micro_usd: u64) -> CostCap {
    CostCap::new(NonZeroU64::new(micro_usd).expect("a nonzero cap"))
}

#[test]
fn admits_requests_while_the_spend_and_their_estimate_stay_within_the_cap() {
    // Arrange
    let cap = cap(1_000);
    let clone = cap.clone();

    // Act
    let first = cap.admit(1_000);
    clone.charge(600);
    let within = cap.admit(400);
    let past = cap.admit(401);

    // Assert
    assert!(first);
    assert!(within);
    assert!(!past);
    assert!(clone.refused());
    assert_eq!(cap.spent_micro_usd(), 600);
    assert_eq!(cap.max_micro_usd(), 1_000);
}

#[test]
fn admits_requests_without_an_estimate_until_the_spend_passes_the_cap() {
    // Arrange
    let cap = cap(500);

    // Act
    cap.charge(500);
    let at_cap = cap.admit(0);
    cap.charge(1);
    let past_cap = cap.admit(0);

    // Assert
    assert!(at_cap);
    assert!(!past_cap);
}

#[test]
fn spend_saturates_and_never_wraps() {
    // Arrange
    let cap = cap(u64::MAX);

    // Act
    cap.charge(u64::MAX);
    cap.charge(1);
    let admitted = cap.admit(1);

    // Assert
    assert_eq!(cap.spent_micro_usd(), u64::MAX);
    assert!(admitted);
    assert!(!cap.refused());
}

#[test]
fn clones_equal_each_other_but_not_a_separate_cap_of_the_same_size() {
    // Arrange
    let cap = cap(1);

    // Act
    let clone = cap.clone();
    let separate = self::cap(1);

    // Assert
    assert_eq!(cap, clone);
    assert_ne!(cap, separate);
    assert!(!cap.refused());
}
