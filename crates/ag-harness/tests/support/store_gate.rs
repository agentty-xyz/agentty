//! Deterministic acquisition and cleanup barriers around a public store.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use ag_harness::model::{ModelMessage, ModelMetadata};
use ag_harness::recovery::HostTurnRecord;
use ag_harness::store::{
    HistoryProjection, LoadedSession, ModelSwitch, NewSession, Reservation, SessionStore,
    StoreBackend, StoreIdentity, StoredTurn, TurnAdmission, TurnOwner, TurnUsage, WriteRecord,
};
use ag_harness::{SessionError, TurnError, TurnOutcome, TurnRange};
use async_trait::async_trait;
use tokio::sync::Notify;
use tokio::time::Instant;

pub(crate) struct Gate {
    pub(crate) after_commit: bool,
    pub(crate) entered: Notify,
    pub(crate) fail_cleanup: AtomicBool,
    /// Usage records that succeed before every later one fails.
    pub(crate) usage_records: AtomicUsize,
    pub(crate) identity: StoreIdentity,
    pub(crate) interrupted: Notify,
    pub(crate) panic_acquire: AtomicBool,
    pub(crate) panic_switch: bool,
    /// Holds each interrupt between `entered` and `release`.
    pub(crate) pause_interrupt: AtomicBool,
    pub(crate) pause_switch: bool,
    pub(crate) release: Notify,
    pub(crate) reserve_session: Option<String>,
    pub(crate) store: Arc<dyn SessionStore>,
}

impl Gate {
    pub(crate) fn new(store: Arc<dyn SessionStore>, after_commit: bool) -> Self {
        Self {
            after_commit,
            entered: Notify::new(),
            fail_cleanup: AtomicBool::new(false),
            usage_records: AtomicUsize::new(usize::MAX),
            identity: store.identity().clone(),
            interrupted: Notify::new(),
            panic_acquire: AtomicBool::new(false),
            panic_switch: false,
            pause_interrupt: AtomicBool::new(false),
            pause_switch: false,
            release: Notify::new(),
            reserve_session: None,
            store,
        }
    }

    async fn pause(&self) {
        self.entered.notify_one();
        self.release.notified().await;
    }
}

#[async_trait]
impl StoreBackend for Gate {
    fn identity(&self) -> &StoreIdentity {
        &self.identity
    }

    async fn create_session(
        &self,
        config: &NewSession,
        metadata: Option<ModelMetadata>,
        budget: usize,
    ) -> Result<(), SessionError> {
        self.store.create_session(config, metadata, budget).await
    }

    async fn load_session(&self, id: &str) -> Result<LoadedSession, SessionError> {
        self.store.load_session(id).await
    }

    async fn publish_checkpoint(
        &self,
        session_id: &str,
        checkpoint: &ag_harness::store::SessionCheckpoint,
    ) -> Result<(), SessionError> {
        self.store.publish_checkpoint(session_id, checkpoint).await
    }

    async fn record_compaction_backoff(
        &self,
        session_id: &str,
        backoff: ag_harness::store::CompactionBackoff,
    ) -> Result<(), SessionError> {
        self.store
            .record_compaction_backoff(session_id, backoff)
            .await
    }

    async fn load_compaction_source(
        &self,
        session_id: &str,
        max_history_bytes: usize,
    ) -> Result<ag_harness::store::CompactionSource, SessionError> {
        self.store
            .load_compaction_source(session_id, max_history_bytes)
            .await
    }

    async fn load_call_ids(&self, session_id: &str) -> Result<HashSet<String>, SessionError> {
        self.store.load_call_ids(session_id).await
    }

    async fn switch_model(&self, id: &str, switch: &ModelSwitch) -> Result<i64, SessionError> {
        if self.panic_switch {
            std::panic::resume_unwind(Box::new("injected switch panic"));
        }
        if self.pause_switch && !self.after_commit {
            self.pause().await;
        }
        let result = self.store.switch_model(id, switch).await;
        if self.pause_switch && self.after_commit {
            self.pause().await;
        }
        result
    }

    async fn reserve_turn(
        &self,
        id: &str,
        admission: &TurnAdmission,
    ) -> Result<Reservation, SessionError> {
        let id = self.reserve_session.as_deref().unwrap_or(id);
        if admission.host_id().is_some() {
            return self.store.reserve_turn(id, admission).await;
        }
        if self.panic_acquire.load(Ordering::SeqCst) {
            std::panic::resume_unwind(Box::new("injected acquisition panic"));
        }
        if !self.after_commit {
            self.pause().await;
        }
        let reserved = self.store.reserve_turn(id, admission).await?;
        if self.after_commit {
            self.pause().await;
        }

        Ok(reserved)
    }

    async fn load_request(
        &self,
        id: &str,
        host_id: &str,
    ) -> Result<Option<HostTurnRecord>, SessionError> {
        self.store.load_request(id, host_id).await
    }

    async fn complete_request(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
        outcome: &TurnOutcome,
        projection: HistoryProjection,
    ) -> Result<(), SessionError> {
        self.store
            .complete_request(owner, messages, outcome, projection)
            .await
    }

    async fn renew(&self, owner: &TurnOwner) -> Result<Instant, SessionError> {
        self.store.renew(owner).await
    }

    async fn append_messages(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
    ) -> Result<(), SessionError> {
        self.store.append_messages(owner, messages).await
    }

    async fn record_usage(&self, owner: &TurnOwner, usage: &TurnUsage) -> Result<(), SessionError> {
        let remaining = self
            .usage_records
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            });
        if remaining.is_err() {
            return Err(SessionError::Store {
                operation: "record usage",
                source: Box::new(std::io::Error::other("injected usage failure")),
            });
        }

        self.store.record_usage(owner, usage).await
    }

    async fn load_usage(&self, id: &str) -> Result<Vec<Option<TurnUsage>>, SessionError> {
        self.store.load_usage(id).await
    }

    async fn complete_turn(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
        projection: HistoryProjection,
    ) -> Result<(), SessionError> {
        self.store.complete_turn(owner, messages, projection).await
    }

    async fn fail_turn(&self, owner: &TurnOwner, error: &TurnError) -> Result<(), SessionError> {
        self.store.fail_turn(owner, error).await
    }

    async fn interrupt(&self, owner: &TurnOwner) -> Result<(), SessionError> {
        self.interrupted.notify_one();
        if self.pause_interrupt.load(Ordering::SeqCst) {
            self.pause().await;
        }
        if self.fail_cleanup.load(Ordering::SeqCst) {
            return Err(SessionError::Store {
                operation: "interrupt",
                source: Box::new(std::io::Error::other("injected cleanup failure")),
            });
        }

        self.store.interrupt(owner).await
    }

    async fn load_transcript(
        &self,
        session_id: &str,
        range: &TurnRange,
    ) -> Result<Vec<StoredTurn>, SessionError> {
        self.store.load_transcript(session_id, range).await
    }

    async fn load_writes(&self, id: &str) -> Result<Vec<WriteRecord>, SessionError> {
        self.store.load_writes(id).await
    }

    async fn write_intent(
        &self,
        owner: &TurnOwner,
        call: &str,
        root: &Path,
        path: &str,
        expected: Option<&[u8]>,
        resulting: &[u8],
    ) -> Result<i64, SessionError> {
        self.store
            .write_intent(owner, call, root, path, expected, resulting)
            .await
    }

    async fn finish_write(
        &self,
        owner: &TurnOwner,
        id: i64,
        applied: bool,
    ) -> Result<(), SessionError> {
        self.store.finish_write(owner, id, applied).await
    }
}
