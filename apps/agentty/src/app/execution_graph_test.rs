//! Execution graph launch validation, handoff, and task graph unit tests, with
//! shared graph fixtures.

use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ag_contracts::{MockAgentChannel, PermissionMode, TurnRequest, TurnResult};
use ag_git::{DiffStats, MockGitClient};
use ag_protocol::{
    AgentResponse, ProtocolRequestProfile, QuestionItem, TurnPrompt, TurnPromptAttachment,
};
use ag_session::{
    AgentDefinition, AgentKind, AgentModel, AgentSelection, EnvId, ExecutionGraph,
    ExecutionGraphStatus, GraphBlockedReason, GraphCompletionGate, GraphContext,
    GraphControlRequest, GraphDependency, GraphExecutionProfile, GraphInputBinding, GraphNode,
    GraphNodeStatus, GraphOutput, GraphPostProcessing, GraphResultState, GraphWorkspaceAccess,
    SessionId, StartExecutionGraphRequest,
};
use ag_worker::SessionRunClient;
use tokio::sync::{Notify, mpsc, watch};

use super::{
    GraphDriverSession, GraphNodeLeases, SessionEnvs, SessionWorktreeEnvs, can_still_finish,
};
use crate::app::App;
use crate::app::service::MockSessionRunFactory;
use crate::app::service::test_support::accepting_session_commands;
use crate::app::session::SessionManager;
use crate::domain::session::{QueuedMessage, SessionHandles, Status};
use crate::domain::session_message::{SessionMessageKind, SessionTranscript};
use crate::infra::build_host::BuildHost;
use crate::infra::db::{AppRepositories, StoredGraphResult};
use crate::infra::fs::MockFsClient;
use crate::presentation::execution_graph::tests::acceptance_gated_view;
use crate::test_support::{
    SessionFixtureBuilder, new_test_app_with_clients, session_manager_with_handles,
    test_app_clients,
};

#[path = "execution_graph_driver_test.rs"]
pub(in crate::app) mod driver;

#[path = "execution_graph_boundary_test.rs"]
mod boundary;

#[path = "execution_graph_lifecycle_test.rs"]
mod lifecycle;

#[path = "execution_graph_control_test.rs"]
mod control;

#[path = "execution_graph_wake_test.rs"]
mod wake;

#[tokio::test]
async fn graph_launch_rejects_missing_budgets_and_unsupported_profiles_before_persistence() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let service = app.session_service();
    for scenario in [
        "budget",
        "fresh-writer",
        "invalid",
        "missing-session",
        "ineligible",
    ] {
        let mut graph = graph();
        let mut limits = BTreeMap::from([("calls".into(), 1)]);
        match scenario {
            "budget" => limits.clear(),
            "fresh-writer" => {
                graph.nodes.truncate(1);
                graph.nodes[0].execution.context = GraphContext::Fresh;
                graph.nodes[0].execution.response_profile = ProtocolRequestProfile::UtilityPrompt;
                graph.nodes[0].outputs[0].schema = ProtocolRequestProfile::UtilityPrompt;
                graph.nodes[0].definition.read_only = false;
                graph.nodes[0].execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
            }
            "invalid" => graph.nodes.clear(),
            "missing-session" => {
                graph.session_id = "missing".into();
                for node in &mut graph.nodes {
                    node.env_id = EnvId::SessionWorktree("missing".into());
                }
            }
            _ => {
                *app.sessions.session_handles()["sess"]
                    .status
                    .lock()
                    .expect("status") = Status::Done;
            }
        }

        // Act
        let result = app
            .drive_session_request(service.start_execution_graph(StartExecutionGraphRequest {
                graph,
                provider_call_limits: limits,
            }))
            .await;

        // Assert
        assert!(result.is_err(), "{scenario}");
        assert!(
            app.services
                .db()
                .graphs()
                .load_graph("graph", None)
                .await
                .expect("snapshot")
                .is_none()
        );
    }
}

#[tokio::test]
async fn graph_handoffs_reject_stale_or_conflicting_claims_before_worker_delivery() {
    for scenario in [
        "utility",
        "env",
        "task-worktree-env",
        "node",
        "receipt",
        "running",
        "missing-graph",
        "missing-session",
        "status",
    ] {
        // Arrange
        let (mut app, _directory) = crate::test_support::new_test_app().await;
        seed_session(&mut app.sessions, app.services.db()).await;
        let mut request = claimed_handoff_request(&mut app).await;
        match scenario {
            "utility" => {
                request.dispatch.record.execution = ag_session::GraphExecutionRef::UtilityRun {
                    run_id: "utility".into(),
                }
            }
            "env" => {
                request.location = ag_worker::GraphEnvLocation::Folder("other-workspace".into());
            }
            // A task worktree node runs only in its own worktree's folder,
            // never in the session's.
            "task-worktree-env" => {
                request.dispatch.node.env_id = EnvId::TaskWorktree(
                    ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", "first"),
                );
            }
            "node" => request.dispatch.node.objective.push_str("changed"),
            "receipt" => request.dispatch.record.node_id = "missing".into(),
            "running" => {
                let operation_id = task_operation_id(&request.dispatch.record.execution);
                app.services
                    .db()
                    .operations()
                    .mark_session_operation_running(operation_id)
                    .await
                    .expect("running");
            }
            "missing-graph" => request.dispatch.record.graph_id = "missing".into(),
            "missing-session" => {
                *app.sessions = session_manager_with_handles(Vec::new(), HashMap::new());
            }
            "status" => {
                *app.sessions.session_handles()["sess"]
                    .status
                    .lock()
                    .expect("status") = Status::Done;
            }
            _ => {}
        }
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();

        // Act
        app.sessions
            .enqueue_claimed_graph_task(
                &app.services,
                request,
                tokio_util::sync::CancellationToken::new(),
                response_tx,
            )
            .await;

        // Assert
        assert!(
            response_rx.await.expect("completion").is_err(),
            "{scenario}"
        );
    }
}

#[test]
fn graph_can_still_finish_only_while_it_runs_or_waits_with_budget_and_room_left() {
    // Arrange
    let gated = acceptance_gated_view().progress.expect("gated progress");
    let with_status = |status| {
        let mut progress = gated.clone();
        progress.status = status;

        progress
    };
    let waiting_for = |reason| {
        let mut progress = gated.clone();
        progress.nodes[1].blocked.push(reason);

        progress
    };

    // Act
    let finishable = [gated.clone(), with_status(ExecutionGraphStatus::Running)]
        .map(|progress| can_still_finish(&progress));
    let stuck = [
        with_status(ExecutionGraphStatus::Paused),
        with_status(ExecutionGraphStatus::Failed),
        with_status(ExecutionGraphStatus::Completed),
        with_status(ExecutionGraphStatus::Cancelled),
        waiting_for(GraphBlockedReason::BudgetExhausted("calls".into())),
        waiting_for(GraphBlockedReason::WorktreeLimit {
            limit: 10,
            used: 10,
        }),
        waiting_for(GraphBlockedReason::DiskSpace {
            free: 1,
            needed: 2,
            unmeasured: 0,
        }),
        {
            let mut progress = gated.clone();
            progress.nodes[1].status = GraphNodeStatus::Uncommitted;

            progress
        },
    ]
    .map(|progress| can_still_finish(&progress));

    // Assert
    assert_eq!(finishable, [true; 2]);
    assert_eq!(stuck, [false; 8]);
}

