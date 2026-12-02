//! Budget ledger unit tests: `SharedBudget` admission against its caps,
//! waiting on open reservations, commits that replace estimates with actual
//! spend, releases of dropped reservations, quota windows that refuse at
//! once and reset after their period, and the `Unlimited` default.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::task::{JoinHandle, yield_now};
use tokio::time::{advance, timeout};

use crate::budget::{
    Balance, BudgetLedger, Estimate, Quota, QuotaBalance, Reservation, SharedBudget, Unlimited,
};
use crate::catalog::PricingSource;
use crate::limit::LimitKind;
use crate::run::Usage;
use crate::usage::Cost;

/// Returns a cost of `micro_usd` from host prices.
fn cost(micro_usd: u64) -> Cost {
    Cost {
        micro_usd,
        pricing: PricingSource::Host,
    }
}

/// Returns reported usage of `input` and `output` tokens.
fn usage(input: u64, output: u64) -> Usage {
    Usage {
        input,
        output,
        ..Usage::default()
    }
}

/// Starts reserving `estimate` on a clone of `budget` and lets the
/// reservation run until it waits or finishes.
async fn spawn_reserve(
    budget: &SharedBudget,
    estimate: Estimate,
) -> JoinHandle<Result<Reservation, LimitKind>> {
    let budget = budget.clone();
    let task = tokio::spawn(async move { budget.reserve(estimate).await });
    yield_now().await;

    task
}

/// Quota window length the quota tests use.
const PERIOD: Duration = Duration::from_secs(60);

/// Reserves `estimate` on `budget` without letting time pass, so a refusal
/// shows the ledger answered at once instead of waiting.
async fn reserve_now(budget: &SharedBudget, estimate: Estimate) -> Result<Reservation, LimitKind> {
    timeout(Duration::ZERO, budget.reserve(estimate))
        .await
        .expect("a quota answers without waiting")
}

/// Returns the quota window of `budget`'s balance.
fn window(budget: &SharedBudget) -> QuotaBalance {
    budget.balance().quota.expect("budget has a quota")
}

#[tokio::test]
async fn shared_budget_refuses_an_estimate_that_passes_its_cost_cap_beside_spend() {
    // Arrange
    let budget = SharedBudget::new().with_max_micro_usd(250);
    let estimate = Estimate::new(10, 5).with_cost(cost(100));
    for _ in 0..2 {
        let reservation = budget.reserve(estimate).await.expect("estimate fits");
        budget.commit(reservation, &usage(10, 5), Some(cost(100)));
    }

    // Act
    let refused = budget.reserve(estimate).await;

    // Assert
    assert_eq!(refused.err(), Some(LimitKind::Cost));
    let balance = budget.balance();
    assert_eq!(
        (balance.spent_micro_usd, balance.reserved_micro_usd),
        (200, 0)
    );
}

#[tokio::test]
async fn shared_budget_refuses_an_estimate_that_passes_its_token_cap_alone() {
    // Arrange
    let budget = SharedBudget::new()
        .with_max_micro_usd(1_000)
        .with_max_tokens(20);

    // Act
    let admitted = budget.reserve(Estimate::new(10, 5)).await;
    let refused = budget.reserve(Estimate::new(15, 6)).await;

    // Assert
    assert_eq!(
        admitted.map(|reservation| reservation.estimate().tokens()),
        Ok(15)
    );
    assert_eq!(refused.err(), Some(LimitKind::Tokens));
}

#[tokio::test]
async fn shared_budget_checks_cost_before_tokens() {
    // Arrange
    let budget = SharedBudget::new()
        .with_max_micro_usd(50)
        .with_max_tokens(5);

    // Act
    let refused = budget
        .reserve(Estimate::new(10, 5).with_cost(cost(100)))
        .await;

    // Assert
    assert_eq!(refused.err(), Some(LimitKind::Cost));
}

