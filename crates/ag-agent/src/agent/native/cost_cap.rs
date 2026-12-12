//! Harness budget ledger that draws a run's model requests from the host's
//! shared [`CostCap`].

use std::sync::Arc;

use ag_contracts::CostCap;
use ag_harness::budget::{BudgetLedger, Estimate, Reservation};
use ag_harness::catalog::PricingSource;
use ag_harness::{Cost, LimitKind, RunRequest, Usage};
use async_trait::async_trait;

/// [`BudgetLedger`] that admits each model request of a run while the
/// cap's spend and the request's estimated cost stay within it, and charges
/// the cap what the request cost once it settled.
pub(crate) struct CostCapLedger {
    cap: CostCap,
}

impl CostCapLedger {
    /// Returns `request` drawing its model requests from `cap`, or
    /// `request` unchanged without one.
    pub(crate) fn apply(request: RunRequest, cap: Option<&CostCap>) -> RunRequest {
        match cap {
            Some(cap) => request.budget(Arc::new(Self { cap: cap.clone() })),
            None => request,
        }
    }
}

#[async_trait]
impl BudgetLedger for CostCapLedger {
    /// Admits `estimate` when the cap does; a request to a model without
    /// prices is estimated at nothing.
    async fn reserve(&self, estimate: Estimate) -> Result<Reservation, LimitKind> {
        let estimate_micro_usd = estimate.cost.map_or(0, |cost| cost.micro_usd);
        if !self.cap.admit(estimate_micro_usd) {
            return Err(LimitKind::Cost);
        }

        Ok(Reservation::new(estimate, drop))
    }

    /// Charges the request's cost, as the harness's `SharedBudget` counts
    /// it: the estimated cost when the provider reported no usage, unless
    /// the endpoint reported what it charged.
    fn commit(&self, reservation: Reservation, actual: &Usage, cost: Option<Cost>) {
        let estimate = reservation.settle();
        let charged = if actual.unreported_requests > 0 {
            cost.filter(|cost| cost.pricing == PricingSource::Endpoint)
                .or(estimate.cost)
        } else {
            cost
        };
        self.cap.charge(charged.map_or(0, |cost| cost.micro_usd));
    }
}

#[cfg(test)]
#[path = "cost_cap_test.rs"]
mod tests;
