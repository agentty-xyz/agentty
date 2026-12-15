//! Cost cap shared by every in-process harness run of one host.

use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, PoisonError};

use ag_harness::budget::{BudgetLedger, Estimate, Reservation, SharedBudget};
use ag_harness::{Cost, LimitKind, RunRequest, Usage};
use async_trait::async_trait;

/// Cap on what the model requests of in-process harness runs may cost
/// together. Clones share one account, so session turns, their follow-up
/// work, and utility prompts given the same cap draw from it together.
///
/// The cap is a harness [`SharedBudget`]: each request reserves its
/// estimated cost before it is sent and is charged what it cost once it
/// settles. A request whose estimate, beside what is spent, would pass the
/// cap is refused, which ends its run with a `budget_exhausted` failure on
/// the `cost` limit, or, for a delegated child's request, only its
/// `delegate` call; one that only open reservations keep out waits for
/// them. Spend therefore passes the cap only by what requests cost beyond
/// their estimates. An estimate reserves the model's whole output limit, so
/// a cap below one request's estimate refuses the first request, and
/// requests to a model without prices count only what their endpoint
/// reported it charged.
#[derive(Clone, Debug)]
pub struct HarnessCostCap {
    budget: SharedBudget,
    max_micro_usd: u64,
    /// Estimated micro-USD of the latest priced request the cap refused.
    refused_estimate: Arc<Mutex<Option<u64>>>,
}

impl HarnessCostCap {
    /// Creates a cap of `max_micro_usd` with nothing spent.
    pub fn new(max_micro_usd: NonZeroU64) -> Self {
        let max_micro_usd = max_micro_usd.get();

        Self {
            budget: SharedBudget::new().with_max_micro_usd(max_micro_usd),
            max_micro_usd,
            refused_estimate: Arc::default(),
        }
    }

    /// Returns the cap in micro-USD.
    pub fn max_micro_usd(&self) -> u64 {
        self.max_micro_usd
    }

    /// Returns what the settled requests cost, in micro-USD.
    pub fn spent_micro_usd(&self) -> u64 {
        self.budget.balance().spent_micro_usd
    }

    /// Returns the estimated cost, in micro-USD, of the latest priced
    /// request the cap refused, or `None` while it refused none; a request
    /// to a model without prices carries no estimated cost.
    pub fn refused_estimate_micro_usd(&self) -> Option<u64> {
        *self
            .refused_estimate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns `request` drawing its model requests from `cap`, or
    /// `request` unchanged without one.
    pub(crate) fn apply(request: RunRequest, cap: Option<&Self>) -> RunRequest {
        match cap {
            Some(cap) => request.budget(Arc::new(cap.clone())),
            None => request,
        }
    }
}

impl PartialEq for HarnessCostCap {
    /// Two caps are equal when they share one account.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.refused_estimate, &other.refused_estimate)
    }
}

impl Eq for HarnessCostCap {}

#[async_trait]
impl BudgetLedger for HarnessCostCap {
    /// Reserves `estimate` from the shared budget, recording its cost when
    /// the cap refuses a priced request.
    async fn reserve(&self, estimate: Estimate) -> Result<Reservation, LimitKind> {
        let reserved = self.budget.reserve(estimate).await;
        if let (Err(LimitKind::Cost), Some(cost)) = (&reserved, estimate.cost) {
            *self
                .refused_estimate
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(cost.micro_usd);
        }

        reserved
    }

    fn commit(&self, reservation: Reservation, actual: &Usage, cost: Option<Cost>) {
        self.budget.commit(reservation, actual, cost);
    }
}

#[cfg(test)]
#[path = "cost_cap_test.rs"]
mod tests;