#[tokio::test(start_paused = true)]
async fn a_reservation_blocked_only_by_open_reservations_waits_and_fits_once_they_settle_below_estimate()
 {
    // Arrange
    let budget = SharedBudget::new().with_max_micro_usd(250);
    let estimate = Estimate::new(10, 5).with_cost(cost(100));
    let first = budget.reserve(estimate).await.expect("estimate fits");
    let second = budget.reserve(estimate).await.expect("estimate fits");
    let waiting = spawn_reserve(&budget, estimate).await;
    let blocked = !waiting.is_finished();

    // Act
    budget.commit(first, &usage(1, 1), Some(cost(10)));
    budget.commit(second, &usage(1, 1), Some(cost(10)));
    let admitted = waiting.await.expect("reserve task");

    // Assert
    assert!(blocked, "open reservations keep the third request waiting");
    assert!(admitted.is_ok(), "the settled requests left room for it");
    let balance = budget.balance();
    assert_eq!(
        (balance.spent_micro_usd, balance.reserved_micro_usd),
        (20, 100)
    );
}

#[tokio::test(start_paused = true)]
async fn a_waiting_reservation_is_refused_once_committed_spend_leaves_no_room() {
    // Arrange
    let budget = SharedBudget::new().with_max_tokens(20);
    let open = budget.reserve(Estimate::new(10, 5)).await.expect("fits");
    let waiting = spawn_reserve(&budget, Estimate::new(10, 0)).await;
    let blocked = !waiting.is_finished();

    // Act
    budget.commit(open, &usage(12, 5), None);
    let refused = waiting.await.expect("reserve task");

    // Assert
    assert!(blocked);
    assert_eq!(refused.err(), Some(LimitKind::Tokens));
}

#[tokio::test]
async fn commit_replaces_the_estimate_with_actual_spend() {
    // Arrange
    let budget = SharedBudget::new().with_max_micro_usd(1_000);
    let reservation = budget
        .reserve(Estimate::new(100, 50).with_cost(cost(300)))
        .await
        .expect("estimate fits");

    // Act
    budget.commit(reservation, &usage(80, 20), Some(cost(120)));

    // Assert
    assert_eq!(
        budget.balance(),
        Balance {
            max_micro_usd: Some(1_000),
            max_tokens: None,
            quota: None,
            reserved_micro_usd: 0,
            reserved_tokens: 0,
            spent_micro_usd: 120,
            spent_tokens: 100,
        }
    );
}

#[tokio::test]
async fn commit_without_reported_usage_charges_the_estimate() {
    // Arrange
    let budget = SharedBudget::new();
    let reservation = budget
        .reserve(Estimate::new(100, 50).with_cost(cost(300)))
        .await
        .expect("uncapped budget admits");
    let unreported = Usage {
        unreported_requests: 1,
        ..Usage::default()
    };

    // Act
    budget.commit(reservation, &unreported, Some(cost(0)));

    // Assert
    let balance = budget.balance();
    assert_eq!((balance.spent_micro_usd, balance.spent_tokens), (300, 150));
}

#[tokio::test]
async fn commit_without_reported_usage_charges_the_cost_its_endpoint_reported() {
    // Arrange
    let budget = SharedBudget::new();
    let reservation = budget
        .reserve(Estimate::new(100, 50))
        .await
        .expect("uncapped budget admits");
    let unreported = Usage {
        unreported_requests: 1,
        ..Usage::default()
    };
    let reported = Cost {
        micro_usd: 500_000,
        pricing: PricingSource::Endpoint,
    };

    // Act
    budget.commit(reservation, &unreported, Some(reported));

    // Assert
    // The tokens stay the estimate; the reported cost replaces its cost.
    let balance = budget.balance();
    assert_eq!(
        (balance.spent_micro_usd, balance.spent_tokens),
        (500_000, 150)
    );
}

#[tokio::test]
async fn unpriced_requests_cost_nothing_against_the_cost_cap() {
    // Arrange
    let budget = SharedBudget::new().with_max_micro_usd(0);

    // Act
    let reservation = budget
        .reserve(Estimate::new(100, 50))
        .await
        .expect("an unpriced estimate costs nothing");
    budget.commit(reservation, &usage(100, 50), None);

    // Assert
    let balance = budget.balance();
    assert_eq!((balance.spent_micro_usd, balance.spent_tokens), (0, 150));
}

#[tokio::test(start_paused = true)]
async fn dropping_a_reservation_releases_it_and_wakes_waiting_reservations() {
    // Arrange
    let budget = SharedBudget::new().with_max_tokens(15);
    let reservation = budget
        .reserve(Estimate::new(10, 5))
        .await
        .expect("estimate fits");
    let waiting = spawn_reserve(&budget, Estimate::new(10, 5)).await;
    let blocked = !waiting.is_finished();

    // Act
    drop(reservation);
    let admitted = waiting.await.expect("reserve task");

    // Assert
    assert!(blocked);
    assert!(admitted.is_ok());
    assert_eq!(budget.balance().spent_tokens, 0);
}

