//! Budgets shared across runs: a [`BudgetLedger`] reserves an [`Estimate`]
//! before every model request and commits the request's actual usage and
//! cost after it, so parallel runs drawing on one budget stop together.
//!
//! [`SharedBudget`] is the built-in ledger, with optional caps on total
//! micro-USD and total tokens and an optional per-window [`Quota`];
//! [`Unlimited`], the default, never refuses. Set a ledger for every run of
//! a harness with [`crate::HarnessBuilder::budget`], or for one run with
//! [`crate::RunRequest::budget`].

use std::fmt;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::catalog::PricingSource;
use crate::limit::LimitKind;
use crate::run::Usage;
use crate::usage::Cost;

/// Shared spending account that admits or refuses each model request.
///
/// The harness calls [`Self::reserve`] before every model request of a
/// run, including context summaries, re-sent invalid outputs, and requests
/// re-sent after a context-window rejection. It reserves once the request
/// holds its model's concurrency permit, if the model has a cap, and sends
/// the request only once the reservation is granted. After sending, it
/// always passes the [`Reservation`] back to [`Self::commit`]: with the
/// request's actual [`Usage`] and its [`Cost`] when the model has prices
/// once the provider answered with usage, and otherwise with a `Usage`
/// whose `unreported_requests` is `1`. The second case covers an answer
/// without usage, a request that failed after it was sent, and one dropped
/// in flight by cancellation or a wall-clock limit, since the provider may
/// have billed any of them. A reservation is released unspent only when it
/// is dropped before its request was sent.
///
/// A refused reservation ends the run with
/// [`crate::ErrorKind::BudgetExhausted`] naming the returned [`LimitKind`],
/// settled like a [`crate::RunLimits`] stop: the run keeps the usage of its
/// completed requests, ends with its `Completed` event, and its session
/// accepts the next run.
#[async_trait]
pub trait BudgetLedger: Send + Sync {
    /// Reserves `estimate` for one model request, waiting if the ledger
    /// chooses to.
    ///
    /// # Errors
    /// Returns the cap the request would exceed; the request is not sent.
    async fn reserve(&self, estimate: Estimate) -> Result<Reservation, LimitKind>;

    /// Settles `reservation` with the request's `actual` usage and its
    /// `cost`, or `None` for a model without prices whose endpoint reported
    /// no charge.
    ///
    /// `actual.unreported_requests` is not zero when the provider reported
    /// no input or output count for the request's response or for a
    /// discarded one, or never answered; the counts it lacks are then zero.
    fn commit(&self, reservation: Reservation, actual: &Usage, cost: Option<Cost>);
}

/// What one model request is expected to use, reserved before it is sent.
///
/// The harness estimates input tokens from the request's estimated weight,
/// calibrated by the provider's earlier usage reports. It reserves output
/// tokens up to the run's [`crate::GenerationParams::max_output_tokens`],
/// or else the cataloged model's [`crate::catalog::ModelSpec::max_output`],
/// lowered to the request's [`crate::model::ModelRequest::sized_output_tokens`]
/// when the model sends that bound (see
/// [`crate::Model::applies_output_bound`]),
/// or else the output the model's context budget reserves, calibrated like
/// input. A model with prices also gets the cost of those tokens at its
/// input and output prices.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Estimate {
    /// Cost of the estimated tokens, or `None` for a model without prices.
    pub cost: Option<Cost>,
    /// Expected input tokens.
    pub input_tokens: u64,
    /// Output tokens reserved for the response.
    pub output_tokens: u64,
}

impl Estimate {
    /// Estimates `input_tokens` and `output_tokens` with no cost.
    pub const fn new(input_tokens: u64, output_tokens: u64) -> Self {
        Self {
            cost: None,
            input_tokens,
            output_tokens,
        }
    }

    /// Sets the cost of the estimated tokens.
    #[must_use]
    pub const fn with_cost(mut self, cost: Cost) -> Self {
        self.cost = Some(cost);

        self
    }

