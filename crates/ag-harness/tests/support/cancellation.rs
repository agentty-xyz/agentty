//! Public cancellation contract, also run as a source coverage suite.

use std::collections::HashSet;
use std::future::{Future, IntoFuture as _, pending};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use ag_harness::lifecycle::TurnErrorType;
use ag_harness::model::{
    CompletionMetadata, CompletionUsage, ModelCompletion, ModelMessage, ModelMetadata,
    ModelRequest, ModelResponse,
};
use ag_harness::recovery::HostTurnRecord;
#[cfg(feature = "sqlite")]
use ag_harness::store::SqliteStore;
use ag_harness::store::{
    HistoryProjection, LoadedSession, MemoryStore, ModelSwitch, NewSession, Reservation,
    SessionStore, StoreBackend, StoreIdentity, TurnAdmission, TurnOwner, WriteRecord, WriteStatus,
};
use ag_harness::tool::{FileSystem, LocalFileSystem, ToolCall};
use ag_harness::turn::{SettlementError, SettlementPhase};
use ag_harness::{
    ErrorKind, Harness, Model, ModelError, OutputSchema, RunOutput, RunRequest, SessionError,
    ToolSet, TurnControl, TurnError, TurnOptions, TurnOutcome,
};
use async_trait::async_trait;
use serde_json::json;
use tokio::io::AsyncRead;
use tokio::sync::Notify;
use tokio::time::{Instant, timeout};

use crate::context_budget_fixture::unbounded_context_budget;
use crate::repository_fixture::repository_with_host_git;
use crate::store_fixture::ExternalStore;

fn schema() -> OutputSchema {
    OutputSchema::new(json!({"type":"object"})).expect("schema")
}

fn options() -> TurnOptions {
    TurnOptions::from_output(schema())
}

async fn bounded<T>(future: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(5), future)
        .await
        .expect("bounded operation")
}

fn completed_turns(loaded: &LoadedSession) -> usize {
    loaded
        .turns
        .iter()
        .filter(|(_, turn)| turn.stop.is_none())
        .count()
}

async fn unsettled(control: &TurnControl) {
    assert!(
        timeout(Duration::from_millis(20), control.settled())
            .await
            .is_err()
    );
}

#[derive(Default)]
struct Probe {
    calls: AtomicUsize,
    dropped: Notify,
    entered: Notify,
    requests: std::sync::Mutex<Vec<ModelRequest>>,
}

struct DropNotice(Arc<Probe>);

impl Drop for DropNotice {
    fn drop(&mut self) {
        self.0.dropped.notify_one();
    }
}

struct TestModel(Arc<Probe>);

#[async_trait]
impl Model for TestModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        self.0.calls.fetch_add(1, Ordering::SeqCst);
        self.0
            .requests
            .lock()
            .expect("requests")
            .push(request.clone());
        self.0.entered.notify_one();
        let _notice = DropNotice(Arc::clone(&self.0));
        if matches!(
            request.messages().last(),
            Some(ModelMessage::ToolResult { .. })
        ) {
            return Ok(ModelCompletion::from_response(ModelResponse::Output(
                json!({}),
            )));
        }
        match request.prompt() {
            "wait" => pending().await,
            "panic" => std::panic::resume_unwind(Box::new("injected model panic")),
            "write" => Ok(ModelCompletion::new(
                CompletionMetadata::new("tool_calls").with_usage(Some(
                    CompletionUsage::default()
                        .with_input_tokens(Some(30))
                        .with_output_tokens(Some(5)),
                )),
                ModelResponse::ToolCall(
                    ToolCall::from_json(
                        "write".into(),
                        "write",
                        &json!({
                            "path":"file.txt",
                            "patch":"--- /dev/null\n+++ b/file.txt\n@@ -0,0 +1 @@\n+new\n"
                        })
                        .to_string(),
                        None,
                    )
                    .expect("write call"),
                ),
            )),
            "fail" => Err(ModelError::ResponseBodyTooLarge),
            _ => Ok(ModelCompletion::from_response(ModelResponse::Output(
                json!({}),
            ))),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    None,
    Acquire,
    AcquireAck,
    AcquirePanic,
    Complete,
    CompleteAck,
    Fail,
    Cleanup,
    Renew,
    Intent,
    Outcome,
}

struct Gate {
    cleanup_attempts: AtomicUsize,
    entered: Notify,
    fail_append: AtomicBool,
    fail_cleanup: AtomicBool,
    fail_outcome: AtomicBool,
    fail_writes: AtomicBool,
    lookup: Notify,
    phase: Phase,
    release: Notify,
    store: Arc<dyn SessionStore>,
}

impl Gate {
    fn new(store: Arc<dyn SessionStore>, phase: Phase) -> Self {
        Self {
            cleanup_attempts: AtomicUsize::new(0),
            entered: Notify::new(),
            fail_append: AtomicBool::new(false),
            fail_cleanup: AtomicBool::new(false),
            fail_outcome: AtomicBool::new(false),
            fail_writes: AtomicBool::new(false),
            lookup: Notify::new(),
            phase,
            release: Notify::new(),
            store,
        }
    }

    async fn pause(&self, phase: Phase) {
        if self.phase == phase {
            self.entered.notify_one();
            self.release.notified().await;
        }
    }
}

#[async_trait]
impl StoreBackend for Gate {
    fn identity(&self) -> &StoreIdentity {
        self.store.identity()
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
        self.store.switch_model(id, switch).await
    }

    async fn reserve_turn(
        &self,
        id: &str,
        admission: &TurnAdmission,
    ) -> Result<Reservation, SessionError> {
        if admission.host_id().is_some() && self.phase == Phase::AcquirePanic {
            std::panic::resume_unwind(Box::new("injected host acquisition panic"));
        }
        self.pause(Phase::Acquire).await;
        let reservation = self.store.reserve_turn(id, admission).await?;
        self.pause(Phase::AcquireAck).await;

        Ok(reservation)
    }

    async fn load_request(
        &self,
        id: &str,
        host_id: &str,
    ) -> Result<Option<HostTurnRecord>, SessionError> {
        let result = self.store.load_request(id, host_id).await;
        self.lookup.notify_one();

        result
    }

    async fn complete_request(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
        outcome: &TurnOutcome,
        projection: HistoryProjection,
    ) -> Result<(), SessionError> {
        self.pause(Phase::Complete).await;
        self.store
            .complete_request(owner, messages, outcome, projection)
            .await?;
        self.pause(Phase::CompleteAck).await;

        Ok(())
    }

