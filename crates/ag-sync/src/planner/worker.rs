//! The planning worker: one background task that turns each `submitted` idea
//! into a proposal through the [`Planner`]. It runs at start and after each
//! idea a person submits, which wakes it, and never on a timer, so an idle
//! database stays idle. A round starts by recovering the ideas that a
//! stopped run left `planning` past their lease, then takes the oldest
//! `submitted` idea until none waits; when ideas are still within their
//! lease, the worker runs again once the earliest lease ends. A run that fails
//! or times out is tried again after a backoff, unless the failure is final;
//! after the last attempt, at once for a final failure, or at once for a
//! proposal the project could not apply, the idea is `failed`. An idea of a
//! project the worker's scope leaves out is `failed` at once, with no model
//! run. A proposal is never applied: the owner's accept does that. It logs an
//! idea's identifier, an outcome, and counts, never an idea's text, a proposal,
//! or a failure's reason. An outcome the store refused, because a recovery
//! ended the run, is neither counted nor logged as planned: the run logs that
//! it lost the idea.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::proposal::Proposal;
use tokio::sync::Notify;

use crate::clock::Clock;
use crate::domain::idea::IdeaId;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::SyncError;
use crate::planner::{EveryProject, PlanFailure, Planner, PlanningInput, PlanningScope};
use crate::store::{Store, TakenIdea};

/// How many attempts an idea's run gets in all, counting the first.
pub const MAX_ATTEMPTS: u32 = 3;

/// Why an idea of a project the scope leaves out failed.
const UNPLANNED: &str = "This project does not plan ideas";

/// What one round did, which it logs: counts only.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Round {
    /// Ideas a stopped run left `planning` whose runs were spent, which
    /// recovery failed.
    pub exhausted: u64,
    /// Ideas that failed after the last attempt did.
    pub failed: u64,
    /// Ideas whose proposal the project could not apply, which failed at
    /// once.
    pub invalid: u64,
    /// Ideas of a project the scope leaves out, which failed at once without
    /// a model run.
    pub unplanned: u64,
    /// Whether the store failed, which ends the round.
    pub interrupted: bool,
    /// Ideas that now wait for the owner.
    pub proposed: u64,
    /// When the earliest lease of an idea that a run holds ends, if one
    /// does.
    pub next_ms: Option<u64>,
    /// Ideas a stopped run left `planning` that recovery returned to
    /// `submitted`.
    pub requeued: u64,
    /// Failed attempts that were tried again.
    pub retried: u64,
}

/// How long the worker waits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timing {
    /// The wait after the first failed attempt, which doubles after each.
    pub backoff: Duration,
    /// How long a round that the store interrupted waits for a wake before
    /// it runs again.
    pub retry_after: Duration,
    /// How long one attempt may take.
    pub time_limit: Duration,
}

impl Timing {
    /// How long a run may hold an idea `planning`: the time limits and
    /// backoffs of its [`MAX_ATTEMPTS`] attempts, and one time limit more for
    /// the store's own steps. Past it, no run holds the idea.
    pub fn lease(&self) -> Duration {
        let backoffs = self.backoff.saturating_mul((1 << (MAX_ATTEMPTS - 1)) - 1);

        self.time_limit
            .saturating_mul(MAX_ATTEMPTS + 1)
            .saturating_add(backoffs)
    }
}

/// Plans the ideas of every project its scope allows.
pub struct Worker {
    clock: Arc<dyn Clock>,
    planner: Arc<dyn Planner>,
    scope: Arc<dyn PlanningScope>,
    store: Arc<dyn Store>,
    timing: Timing,
    wake: Arc<Notify>,
}

impl Worker {
    /// Returns a worker that plans through `planner`, at start and
    /// whenever `wake` is notified.
    pub fn new(
        (store, clock, planner): (Arc<dyn Store>, Arc<dyn Clock>, Arc<dyn Planner>),
        timing: Timing,
        wake: Arc<Notify>,
    ) -> Self {
        Self {
            clock,
            planner,
            scope: Arc::new(EveryProject),
            store,
            timing,
            wake,
        }
    }

    /// Returns the worker that plans only the projects `scope` allows; it
    /// fails an idea of any other at once, without a model run.
    /// Give the service the same scope, which refuses new ideas of a project
    /// the worker leaves out.
    #[must_use]
    pub fn with_scope(self, scope: Arc<dyn PlanningScope>) -> Self {
        Self { scope, ..self }
    }

    /// Runs a round at once, then one after each wake, after `retry_after`
    /// following a round the store interrupted, or when the earliest lease
    /// the round found held ends, until the task is aborted.
    pub async fn run(self) {
        loop {
            let round = self.round().await;
            let wait = if round.interrupted {
                Some(self.timing.retry_after)
            } else {
                round
                    .next_ms
                    .map(|at_ms| Duration::from_millis(at_ms.saturating_sub(self.clock.now_ms())))
            };
            match wait {
                Some(wait) => {
                    tokio::select! {
                        () = self.wake.notified() => {}
                        () = tokio::time::sleep(wait) => {}
                    }
                }
                None => self.wake.notified().await,
            }
        }
    }