#[tokio::test]
async fn clones_share_one_account() {
    // Arrange
    let budget = SharedBudget::new().with_max_tokens(100);
    let clone = budget.clone();

    // Act
    let reservation = clone.reserve(Estimate::new(30, 10)).await.expect("fits");
    clone.commit(reservation, &usage(30, 10), None);

    // Assert
    assert_eq!(budget.balance().spent_tokens, 40);
}

#[tokio::test]
async fn committed_spend_exceeds_the_cap_only_by_overshoot_beyond_estimates() {
    // Arrange
    let budget = SharedBudget::new().with_max_tokens(100);
    let mut overshoot = 0;

    // Act
    loop {
        let Ok(reservation) = budget.reserve(Estimate::new(30, 10)).await else {
            break;
        };
        let actual = usage(45, 10);
        overshoot += actual.input + actual.output - reservation.estimate().tokens();
        budget.commit(reservation, &actual, None);
    }

    // Assert
    let balance = budget.balance();
    assert_eq!(balance.spent_tokens, 110);
    assert!(balance.spent_tokens > 100);
    assert!(balance.spent_tokens <= 100 + overshoot);
}

#[tokio::test(start_paused = true)]
async fn a_quota_window_opens_at_the_first_reservation_and_counts_down() {
    // Arrange
    let quota = Quota::new(PERIOD).with_max_requests(5);
    let budget = SharedBudget::new().with_quota(quota);
    let unopened = window(&budget);

    // Act
    let reservation = budget.reserve(Estimate::new(1, 1)).await.expect("fits");
    advance(Duration::from_secs(20)).await;
    let counting = window(&budget);
    advance(PERIOD).await;
    let ended = window(&budget);
    drop(reservation);

    // Assert
    assert_eq!(
        unopened,
        QuotaBalance {
            micro_usd: 0,
            quota,
            requests: 0,
            resets_in: None,
            tokens: 0,
        }
    );
    assert_eq!(
        (counting.requests, counting.resets_in),
        (1, Some(Duration::from_secs(40)))
    );
    assert_eq!(ended.resets_in, Some(Duration::ZERO));
}

#[tokio::test(start_paused = true)]
async fn a_quota_refuses_a_request_past_its_request_cap_at_once_until_the_window_resets() {
    // Arrange
    let budget = SharedBudget::new().with_quota(Quota::new(PERIOD).with_max_requests(2));
    for _ in 0..2 {
        let reservation = reserve_now(&budget, Estimate::new(1, 1))
            .await
            .expect("fits");
        budget.commit(reservation, &usage(1, 1), None);
    }

    // Act
    let refused = reserve_now(&budget, Estimate::new(1, 1)).await;
    advance(Duration::from_secs(59)).await;
    let still_refused = reserve_now(&budget, Estimate::new(1, 1)).await;
    advance(Duration::from_secs(1)).await;
    let reset = reserve_now(&budget, Estimate::new(1, 1)).await;

    // Assert
    assert_eq!(refused.err(), Some(LimitKind::WindowQuota));
    assert_eq!(still_refused.err(), Some(LimitKind::WindowQuota));
    assert!(reset.is_ok(), "a new window opened after the period");
    let window = window(&budget);
    assert_eq!((window.requests, window.resets_in), (1, Some(PERIOD)));
    assert_eq!(budget.balance().spent_tokens, 4, "totals never reset");
}

#[tokio::test(start_paused = true)]
async fn a_quota_refuses_an_estimate_past_its_token_cap_beside_committed_tokens() {
    // Arrange
    let budget = SharedBudget::new().with_quota(Quota::new(PERIOD).with_max_tokens(30));
    let estimate = Estimate::new(10, 5);
    let first = reserve_now(&budget, estimate).await.expect("fits");
    // Requests in flight do not count against the window's token cap.
    let second = reserve_now(&budget, estimate).await.expect("fits");
    budget.commit(first, &usage(10, 5), None);
    budget.commit(second, &usage(10, 5), None);

    // Act
    let refused = reserve_now(&budget, estimate).await;

    // Assert
    assert_eq!(refused.err(), Some(LimitKind::WindowQuota));
    assert_eq!(window(&budget).tokens, 30);
}

