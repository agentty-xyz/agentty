//! Cost cap tests covering admission, refusal, the refused estimate, and
//! the account clones share.

use std::num::NonZeroU64;

use ag_harness::budget::{BudgetLedger, Estimate};
use ag_harness::{Cost, LimitKind, Usage};
use serde_json::json;

use super::HarnessCostCap;

/// Returns a cost of `micro_usd` priced by `pricing`.
fn cost(micro_usd: u64, pricing: &str) -> Cost {
    serde_json::from_value(json!({"micro_usd": micro_usd, "pricing": pricing}))
        .expect("a valid cost")
}

/// Returns a new cap of `micro_usd`.
fn cap(micro_usd: u64) -> HarnessCostCap {
    HarnessCostCap::new(NonZeroU64::new(micro_usd).expect("a nonzero cap"))
}

/// Returns usage the provider reported, or none for one request when
/// `unreported`.
fn usage(unreported: bool) -> Usage {
    let mut usage = Usage::default();
    usage.unreported_requests = u32::from(unreported);

    usage
}

#[tokio::test]
async fn admits_requests_within_the_cap_and_records_the_estimate_it_refuses() {
    // Arrange
    let cap = cap(1_000);
    let estimate = Estimate::new(10, 10).with_cost(cost(600, "built_in"));

    // Act
    let first = cap.reserve(estimate).await.expect("within the cap");
    cap.commit(first, &usage(false), Some(cost(700, "built_in")));
    let refused = cap.reserve(estimate).await;

    // Assert
    assert_eq!(refused.err(), Some(LimitKind::Cost));
    assert_eq!(cap.max_micro_usd(), 1_000);
    assert_eq!(cap.spent_micro_usd(), 700);
    assert_eq!(cap.refused_estimate_micro_usd(), Some(600));
}

#[tokio::test]
async fn clones_share_one_account_and_an_unpriced_refusal_records_no_estimate() {
    // Arrange
    let cap = cap(1_000);
    let clone = cap.clone();
    let other = self::cap(1_000);
    let estimate = Estimate::new(10, 10).with_cost(cost(600, "built_in"));

    // Act
    let unreported = cap.reserve(estimate).await.expect("within the cap");
    clone.commit(unreported, &usage(true), None);
    let refused = clone.reserve(estimate).await;
    let unpriced = other
        .reserve(Estimate::new(10, 10))
        .await
        .expect("unpriced");
    other.commit(unpriced, &usage(true), Some(cost(2_000, "endpoint")));
    let unpriced_refused = other.reserve(Estimate::new(10, 10)).await;

    // Assert
    assert_eq!(refused.err(), Some(LimitKind::Cost));
    assert_eq!(unpriced_refused.err(), Some(LimitKind::Cost));
    assert_eq!(other.spent_micro_usd(), 2_000);
    assert_eq!(cap.spent_micro_usd(), 600);
    assert_eq!(cap.refused_estimate_micro_usd(), Some(600));
    assert_eq!(cap, clone);
    assert_ne!(cap, other);
    assert_eq!(other.refused_estimate_micro_usd(), None);
}
