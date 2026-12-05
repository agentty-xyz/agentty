//! Session store decorator that pauses lease and terminal operations for
//! deterministic ownership tests.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ag_harness::TurnOutcome;
use ag_harness::recovery::HostTurnRecord;
use async_trait::async_trait;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::TurnError;
use crate::input::TurnInput;
use crate::model::{ModelMessage, ModelMetadata};
use crate::reservation::tests::fixture::AcquiredTurnFixture as _;
use crate::session::{LoadedSession, NewSession, SessionError, StoreIdentity, TurnOwner};
#[cfg(feature = "sqlite")]
use crate::sqlite_store::Database;
#[cfg(not(feature = "sqlite"))]
use crate::store::MemoryStore;
use crate::store::{
    AcquiredTurn, HistoryProjection, ModelSwitch, Reservation, SessionStore, StoreBackend,
    TurnAdmission, WriteRecord,
};
use crate::store_fixture::{options, schema};

/// Store the gate decorates: SQLite when the build includes it, otherwise
/// the memory store.
#[cfg(feature = "sqlite")]
pub(crate) type GatedBackend = Database;
/// Store the gate decorates: SQLite when the build includes it, otherwise
/// the memory store.
#[cfg(not(feature = "sqlite"))]
pub(crate) type GatedBackend = MemoryStore;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum PauseAt {
    Renewal,
    RenewalAcknowledgement,
    RenewalAndCompletion,
    Completion,
    CompletionAcknowledgement,
    Failure,
}

pub(crate) struct GatedStore {
    pub(crate) database: GatedBackend,
    pub(crate) entered: Notify,
    pub(crate) interrupted: Notify,
    pub(crate) pause_at: PauseAt,
    pub(crate) release: Notify,
    pub(crate) renewals: AtomicUsize,
    pub(crate) write_intents: AtomicUsize,
    pub(crate) write_outcomes: AtomicUsize,
}

impl GatedStore {
    pub(crate) fn new(database: GatedBackend, pause_at: PauseAt) -> Self {
        Self {
            database,
            entered: Notify::new(),
            interrupted: Notify::new(),
            pause_at,
            release: Notify::new(),
            renewals: AtomicUsize::new(0),
            write_intents: AtomicUsize::new(0),
            write_outcomes: AtomicUsize::new(0),
        }
    }

    pub(crate) async fn fixture(pause_at: PauseAt) -> (Arc<Self>, AcquiredTurn) {
        #[cfg(feature = "sqlite")]
        let database = Database::open_in_memory().await.expect("database");
        #[cfg(not(feature = "sqlite"))]
        let database = MemoryStore::new();
        let store = Arc::new(Self::new(database, pause_at));
        store
            .create_session(&NewSession::new("session", schema()), None, 100_000)
            .await
            .expect("session");
        let backend: Arc<dyn SessionStore> = store.clone();
        let acquired = AcquiredTurn::begin(
            Arc::clone(&backend),
            "session",
            &TurnInput::from("prompt"),
            &options(),
            0,
        )
        .await
        .expect("turn");

        (store, acquired)
    }

    async fn pause(&self, phase: PauseAt) {
        if self.pause_at == phase
            || (self.pause_at == PauseAt::RenewalAndCompletion
                && matches!(phase, PauseAt::RenewalAcknowledgement | PauseAt::Completion))
        {
            self.entered.notify_one();
            self.release.notified().await;
        }
    }
}

#[async_trait]
impl StoreBackend for GatedStore {
    fn identity(&self) -> &StoreIdentity {
        self.database.identity()
    }

    async fn create_session(
        &self,
        config: &NewSession,
        metadata: Option<ModelMetadata>,
        budget: usize,
    ) -> Result<(), SessionError> {
        self.database.create_session(config, metadata, budget).await
    }

    async fn load_session(&self, id: &str) -> Result<LoadedSession, SessionError> {
        self.database.load_session(id).await
    }

    async fn publish_checkpoint(
        &self,
        session_id: &str,
        checkpoint: &crate::store::SessionCheckpoint,
    ) -> Result<(), SessionError> {
        self.database
            .publish_checkpoint(session_id, checkpoint)
            .await
    }

    async fn record_compaction_backoff(
        &self,
        session_id: &str,
        backoff: crate::compaction::CompactionBackoff,
    ) -> Result<(), SessionError> {
        self.database
            .record_compaction_backoff(session_id, backoff)
            .await
    }

    async fn load_compaction_source(
        &self,
        session_id: &str,
        max_history_bytes: usize,
    ) -> Result<crate::store::CompactionSource, SessionError> {
        self.database
            .load_compaction_source(session_id, max_history_bytes)
            .await
    }

    async fn load_call_ids(&self, session_id: &str) -> Result<HashSet<String>, SessionError> {
        self.database.load_call_ids(session_id).await
    }

    async fn switch_model(&self, id: &str, switch: &ModelSwitch) -> Result<i64, SessionError> {
        self.database.switch_model(id, switch).await
    }

    async fn reserve_turn(
        &self,
        id: &str,
        admission: &TurnAdmission,
    ) -> Result<Reservation, SessionError> {
        self.database.reserve_turn(id, admission).await
    }

    async fn load_request(
        &self,
        id: &str,
        host_id: &str,
    ) -> Result<Option<HostTurnRecord>, SessionError> {
        self.database.load_request(id, host_id).await
    }

    async fn complete_request(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
        outcome: &TurnOutcome,
        projection: HistoryProjection,
    ) -> Result<(), SessionError> {
        self.database
            .complete_request(owner, messages, outcome, projection)
            .await
    }

    async fn renew(&self, owner: &TurnOwner) -> Result<Instant, SessionError> {
        self.renewals.fetch_add(1, Ordering::SeqCst);
        self.pause(PauseAt::Renewal).await;
        let renewed = self.database.renew(owner).await?;
        self.pause(PauseAt::RenewalAcknowledgement).await;

        Ok(renewed)
    }

    async fn append_messages(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
    ) -> Result<(), SessionError> {
        StoreBackend::append_messages(&self.database, owner, messages).await
    }

    async fn complete_turn(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
        projection: HistoryProjection,
    ) -> Result<(), SessionError> {
        self.pause(PauseAt::Completion).await;
        StoreBackend::complete_turn(&self.database, owner, messages, projection).await?;
        self.pause(PauseAt::CompletionAcknowledgement).await;

        Ok(())
    }

    async fn fail_turn(&self, owner: &TurnOwner, error: &TurnError) -> Result<(), SessionError> {
        self.pause(PauseAt::Failure).await;
        StoreBackend::fail_turn(&self.database, owner, error).await
    }

    async fn interrupt(&self, owner: &TurnOwner) -> Result<(), SessionError> {
        let result = self.database.interrupt(owner).await;
        self.interrupted.notify_one();

        result
    }

    async fn load_writes(&self, id: &str) -> Result<Vec<WriteRecord>, SessionError> {
        self.database.load_writes(id).await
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
        self.write_intents.fetch_add(1, Ordering::SeqCst);
        self.database
            .write_intent(owner, call, root, path, expected, resulting)
            .await
    }

    async fn finish_write(
        &self,
        owner: &TurnOwner,
        id: i64,
        applied: bool,
    ) -> Result<(), SessionError> {
        self.write_outcomes.fetch_add(1, Ordering::SeqCst);
        self.database.finish_write(owner, id, applied).await
    }
}