#[tokio::test(start_paused = true)]
async fn a_quota_charges_unreported_requests_their_estimate_against_its_cost_cap() {
    // Arrange
    let budget = SharedBudget::new().with_quota(Quota::new(PERIOD).with_max_micro_usd(250));
    let estimate = Estimate::new(10, 5).with_cost(cost(100));
    let unreported = Usage {
        unreported_requests: 1,
        ..Usage::default()
    };
    for _ in 0..2 {
        let reservation = reserve_now(&budget, estimate).await.expect("fits");
        budget.commit(reservation, &unreported, None);
    }

    // Act
    let refused = reserve_now(&budget, estimate).await;

    // Assert
    assert_eq!(refused.err(), Some(LimitKind::WindowQuota));
    let window = window(&budget);
    assert_eq!((window.micro_usd, window.tokens), (200, 30));
}

#[tokio::test(start_paused = true)]
async fn a_request_dropped_unsent_gives_its_slot_back_only_in_its_own_window() {
    // Arrange
    let budget = SharedBudget::new().with_quota(Quota::new(PERIOD).with_max_requests(1));
    let dropped = reserve_now(&budget, Estimate::new(1, 1))
        .await
        .expect("fits");
    drop(dropped);
    let stale = reserve_now(&budget, Estimate::new(1, 1))
        .await
        .expect("the dropped request gave its slot back");
    advance(PERIOD).await;
    let current = reserve_now(&budget, Estimate::new(1, 1))
        .await
        .expect("a new window opened");

    // Act
    drop(stale);
    let refused = reserve_now(&budget, Estimate::new(1, 1)).await;

    // Assert
    assert_eq!(refused.err(), Some(LimitKind::WindowQuota));
    assert_eq!(window(&budget).requests, 1);
    assert_eq!(budget.balance().reserved_tokens, 2);
    drop(current);
}

#[tokio::test(start_paused = true)]
async fn a_replaced_quota_never_takes_back_a_slot_from_an_earlier_window() {
    // Arrange
    let budget = SharedBudget::new().with_quota(Quota::new(PERIOD).with_max_requests(1));
    let earlier = reserve_now(&budget, Estimate::new(1, 1))
        .await
        .expect("fits");
    let budget = budget.with_quota(Quota::new(PERIOD).with_max_requests(1));
    let current = reserve_now(&budget, Estimate::new(1, 1))
        .await
        .expect("the new quota opened a new window");

    // Act
    drop(earlier);
    let refused = reserve_now(&budget, Estimate::new(1, 1)).await;

    // Assert
    assert_eq!(refused.err(), Some(LimitKind::WindowQuota));
    assert_eq!(window(&budget).requests, 1);
    drop(current);
}

#[tokio::test(start_paused = true)]
async fn a_quota_refuses_an_estimate_past_its_token_cap_alone_in_every_window() {
    // Arrange
    let budget = SharedBudget::new().with_quota(Quota::new(PERIOD).with_max_tokens(10));
    let estimate = Estimate::new(5, 6);
    let first = reserve_now(&budget, estimate).await;
    advance(PERIOD).await;

    // Act
    let after_reset = reserve_now(&budget, estimate).await;

    // Assert
    assert_eq!(first.err(), Some(LimitKind::WindowQuota));
    assert_eq!(after_reset.err(), Some(LimitKind::WindowQuota));
    assert_eq!(window(&budget).requests, 0);
}

#[tokio::test(start_paused = true)]
async fn a_commit_after_the_period_counts_in_a_new_window() {
    // Arrange
    let budget = SharedBudget::new().with_quota(Quota::new(PERIOD).with_max_tokens(100));
    let reservation = reserve_now(&budget, Estimate::new(10, 5))
        .await
        .expect("fits");
    advance(PERIOD).await;

    // Act
    budget.commit(reservation, &usage(10, 5), None);

    // Assert
    let window = window(&budget);
    assert_eq!(
        (window.requests, window.tokens, window.resets_in),
        (0, 15, Some(PERIOD))
    );
}

#[tokio::test(start_paused = true)]
async fn a_zero_period_quota_opens_a_new_window_for_every_reservation() {
    // Arrange
    let budget = SharedBudget::new().with_quota(Quota::new(Duration::ZERO).with_max_requests(1));

    // Act
    let first = reserve_now(&budget, Estimate::new(1, 1)).await;
    let second = reserve_now(&budget, Estimate::new(1, 1)).await;

    // Assert
    assert!(first.is_ok() && second.is_ok());
    let window = window(&budget);
    assert_eq!(
        (window.requests, window.resets_in),
        (1, Some(Duration::ZERO))
    );
}