    /// Plans every idea that waits, and logs the counts when it did
    /// anything.
    pub async fn round(&self) -> Round {
        let mut round = Round::default();
        round.interrupted = self.work(&mut round).await.is_err();
        if round != Round::default() {
            tracing::info!(?round, "idea planning round ended");
        }

        round
    }

    /// Recovers the ideas that stopped runs left `planning`, then takes the
    /// waiting ideas one at a time.
    ///
    /// # Errors
    ///
    /// Returns the store's failure, which ends the round.
    async fn work(&self, round: &mut Round) -> Result<(), SyncError> {
        let lease_ms = u64::try_from(self.timing.lease().as_millis()).unwrap_or(u64::MAX);
        let recovered = self
            .store
            .recover_ideas(self.clock.now_ms(), lease_ms)
            .await?;
        round.exhausted = recovered.failed;
        round.next_ms = recovered.next_ms;
        round.requeued = recovered.requeued;
        loop {
            let run_ms = self.clock.now_ms();
            let Some(taken) = self.store.take_idea(run_ms).await? else {
                break;
            };
            self.plan(taken, run_ms, round).await?;
        }

        Ok(())
    }

    /// Runs the planner on `taken` until it answers or its attempts end,
    /// then stores the proposal or the failure.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn plan(
        &self,
        taken: TakenIdea,
        run_ms: u64,
        round: &mut Round,
    ) -> Result<(), SyncError> {
        let id = IdeaId::of(&taken.idea);
        let access = ProjectAccess {
            member: taken.project.owner,
            project: taken.project,
        };
        if !self.scope.plans(&access.project) {
            let stored = self
                .store
                .fail_idea(&access, &id, run_ms, UNPLANNED, self.clock.now_ms())
                .await?;
            round.unplanned += u64::from(stored);
            report(&id, "unplanned", stored);

            return Ok(());
        }
        let input = PlanningInput {
            access: access.clone(),
            idea: taken.idea,
        };
        let mut attempt = 1_u32;
        let failure = loop {
            match self.attempt(&input).await {
                Ok(proposal) => return self.settle(&access, (&id, run_ms), &proposal, round).await,
                Err(failure) if failure.retryable && attempt < MAX_ATTEMPTS => {
                    tracing::warn!(
                        idea = id.as_str(),
                        attempt,
                        "planner run failed, trying again"
                    );
                    round.retried += 1;
                    tokio::time::sleep(self.timing.backoff.saturating_mul(1 << (attempt - 1)))
                        .await;
                    attempt += 1;
                }
                Err(failure) => break failure,
            }
        };
        let stored = self
            .store
            .fail_idea(&access, &id, run_ms, &failure.reason, self.clock.now_ms())
            .await?;
        round.failed += u64::from(stored);
        report(&id, "failed", stored);

        Ok(())
    }

    /// Runs the planner once, within its time limit.
    async fn attempt(&self, input: &PlanningInput) -> Result<Proposal, PlanFailure> {
        tokio::time::timeout(self.timing.time_limit, self.planner.plan(input.clone()))
            .await
            .unwrap_or_else(|_| Err(PlanFailure::timed_out()))
    }

    /// Stores `proposal` for the idea `id` when the project could apply it as
    /// it is now, and otherwise fails the idea with the first rule it breaks.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn settle(
        &self,
        access: &ProjectAccess,
        (id, run_ms): (&IdeaId, u64),
        proposal: &Proposal,
        round: &mut Round,
    ) -> Result<(), SyncError> {
        let snapshot = self.store.proposal_snapshot(access).await?;
        let now_ms = self.clock.now_ms();
        match proposal.check(&snapshot) {
            Ok(()) => {
                let stored = self
                    .store
                    .propose_idea(access, id, run_ms, proposal, now_ms)
                    .await?;
                round.proposed += u64::from(stored);
                report(id, "proposed", stored);
            }
            Err(refusal) => {
                let stored = self
                    .store
                    .fail_idea(
                        access,
                        id,
                        run_ms,
                        &format!("The proposal could not be applied: {refusal}"),
                        now_ms,
                    )
                    .await?;
                round.invalid += u64::from(stored);
                report(id, "invalid", stored);
            }
        }

        Ok(())
    }
}

/// Logs the `outcome` of the idea `id` when the store kept it. A store
/// refuses it when a recovery ended the run, so the run logs that it lost the
/// idea instead.
fn report(id: &IdeaId, outcome: &'static str, stored: bool) {
    if stored {
        tracing::info!(idea = id.as_str(), outcome, "idea planned");
    } else {
        tracing::warn!(idea = id.as_str(), outcome, "planner run lost its idea");
    }
}

#[cfg(test)]
#[path = "worker_test.rs"]
mod tests;