    /// Returns the estimated input plus output tokens, saturating.
    pub const fn tokens(self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    /// Returns the estimated cost in micro-USD, zero without a cost.
    const fn micro_usd(self) -> u64 {
        match self.cost {
            Some(cost) => cost.micro_usd,
            None => 0,
        }
    }
}

/// Function that returns a dropped [`Reservation`]'s estimate to its ledger.
type Release = Box<dyn FnOnce(Estimate) + Send>;

/// Budget a [`BudgetLedger`] set aside for one model request.
///
/// It is settled exactly once: the ledger's [`BudgetLedger::commit`]
/// consumes it with [`Self::settle`], and dropping it unsettled runs the
/// release function it was created with, so reserved budget never leaks.
#[must_use = "dropping a reservation releases it"]
pub struct Reservation {
    estimate: Estimate,
    release: Option<Release>,
}

impl Reservation {
    /// Reserves `estimate`; dropping the reservation unsettled calls
    /// `release` with it.
    pub fn new(estimate: Estimate, release: impl FnOnce(Estimate) + Send + 'static) -> Self {
        Self {
            estimate,
            release: Some(Box::new(release)),
        }
    }

    /// Returns the reserved estimate.
    pub fn estimate(&self) -> Estimate {
        self.estimate
    }

    /// Consumes the reservation without releasing it and returns its
    /// estimate, for a ledger recording the actual spend in its place.
    pub fn settle(mut self) -> Estimate {
        self.release = None;

        self.estimate
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release(self.estimate);
        }
    }
}

impl fmt::Debug for Reservation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Reservation")
            .field("estimate", &self.estimate)
            .finish_non_exhaustive()
    }
}

/// Ledger that admits every request and records nothing, the default.
#[derive(Clone, Copy, Debug, Default)]
pub struct Unlimited;

#[async_trait]
impl BudgetLedger for Unlimited {
    async fn reserve(&self, estimate: Estimate) -> Result<Reservation, LimitKind> {
        Ok(Reservation::new(estimate, drop))
    }

    fn commit(&self, _reservation: Reservation, _actual: &Usage, _cost: Option<Cost>) {}
}

/// Built-in [`BudgetLedger`] with optional caps on total micro-USD and
/// total input plus output tokens, shared by every run given it.
///
/// Clones share one account: keep a clone to read [`Self::balance`] and
/// hand others, as `Arc<dyn BudgetLedger>`, to harnesses and runs.
///
/// A reservation is admitted while committed spend, open reservations, and
/// its own estimate together stay within every cap. When only open
/// reservations keep it out, it waits for them to be committed or released
/// and checks again, since they may settle below their estimates. It is
/// refused, with [`LimitKind::Cost`] or [`LimitKind::Tokens`], cost checked
/// first, only once committed spend and its estimate alone pass a cap.
/// Committed spend never shrinks, so a refusal is final: the same estimate
/// would be refused again. A commit replaces the reservation's estimate
/// with the actual usage and cost, or with the estimate itself when the
/// provider reported no input or output count; a cost the endpoint reported
/// for such a request still replaces the estimated cost. Requests of a model
/// without prices count against the cost cap only what their endpoint
/// reported it charged, and nothing before they are answered, since their
/// estimates carry no cost; cap their tokens as well.
///
/// Admission is decided atomically under one lock; with equal per-request
/// estimates and equal actual costs, the number of admitted requests is
/// fixed regardless of how parallel runs interleave. Committed spend can
/// exceed a cap only by what requests actually used beyond their
/// estimates: at any moment, committed spend is at most the cap plus the
/// sum, over the committed requests, of `actual - estimate` where positive.
/// A request whose usage never exceeds its estimate, such as one whose
/// output stays within the reserved output and whose input matches the
/// calibrated estimate, therefore never takes the total past the cap. The
/// bound is only as tight as the output reserve: set
/// [`crate::GenerationParams::max_output_tokens`] or
/// [`crate::catalog::ModelSpec::with_max_output`] so estimates cover the
/// output a response can bring.
///
/// [`Self::with_quota`] adds caps on what each fixed time window may use,
/// checked after the caps above. A quota never waits: a request that would
/// pass one of its caps is refused at once with [`LimitKind::WindowQuota`],
/// also while open reservations would keep it waiting for the caps above,
/// and the same request is refused again until the window resets, which
/// [`QuotaBalance::resets_in`] reports, unless its estimate alone passes a
/// quota cap, which no window admits. [`Quota`] describes how windows open
/// and what they count.
#[derive(Clone, Debug, Default)]
pub struct SharedBudget {
    account: Arc<Account>,
}

impl SharedBudget {
    /// Creates an uncapped budget without a quota; add caps with
    /// [`Self::with_max_micro_usd`] and [`Self::with_max_tokens`], and a
    /// quota with [`Self::with_quota`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Caps the total cost of committed and reserved requests at
    /// `micro_usd`.
    #[must_use]
    pub fn with_max_micro_usd(self, micro_usd: u64) -> Self {
        self.account.lock().balance.max_micro_usd = Some(micro_usd);

        self
    }