    async fn renew(&self, owner: &TurnOwner) -> Result<Instant, SessionError> {
        self.pause(Phase::Renew).await;
        self.store.renew(owner).await
    }

    async fn append_messages(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
    ) -> Result<(), SessionError> {
        if self.fail_append.load(Ordering::SeqCst) {
            return Err(SessionError::Store {
                operation: "append messages",
                source: Box::new(io::Error::other("injected append failure")),
            });
        }
        self.store.append_messages(owner, messages).await
    }

    async fn complete_turn(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
        projection: HistoryProjection,
    ) -> Result<(), SessionError> {
        self.pause(Phase::Complete).await;
        self.store
            .complete_turn(owner, messages, projection)
            .await?;
        self.pause(Phase::CompleteAck).await;
        Ok(())
    }

    async fn fail_turn(&self, owner: &TurnOwner, error: &TurnError) -> Result<(), SessionError> {
        self.pause(Phase::Fail).await;
        self.store.fail_turn(owner, error).await
    }

    async fn interrupt(&self, owner: &TurnOwner) -> Result<(), SessionError> {
        self.pause(Phase::Cleanup).await;
        if self.fail_cleanup.load(Ordering::SeqCst) {
            self.cleanup_attempts.fetch_add(1, Ordering::SeqCst);

            return Err(SessionError::Store {
                operation: "cleanup",
                source: Box::new(std::io::Error::other("injected cleanup failure")),
            });
        }
        self.store.interrupt(owner).await
    }

    async fn load_writes(&self, id: &str) -> Result<Vec<WriteRecord>, SessionError> {
        if self.fail_writes.load(Ordering::SeqCst) {
            return Err(SessionError::Store {
                operation: "load writes",
                source: Box::new(io::Error::other("injected write journal failure")),
            });
        }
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
        let intent = self
            .store
            .write_intent(owner, call, root, path, expected, resulting)
            .await?;
        self.pause(Phase::Intent).await;
        Ok(intent)
    }

    async fn finish_write(
        &self,
        owner: &TurnOwner,
        id: i64,
        applied: bool,
    ) -> Result<(), SessionError> {
        self.pause(Phase::Outcome).await;
        if self.fail_outcome.load(Ordering::SeqCst) {
            return Err(SessionError::Store {
                operation: "record write outcome",
                source: Box::new(io::Error::other("injected outcome failure")),
            });
        }
        self.store.finish_write(owner, id, applied).await
    }
}

/// Returns one empty store of each backend this build includes.
#[cfg(feature = "sqlite")]
async fn stores() -> Vec<Arc<dyn SessionStore>> {
    vec![
        Arc::new(MemoryStore::new()),
        Arc::new(ExternalStore::new()),
        Arc::new(
            SqliteStore::open(Path::new(":memory:"))
                .await
                .expect("sqlite"),
        ),
    ]
}

/// Returns one empty store of each backend this build includes.
#[cfg(not(feature = "sqlite"))]
fn stores() -> std::future::Ready<Vec<Arc<dyn SessionStore>>> {
    std::future::ready(vec![
        Arc::new(MemoryStore::new()),
        Arc::new(ExternalStore::new()),
    ])
}

#[tokio::test]
async fn cancellation_before_poll_and_unstarted_drop_do_not_execute() {
    // Arrange
    let probe = Arc::new(Probe::default());
    let harness = Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget());
    let turn = harness.turn("wait", options()).start();
    let control = turn.control();

    // Act
    control.cancel();
    control.cancel();
    let error = turn.await.expect_err("cancelled");
    bounded(control.settled()).await.expect("settled");
    control.retry_settlement().await.expect("no cleanup needed");
    let unstarted = harness.turn("wait", options()).start();
    let unstarted_control = unstarted.control();
    drop(unstarted);
    bounded(unstarted_control.settled())
        .await
        .expect("unstarted settled");

    // Assert
    assert!(matches!(error, TurnError::Cancelled));
    assert_eq!(error.error_type(), TurnErrorType::Cancelled);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn one_shot_cancellation_drop_success_and_panic_settle_without_storage() {
    // Arrange
    for prompt in ["wait", "ok", "panic"] {
        let probe = Arc::new(Probe::default());
        let harness = Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget());
        let mut turn = Box::pin(harness.turn(prompt, options()).start());
        let control = turn.control();

        // Act
        if prompt == "wait" {
            tokio::select! {
                result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
                () = probe.entered.notified() => {},
            }
            drop(turn);
            bounded(probe.dropped.notified()).await;
        } else {
            let result = bounded(turn).await;
            assert_eq!(result.is_ok(), prompt == "ok");
        }
        bounded(control.settled()).await.expect("settled");
        control.cancel();

        // Assert
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn abandoned_acquisition_keeps_admission_and_never_executes() {
    // Arrange
    for store in stores().await {
        for phase in [Phase::Acquire, Phase::AcquireAck] {
            let gate = Arc::new(Gate::new(Arc::clone(&store), phase));
            let probe = Arc::new(Probe::default());
            let harness = Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget())
                .store(gate.clone());
            let id = if phase == Phase::Acquire {
                "before"
            } else {
                "after"
            };
            let mut session = harness
                .session(id, schema())
                .create()
                .await
                .expect("session");
            let mut successor = harness.resume(id).await.expect("successor");
            let mut turn = Box::pin(session.turn("ok").options(options()).start());
            let control = turn.control();
            tokio::select! {
                result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
                () = gate.entered.notified() => {},
            }

            // Act
            control.cancel();
            assert!(matches!(
                bounded(turn).await,
                Err(SessionError::Turn(TurnError::Cancelled))
            ));
            unsettled(&control).await;
            assert!(matches!(
                successor.send("ok").await,
                Err(SessionError::Busy { .. })
            ));
            gate.release.notify_one();
            bounded(control.settled()).await.expect("cleanup settled");

            // Assert
            assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
            assert_eq!(
                completed_turns(&store.load_session(id).await.expect("history")),
                0
            );
            gate.release.notify_one();
            successor.send("ok").await.expect("successor completes");
        }
    }
}

