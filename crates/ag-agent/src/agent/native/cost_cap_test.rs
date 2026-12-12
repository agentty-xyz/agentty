//! Cost cap ledger tests covering admission, refusal, and what a settled
//! request charges.

use std::num::NonZeroU64;

use ag_contracts::CostCap;
use ag_harness::budget::{BudgetLedger, Estimate};
use ag_harness::{Cost, LimitKind, Usage};
use serde_json::json;

use super::CostCapLedger;

/// Returns a cost of `micro_usd` priced by `pricing`.
fn cost(micro_usd: u64, pricing: &str) -> Cost {
    serde_json::from_value(json!({"micro_usd": micro_usd, "pricing": pricing}))
        .expect("a valid cost")
}

/// Returns a ledger on a new cap of `micro_usd`, with the cap.
fn ledger(micro_usd: u64) -> (CostCapLedger, CostCap) {
    let cap = CostCap::new(NonZeroU64::new(micro_usd).expect("a nonzero cap"));

    (CostCapLedger { cap: cap.clone() }, cap)
}

/// Returns usage the provider reported, or none for one request when
/// `unreported`.
fn usage(unreported: bool) -> Usage {
    let mut usage = Usage::default();
    usage.unreported_requests = u32::from(unreported);

    usage
}

#[tokio::test]
async fn admits_requests_within_the_cap_and_refuses_the_one_past_it() {
    // Arrange
    let (ledger, cap) = ledger(1_000);
    let estimate = Estimate::new(10, 10).with_cost(cost(600, "built_in"));

    // Act
    let first = ledger.reserve(estimate).await.expect("within the cap");
    ledger.commit(first, &usage(false), Some(cost(700, "built_in")));
    let refused = ledger.reserve(estimate).await;

    // Assert
    assert_eq!(refused.err(), Some(LimitKind::Cost));
    assert_eq!(cap.spent_micro_usd(), 700);
    assert!(cap.refused());
}

#[tokio::test]
async fn an_unreported_request_charges_its_estimate_or_the_amount_its_endpoint_reported() {
    // Arrange
    let (ledger, cap) = ledger(10_000);
    let priced = Estimate::new(10, 10).with_cost(cost(300, "built_in"));
    let unpriced = Estimate::new(10, 10);

    // Act
    let estimated = ledger.reserve(priced).await.expect("admitted");
    ledger.commit(estimated, &usage(true), Some(cost(1, "built_in")));
    let reported = ledger.reserve(unpriced).await.expect("admitted");
    ledger.commit(reported, &usage(true), Some(cost(50, "endpoint")));
    let unknown = ledger.reserve(unpriced).await.expect("admitted");
    ledger.commit(unknown, &usage(true), None);
    let free = ledger.reserve(unpriced).await.expect("admitted");
    ledger.commit(free, &usage(false), None);

    // Assert
    assert_eq!(cap.spent_micro_usd(), 350);
    assert!(!cap.refused());
}