#[tokio::test(start_paused = true)]
async fn a_quota_without_caps_never_refuses() {
    // Arrange
    let budget = SharedBudget::new().with_quota(Quota::new(PERIOD));
    let huge = Estimate::new(u64::MAX, u64::MAX).with_cost(cost(u64::MAX));

    // Act
    let mut reservations = Vec::new();
    for _ in 0..3 {
        reservations.push(reserve_now(&budget, huge).await);
    }

    // Assert
    assert!(reservations.iter().all(Result::is_ok));
    assert_eq!(window(&budget).requests, 3);
}

#[tokio::test(start_paused = true)]
async fn total_caps_are_checked_before_the_quota_and_still_wait_for_open_reservations() {
    // Arrange
    let budget = SharedBudget::new()
        .with_max_tokens(15)
        .with_quota(Quota::new(PERIOD).with_max_requests(2));
    let open = reserve_now(&budget, Estimate::new(10, 5))
        .await
        .expect("fits");
    let past_total = reserve_now(&budget, Estimate::new(20, 0)).await;
    let waiting = spawn_reserve(&budget, Estimate::new(10, 5)).await;
    let blocked = !waiting.is_finished();

    // Act
    drop(open);
    let admitted = waiting.await.expect("reserve task");

    // Assert
    assert_eq!(past_total.err(), Some(LimitKind::Tokens));
    assert!(blocked, "the open reservation keeps the request waiting");
    assert!(admitted.is_ok());
    assert_eq!(window(&budget).requests, 1);
}

#[tokio::test(start_paused = true)]
async fn a_quota_refuses_at_once_a_request_the_total_caps_would_keep_waiting() {
    // Arrange
    let budget = SharedBudget::new()
        .with_max_tokens(15)
        .with_quota(Quota::new(PERIOD).with_max_requests(1));
    let open = reserve_now(&budget, Estimate::new(10, 5))
        .await
        .expect("fits");

    // Act
    let refused = reserve_now(&budget, Estimate::new(10, 5)).await;

    // Assert
    assert_eq!(refused.err(), Some(LimitKind::WindowQuota));
    drop(open);
}

#[test]
fn quota_builders_set_each_cap() {
    // Arrange
    let quota = Quota::new(PERIOD);

    // Act
    let capped = quota
        .with_max_requests(1)
        .with_max_tokens(2)
        .with_max_micro_usd(3);

    // Assert
    assert_eq!(
        (quota.max_requests, quota.max_tokens, quota.max_micro_usd),
        (None, None, None)
    );
    assert_eq!(
        (
            capped.max_requests,
            capped.max_tokens,
            capped.max_micro_usd,
            capped.period
        ),
        (Some(1), Some(2), Some(3), PERIOD)
    );
}

#[tokio::test]
async fn unlimited_admits_saturating_estimates_while_others_are_open() {
    // Arrange
    let ledger = Unlimited;
    let huge = Estimate::new(u64::MAX, u64::MAX).with_cost(cost(u64::MAX));

    // Act
    let first = ledger.reserve(huge).await.expect("unlimited admits");
    let second = ledger.reserve(huge).await.expect("unlimited admits again");
    ledger.commit(first, &usage(1, 1), None);

    // Assert
    assert_eq!(second.estimate().tokens(), u64::MAX);
}

#[test]
fn a_reservation_runs_its_release_only_when_dropped_unsettled() {
    // Arrange
    let released = Arc::new(AtomicU64::new(0));
    let reservation = |released: &Arc<AtomicU64>| {
        let released = Arc::clone(released);

        Reservation::new(Estimate::new(3, 4), move |estimate| {
            released.fetch_add(estimate.tokens(), Ordering::SeqCst);
        })
    };

    // Act
    let settled = reservation(&released).settle();
    drop(reservation(&released));

    // Assert
    assert_eq!(settled, Estimate::new(3, 4));
    assert_eq!(released.load(Ordering::SeqCst), 7);
    assert_eq!(
        format!("{:?}", reservation(&released)),
        "Reservation { estimate: Estimate { cost: None, input_tokens: 3, output_tokens: 4 }, .. }"
    );
}