    /// Caps the total input plus output tokens of committed and reserved
    /// requests at `tokens`.
    #[must_use]
    pub fn with_max_tokens(self, tokens: u64) -> Self {
        self.account.lock().balance.max_tokens = Some(tokens);

        self
    }

    /// Caps what each time window may use at `quota`, replacing an earlier
    /// quota and its window.
    #[must_use]
    pub fn with_quota(self, quota: Quota) -> Self {
        let mut ledger = self.account.lock();
        // Keeps counting windows, so a reservation from a replaced window
        // never gives its slot back to the new one.
        let number = ledger.window.as_ref().map_or(0, |window| window.number);
        ledger.window = Some(Window {
            number,
            ..Window::new(quota)
        });
        drop(ledger);

        self
    }

    /// Returns the committed spend, open reservations, and quota window now.
    pub fn balance(&self) -> Balance {
        self.account.lock().snapshot(Instant::now())
    }
}

#[async_trait]
impl BudgetLedger for SharedBudget {
    async fn reserve(&self, estimate: Estimate) -> Result<Reservation, LimitKind> {
        let window = loop {
            // Registered before the check, so a settlement between the
            // check and the wait still wakes this reservation.
            let mut settled = pin!(self.account.settled.notified());
            settled.as_mut().enable();
            let admission = self.account.lock().admit(estimate, Instant::now());
            match admission {
                Admission::Admitted { window } => break window,
                Admission::Refused(limit) => return Err(limit),
                Admission::Waiting => settled.await,
            }
        };
        let account = Arc::clone(&self.account);

        Ok(Reservation::new(estimate, move |estimate| {
            account.release(estimate, window);
        }))
    }

    fn commit(&self, reservation: Reservation, actual: &Usage, cost: Option<Cost>) {
        let estimate = reservation.settle();
        let (micro_usd, tokens) = if actual.unreported_requests > 0 {
            // An amount the endpoint reported needs no token counts.
            let reported = cost.filter(|cost| cost.pricing == PricingSource::Endpoint);

            (
                reported.map_or(estimate.micro_usd(), |cost| cost.micro_usd),
                estimate.tokens(),
            )
        } else {
            (
                cost.map_or(0, |cost| cost.micro_usd),
                actual.input.saturating_add(actual.output),
            )
        };
        self.account.settle(estimate, micro_usd, tokens);
    }
}

/// Caps on what one time window of a [`SharedBudget`] may use; every unset
/// cap is unlimited, so a quota without caps never refuses.
///
/// The first window opens at the budget's first reservation. Once `period`
/// has passed since a window opened, the next reservation or commit opens a
/// new one with nothing used, so a zero `period` gives every reservation a
/// fresh window.
///
/// A window counts each admitted request when it is reserved; a request
/// dropped before it was sent gives its slot back while its window is still
/// current. It counts tokens and micro-USD when a request is committed, in
/// the window current then, like the budget's totals: the actual usage and
/// cost, or the estimate when the provider reported no input or output
/// count. A request is refused when one more request, or its estimate
/// beside what the window has committed, would pass a cap. Requests still
/// in flight do not count against the token and cost caps, so a window can
/// pass those caps by what its requests in flight use; the request cap is
/// exact. Bound total spending with the budget's own caps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Quota {
    /// Cap on the micro-USD committed within one window, if any.
    pub max_micro_usd: Option<u64>,
    /// Cap on the requests admitted within one window, if any.
    pub max_requests: Option<u64>,
    /// Cap on the input plus output tokens committed within one window, if
    /// any.
    pub max_tokens: Option<u64>,
    /// Length of one window.
    pub period: Duration,
}

impl Quota {
    /// Creates a quota with windows of `period` and no caps; add them with
    /// [`Self::with_max_requests`], [`Self::with_max_tokens`], and
    /// [`Self::with_max_micro_usd`].
    pub const fn new(period: Duration) -> Self {
        Self {
            max_micro_usd: None,
            max_requests: None,
            max_tokens: None,
            period,
        }
    }

    /// Caps the micro-USD committed within one window at `micro_usd`.
    #[must_use]
    pub const fn with_max_micro_usd(mut self, micro_usd: u64) -> Self {
        self.max_micro_usd = Some(micro_usd);

        self
    }

    /// Caps the requests admitted within one window at `requests`.
    #[must_use]
    pub const fn with_max_requests(mut self, requests: u64) -> Self {
        self.max_requests = Some(requests);

        self
    }

    /// Caps the input plus output tokens committed within one window at
    /// `tokens`.
    #[must_use]
    pub const fn with_max_tokens(mut self, tokens: u64) -> Self {
        self.max_tokens = Some(tokens);

        self
    }
}

