//! Shared cap on what the model requests of a host's harness runs may cost.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Most the model requests of in-process harness runs may cost together, in
/// millionths of a US dollar, shared by every clone.
///
/// An adapter asks [`Self::admit`] before each model request with the
/// request's estimated cost and sends it only when admitted; once the request
/// settled, it adds the request's cost with [`Self::charge`]. A request is
/// refused once the spend so far and its estimate together pass the cap, so
/// a request whose actual cost exceeds its estimate can take the spend past
/// the cap. Requests in flight do not count against one another, so runs
/// sharing a cap in parallel can each pass it by what their requests in
/// flight cost. A request priced at nothing before it is answered, such as
/// one to a model without prices, is admitted until the spend passes the
/// cap.
///
/// Clones compare equal only when they share one account.
#[derive(Clone, Debug)]
pub struct CostCap {
    account: Arc<Account>,
}

impl CostCap {
    /// Creates a cap of `max_micro_usd` with nothing spent.
    pub fn new(max_micro_usd: NonZeroU64) -> Self {
        Self {
            account: Arc::new(Account {
                max_micro_usd: max_micro_usd.get(),
                refused: AtomicBool::new(false),
                spent_micro_usd: AtomicU64::new(0),
            }),
        }
    }

    /// Returns the cap in micro-USD.
    pub fn max_micro_usd(&self) -> u64 {
        self.account.max_micro_usd
    }

    /// Returns what the charged requests cost so far, in micro-USD.
    pub fn spent_micro_usd(&self) -> u64 {
        self.account.spent_micro_usd.load(Ordering::Relaxed)
    }

    /// Returns whether a request estimated at `estimate_micro_usd` may be
    /// sent: whether the spend so far plus the estimate stays within the
    /// cap. A refusal is remembered for [`Self::refused`].
    pub fn admit(&self, estimate_micro_usd: u64) -> bool {
        let admitted =
            self.spent_micro_usd().saturating_add(estimate_micro_usd) <= self.max_micro_usd();
        if !admitted {
            self.account.refused.store(true, Ordering::Relaxed);
        }

        admitted
    }

    /// Adds `micro_usd`, the cost of a settled request, to the spend,
    /// saturating.
    pub fn charge(&self, micro_usd: u64) {
        let _ = self.account.spent_micro_usd.try_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |spent| Some(spent.saturating_add(micro_usd)),
        );
    }

    /// Returns whether the cap refused a request, which ended its run.
    pub fn refused(&self) -> bool {
        self.account.refused.load(Ordering::Relaxed)
    }
}

impl PartialEq for CostCap {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.account, &other.account)
    }
}

impl Eq for CostCap {}

/// Account every clone of one [`CostCap`] shares.
#[derive(Debug)]
struct Account {
    max_micro_usd: u64,
    /// Whether a request was refused.
    refused: AtomicBool,
    spent_micro_usd: AtomicU64,
}

#[cfg(test)]
#[path = "cost_cap_test.rs"]
mod tests;
