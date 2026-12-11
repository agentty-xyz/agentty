//! The background embedder: one task in the process that fills the vectors
//! of the tasks that lack one of the current model, at start and whenever a
//! write wakes it, so no write waits for a model. A round that failed on a
//! task, ran out of time on one, or was interrupted runs again after a pause
//! even without a write.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::domain::refusal::SyncError;
use crate::embedding::cpu::{Cpu, Spent};
use crate::embedding::engine::{Engine, Missed};
use crate::embedding::memory::Memory;
use crate::embedding::{Pending, Position};
use crate::store::Store;

/// How many pending tasks one read takes.
const PAGE: usize = 32;

/// What one round did, which it logs.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Round {
    /// Tasks whose vector it stored.
    pub embedded: u64,
    /// Tasks the model failed on or made a vector for that cannot be stored.
    pub failed: u64,
    /// Tasks the model did not embed within the time limit.
    pub timed_out: u64,
    /// Tasks that changed while they were embedded, left for the next round.
    pub changed: u64,
    /// Whether the store failed, which ends the round.
    pub interrupted: bool,
}

impl Round {
    /// Adds the counts of `page` to this round's.
    fn add(&mut self, page: &Self) {
        self.embedded += page.embedded;
        self.failed += page.failed;
        self.timed_out += page.timed_out;
        self.changed += page.changed;
    }

    /// Whether a task waits for another round without a write: one the
    /// model failed on or ran out of time on, or all after an interruption.
    fn missed(&self) -> bool {
        self.failed > 0 || self.timed_out > 0 || self.interrupted
    }
}

/// Fills vectors with one model.
pub struct Worker {
    /// The model, whose one permit searches share.
    engine: Arc<Engine>,
    /// How long a round that failed or was interrupted waits for a wake
    /// before it runs again.
    retry_after: Duration,
    store: Arc<dyn Store>,
    /// How long one task may wait for the model and be embedded.
    time_limit: Duration,
    wake: Arc<Notify>,
}

impl Worker {
    /// Returns a worker that embeds with `engine` into `store` whenever
    /// `wake` is notified, and `retry_after` after a round that failed or was
    /// interrupted. A task not embedded within `time_limit` counts as timed
    /// out.
    pub fn new(
        store: Arc<dyn Store>,
        engine: Arc<Engine>,
        wake: Arc<Notify>,
        retry_after: Duration,
        time_limit: Duration,
    ) -> Self {
        Self {
            engine,
            retry_after,
            store,
            time_limit,
            wake,
        }
    }

    /// Runs a round at once, then one after each wake, until the task is
    /// aborted. A wake during a round starts the next one when it ends. After
    /// a round that failed or ran out of time on a task or was interrupted,
    /// the next one also starts once `retry_after` passes without a wake.
    pub async fn run(self) {
        loop {
            let round = self.round().await;
            if round.missed() {
                tokio::select! {
                    () = self.wake.notified() => {}
                    () = tokio::time::sleep(self.retry_after) => {}
                }
            } else {
                self.wake.notified().await;
            }
        }
    }

    /// Embeds every task pending when the round reaches it, oldest first,
    /// and, when it did anything, logs the counts, how long it took, and
    /// the memory in use.
    pub async fn round(&self) -> Round {
        let started = Instant::now();
        let mut round = Round::default();
        round.interrupted = self.fill(&mut round).await.is_err();
        if round != Round::default() {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let Memory {
                mem_available: mem_available_kb,
                mem_total: mem_total_kb,
                vm_hwm: vm_hwm_kb,
                vm_rss: vm_rss_kb,
            } = Memory::read();
            tracing::info!(
                ?round,
                elapsed_ms,
                vm_hwm_kb,
                vm_rss_kb,
                mem_total_kb,
                mem_available_kb,
                "embedding round ended"
            );
        }

        round
    }

    /// Pages through the pending tasks into `round` until none is left,
    /// logging each page's counts, how long it took, and the machine's
    /// processor time and page faults meanwhile.
    ///
    /// # Errors
    ///
    /// Returns the store's failure, which ends the round.
    async fn fill(&self, round: &mut Round) -> Result<(), SyncError> {
        let model = self.engine.model();
        let mut after: Option<Position> = None;
        loop {
            let pending = self
                .store
                .pending_embeddings(model, after.as_ref(), PAGE)
                .await?;
            let Some(last) = pending.last() else {
                return Ok(());
            };
            after = Some(last.position.clone());
            let started = Instant::now();
            let cpu_before = Cpu::read();
            let mut page = Round::default();
            let filled = self.fill_page(pending, model, &mut page).await;
            round.add(&page);
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let Spent {
                busy_ms,
                system_ms,
                steal_ms,
                page_faults,
            } = Cpu::spent(cpu_before, Cpu::read());
            tracing::info!(
                ?page,
                elapsed_ms,
                busy_ms,
                system_ms,
                steal_ms,
                page_faults,
                "embedding page ended"
            );
            filled?;
        }
    }

    /// Embeds and stores each of `pending` into `page`.
    ///
    /// # Errors
    ///
    /// Returns the store's failure, which ends the round.
    async fn fill_page(
        &self,
        pending: Vec<Pending>,
        model: &str,
        page: &mut Round,
    ) -> Result<(), SyncError> {
        for task in pending {
            match self.engine.embed(task.source.text(), self.time_limit).await {
                Ok(vector) => {
                    if self.store.store_embedding(&task, model, &vector).await? {
                        page.embedded += 1;
                    } else {
                        page.changed += 1;
                    }
                }
                Err(Missed::Failed) => page.failed += 1,
                Err(Missed::TimedOut) => page.timed_out += 1,
            }
        }

        Ok(())
    }
}

#[cfg(test)]
#[path = "worker_test.rs"]
mod tests;