#[tokio::test]
async fn terminal_acknowledgment_survives_cancellation_and_caller_drop() {
    // Arrange
    for store in stores().await {
        for (index, phase) in [Phase::Complete, Phase::CompleteAck, Phase::Fail]
            .into_iter()
            .enumerate()
        {
            let gate = Arc::new(Gate::new(Arc::clone(&store), phase));
            let probe = Arc::new(Probe::default());
            let harness =
                Harness::new(TestModel(probe), unbounded_context_budget()).store(gate.clone());
            let id = index.to_string();
            let mut session = harness
                .session(&id, schema())
                .create()
                .await
                .expect("session");
            let mut successor = harness.resume(&id).await.expect("successor");
            let prompt = if phase == Phase::Fail { "fail" } else { "ok" };
            let mut turn = Box::pin(session.turn(prompt).options(options()).start());
            let control = turn.control();
            tokio::select! {
                result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
                () = gate.entered.notified() => {},
            }

            // Act
            if phase == Phase::CompleteAck {
                drop(turn);
            } else {
                control.cancel();
                assert!(matches!(
                    bounded(turn).await,
                    Err(SessionError::Turn(TurnError::Cancelled))
                ));
            }
            unsettled(&control).await;
            assert!(matches!(
                successor.send("ok").await,
                Err(SessionError::Busy { .. })
            ));
            gate.release.notify_one();
            bounded(control.settled())
                .await
                .expect("terminal persistence settled");
            control.cancel();
            control
                .retry_settlement()
                .await
                .expect("stale retry is inert");

            // Assert
            assert_eq!(
                completed_turns(&store.load_session(&id).await.expect("history")),
                usize::from(phase != Phase::Fail)
            );
            gate.release.notify_one();
            successor.send("ok").await.expect("successor unaffected");
        }
    }
}

#[tokio::test]
async fn cleanup_failure_is_observable_and_retry_is_owner_scoped() {
    // Arrange
    for store in stores().await {
        let gate = Arc::new(Gate::new(store, Phase::None));
        gate.fail_cleanup.store(true, Ordering::SeqCst);
        let probe = Arc::new(Probe::default());
        let harness = Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget())
            .store(gate.clone());
        let mut session = harness
            .session("session", schema())
            .create()
            .await
            .expect("session");
        let mut turn = Box::pin(session.turn("wait").options(options()).start());
        let control = turn.control();
        tokio::select! {
            result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
            () = probe.entered.notified() => {},
        }

        // Act
        control.cancel();
        assert!(matches!(
            bounded(turn).await,
            Err(SessionError::Turn(TurnError::Cancelled))
        ));
        let error = bounded(control.settled())
            .await
            .expect_err("cleanup failed");
        assert!(bounded(control.retry_settlement()).await.is_err());
        assert!(session.send("ok").await.is_err());
        gate.fail_cleanup.store(false, Ordering::SeqCst);
        bounded(control.retry_settlement())
            .await
            .expect("cleanup recovered");
        bounded(control.settled()).await.expect("settled");
        let next = session.turn("ok").options(options()).start();
        let next_control = next.control();
        control.cancel();
        control.retry_settlement().await.expect("old retry inert");
        bounded(next).await.expect("next turn completes");
        bounded(next_control.settled()).await.expect("next settled");

        // Assert
        assert!(error.to_string().contains("injected cleanup failure"));
        assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn provider_drop_is_prompt_while_cleanup_stalls() {
    // Arrange
    for store in stores().await {
        let gate = Arc::new(Gate::new(store, Phase::Cleanup));
        let probe = Arc::new(Probe::default());
        let harness = Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget())
            .store(gate.clone());
        let mut session = harness
            .session("session", schema())
            .create()
            .await
            .expect("session");
        let mut turn = Box::pin(session.turn("wait").options(options()).start());
        let control = turn.control();
        tokio::select! {
            result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
            () = probe.entered.notified() => {},
        }

        // Act
        drop(turn);
        bounded(probe.dropped.notified()).await;
        bounded(gate.entered.notified()).await;
        unsettled(&control).await;
        gate.release.notify_one();

        // Assert
        bounded(control.settled())
            .await
            .expect("cleanup acknowledged");
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    }
}

struct DeferredReplacement {
    entered: Arc<Notify>,
    finished: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl FileSystem for DeferredReplacement {
    async fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        LocalFileSystem.canonicalize(path).await
    }

    async fn open_beneath(
        &self,
        root: &Path,
        path: &Path,
    ) -> io::Result<Box<dyn AsyncRead + Send + Unpin>> {
        LocalFileSystem.open_beneath(root, path).await
    }

    async fn replace_beneath(
        &self,
        root: &Path,
        path: &Path,
        expected: Option<Vec<u8>>,
        content: Vec<u8>,
    ) -> io::Result<()> {
        let root = root.to_path_buf();
        let path = path.to_path_buf();
        let release = Arc::clone(&self.release);
        let finished = Arc::clone(&self.finished);
        let task = tokio::spawn(async move {
            release.notified().await;
            let result = LocalFileSystem
                .replace_beneath(&root, &path, expected, content)
                .await;
            finished.notify_one();

            result
        });
        self.entered.notify_one();

        task.await.expect("replacement worker")
    }
}

fn write_options() -> TurnOptions {
    TurnOptions::from_output(schema()).with_tools(ToolSet::empty().with_write())
}

#[tokio::test]
async fn settlement_waits_for_filesystem_effect_completion() {
    // Arrange
    for store in stores().await {
        let root = tempfile::tempdir().expect("repository");
        let entered = Arc::new(Notify::new());
        let finished = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let harness = Harness::new(
            TestModel(Arc::new(Probe::default())),
            unbounded_context_budget(),
        )
        .store(store)
        .repository(repository_with_host_git(root.path()))
        .file_system(DeferredReplacement {
            entered: Arc::clone(&entered),
            finished: Arc::clone(&finished),
            release: Arc::clone(&release),
        });
        let mut session = harness
            .session("write", schema())
            .create()
            .await
            .expect("session");
        let mut turn = Box::pin(session.turn("write").options(write_options()).start());
        let control = turn.control();
        tokio::select! {
            result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
            () = entered.notified() => {},
        }

        // Act
        control.cancel();
        assert!(matches!(
            bounded(turn).await,
            Err(SessionError::Turn(TurnError::Cancelled))
        ));
        unsettled(&control).await;

        // Assert
        assert!(!root.path().join("file.txt").exists());
        assert_eq!(
            session.writes().await.expect("journal")[0].status,
            WriteStatus::Pending
        );
        assert!(matches!(
            session.send("ok").await,
            Err(SessionError::Busy { .. })
        ));
        control.retry_settlement().await.expect("no cleanup needed");
        assert!(matches!(
            session.send("ok").await,
            Err(SessionError::Busy { .. })
        ));
        release.notify_one();
        bounded(finished.notified()).await;
        bounded(control.settled())
            .await
            .expect("effects acknowledged");
        assert_eq!(
            tokio::fs::read(root.path().join("file.txt"))
                .await
                .expect("late replacement"),
            b"new\n"
        );
        assert_eq!(
            session.writes().await.expect("journal")[0].status,
            WriteStatus::Applied
        );
        let mut successor = Box::pin(session.turn("wait").options(options()).start());
        let successor_control = successor.control();
        tokio::select! {
            result = &mut successor => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
            () = tokio::time::sleep(Duration::from_millis(20)) => {},
        }
        control.cancel();
        control.retry_settlement().await.expect("stale retry");
        bounded(control.settled()).await.expect("stale effects");
        unsettled(&successor_control).await;
        drop(successor);
        bounded(successor_control.settled())
            .await
            .expect("successor cleanup");
    }
}