#[tokio::test]
async fn task_graph_preserves_context_and_waits_for_acceptance_and_ordered_effects() {
    // Arrange
    let GraphScenario {
        mut app,
        directory: _directory,
        effects_entered,
        effects_release,
        mut observed_rx,
    } = GraphScenario::new().await;
    let db = app.services.db().clone();
    let _consumer = app.sessions.foreground_consumer();
    let service = app.session_service();
    let request = StartExecutionGraphRequest {
        graph: graph(),
        provider_call_limits: BTreeMap::from([("calls".into(), 2)]),
    };

    // Act: launch the reader; the acceptance gate keeps the writer unclaimed.
    app.drive_session_request(service.start_execution_graph(request.clone()))
        .await
        .expect("launch");
    let first = app
        .drive_session_request(async { observed_rx.recv().await.expect("first turn") })
        .await;
    let result = app
        .drive_session_request(wait_result(
            db.clone(),
            app.services.graph_wake.subscribe(),
            "first",
        ))
        .await;
    assert_reader_result(&mut app, &first, &request, &result).await;

    // Act: explicit acceptance wakes the writer, whose effects still own
    // settlement.
    let review = app
        .services
        .graph_resources
        .background_readers(&EnvId::SessionWorktree("sess".into()))
        .read_owned()
        .await;
    app.drive_session_request(service.accept_execution_graph_result(result.result.reference))
        .await
        .expect("accept");
    queue_sync_behind_selected_graph_writer(&mut app, &mut observed_rx).await;
    drop(review);
    let second = app
        .drive_session_request(async { observed_rx.recv().await.expect("second turn") })
        .await;
    effects_entered.notified().await;
    let task = db
        .tasks()
        .load_task("task-second")
        .await
        .expect("task")
        .expect("present");

    // Assert
    assert_eq!(
        task.attempts[0].status,
        ag_session::TaskAttemptStatus::Running
    );
    assert_eq!(second.permission_mode, PermissionMode::AutoEdit);
    assert!(second.prompt.agent_text().contains("result @decorator"));
    assert_writer_build_job_caps(&first, &second);
    assert!(
        app.services
            .graph_resources
            .environment(&EnvId::SessionWorktree("sess".into()))
            .try_write()
            .is_err()
    );
    assert!(
        app.services
            .graph_resources
            .background_readers(&EnvId::SessionWorktree("sess".into()))
            .try_read()
            .is_err()
    );
    assert_eq!(
        db.graphs()
            .list_results("graph", "second", "response")
            .await
            .expect("results")
            .len(),
        0
    );

    // Act: finish effects and inspect the authoritative result and ordinary
    // chat.
    effects_release.notify_one();
    let second_result = app
        .drive_session_request(wait_result(
            db.clone(),
            app.services.graph_wake.subscribe(),
            "second",
        ))
        .await;
    assert_eq!(second_result.result.state, GraphResultState::Validated);
    assert_ordinary_context(&db).await;
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn independent_graph_readers_overlap_beside_the_session_worker() {
    // Arrange: each reader's turn ends only once both readers are inside
    // their turns, which serial execution never reaches.
    let both_started = Arc::new(tokio::sync::Barrier::new(2));
    let (mut app, _directory) = reader_app(move || {
        let both_started = both_started.clone();
        Box::pin(async move {
            both_started.wait().await;
            Ok(reader_turn_result())
        })
    })
    .await;
    let mut graph = graph();
    graph.nodes = vec![node("first"), node("second")];
    let service = app.session_service();

    // Act
    app.drive_session_request(service.start_execution_graph(StartExecutionGraphRequest {
        graph,
        provider_call_limits: BTreeMap::from([("calls".into(), 2)]),
    }))
    .await
    .expect("launch");
    for node_id in ["first", "second"] {
        app.drive_session_request(tokio::time::timeout(
            std::time::Duration::from_secs(5),
            wait_result(
                app.services.db().clone(),
                app.services.graph_wake.subscribe(),
                node_id,
            ),
        ))
        .await
        .expect("readers overlap");
    }

    // Assert
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn stopping_the_session_cancels_graph_readers_beside_its_worker() {
    // Arrange: the reader's turn runs until it is canceled.
    let started = Arc::new(Notify::new());
    let turn_started = started.clone();
    let (mut app, _directory) = reader_app(move || {
        turn_started.notify_one();
        Box::pin(std::future::pending())
    })
    .await;
    let mut graph = graph();
    graph.nodes.truncate(1);
    let service = app.session_service();
    app.drive_session_request(service.start_execution_graph(StartExecutionGraphRequest {
        graph,
        provider_call_limits: BTreeMap::from([("calls".into(), 1)]),
    }))
    .await
    .expect("launch");
    app.drive_session_request(started.notified()).await;
    app.sessions.sync_from_handles();

    // Act
    app.stop_session_turn("sess").await.expect("stop");

    // Assert
    let db = app.services.db().clone();
    app.drive_session_request(tokio::time::timeout(
        std::time::Duration::from_secs(5),
        async {
            while db
                .tasks()
                .load_task("task-first")
                .await
                .expect("task")
                .expect("present")
                .attempts[0]
                .status
                != ag_session::TaskAttemptStatus::Canceled
            {
                tokio::task::yield_now().await;
            }
        },
    ))
    .await
    .expect("stop cancels the reader");
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn canceling_a_graph_reader_keeps_queued_chat_prompts() {
    // Arrange: the reader's turn runs until it is canceled while a chat
    // prompt waits for the session's own turns; a question raised meanwhile
    // pauses the worker, so only a clear could remove the prompt.
    let started = Arc::new(Notify::new());
    let turn_started = started.clone();
    let (mut app, _directory) = reader_app(move || {
        turn_started.notify_one();
        Box::pin(std::future::pending())
    })
    .await;
    let mut graph = graph();
    graph.nodes.truncate(1);
    let revision = graph.revision;
    let service = app.session_service();
    app.drive_session_request(service.start_execution_graph(StartExecutionGraphRequest {
        graph,
        provider_call_limits: BTreeMap::from([("calls".into(), 1)]),
    }))
    .await
    .expect("launch");
    app.drive_session_request(started.notified()).await;
    let handles = &app.sessions.session_handles()["sess"];
    *handles.status.lock().expect("status") = Status::Question;
    let queue = Arc::clone(&handles.queued_messages);
    let queued_prompt = QueuedMessage::new(1, TurnPrompt::from_text("queued follow-up".into()));
    queue
        .lock()
        .expect("queue")
        .push_back(queued_prompt.clone());
    // The reader's context holds one queue handle until its task ends.
    // Cleanup abandons queued prompts, so the reader's end is observed
    // directly.
    let holders_while_reading = Arc::strong_count(&queue);

    // Act
    app.drive_session_request(service.cancel_execution_graph(GraphControlRequest {
        graph_id: "graph".into(),
        revision,
    }))
    .await
    .expect("cancel");
    app.drive_session_request(tokio::time::timeout(
        std::time::Duration::from_secs(5),
        async {
            while Arc::strong_count(&queue) >= holders_while_reading {
                tokio::task::yield_now().await;
            }
        },
    ))
    .await
    .expect("the reader ends");

    // Assert
    assert_eq!(*queue.lock().expect("queue"), [queued_prompt]);
    app.services.wait_for_cleanup_tasks(None).await;
}

type ReaderTurn = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<TurnResult, ag_contracts::AgentError>> + Send>,
>;

/// Builds an app whose `sess` session runs graph reader turns through `turn`.
async fn reader_app(
    turn: impl Fn() -> ReaderTurn + Clone + Send + Sync + 'static,
) -> (App, tempfile::TempDir) {
    let mut factory = MockSessionRunFactory::new();
    factory
        .expect_session_commands()
        .returning(accepting_session_commands);
    factory.expect_create().once().returning(|id, _| {
        let mut channel = MockAgentChannel::new();
        channel
            .expect_shutdown_session()
            .returning(|_| Box::pin(async { Ok(()) }));
        SessionRunClient::from_channel(id.to_string(), Arc::new(channel))
    });
    factory
        .expect_create_graph_task()
        .returning(move |context_id, _, _| {
            let turn = turn.clone();
            let mut channel = MockAgentChannel::new();
            channel
                .expect_run_turn()
                .once()
                .returning(move |_, mut request, _| {
                    // Spend the reserved call so no budget clone outlives the
                    // turn and delays cleanup.
                    if let Some(budget) = request.provider_call_budget.take() {
                        budget.consume().expect("reserved provider call");
                    }

                    turn()
                });
            channel
                .expect_shutdown_session()
                .returning(|_| Box::pin(async { Ok(()) }));
            Ok(SessionRunClient::from_channel(
                context_id.into(),
                Arc::new(channel),
            ))
        });
    let clients = test_app_clients().with_session_run_factory(Arc::new(factory));
    let (mut app, directory) = new_test_app_with_clients(clients).await;
    let git = install_session_worktree(&mut app);
    app.services.set_git_client(Arc::new(git));
    seed_session(&mut app.sessions, app.services.db()).await;

    (app, directory)
}

fn reader_turn_result() -> TurnResult {
    TurnResult {
        assistant_message: AgentResponse::plain("read"),
        context_reset: false,
        harness_report: None,
        provider_conversation_id: None,
        usage: ag_contracts::test_support::token_usage("graph-model", 1, 1),
    }
}

async fn queue_sync_behind_selected_graph_writer(
    app: &mut App,
    observed_rx: &mut mpsc::UnboundedReceiver<TurnRequest>,
) {
    let status = app.sessions.session_handles()["sess"].status.clone();
    let background_readers = app
        .services
        .graph_resources
        .background_readers(&EnvId::SessionWorktree("sess".into()));
    // The node's status lease shows `InProgress` before the worker selects
    // the writer, so also wait for the selected writer to queue behind the
    // held review, which turns new readers away.
    app.drive_session_request(tokio::time::timeout(
        std::time::Duration::from_secs(5),
        async {
            while background_readers.try_read().is_ok()
                || *status.lock().expect("status") != Status::InProgress
            {
                tokio::task::yield_now().await;
            }
        },
    ))
    .await
    .expect("selected writer publishes ownership while waiting for review");
    app.sessions.sync_from_handles();
    app.rebase_session("sess")
        .await
        .expect("sync queues behind selected writer");
    assert_eq!(*status.lock().expect("status"), Status::InProgress);
    assert!(
        observed_rx.try_recv().is_err(),
        "review still excludes provider execution"
    );
    // This test owns sync admission; sync execution is covered separately.
    let sync = app
        .services
        .db()
        .operations()
        .load_unfinished_session_operations()
        .await
        .expect("operations")
        .into_iter()
        .find(|operation| operation.kind == "rebase")
        .expect("queued sync");
    app.services
        .db()
        .operations()
        .mark_session_operation_canceled(&sync.id, "admission checked")
        .await
        .expect("cancel queued sync");
}

async fn assert_ordinary_context(db: &AppRepositories) {
    let ordinary = db
        .sessions()
        .load_session("sess")
        .await
        .expect("session")
        .expect("present");

    // Assert
    assert_eq!(
        db.sessions()
            .get_session_provider_conversation_id("sess")
            .await
            .expect("ordinary provider")
            .as_deref(),
        Some("ordinary-provider")
    );
    assert_eq!(
        db.sessions()
            .get_session_instruction_conversation_id("sess")
            .await
            .expect("ordinary instructions")
            .as_deref(),
        Some("ordinary-instructions")
    );
    assert!(
        ordinary
            .questions
            .as_deref()
            .expect("ordinary questions")
            .contains("ordinary question")
    );
    // Graph conversations stay out of chat; only the approval the user owes
    // is announced there, once.
    assert_eq!(
        db.sessions()
            .load_session_messages("sess")
            .await
            .expect("messages")
            .into_iter()
            .map(|message| (message.kind, message.content))
            .collect::<Vec<_>>(),
        [(
            SessionMessageKind::WorkflowNotice.as_str().to_string(),
            "result @decorator\n\n`first` of `graph` awaits your approval; reply in chat to \
             accept or revise it."
                .to_string(),
        )]
    );
    assert!(
        db.tasks()
            .load_task("task-second")
            .await
            .expect("task")
            .expect("present")
            .completed_at
            .is_none()
    );
}

/// Asserts that only the `writer` turn of [`GraphScenario`] got build job
/// caps, two jobs on its twelve cores, which only lower the user's values.
fn assert_writer_build_job_caps(reader: &TurnRequest, writer: &TurnRequest) {
    assert_eq!(
        reader.tool_environment,
        ag_contracts::ToolEnvironment::default()
    );
    assert_eq!(
        [
            "CARGO_BUILD_JOBS",
            "MAKEFLAGS",
            "RUST_TEST_THREADS",
            ag_contracts::BUILD_JOBS_VARIABLE,
        ]
        .map(|name| writer.tool_environment.get(name)),
        // The user's lower Cargo limit is inherited unchanged; their
        // unlimited `make` gets the cap.
        [None, Some("-j -j2"), Some("2"), Some("2")]
    );
}

struct GraphScenario {
    app: App,
    directory: tempfile::TempDir,
    effects_entered: Arc<Notify>,
    effects_release: Arc<Notify>,
    observed_rx: mpsc::UnboundedReceiver<TurnRequest>,
}

impl GraphScenario {
    async fn new() -> Self {
        let (observed_tx, observed_rx) = mpsc::unbounded_channel::<TurnRequest>();
        let effects_entered = Arc::new(Notify::new());
        let effects_release = Arc::new(Notify::new());
        let mut factory = MockSessionRunFactory::new();
        factory
            .expect_session_commands()
            .returning(accepting_session_commands);
        factory.expect_create().once().returning(|id, _| {
            let mut channel = MockAgentChannel::new();
            channel
                .expect_shutdown_session()
                .returning(|_| Box::pin(async { Ok(()) }));
            SessionRunClient::from_channel(id.to_string(), Arc::new(channel))
        });
        factory.expect_create_graph_task().times(2).returning(
            move |context_id, session_id, kind| {
                assert!(uuid::Uuid::parse_str(context_id).is_ok());
                assert_eq!(session_id.as_str(), "sess");
                assert_eq!(kind, AgentKind::Codex);
                let mut channel = MockAgentChannel::new();
                let observed = observed_tx.clone();
                channel
                    .expect_run_turn()
                    .once()
                    .returning(move |_, mut request, _| {
                        // Observe the request without its budget: a retained
                        // clone keeps the graph's spending writer open, so
                        // cleanup would wait out its shutdown deadline.
                        request
                            .provider_call_budget
                            .take()
                            .expect("graph budget")
                            .consume()
                            .expect("reserved provider call");
                        observed.send(request).expect("observe task");
                        Box::pin(async {
                            Ok(TurnResult {
                                assistant_message: AgentResponse::plain("result @decorator"),
                                context_reset: false,
                                harness_report: None,
                                provider_conversation_id: Some("isolated-provider".into()),
                                usage: ag_contracts::test_support::token_usage("graph-model", 3, 5),
                            })
                        })
                    });
                channel
                    .expect_shutdown_session()
                    .once()
                    .returning(|_| Box::pin(async { Ok(()) }));
                Ok(SessionRunClient::from_channel(
                    context_id.into(),
                    Arc::new(channel),
                ))
            },
        );
        // Twelve cores give the default six writer slots two build jobs each.
        let build_host = BuildHost::new(
            std::num::NonZeroUsize::new(12).expect("cores"),
            BTreeMap::from([
                ("CARGO_BUILD_JOBS".to_string(), "1".to_string()),
                ("MAKEFLAGS".to_string(), "-j".to_string()),
            ]),
        );
        let clients = test_app_clients()
            .with_session_run_factory(Arc::new(factory))
            .with_build_host(build_host);
        let (mut app, directory) = new_test_app_with_clients(clients).await;
        install_graph_environment(&mut app, &effects_entered, &effects_release);
        seed_session(&mut app.sessions, app.services.db()).await;
        *app.sessions.session_handles()["sess"]
            .status
            .lock()
            .expect("status") = Status::Draft;
        app.services
            .db()
            .sessions()
            .update_session_status_with_timing_at("sess", "Draft", 0)
            .await
            .expect("prepared draft");

        Self {
            app,
            directory,
            effects_entered,
            effects_release,
            observed_rx,
        }
    }
}

fn install_graph_environment(
    app: &mut App,
    effects_entered: &Arc<Notify>,
    effects_release: &Arc<Notify>,
) {
    let mut git = install_session_worktree(app);
    let entered = effects_entered.clone();
    let release = effects_release.clone();
    git.expect_is_worktree_clean().once().returning(move |_| {
        let entered = entered.clone();
        let release = release.clone();
        Box::pin(async move {
            entered.notify_one();
            release.notified().await;
            Ok(true)
        })
    });
    app.services.set_git_client(Arc::new(git));
}

/// Installs a filesystem where the `sess` worktree exists and returns the
/// Git client that validates it, for callers to extend and install.
fn install_session_worktree(app: &mut App) -> MockGitClient {
    let mut fs = MockFsClient::new();
    fs.expect_is_dir().returning(|_| true);
    app.services.set_fs_client(Arc::new(fs));
    let mut git = MockGitClient::new();
    git.expect_detect_git_info()
        .returning(|_| Box::pin(async { Some("wt/sess".into()) }));
    git.expect_main_checkout_working_tree()
        .returning(|_| Box::pin(async { Ok(None) }));
    git.expect_diff()
        .returning(|_, _| Box::pin(async { Ok(String::new()) }));
    git.expect_diff_stats()
        .returning(|_, _| Box::pin(async { Ok(DiffStats::default()) }));

    git
}

async fn assert_reader_result(
    app: &mut App,
    first: &TurnRequest,
    request: &StartExecutionGraphRequest,
    result: &StoredGraphResult,
) {
    let db = app.services.db().clone();
    let graph = &request.graph;
    let service = app.session_service();
    let pending = db
        .graphs()
        .list_executions("graph", graph.revision)
        .await
        .expect("executions");

    // Assert
    assert_eq!(first.model, "gpt-6.1-sol");
    assert_eq!(first.permission_mode, PermissionMode::ReadOnly);
    assert_eq!(first.agent_profile.current(), Some("Captured instructions"));
    assert_eq!(first.continuation.provider_conversation_id(), None);
    assert_eq!(first.continuation.replay_transcript(), None);
    assert_eq!(
        first
            .prompt
            .attachments
            .iter()
            .map(|image| &image.local_image_path)
            .collect::<Vec<_>>(),
        graph.nodes[0]
            .request
            .attachments
            .iter()
            .map(|image| &image.local_image_path)
            .collect::<Vec<_>>()
    );
    assert!(first.prompt.text.contains("\"src/main.rs\""));
    assert_eq!(pending.len(), 1);
    assert_eq!(result.result.state, GraphResultState::Validated);
    let history = db
        .graphs()
        .load_task_turn(&pending[0].execution)
        .await
        .expect("history")
        .expect("observed response");
    assert_eq!(
        history.provider_conversation_id.as_deref(),
        Some("isolated-provider")
    );
    app.drive_session_request(service.start_execution_graph(request.clone()))
        .await
        .expect("idempotent launch");
    let mut conflicting = request.clone();
    conflicting.provider_call_limits.insert("calls".into(), 3);
    assert!(
        app.drive_session_request(service.start_execution_graph(conflicting))
            .await
            .is_err()
    );

    let mut stale = result.result.reference.clone();
    stale.graph_revision = NonZeroU64::new(2).expect("revision");
    assert!(
        app.drive_session_request(service.accept_execution_graph_result(stale))
            .await
            .is_err()
    );
    let mut missing = result.result.reference.clone();
    missing.graph_id = "missing".into();
    assert!(
        app.drive_session_request(service.accept_execution_graph_result(missing))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn session_worktree_envs_locate_only_their_session_worktree_nodes() {
    // Arrange
    let environments =
        SessionWorktreeEnvs::resolver(SessionId::from("sess"), PathBuf::from("workspace"));
    let node = graph().nodes.remove(0);
    let mut foreign = node.clone();
    foreign.env_id = EnvId::SessionWorktree("other".into());
    let location = ag_worker::GraphEnvLocation::Folder("workspace".into());

    // Act
    let placed = environments.locate("graph", &node).await;
    let refused = environments.locate("graph", &foreign).await;
    let prepared = environments
        .prepare(&run_request().dispatch, &location)
        .await;

    // Assert
    assert_eq!(placed, Ok(Some(location)));
    assert_eq!(
        refused,
        Err(ag_contracts::OneShotError::new(
            "Graph node first names an Env other than its session worktree"
        ))
    );
    assert_eq!(prepared, Ok(()));
}

#[tokio::test]
async fn session_envs_place_task_worktree_nodes_and_announce_each_creation() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let worktree = ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", "first");
    let folder = SessionManager::task_worktree_folder(app.services.base_path(), &worktree);
    let (fs_client, git_client) = creating_task_worktree(&worktree);
    app.services.set_fs_client(Arc::new(fs_client));
    app.services.set_git_client(Arc::new(git_client));
    app.services
        .db()
        .task_worktrees()
        .reserve_task_worktree(
            &worktree,
            &crate::infra::db::TaskWorktreeOwner {
                graph_id: "graph".into(),
                node_id: "first".into(),
            },
            "main",
        )
        .await
        .expect("reservation");
    let leases = GraphNodeLeases::default();
    let transcript = Arc::new(Mutex::new(SessionTranscript::ephemeral(Vec::new())));
    let environments = SessionEnvs::resolver(
        app.services.clone(),
        (SessionId::from("sess"), PathBuf::from("workspace")),
        leases.clone(),
        Arc::new(Mutex::new(Status::Review)),
        Arc::clone(&transcript),
    );
    let mut request = run_request();
    request.dispatch.node.env_id = EnvId::TaskWorktree(worktree.clone());
    let mut foreign = request.dispatch.node.clone();
    foreign.env_id = EnvId::TaskWorktree(ag_session::TaskWorktreeId::for_node(
        &"other".into(),
        "graph",
        "first",
    ));
    let mut unreserved = request.dispatch.clone();
    unreserved.node.env_id = EnvId::TaskWorktree(ag_session::TaskWorktreeId::for_node(
        &"sess".into(),
        "graph",
        "second",
    ));
    let location = ag_worker::GraphEnvLocation::Folder(folder.clone());

    // Act
    let placed = environments.locate("graph", &request.dispatch.node).await;
    let room = environments.admit_new_env(
        &request.dispatch.node,
        &ag_worker::GraphEnvDemand::default(),
    );
    let refused = environments.locate("graph", &foreign).await;
    let prepared = environments.prepare(&request.dispatch, &location).await;
    let missing = environments.prepare(&unreserved, &location).await;
    let session_node = environments
        .prepare(&run_request().dispatch, &location)
        .await;

    // Assert
    assert_eq!(placed, Ok(Some(location)));
    assert_eq!(room, Ok(()), "the volume has room");
    assert!(refused.is_err());
    assert_eq!(prepared, Ok(()));
    assert_eq!(session_node, Ok(()));
    let missing = missing.expect_err("no record").to_string();
    assert!(missing.ends_with("has no record"));
    let notice = transcript
        .lock()
        .expect("transcript")
        .replay_text()
        .expect("notice");
    assert!(
        notice.contains(&format!(
            "[Worktree] Created {} for node first from main (1 of 10 worktrees in use)",
            worktree.branch()
        )),
        "creation notice"
    );
    // Each preparation held the session's status until the pass settles.
    assert_eq!(leases.0.lock().expect("leases").len(), 2);
    assert_eq!(
        app.services
            .db()
            .task_worktrees()
            .load_task_worktree(&worktree)
            .await
            .expect("record")
            .map(|row| row.state),
        Some(crate::infra::db::TaskWorktreeState::Ready)
    );
}

/// Filesystem and Git that create `worktree` from `main` at `base-commit`
/// with nothing left over: its folder exists only once it was added.
#[tokio::test]
async fn session_envs_admit_a_new_worktree_only_above_the_disk_floor() {
    // Arrange: the volume has 1 GiB free, below the default 20 GiB floor,
    // until a sample fails; `ready` already has its folder.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let samples = Arc::new(AtomicUsize::new(0));
    let sample_count = Arc::clone(&samples);
    let mut fs_client = MockFsClient::new();
    fs_client
        .expect_is_dir()
        .returning(|path| path.to_string_lossy().ends_with("ready"));
    fs_client.expect_available_space().returning(move |_| {
        let sample = sample_count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if sample == 0 {
                Ok(1 << 30)
            } else {
                Err(crate::infra::fs::FsError::Io(std::io::Error::other(
                    "unreadable volume",
                )))
            }
        })
    });
    app.services.set_fs_client(Arc::new(fs_client));
    let environments = SessionEnvs::resolver(
        app.services.clone(),
        (SessionId::from("sess"), PathBuf::from("workspace")),
        GraphNodeLeases::default(),
        Arc::new(Mutex::new(Status::Review)),
        Arc::new(Mutex::new(SessionTranscript::ephemeral(Vec::new()))),
    );
    let mut node = run_request().dispatch.node;
    node.env_id = EnvId::TaskWorktree(ag_session::TaskWorktreeId::for_node(
        &"sess".into(),
        "graph",
        "first",
    ));
    let mut ready = node.clone();
    ready.id = "ready".into();
    ready.env_id = EnvId::TaskWorktree(ag_session::TaskWorktreeId {
        session_id: "sess".into(),
        worktree_id: "ready".into(),
    });
    let demand = ag_worker::GraphEnvDemand {
        largest_sibling_bytes: 0,
        unmeasured_siblings: 0,
    };
    let gib = 1_u64 << 30;

    // Act
    environments.locate("graph", &node).await.expect("located");
    let short = environments.admit_new_env(&node, &demand);
    let unsampled = environments.admit_new_env(&node, &demand);
    environments.locate("graph", &node).await.expect("located");
    let unreadable = environments.admit_new_env(&node, &demand);
    environments.locate("graph", &ready).await.expect("located");
    let existing = environments.admit_new_env(&ready, &demand);
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(
        short,
        Err(GraphBlockedReason::DiskSpace {
            free: gib,
            needed: 20 * gib,
            unmeasured: 0,
        })
    );
    assert_eq!([unsampled, unreadable, existing], [Ok(()), Ok(()), Ok(())]);
    assert_eq!(
        samples.load(Ordering::SeqCst),
        2,
        "an existing folder needs no sample"
    );
}

/// One-revision graph of `count` independent standalone writers of `sess`.
fn standalone_wave(count: usize) -> ExecutionGraph {
    let template = run_request().dispatch.node;
    let nodes = (0..count)
        .map(|index| {
            let mut node = template.clone();
            node.id = format!("writer-{index}");
            node.env_id = EnvId::TaskWorktree(ag_session::TaskWorktreeId::for_node(
                &"sess".into(),
                "graph",
                &node.id,
            ));
            node.definition.read_only = false;
            node.execution.workspace_access = ag_session::GraphWorkspaceAccess::ExclusiveWrite;
            node.execution.post_processing = ag_session::GraphPostProcessing::SessionWorkflow;
            node.execution.shared_budget_id = None;
            node.execution.context = GraphContext::TaskConversation {
                task_id: format!("task-{}", node.id),
            };
            node.inputs.clear();
            node.dependencies.clear();

            node
        })
        .collect::<Vec<_>>();

    ExecutionGraph { nodes, ..graph() }
}

/// Places `node` of `wave` and claims it through a [`RoomGate`], returning
/// whether the claim admitted it.
async fn claim_with_room(
    app: &App,
    environments: &Arc<dyn ag_worker::GraphEnvResolver>,
    wave: &ExecutionGraph,
    node: &ag_session::GraphNode,
) -> bool {
    let location = environments
        .locate(&wave.id, node)
        .await
        .expect("located")
        .expect("location");
    let admission = app
        .services
        .db()
        .graph_dispatch()
        .claim_gated(
            &wave.id,
            wave.revision,
            &node.id,
            &uuid::Uuid::new_v4().to_string(),
            &location,
            Arc::new(RoomGate {
                environments: Arc::clone(environments),
                node: node.clone(),
            }),
        )
        .await
        .expect("claim");

    matches!(admission, ag_worker::GraphAdmission::Claimed(_))
}

/// Gate that asks the resolver about room for a new Env, as the executor's
/// writer gate does first.
struct RoomGate {
    environments: Arc<dyn ag_worker::GraphEnvResolver>,
    node: ag_session::GraphNode,
}

impl ag_worker::GraphAdmissionGate for RoomGate {
    fn admit(&self, demand: &ag_worker::GraphClaimDemand) -> bool {
        demand
            .new_env
            .as_ref()
            .is_none_or(|env| self.environments.admit_new_env(&self.node, env).is_ok())
    }
}

#[tokio::test]
async fn ten_standalone_writers_ready_together_are_not_all_admitted_on_one_reading() {
    // Arrange: 21 GiB free, none of the project's worktrees measured yet.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let mut fs_client = MockFsClient::new();
    fs_client.expect_is_dir().returning(|_| false);
    fs_client
        .expect_available_space()
        .returning(|_| Box::pin(async { Ok(21 << 30) }));
    app.services.set_fs_client(Arc::new(fs_client));
    let wave = standalone_wave(10);
    app.services
        .db()
        .graphs()
        .save_graph(&wave, None)
        .await
        .expect("graph");
    let environments = SessionEnvs::resolver(
        app.services.clone(),
        (SessionId::from("sess"), PathBuf::from("workspace")),
        GraphNodeLeases::default(),
        Arc::new(Mutex::new(Status::Review)),
        Arc::new(Mutex::new(SessionTranscript::ephemeral(Vec::new()))),
    );

    // Act: each claim reads the free space once, as a wave does.
    let mut admitted = 0;
    for node in &wave.nodes {
        admitted += usize::from(claim_with_room(&app, &environments, &wave, node).await);
    }

    // Assert
    assert_eq!(admitted, 1, "the rest wait until the first is measured");
}

#[tokio::test]
async fn unmeasured_worktrees_refuse_a_node_only_until_they_are_measured() {
    // Arrange, Act, Assert: at the default floor the node waits until the
    // worktrees are measured; a floor of zero reserves nothing for them.
    let default_floor = admission_with_unmeasured_worktrees(
        crate::domain::graph_resource::DiskSpaceFloor::default(),
    )
    .await;
    let no_floor =
        admission_with_unmeasured_worktrees(crate::domain::graph_resource::DiskSpaceFloor::ALL[0])
            .await;

    assert_eq!(
        default_floor,
        (
            Err(GraphBlockedReason::DiskSpace {
                free: 60 << 30,
                needed: 80 << 30,
                unmeasured: 3,
            }),
            false,
            Some(3 << 30),
            true
        ),
        "refused while three worktrees are unmeasured, admitted once measured"
    );
    assert_eq!(
        no_floor,
        (Ok(()), true, None, false),
        "admitted at once, so nothing asks for a measurement and nothing is left to claim"
    );
}

/// With `floor` kept free, 60 GiB free, and three ready worktrees of the
/// project a restart left unmeasured, each taking 1 GiB: what a new
/// worktree's admission answers, whether its first claim succeeds, what the
/// worktrees measure afterwards, and whether a claim then succeeds.
async fn admission_with_unmeasured_worktrees(
    floor: crate::domain::graph_resource::DiskSpaceFloor,
) -> (Result<(), GraphBlockedReason>, bool, Option<u64>, bool) {
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    app.services.set_graph_resource_limits(
        crate::domain::graph_resource::GraphWriterLimit::default(),
        floor,
    );
    let records = app.services.db().task_worktrees();
    for index in 0..3 {
        let worktree = ag_session::TaskWorktreeId::for_node(
            &"sess".into(),
            "earlier",
            &format!("kept-{index}"),
        );
        records
            .reserve_task_worktree(
                &worktree,
                &crate::infra::db::TaskWorktreeOwner {
                    graph_id: "earlier".into(),
                    node_id: format!("kept-{index}"),
                },
                "main",
            )
            .await
            .expect("reservation");
        records
            .fix_task_worktree_base(&worktree, "base")
            .await
            .expect("base");
        records
            .mark_task_worktree_ready(&worktree)
            .await
            .expect("ready");
    }
    let mut fs_client = MockFsClient::new();
    fs_client.expect_is_dir().returning(|_| false);
    fs_client
        .expect_available_space()
        .returning(|_| Box::pin(async { Ok(60 << 30) }));
    fs_client.expect_directory_size().returning(|path, _| {
        let is_worktree = !path.to_string_lossy().contains("harness");
        Box::pin(async move {
            Ok(crate::infra::fs::DirectorySize {
                holds_repository: false,
                bytes: if is_worktree { 1 << 30 } else { 0 },
                is_lower_bound: false,
            })
        })
    });
    app.services.set_fs_client(Arc::new(fs_client));
    let environments = SessionEnvs::resolver(
        app.services.clone(),
        (SessionId::from("sess"), PathBuf::from("workspace")),
        GraphNodeLeases::default(),
        Arc::new(Mutex::new(Status::Review)),
        Arc::new(Mutex::new(SessionTranscript::ephemeral(Vec::new()))),
    );
    let wave = standalone_wave(1);
    app.services
        .db()
        .graphs()
        .save_graph(&wave, None)
        .await
        .expect("graph");
    let node = &wave.nodes[0];

    // The first claim counts the floor for each unmeasured worktree and
    // asks for them to be measured; the rescan's claim then reads sizes.
    environments.locate(&wave.id, node).await.expect("located");
    let reason = environments.admit_new_env(
        node,
        &ag_worker::GraphEnvDemand {
            largest_sibling_bytes: 0,
            unmeasured_siblings: 3,
        },
    );
    let first = claim_with_room(&app, &environments, &wave, node).await;
    app.services.wait_for_cleanup_tasks(None).await;
    let space = SessionManager::task_worktree_usage(&app.services, "sess").await;
    let rescan = claim_with_room(&app, &environments, &wave, node).await;

    (
        reason,
        first,
        space.total().map(|total| total.bytes),
        rescan,
    )
}

fn creating_task_worktree(worktree: &ag_session::TaskWorktreeId) -> (MockFsClient, MockGitClient) {
    let created = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut fs_client = MockFsClient::new();
    let is_created = Arc::clone(&created);
    fs_client
        .expect_is_dir()
        .returning(move |_| is_created.load(std::sync::atomic::Ordering::SeqCst));
    fs_client.expect_is_symlink().returning(|_| false);
    fs_client
        .expect_available_space()
        .returning(|_| Box::pin(async { Ok(u64::MAX) }));
    let mut git_client = MockGitClient::new();
    git_client
        .expect_main_repo_root()
        .returning(|_| Box::pin(async { Ok(PathBuf::from("/repo")) }));
    git_client
        .expect_repository_common_dir()
        .returning(|_| Box::pin(async { Ok(PathBuf::from("/repo/.git")) }));
    git_client
        .expect_worktree_lock()
        .returning(|_, _| Box::pin(async { Ok(ag_git::WorktreeLock::Unlocked) }));
    git_client
        .expect_prune_worktrees()
        .returning(|_| Box::pin(async { Ok(()) }));
    git_client
        .expect_merge_base()
        .returning(|_, _, _| Box::pin(async { Ok("base-commit".to_string()) }));
    git_client.expect_ref_hash().returning(|_, reference| {
        Box::pin(async move {
            if reference == "main" {
                Ok("base-commit".to_string())
            } else {
                Err(ag_git::GitError::OutputParse("no such branch".into()))
            }
        })
    });
    git_client
        .expect_create_worktree()
        .withf(|_, _, _, start| start == "base-commit")
        .returning(move |_, _, _, _| {
            created.store(true, std::sync::atomic::Ordering::SeqCst);

            Box::pin(async { Ok(()) })
        });
    let branch = worktree.branch();
    git_client
        .expect_detect_git_info()
        .returning(move |_| Box::pin(std::future::ready(Some(branch.clone()))));
    git_client
        .expect_main_checkout_working_tree()
        .returning(|_| Box::pin(async { Ok(None) }));

    (fs_client, git_client)
}

async fn claimed_handoff_request(app: &mut App) -> ag_worker::GraphRunRequest {
    let mut graph = graph();
    graph.nodes.truncate(1);
    app.services
        .db()
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("save");
    let dispatch = claimed_dispatch(
        app.services
            .db()
            .graph_dispatch()
            .claim(
                "graph",
                graph.revision,
                "first",
                "aaaaaaaa-0000-0000-0000-000000000001",
                &ag_worker::GraphEnvLocation::Folder("workspace".into()),
            )
            .await
            .expect("claim"),
    );
    ag_worker::GraphRunRequest {
        build_jobs: None,
        dispatch,
        location: ag_worker::GraphEnvLocation::Folder("workspace".into()),
        permission_mode: PermissionMode::ReadOnly,
        provider_call_budget: None,
    }
}

pub(crate) fn claimed_dispatch(admission: ag_worker::GraphAdmission) -> ag_worker::GraphDispatch {
    match admission {
        ag_worker::GraphAdmission::Claimed(dispatch) => Some(*dispatch),
        ag_worker::GraphAdmission::Blocked | ag_worker::GraphAdmission::Existing(_) => None,
    }
    .expect("new graph dispatch")
}

pub(crate) fn task_operation_id(execution: &ag_session::GraphExecutionRef) -> &str {
    match execution {
        ag_session::GraphExecutionRef::TaskAttempt { operation_id, .. } => {
            Some(operation_id.as_str())
        }
        ag_session::GraphExecutionRef::UtilityRun { .. } => None,
    }
    .expect("task execution")
}

pub(in crate::app) async fn seed_session(manager: &mut SessionManager, db: &AppRepositories) {
    seed_session_in(manager, db, "project").await;
}

/// [`seed_session`] whose project lives at `project_path`.
pub(in crate::app) async fn seed_session_in(
    manager: &mut SessionManager,
    db: &AppRepositories,
    project_path: &str,
) {
    let project = db
        .projects()
        .upsert_project(project_path, None)
        .await
        .expect("project");
    db.sessions()
        .insert_session("sess", "gpt-6.1-sol", "main", "Review", project)
        .await
        .expect("session");
    db.sessions()
        .update_session_provider_conversation_id("sess", Some("ordinary-provider".into()))
        .await
        .expect("provider");
    db.sessions()
        .update_session_instruction_conversation_id("sess", Some("ordinary-instructions".into()))
        .await
        .expect("instructions");
    db.sessions()
        .update_session_questions(
            "sess",
            &serde_json::json!([QuestionItem::new("ordinary question")]).to_string(),
        )
        .await
        .expect("questions");
    *manager = session_manager_with_handles(
        vec![
            SessionFixtureBuilder::new()
                .id("sess")
                .folder(PathBuf::from("workspace"))
                .build(),
        ],
        HashMap::from([("sess".into(), SessionHandles::new(Status::Review))]),
    );
}

/// Driver session state for a graph run in the `workspace` folder with an
/// empty chat.
fn driver_session() -> GraphDriverSession {
    GraphDriverSession {
        disk_rescan: crate::app::execution_graph::disk_rescan_every(
            crate::app::session::DISK_WAIT_RESCAN,
        ),
        environments: SessionWorktreeEnvs::resolver(
            SessionId::from("sess"),
            PathBuf::from("workspace"),
        ),
        leases: GraphNodeLeases::default(),
        transcript: Arc::new(Mutex::new(SessionTranscript::ephemeral(Vec::new()))),
    }
}

async fn wait_result(
    db: AppRepositories,
    mut wake: watch::Receiver<u64>,
    node: &str,
) -> StoredGraphResult {
    loop {
        wake.borrow_and_update();
        if let Some(result) = db
            .graphs()
            .list_results("graph", node, "response")
            .await
            .expect("results")
            .into_iter()
            .next()
        {
            return result;
        }
        wake.changed().await.expect("graph driver wakeup");
    }
}

pub(crate) fn graph() -> ExecutionGraph {
    let first = node("first");
    let mut second = node("second");
    second.definition.read_only = false;
    second.execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    second.execution.post_processing = GraphPostProcessing::SessionWorkflow;
    second.dependencies.push(GraphDependency {
        node_id: "first".into(),
        gate: GraphCompletionGate::ResultAccepted {
            output_name: "response".into(),
        },
    });
    second.inputs.push(GraphInputBinding {
        name: "accepted-input".into(),
        output_name: "response".into(),
        producer_node_id: "first".into(),
    });

    ExecutionGraph {
        id: "graph".into(),
        nodes: vec![first, second],
        revision: NonZeroU64::MIN,
        session_id: SessionId::from("sess"),
    }
}

pub(crate) fn run_request() -> ag_worker::GraphRunRequest {
    ag_worker::GraphRunRequest {
        build_jobs: None,
        dispatch: ag_worker::GraphDispatch {
            inputs: Vec::new(),
            node: graph().nodes.remove(0),
            record: ag_worker::GraphExecutionRecord {
                execution: ag_session::GraphExecutionRef::TaskAttempt {
                    attempt_id: "attempt".into(),
                    operation_id: "operation".into(),
                    task_id: "task-first".into(),
                },
                graph_id: "graph".into(),
                graph_revision: NonZeroU64::MIN,
                inputs: Vec::new(),
                node_id: "first".into(),
            },
        },
        location: ag_worker::GraphEnvLocation::Folder("workspace".into()),
        permission_mode: PermissionMode::ReadOnly,
        provider_call_budget: None,
    }
}

#[tokio::test]
async fn a_driver_that_read_its_graph_settled_drives_on_when_an_approval_reopened_it() {
    // Arrange: the driver read its graph complete and stopped; an approval
    // then appended nodes, so the graph reads open again, but found the
    // driver still marked running and started none.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    let mut progress = acceptance_gated_view().progress.expect("progress");
    for (status, cancelled, expected) in [
        (ag_session::ExecutionGraphStatus::Running, false, true),
        (ag_session::ExecutionGraphStatus::Paused, false, true),
        (ag_session::ExecutionGraphStatus::Completed, false, false),
        (ag_session::ExecutionGraphStatus::Cancelled, false, false),
        (ag_session::ExecutionGraphStatus::Running, true, false),
    ] {
        progress.status = status;
        let read = progress.clone();
        let mut repository = ag_store::MockGraphRepository::new();
        repository
            .expect_progress()
            .returning(move |_| Ok(Some(read.clone())));
        app.services.set_graph_repository(Arc::new(repository));
        let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let releases = Arc::new(AtomicUsize::new(0));
        let activity = counted_activity(&running, &releases);
        let cancellation = tokio_util::sync::CancellationToken::new();
        if cancelled {
            cancellation.cancel();
        }

        // Act
        let keeps_driving = activity
            .keeps_driving(&app.services, "graph", &cancellation)
            .await;

        // Assert: the driver keeps the running mark only while it drives on,
        // and gives up its queue place once each time it stops owning it.
        assert_eq!(keeps_driving, expected, "{status:?}, cancelled {cancelled}");
        assert_eq!(running.load(Ordering::Acquire), expected, "{status:?}");
        assert_eq!(releases.load(Ordering::SeqCst), 1, "{status:?}");
        drop(activity);
        assert!(!running.load(Ordering::Acquire));
        assert_eq!(
            releases.load(Ordering::SeqCst),
            1 + usize::from(expected),
            "{status:?}"
        );
    }
    // A failed re-read keeps the driver, since it cannot tell the graph
    // did not reopen.
    let mut repository = ag_store::MockGraphRepository::new();
    repository.expect_progress().returning(|_| {
        Err(ag_store::DbError::InvalidData {
            entity: "graph",
            reason: "offline".into(),
        })
    });
    app.services.set_graph_repository(Arc::new(repository));
    let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let releases = Arc::new(AtomicUsize::new(0));
    let unread = counted_activity(&running, &releases)
        .keeps_driving(
            &app.services,
            "graph",
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;
    assert!(unread);
}

/// An activity over `running` that counts in `releases` how often it gives
/// up its writer-queue place.
fn counted_activity(
    running: &Arc<std::sync::atomic::AtomicBool>,
    releases: &Arc<AtomicUsize>,
) -> super::GraphDriverActivity {
    let counter = Arc::clone(releases);

    super::GraphDriverActivity::new(
        Arc::clone(running),
        Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }),
    )
}

#[tokio::test]
async fn a_driver_started_while_the_settled_one_rereads_is_the_only_one_left() {
    // Arrange: driver one read its graph complete; while it reads the graph
    // again, an expansion approval finds the flag clear and starts driver
    // two, which takes the flag and joins the writer queue.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    let mut progress = acceptance_gated_view().progress.expect("progress");
    progress.status = ag_session::ExecutionGraphStatus::Running;
    let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let releases = Arc::new(AtomicUsize::new(0));
    let releases_before_second = Arc::new(AtomicUsize::new(usize::MAX));
    let (second_spawn, seen) = (Arc::clone(&running), Arc::clone(&releases));
    let before = Arc::clone(&releases_before_second);
    let mut repository = ag_store::MockGraphRepository::new();
    repository.expect_progress().returning(move |_| {
        // The second spawn wins the flag only because the first cleared it.
        assert!(!second_spawn.swap(true, Ordering::AcqRel));
        before.store(seen.load(Ordering::SeqCst), Ordering::SeqCst);

        Ok(Some(progress.clone()))
    });
    app.services.set_graph_repository(Arc::new(repository));
    let first = counted_activity(&running, &releases);

    // Act
    let first_drives_on = first
        .keeps_driving(
            &app.services,
            "graph",
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;
    drop(first);

    // Assert: the first driver stops and leaves the flag and the second
    // driver's queue place alone, so the graph stays live with one driver.
    assert!(!first_drives_on);
    assert!(running.load(Ordering::Acquire));
    assert_eq!(
        releases.load(Ordering::SeqCst),
        releases_before_second.load(Ordering::SeqCst),
        "the first driver gave up the queue place after the second joined it"
    );
}

#[tokio::test]
async fn the_driver_loop_drives_again_only_while_a_settled_graph_reopens() {
    // Arrange: the graph settles twice and was reopened after the first.
    let (drives, checks) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let (stopped_drives, stopped_checks) = (AtomicUsize::new(0), AtomicUsize::new(0));

    // Act
    super::drive_until_settled(
        || {
            drives.fetch_add(1, Ordering::SeqCst);
            std::future::ready(true)
        },
        || std::future::ready(checks.fetch_add(1, Ordering::SeqCst) == 0),
    )
    .await;
    // A driver that stopped for another reason, such as cancellation, never
    // checks for a reopened graph.
    super::drive_until_settled(
        || {
            stopped_drives.fetch_add(1, Ordering::SeqCst);
            std::future::ready(false)
        },
        || {
            stopped_checks.fetch_add(1, Ordering::SeqCst);
            std::future::ready(true)
        },
    )
    .await;

    // Assert
    assert_eq!(drives.load(Ordering::SeqCst), 2);
    assert_eq!(checks.load(Ordering::SeqCst), 2);
    assert_eq!(stopped_drives.load(Ordering::SeqCst), 1);
    assert_eq!(stopped_checks.load(Ordering::SeqCst), 0);
}

fn node(id: &str) -> GraphNode {
    GraphNode {
        agent: AgentSelection::new(AgentKind::Codex, AgentModel::Gpt61Sol),
        definition: AgentDefinition {
            description: "Test agent".into(),
            id: "custom-agent".into(),
            name: "Custom agent".into(),
            prompt: "Captured instructions".into(),
            read_only: true,
        },
        dependencies: Vec::new(),
        env_id: EnvId::SessionWorktree("sess".into()),
        execution: GraphExecutionProfile {
            context: GraphContext::TaskConversation {
                task_id: format!("task-{id}"),
            },
            post_processing: GraphPostProcessing::None,
            response_profile: ProtocolRequestProfile::SessionTurn,
            shared_budget_id: Some("calls".into()),
            workspace_access: GraphWorkspaceAccess::SharedRead,
        },
        id: id.into(),
        inputs: Vec::new(),
        objective: "Inspect the requested code".into(),
        outputs: vec![GraphOutput {
            name: "response".into(),
            schema: ProtocolRequestProfile::SessionTurn,
        }],
        parent_id: None,
        request: TurnPrompt {
            text: "Inspect @src/main.rs [Image #1]".into(),
            attachments: vec![TurnPromptAttachment {
                local_image_path: "image.png".into(),
                placeholder: "[Image #1]".into(),
            }],
            ..TurnPrompt::from_text(String::new())
        },
    }
}

#[tokio::test]
async fn graphs_with_standalone_nodes_reconcile_their_sessions_worktrees() {
    // Arrange
    let (app, _directory) = crate::test_support::new_test_app().await;
    let mut standalone = graph();
    standalone.nodes[0].env_id = EnvId::TaskWorktree(ag_session::TaskWorktreeId::for_node(
        &"sess".into(),
        "graph",
        "first",
    ));

    // Act: the session keeps no worktree, so nothing is removed or
    // measured.
    app.services.reconcile_graph_worktrees(&graph());
    app.services.reconcile_graph_worktrees(&standalone);
    app.services.tidy_graph_space(&graph());
    app.services.tidy_graph_space(&standalone);
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(
        app.services
            .db()
            .task_worktrees()
            .list_task_worktrees("sess")
            .await
            .expect("rows"),
        Vec::new()
    );
}