/// Snapshot of a [`SharedBudget`]: its caps, committed spend, open
/// reservations, and quota window.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct Balance {
    /// Cap on total micro-USD, if any.
    pub max_micro_usd: Option<u64>,
    /// Cap on total input plus output tokens, if any.
    pub max_tokens: Option<u64>,
    /// The quota window, or `None` for a budget without a [`Quota`].
    pub quota: Option<QuotaBalance>,
    /// Estimated micro-USD of open reservations.
    pub reserved_micro_usd: u64,
    /// Estimated tokens of open reservations.
    pub reserved_tokens: u64,
    /// Micro-USD of committed requests.
    pub spent_micro_usd: u64,
    /// Input plus output tokens of committed requests.
    pub spent_tokens: u64,
}

impl Balance {
    /// Returns whether `estimate` fits every cap beside committed spend and
    /// open reservations, or `false` when it fits beside committed spend
    /// alone.
    ///
    /// # Errors
    /// Returns the cap `estimate` passes beside committed spend alone, cost
    /// checked first.
    fn fits(&self, estimate: Estimate) -> Result<bool, LimitKind> {
        let caps = [
            (
                LimitKind::Cost,
                self.max_micro_usd,
                self.spent_micro_usd,
                self.reserved_micro_usd,
                estimate.micro_usd(),
            ),
            (
                LimitKind::Tokens,
                self.max_tokens,
                self.spent_tokens,
                self.reserved_tokens,
                estimate.tokens(),
            ),
        ];
        let mut fits = true;
        for (limit, max, spent, reserved, more) in caps {
            let Some(max) = max else {
                continue;
            };
            if spent.saturating_add(more) > max {
                return Err(limit);
            }
            if spent.saturating_add(reserved).saturating_add(more) > max {
                fits = false;
            }
        }

        Ok(fits)
    }

    /// Adds `estimate` to the open reservations.
    fn reserve(&mut self, estimate: Estimate) {
        self.reserved_micro_usd = self.reserved_micro_usd.saturating_add(estimate.micro_usd());
        self.reserved_tokens = self.reserved_tokens.saturating_add(estimate.tokens());
    }

    /// Removes `estimate` from the open reservations.
    fn unreserve(&mut self, estimate: Estimate) {
        self.reserved_micro_usd = self.reserved_micro_usd.saturating_sub(estimate.micro_usd());
        self.reserved_tokens = self.reserved_tokens.saturating_sub(estimate.tokens());
    }
}

/// Snapshot of a [`SharedBudget`]'s [`Quota`] window: the caps and what the
/// current window has used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct QuotaBalance {
    /// Micro-USD committed within the window.
    pub micro_usd: u64,
    /// The quota's caps and period.
    pub quota: Quota,
    /// Requests admitted within the window.
    pub requests: u64,
    /// Time until the window resets: zero once its period has passed, when
    /// the next reservation opens a new window, and `None` before the first
    /// window opens.
    pub resets_in: Option<Duration>,
    /// Input plus output tokens committed within the window.
    pub tokens: u64,
}

/// The ledger of a [`SharedBudget`] and the signal waiting reservations
/// watch for settlements.
#[derive(Debug, Default)]
struct Account {
    ledger: Mutex<Ledger>,
    settled: Notify,
}

impl Account {
    fn lock(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns a dropped reservation of `estimate`, admitted in quota
    /// window number `window`, unspent, and wakes the waiting reservations
    /// to check again.
    fn release(&self, estimate: Estimate, window: u64) {
        self.lock().release(estimate, window);
        self.settled.notify_waiters();
    }

    /// Returns `estimate`'s reservation, spends `micro_usd` and `tokens`,
    /// and wakes the waiting reservations to check again.
    fn settle(&self, estimate: Estimate, micro_usd: u64, tokens: u64) {
        self.lock()
            .settle(estimate, micro_usd, tokens, Instant::now());
        self.settled.notify_waiters();
    }
}

/// The totals and quota window of a [`SharedBudget`], kept under one lock
/// so admission is atomic.
#[derive(Debug, Default)]
struct Ledger {
    /// Caps, committed spend, and open reservations; its `quota` stays
    /// `None`, since [`Self::snapshot`] fills it in from `window`.
    balance: Balance,
    window: Option<Window>,
}

impl Ledger {
    /// Reserves `estimate` at `now` when it fits every cap and every quota
    /// cap.
    fn admit(&mut self, estimate: Estimate, now: Instant) -> Admission {
        let fits = match self.balance.fits(estimate) {
            Ok(fits) => fits,
            Err(limit) => return Admission::Refused(limit),
        };
        if let Some(window) = &mut self.window {
            window.roll(now);
            if !window.admits(estimate) {
                return Admission::Refused(LimitKind::WindowQuota);
            }
        }
        if !fits {
            return Admission::Waiting;
        }
        self.balance.reserve(estimate);
        let window = self.window.as_mut().map_or(0, Window::count_request);

        Admission::Admitted { window }
    }