#[tokio::test]
async fn host_request_cancellation_retains_effect_and_outcome_admission() {
    // Arrange
    for store in stores().await {
        let root = tempfile::tempdir().expect("repository");
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let gate = Arc::new(Gate::new(store, Phase::Outcome));
        let probe = Arc::new(Probe::default());
        let harness = Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget())
            .store(gate.clone())
            .execution_identity(
                ag_harness::recovery::ExecutionIdentity::new("model", "1").expect("identity"),
            )
            .repository(repository_with_host_git(root.path()))
            .file_system(DeferredReplacement {
                entered: entered.clone(),
                finished: Arc::new(Notify::new()),
                release: release.clone(),
            });
        let mut session = harness
            .session("host-write", schema())
            .create()
            .await
            .expect("session");
        let mut turn = Box::pin(
            session
                .turn("write")
                .options(write_options())
                .host_id("write-id")
                .start(),
        );
        let control = turn.control();
        tokio::select! {
            result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
            () = bounded(entered.notified()) => {},
        }

        // Act
        control.cancel();
        assert!(matches!(
            bounded(turn).await,
            Err(SessionError::Turn(TurnError::Cancelled))
        ));
        unsettled(&control).await;

        // Assert
        assert!(matches!(
            session
                .turn("write")
                .options(write_options())
                .host_id("write-id")
                .await,
            Err(SessionError::HostTurnStopped(_))
        ));
        assert!(matches!(
            session
                .turn("ok")
                .options(options())
                .host_id("successor")
                .await,
            Err(SessionError::Busy { .. })
        ));
        release.notify_one();
        bounded(gate.entered.notified()).await;
        unsettled(&control).await;
        assert!(matches!(
            session
                .turn("ok")
                .options(options())
                .host_id("successor")
                .await,
            Err(SessionError::Busy { .. })
        ));
        gate.release.notify_one();
        bounded(control.settled()).await.expect("effects settled");
        let record = session
            .recover("write-id")
            .await
            .expect("lookup")
            .expect("record");
        assert_eq!(record.writes[0].status, WriteStatus::Applied);
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        session
            .turn("ok")
            .options(options())
            .host_id("successor")
            .await
            .expect("successor after effect settlement");
        assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn cancelled_intent_does_not_start_replacement() {
    // Arrange
    for store in stores().await {
        let root = tempfile::tempdir().expect("repository");
        let gate = Arc::new(Gate::new(store, Phase::Intent));
        let harness = Harness::new(
            TestModel(Arc::new(Probe::default())),
            unbounded_context_budget(),
        )
        .store(gate.clone())
        .repository(repository_with_host_git(root.path()));
        let mut session = harness
            .session("intent", schema())
            .create()
            .await
            .expect("session");
        let mut turn = Box::pin(session.turn("write").options(write_options()).start());
        let control = turn.control();
        tokio::select! {
            result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
            () = gate.entered.notified() => {},
        }

        // Act
        drop(turn);
        bounded(control.settled()).await.expect("no effects");
        gate.release.notify_one();

        // Assert
        assert!(!root.path().join("file.txt").exists());
        assert_eq!(
            session.writes().await.expect("journal")[0].status,
            WriteStatus::Pending
        );
        session.send("ok").await.expect("successor");
    }
}

#[tokio::test]
async fn dropped_ordinary_turn_retains_replacement_and_admission() {
    // Arrange
    for store in stores().await {
        let root = tempfile::tempdir().expect("repository");
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let gate = Arc::new(Gate::new(store, Phase::Outcome));
        let harness = Harness::new(
            TestModel(Arc::new(Probe::default())),
            unbounded_context_budget(),
        )
        .store(gate.clone())
        .repository(repository_with_host_git(root.path()))
        .file_system(DeferredReplacement {
            entered: entered.clone(),
            finished: Arc::new(Notify::new()),
            release: release.clone(),
        });
        let mut session = harness
            .session("ordinary", schema())
            .create()
            .await
            .expect("session");
        let mut turn = session.turn("write").options(write_options()).into_future();
        tokio::select! {
            result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
            () = entered.notified() => {},
        }

        // Act
        drop(turn);
        assert!(matches!(
            session.send("ok").await,
            Err(SessionError::Busy { .. })
        ));
        release.notify_one();
        bounded(gate.entered.notified()).await;

        // Assert
        assert!(root.path().join("file.txt").exists());
        assert!(matches!(
            session.send("ok").await,
            Err(SessionError::Busy { .. })
        ));
        gate.release.notify_one();
        bounded(async {
            loop {
                match session.send("ok").await {
                    Ok(_) => break,
                    Err(SessionError::Busy { .. }) => tokio::task::yield_now().await,
                    Err(error) => std::panic::resume_unwind(Box::new(error)),
                }
            }
        })
        .await;
        assert_eq!(
            session.writes().await.expect("journal")[0].status,
            WriteStatus::Applied
        );
    }
}

#[tokio::test]
async fn cancelled_outcome_failure_is_observable_through_settlement() {
    // Arrange
    for store in stores().await {
        let root = tempfile::tempdir().expect("repository");
        let gate = Arc::new(Gate::new(store, Phase::Outcome));
        gate.fail_outcome.store(true, Ordering::SeqCst);
        let harness = Harness::new(
            TestModel(Arc::new(Probe::default())),
            unbounded_context_budget(),
        )
        .store(gate.clone())
        .repository(repository_with_host_git(root.path()));
        let mut session = harness
            .session("outcome", schema())
            .create()
            .await
            .expect("session");
        let mut turn = Box::pin(session.turn("write").options(write_options()).start());
        let control = turn.control();
        tokio::select! {
            result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
            () = gate.entered.notified() => {},
        }

        // Act
        drop(turn);
        unsettled(&control).await;
        assert!(matches!(
            session.send("ok").await,
            Err(SessionError::Busy { .. })
        ));
        gate.release.notify_one();
        let error = bounded(control.settled())
            .await
            .expect_err("outcome failure");

        // Assert
        assert_eq!(error.phase(), SettlementPhase::Writes);
        assert!(error.to_string().contains("injected outcome failure"));
        assert!(root.path().join("file.txt").exists());
        assert_eq!(
            session.writes().await.expect("journal")[0].status,
            WriteStatus::Pending
        );
        session
            .send("ok")
            .await
            .expect("acknowledged effect permits successor");
    }
}

#[tokio::test]
async fn cancelled_write_replays_its_call_placeholder_and_unfinished_write() {
    // Arrange
    for store in stores().await {
        let root = tempfile::tempdir().expect("repository");
        let gate = Arc::new(Gate::new(store, Phase::Outcome));
        gate.fail_outcome.store(true, Ordering::SeqCst);
        let probe = Arc::new(Probe::default());
        let harness = Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget())
            .store(gate.clone())
            .repository(repository_with_host_git(root.path()));
        let mut session = harness
            .session("replay", schema())
            .create()
            .await
            .expect("session");
        let mut turn = Box::pin(session.turn("write").options(write_options()).start());
        let control = turn.control();
        tokio::select! {
            result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
            () = gate.entered.notified() => {},
        }
        drop(turn);
        gate.release.notify_one();
        let _ = bounded(control.settled()).await;

        // Act
        session.send("ok").await.expect("successor");

        // Assert
        let request = probe
            .requests
            .lock()
            .expect("requests")
            .last()
            .cloned()
            .expect("successor request");
        let [input, call, placeholder, note, next] = request.messages() else {
            std::panic::resume_unwind(Box::new(format!(
                "unexpected replay {:?}",
                request.messages()
            )));
        };
        assert_eq!(input, &ModelMessage::User("write".to_string()));
        assert!(matches!(call, ModelMessage::AssistantToolCall(call) if call.id() == "write"));
        assert!(matches!(
            placeholder,
            ModelMessage::ToolResult { call_id, content, .. }
                if call_id == "write" && content.contains("no result was recorded")
        ));
        assert!(matches!(
            note,
            ModelMessage::User(note)
                if note.starts_with("[harness] The turn above was interrupted (cancelled)")
                    && note.ends_with("Writes with unknown outcome: `file.txt`.")
        ));
        assert_eq!(next, &ModelMessage::User("ok".to_string()));
    }
}

#[tokio::test]
async fn failed_exchange_persistence_stops_the_turn_before_its_tool_runs() {
    // Arrange
    for store in stores().await {
        let root = tempfile::tempdir().expect("repository");
        let gate = Arc::new(Gate::new(store, Phase::None));
        gate.fail_append.store(true, Ordering::SeqCst);
        let harness = Harness::new(
            TestModel(Arc::new(Probe::default())),
            unbounded_context_budget(),
        )
        .store(gate.clone())
        .repository(repository_with_host_git(root.path()));
        let mut session = harness
            .session("append", schema())
            .create()
            .await
            .expect("session");

        // Act
        let error = session
            .turn("write")
            .options(write_options())
            .await
            .expect_err("append failure");

        // Assert
        let SessionError::Turn(error) = error else {
            std::panic::resume_unwind(Box::new(format!("unexpected error {error:?}")));
        };
        assert_eq!(error.error_type(), TurnErrorType::Session);
        assert!(error.to_string().contains("injected append failure"));
        assert!(matches!(error, TurnError::MessageJournal { .. }));
        assert!(!root.path().join("file.txt").exists());
        assert_eq!(
            session.writes().await.expect("journal"),
            Vec::<WriteRecord>::new()
        );
    }
}

#[test]
fn settlement_phases_have_stable_names() {
    // Arrange
    let phases = [
        SettlementPhase::Persistence,
        SettlementPhase::Writes,
        SettlementPhase::Commands,
    ];

    // Act
    let names = phases.map(SettlementPhase::as_str);

    // Assert
    assert_eq!(names, ["persistence", "writes", "commands"]);
}

#[tokio::test]
async fn one_shot_drop_retains_effect_completion() {
    // Arrange
    let root = tempfile::tempdir().expect("repository");
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let harness = Harness::new(
        TestModel(Arc::new(Probe::default())),
        unbounded_context_budget(),
    )
    .repository(repository_with_host_git(root.path()))
    .file_system(DeferredReplacement {
        entered: entered.clone(),
        finished: Arc::new(Notify::new()),
        release: release.clone(),
    });
    let mut turn = Box::pin(harness.turn("write", write_options()).start());
    let control = turn.control();
    tokio::select! {
        result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
        () = entered.notified() => {},
    }

    // Act
    drop(turn);
    unsettled(&control).await;
    release.notify_one();
    bounded(control.settled()).await.expect("effect completion");

    // Assert
    assert_eq!(
        tokio::fs::read(root.path().join("file.txt"))
            .await
            .expect("replacement"),
        b"new\n"
    );
}