    /// Returns a reservation of `estimate` unspent, and its request slot
    /// when quota window number `window` is still current.
    fn release(&mut self, estimate: Estimate, window: u64) {
        self.balance.unreserve(estimate);
        if let Some(current) = &mut self.window
            && current.number == window
        {
            current.requests = current.requests.saturating_sub(1);
        }
    }

    /// Settles a reservation of `estimate` as spending `micro_usd` and
    /// `tokens`, counted in the quota window current at `now`.
    fn settle(&mut self, estimate: Estimate, micro_usd: u64, tokens: u64, now: Instant) {
        self.balance.unreserve(estimate);
        self.balance.spent_micro_usd = self.balance.spent_micro_usd.saturating_add(micro_usd);
        self.balance.spent_tokens = self.balance.spent_tokens.saturating_add(tokens);
        if let Some(window) = &mut self.window {
            window.roll(now);
            window.micro_usd = window.micro_usd.saturating_add(micro_usd);
            window.tokens = window.tokens.saturating_add(tokens);
        }
    }

    /// Returns the balance with its quota window as of `now`.
    fn snapshot(&self, now: Instant) -> Balance {
        Balance {
            quota: self.window.as_ref().map(|window| window.balance(now)),
            ..self.balance
        }
    }
}

/// The current window of a [`Quota`] and what it has used.
#[derive(Debug)]
struct Window {
    micro_usd: u64,
    /// Count of windows opened so far, identifying the current one.
    number: u64,
    quota: Quota,
    requests: u64,
    /// When the current window opened, or `None` before the first.
    started_at: Option<Instant>,
    tokens: u64,
}

impl Window {
    const fn new(quota: Quota) -> Self {
        Self {
            micro_usd: 0,
            number: 0,
            quota,
            requests: 0,
            started_at: None,
            tokens: 0,
        }
    }

    /// Opens a new, unused window at `now` when none is open yet or the
    /// current one's period has passed.
    fn roll(&mut self, now: Instant) {
        let ended = self.started_at.is_none_or(|started_at| {
            now.saturating_duration_since(started_at) >= self.quota.period
        });
        if ended {
            *self = Self {
                number: self.number.wrapping_add(1),
                started_at: Some(now),
                ..Self::new(self.quota)
            };
        }
    }

    /// Returns whether one more request with `estimate` fits every cap
    /// beside what the window has used.
    fn admits(&self, estimate: Estimate) -> bool {
        let caps = [
            (self.quota.max_requests, self.requests, 1),
            (self.quota.max_tokens, self.tokens, estimate.tokens()),
            (
                self.quota.max_micro_usd,
                self.micro_usd,
                estimate.micro_usd(),
            ),
        ];

        caps.into_iter()
            .all(|(max, used, more)| max.is_none_or(|max| used.saturating_add(more) <= max))
    }

    /// Counts one admitted request and returns the number of the window it
    /// counts in.
    fn count_request(&mut self) -> u64 {
        self.requests = self.requests.saturating_add(1);

        self.number
    }

    /// Returns what the window has used and when it resets, as of `now`.
    fn balance(&self, now: Instant) -> QuotaBalance {
        QuotaBalance {
            micro_usd: self.micro_usd,
            quota: self.quota,
            requests: self.requests,
            resets_in: self.started_at.map(|started_at| {
                self.quota
                    .period
                    .saturating_sub(now.saturating_duration_since(started_at))
            }),
            tokens: self.tokens,
        }
    }
}

/// Whether a [`SharedBudget`] admits an estimate now.
enum Admission {
    /// The estimate fits every cap and quota cap; `window` is the number of
    /// the quota window its request counts in.
    Admitted { window: u64 },
    /// The estimate fits beside committed spend alone, so it may fit once
    /// open reservations settle.
    Waiting,
    /// The estimate passes this cap beside committed spend alone, or a
    /// quota cap of the current window.
    Refused(LimitKind),
}

#[cfg(test)]
#[path = "budget_test.rs"]
mod tests;