#[tokio::test(start_paused = true)]
async fn stalled_renewal_and_terminal_persistence_keep_hard_deadlines() {
    // Arrange
    for phase in [Phase::Renew, Phase::Complete] {
        let store = Arc::new(ExternalStore::with_leases(
            Duration::from_secs(2),
            Duration::from_secs(2),
        ));
        let gate = Arc::new(Gate::new(store, phase));
        let harness = Harness::new(
            TestModel(Arc::new(Probe::default())),
            unbounded_context_budget(),
        )
        .store(gate.clone());
        let mut session = harness
            .session("deadline", schema())
            .create()
            .await
            .expect("session");
        let prompt = if phase == Phase::Renew { "wait" } else { "ok" };
        let mut turn = Box::pin(session.turn(prompt).options(options()).start());
        let control = turn.control();
        tokio::select! {
            result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
            () = gate.entered.notified() => {},
        }

        // Act
        let error = bounded(turn).await.expect_err("hard deadline");
        bounded(control.settled()).await.expect("cleanup settled");

        // Assert
        assert!(matches!(error, SessionError::OwnershipLost { .. }));
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn controlled_turns_reopen_sqlite_and_preserve_regular_results() {
    // Arrange
    let root = tempfile::tempdir().expect("database directory");
    let path = root.path().join("session.db");
    let probe = Arc::new(Probe::default());
    let harness =
        Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget()).database(&path);
    let mut session = harness
        .session("session", schema())
        .create()
        .await
        .expect("session");

    // Act
    let cancelled = session.turn("wait").options(options()).start();
    let control = cancelled.control();
    control.cancel();
    assert!(matches!(
        cancelled.await,
        Err(SessionError::Turn(TurnError::Cancelled))
    ));
    bounded(control.settled()).await.expect("settled");
    let success = session.turn("ok").options(options()).start();
    let success_control = success.control();
    bounded(success).await.expect("success");
    bounded(success_control.settled())
        .await
        .expect("success settled");
    let failure = session.turn("fail").options(options()).start();
    let failure_control = failure.control();
    assert!(matches!(
        bounded(failure).await,
        Err(SessionError::Turn(TurnError::Model(_)))
    ));
    bounded(failure_control.settled())
        .await
        .expect("failure settled");
    drop(session);
    drop(harness);
    let store = SqliteStore::open(&path).await.expect("reopen");

    // Assert
    let loaded = store.load_session("session").await.expect("history");
    assert_eq!(completed_turns(&loaded), 1);
    assert_eq!(loaded.turns.len(), 2);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
}

struct BrokenReplacement {
    panic: bool,
}

#[async_trait]
impl FileSystem for BrokenReplacement {
    async fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        LocalFileSystem.canonicalize(path).await
    }

    async fn open_beneath(
        &self,
        root: &Path,
        path: &Path,
    ) -> io::Result<Box<dyn AsyncRead + Send + Unpin>> {
        LocalFileSystem.open_beneath(root, path).await
    }

    async fn replace_beneath(
        &self,
        _root: &Path,
        _path: &Path,
        _expected: Option<Vec<u8>>,
        _content: Vec<u8>,
    ) -> io::Result<()> {
        if self.panic {
            std::panic::resume_unwind(Box::new("injected replacement panic"));
        }
        Err(io::Error::other("injected replacement failure"))
    }
}

#[tokio::test]
async fn write_failures_preserve_combined_diagnostics_and_unresolved_admission() {
    // Arrange
    for store in stores().await {
        for panic in [false, true] {
            let root = tempfile::tempdir().expect("repository");
            let gate = Arc::new(Gate::new(store.clone(), Phase::None));
            gate.fail_outcome.store(true, Ordering::SeqCst);
            let harness = Harness::new(
                TestModel(Arc::new(Probe::default())),
                unbounded_context_budget(),
            )
            .store(gate)
            .repository(repository_with_host_git(root.path()))
            .file_system(BrokenReplacement { panic });
            let id = if panic { "panic-write" } else { "failed-write" };
            let mut session = harness
                .session(id, schema())
                .create()
                .await
                .expect("session");
            let turn = session.turn("write").options(write_options()).start();
            let control = turn.control();

            // Act
            let error = bounded(turn).await.expect_err("write failed");
            let effects = bounded(control.settled())
                .await
                .expect_err("effect failure");
            control
                .retry_settlement()
                .await
                .expect("persistence retry does not replay");

            // Assert
            assert_eq!(effects.phase(), SettlementPhase::Writes);
            assert_eq!(
                effects
                    .to_string()
                    .contains("without acknowledging filesystem completion"),
                panic
            );
            assert_eq!(
                session.writes().await.expect("journal")[0].status,
                WriteStatus::Pending
            );
            if panic {
                drop(control);
                assert!(matches!(
                    session.send("ok").await,
                    Err(SessionError::Busy { .. })
                ));
            } else {
                assert!(error.to_string().contains("injected replacement failure"));
                assert!(error.to_string().contains("injected outcome failure"));
                assert!(effects.to_string().contains("injected replacement failure"));
                assert!(effects.to_string().contains("injected outcome failure"));
                session
                    .send("ok")
                    .await
                    .expect("acknowledged failure releases admission");
            }
        }
    }
}

#[tokio::test]
async fn lease_loss_settlement_waits_for_retained_replacement() {
    // Arrange
    let store = Arc::new(ExternalStore::with_leases(
        Duration::from_secs(2),
        Duration::from_secs(2),
    ));
    let gate = Arc::new(Gate::new(store, Phase::Renew));
    let root = tempfile::tempdir().expect("repository");
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let harness = Harness::new(
        TestModel(Arc::new(Probe::default())),
        unbounded_context_budget(),
    )
    .store(gate)
    .repository(repository_with_host_git(root.path()))
    .file_system(DeferredReplacement {
        entered: entered.clone(),
        finished: Arc::new(Notify::new()),
        release: release.clone(),
    });
    let mut session = harness
        .session("lease-write", schema())
        .create()
        .await
        .expect("session");
    let mut turn = Box::pin(session.turn("write").options(write_options()).start());
    let control = turn.control();
    tokio::select! {
        result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
        () = entered.notified() => {},
    }

    // Act
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::time::resume();
    assert!(matches!(
        bounded(turn).await,
        Err(SessionError::OwnershipLost { .. })
    ));
    unsettled(&control).await;
    assert!(matches!(
        session.send("ok").await,
        Err(SessionError::Busy { .. })
    ));
    release.notify_one();
    bounded(control.settled()).await.expect("late outcome");

    // Assert
    assert_eq!(
        session.writes().await.expect("journal")[0].status,
        WriteStatus::Applied
    );
    session.send("ok").await.expect("successor");
}

#[tokio::test]
async fn successful_controlled_writes_settle_once() {
    // Arrange
    for store in stores().await {
        let root = tempfile::tempdir().expect("repository");
        let harness = Harness::new(
            TestModel(Arc::new(Probe::default())),
            unbounded_context_budget(),
        )
        .store(store)
        .repository(repository_with_host_git(root.path()));
        let mut session = harness
            .session("success-write", schema())
            .create()
            .await
            .expect("session");
        let turn = session.turn("write").options(write_options()).start();
        let control = turn.control();

        // Act
        bounded(turn).await.expect("completed write");
        bounded(control.settled()).await.expect("settled");

        // Assert
        assert_eq!(
            session.writes().await.expect("journal")[0].status,
            WriteStatus::Applied
        );
        session.send("ok").await.expect("successor");
    }
}

#[tokio::test]
async fn host_recovery_survives_cancelled_acquisition_and_terminal_acknowledgments() {
    // Arrange
    for store in crate::store_fixture::stores().await {
        for (index, phase) in [
            Phase::Acquire,
            Phase::AcquireAck,
            Phase::Complete,
            Phase::CompleteAck,
        ]
        .into_iter()
        .enumerate()
        {
            let gate = Arc::new(Gate::new(Arc::clone(&store), phase));
            let probe = Arc::new(Probe::default());
            let harness = Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget())
                .store(gate.clone())
                .execution_identity(
                    ag_harness::recovery::ExecutionIdentity::new("model", "1").expect("identity"),
                );
            let mut session = harness
                .session(format!("host-ack-{index}"), schema())
                .create()
                .await
                .expect("session");
            let mut retry = harness.resume(session.id()).await.expect("retry");
            let mut turn = Box::pin(
                session
                    .turn("ok")
                    .options(options())
                    .host_id("host-id")
                    .start(),
            );
            let control = turn.control();

            // Act
            tokio::select! {
                result = &mut turn => std::panic::resume_unwind(Box::new(format!("completed before barrier: {result:?}"))),
                () = bounded(gate.entered.notified()) => {},
            }
            if phase != Phase::Acquire {
                let duplicate = retry.turn("ok").options(options()).host_id("host-id").await;
                if phase == Phase::CompleteAck {
                    assert!(duplicate.is_ok());
                } else {
                    assert!(matches!(
                        duplicate,
                        Err(SessionError::HostTurnInProgress(_))
                    ));
                }
            }
            control.cancel();
            assert!(matches!(
                bounded(turn).await,
                Err(SessionError::Turn(TurnError::Cancelled))
            ));
            unsettled(&control).await;
            gate.release.notify_one();
            bounded(control.settled()).await.expect("settled");
            let record = retry
                .recover("host-id")
                .await
                .expect("recover")
                .expect("record");
            let repeated = retry.turn("ok").options(options()).host_id("host-id").await;

            // Assert
            if matches!(phase, Phase::Complete | Phase::CompleteAck) {
                assert!(matches!(
                    record.status,
                    ag_harness::recovery::HostTurnStatus::Completed(_)
                ));
                assert!(repeated.is_ok());
                assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
            } else {
                assert!(matches!(
                    record.status,
                    ag_harness::recovery::HostTurnStatus::Interrupted { .. }
                ));
                assert!(matches!(repeated, Err(SessionError::HostTurnStopped(_))));
                assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
            }
        }
    }
}

#[tokio::test]
async fn host_retry_waiting_before_reservation_gets_recorded_classification() {
    // Arrange
    for store in crate::store_fixture::stores().await {
        let gate = Arc::new(Gate::new(store, Phase::Acquire));
        let probe = Arc::new(Probe::default());
        let harness = Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget())
            .store(gate.clone())
            .execution_identity(
                ag_harness::recovery::ExecutionIdentity::new("model", "1").expect("identity"),
            );
        let mut first = harness
            .session("queued-host", schema())
            .create()
            .await
            .expect("session");
        let mut retry = harness.resume(first.id()).await.expect("retry");
        let mut turn = Box::pin(first.turn("wait").options(options()).host_id("id").start());
        let control = turn.control();

        // Act
        tokio::select! {
            result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
            () = bounded(gate.entered.notified()) => {},
        }
        bounded(gate.lookup.notified()).await;
        let mut duplicate = Box::pin(retry.turn("wait").options(options()).host_id("id").start());
        tokio::select! {
            result = &mut duplicate => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
            () = bounded(gate.lookup.notified()) => {},
        }
        gate.release.notify_one();
        let result = bounded(duplicate).await;
        bounded(probe.entered.notified()).await;
        control.cancel();
        let original = bounded(turn).await;
        bounded(control.settled()).await.expect("settled");

        // Assert
        assert!(matches!(result, Err(SessionError::HostTurnInProgress(_))));
        assert!(matches!(
            original,
            Err(SessionError::Turn(TurnError::Cancelled))
        ));
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn host_acquisition_panic_releases_admission_without_execution() {
    // Arrange
    for store in crate::store_fixture::stores().await {
        let gate = Arc::new(Gate::new(store, Phase::AcquirePanic));
        let probe = Arc::new(Probe::default());
        let harness = Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget())
            .store(gate)
            .execution_identity(
                ag_harness::recovery::ExecutionIdentity::new("model", "1").expect("identity"),
            );
        let mut session = harness
            .session("panic-host", schema())
            .create()
            .await
            .expect("session");
        let turn = session.turn("ok").options(options()).host_id("id").start();
        let control = turn.control();

        // Act
        let result = bounded(turn).await;
        bounded(control.settled()).await.expect("settled");
        let recovered = session.recover("id").await.expect("lookup");

        // Assert
        assert!(matches!(
            result,
            Err(SessionError::Store {
                operation: "acquire host request",
                ..
            })
        ));
        assert!(recovered.is_none());
        assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn run_cancelled_during_a_write_settles_it_before_reporting() {
    // Arrange
    let root = tempfile::tempdir().expect("repository");
    let entered = Arc::new(Notify::new());
    let finished = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let harness = Harness::new(
        TestModel(Arc::new(Probe::default())),
        unbounded_context_budget(),
    )
    .store(Arc::new(MemoryStore::new()))
    .repository(repository_with_host_git(root.path()))
    .file_system(DeferredReplacement {
        entered: Arc::clone(&entered),
        finished: Arc::clone(&finished),
        release: Arc::clone(&release),
    });
    let session = harness
        .session("write", schema())
        .create()
        .await
        .expect("session");
    let run = session.run(RunRequest::new("write").tools(ToolSet::empty().with_write()));
    let token = run.cancel_token();
    let outcome = tokio::spawn(run.into_future());
    bounded(entered.notified()).await;

    // Act
    token.cancel();
    release.notify_one();
    let outcome = bounded(outcome).await.expect("run task");

    // Assert
    let error = outcome.result.expect_err("cancelled");
    assert_eq!(error.kind(), ErrorKind::Cancelled);
    assert_eq!(outcome.report.model_requests().len(), 1);
    assert_eq!((outcome.usage.input, outcome.usage.output), (30, 5));
    assert!(outcome.settlement.is_ok());
    assert_eq!(outcome.files_changed.len(), 1);
    assert_eq!(outcome.files_changed[0].path, "file.txt");
    assert_eq!(outcome.files_changed[0].status, WriteStatus::Applied);
    assert_eq!(
        tokio::fs::read(root.path().join("file.txt"))
            .await
            .expect("settled replacement"),
        b"new\n"
    );
}

#[tokio::test]
async fn run_reports_persistence_that_fails_after_one_retry_as_retryable() {
    // Arrange
    let gate = Arc::new(Gate::new(Arc::new(MemoryStore::new()), Phase::None));
    gate.fail_cleanup.store(true, Ordering::SeqCst);
    let probe = Arc::new(Probe::default());
    let harness =
        Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget()).store(gate.clone());
    let session = harness
        .session("session", schema())
        .create()
        .await
        .expect("session");
    let run = session.run(RunRequest::new("wait"));
    let token = run.cancel_token();
    let outcome = tokio::spawn(run.into_future());
    bounded(probe.entered.notified()).await;

    // Act
    token.cancel();
    let outcome = bounded(outcome).await.expect("run task");
    let attempts = gate.cleanup_attempts.load(Ordering::SeqCst);
    let unsettled = outcome.settlement.expect_err("persistence failed");
    let blocked = session.run(RunRequest::new("ok")).await.result;
    let still_failing = bounded(unsettled.retry())
        .await
        .expect_err("persistence still fails");
    let kind = still_failing.error().kind();
    let phase = still_failing
        .error()
        .get_ref()
        .downcast_ref::<SettlementError>()
        .map(SettlementError::phase);
    let debug = format!("{still_failing:?}");
    gate.fail_cleanup.store(false, Ordering::SeqCst);
    let retried = bounded(still_failing.retry()).await;

    // Assert
    assert_eq!(attempts, 2, "settlement retried exactly once");
    assert_eq!(
        outcome.result.map_err(|error| error.kind()).err(),
        Some(ErrorKind::Cancelled)
    );
    assert!(blocked.is_err(), "unsettled cleanup blocks new runs");
    assert_eq!(kind, ErrorKind::Store);
    assert_eq!(phase, Some(SettlementPhase::Persistence));
    assert!(debug.starts_with("Unsettled"), "{debug}");
    assert!(retried.is_ok(), "{retried:?}");
    assert!(
        session.run(RunRequest::new("ok")).await.result.is_ok(),
        "a successful retry readmits the session"
    );
}

#[tokio::test]
async fn run_retries_failed_cleanup_before_reporting_cancellation() {
    // Arrange
    let gate = Arc::new(Gate::new(Arc::new(MemoryStore::new()), Phase::Cleanup));
    gate.fail_cleanup.store(true, Ordering::SeqCst);
    let probe = Arc::new(Probe::default());
    let harness =
        Harness::new(TestModel(Arc::clone(&probe)), unbounded_context_budget()).store(gate.clone());
    let session = harness
        .session("session", schema())
        .create()
        .await
        .expect("session");
    let run = session.run(RunRequest::new("wait"));
    let token = run.cancel_token();
    let outcome = tokio::spawn(run.into_future());
    bounded(probe.entered.notified()).await;

    // Act
    token.cancel();
    bounded(gate.entered.notified()).await;
    gate.release.notify_one();
    bounded(gate.entered.notified()).await;
    gate.fail_cleanup.store(false, Ordering::SeqCst);
    gate.release.notify_one();
    let outcome = bounded(outcome).await.expect("run task");

    // Assert
    let error = outcome.result.expect_err("cancelled");
    assert_eq!(error.kind(), ErrorKind::Cancelled);
    assert!(
        session.run(RunRequest::new("ok")).await.result.is_ok(),
        "the retried cleanup readmits the session"
    );
}

#[tokio::test]
async fn run_keeps_its_output_when_its_records_cannot_be_read() {
    // Arrange
    let gate = Arc::new(Gate::new(Arc::new(MemoryStore::new()), Phase::None));
    gate.fail_writes.store(true, Ordering::SeqCst);
    let harness = Harness::new(
        TestModel(Arc::new(Probe::default())),
        unbounded_context_budget(),
    )
    .store(gate.clone());
    let session = harness
        .session("session", schema())
        .create()
        .await
        .expect("session");

    // Act
    let outcome = bounded(session.run(RunRequest::new("ok")).into_future()).await;

    // Assert
    assert_eq!(outcome.result.ok(), Some(RunOutput::Json(json!({}))));
    assert_eq!(
        outcome.records_error.map(|error| error.kind()),
        Some(ErrorKind::Store)
    );
    assert_eq!(outcome.files_changed, []);
    assert_eq!(outcome.report.model_requests().len(), 1);
}

#[tokio::test]
async fn run_reports_an_unsettled_write_beside_its_own_result() {
    // Arrange
    let root = tempfile::tempdir().expect("repository");
    let gate = Arc::new(Gate::new(Arc::new(MemoryStore::new()), Phase::Outcome));
    gate.fail_outcome.store(true, Ordering::SeqCst);
    let harness = Harness::new(
        TestModel(Arc::new(Probe::default())),
        unbounded_context_budget(),
    )
    .store(gate.clone())
    .repository(repository_with_host_git(root.path()));
    let session = harness
        .session("outcome", schema())
        .create()
        .await
        .expect("session");
    let run = session.run(RunRequest::new("write").tools(ToolSet::empty().with_write()));
    let token = run.cancel_token();
    let outcome = tokio::spawn(run.into_future());
    bounded(gate.entered.notified()).await;

    // Act
    token.cancel();
    gate.release.notify_one();
    let outcome = bounded(outcome).await.expect("run task");

    // Assert
    assert_eq!(
        outcome.result.map_err(|error| error.kind()).err(),
        Some(ErrorKind::Cancelled)
    );
    let unsettled = outcome.settlement.expect_err("write outcome failed");
    assert_eq!(unsettled.error().kind(), ErrorKind::ToolFailed);
    assert_eq!(
        unsettled
            .error()
            .get_ref()
            .downcast_ref::<SettlementError>()
            .map(SettlementError::phase),
        Some(SettlementPhase::Writes)
    );
}
