//! Execution graph launch, handoff, pause, and lifecycle storage failure unit
//! tests.

use std::collections::BTreeMap;
use std::future;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ag_contracts::{OneShotError, PermissionMode};
use ag_protocol::ProtocolRequestProfile;
use ag_session::{
    ContinueGraphNodeRequest, ExecutionGraphStatus, ExtendGraphBudgetRequest, GraphBlockedReason,
    GraphContext, GraphControlRequest, GraphExecutionRef, GraphNode, GraphNodeContinuation,
    GraphNodeStatus, GraphResultRef, ResumeExecutionGraphRequest, StartExecutionGraphRequest,
};
use ag_store::MockGraphRepository;
use ag_worker::test_support::{AppServerTurnResponse, MockAppServerClient};
use ag_worker::{GraphEnvLocation, GraphExecutor, GraphNodeRunner, GraphRunRequest};
use async_trait::async_trait;
use sqlx::SqlitePool;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{driver_session, graph, run_request, seed_session, wait_result};
use crate::app::App;
use crate::infra::db::{Database, DbError};
use crate::test_support::{new_test_app, new_test_app_with_clients, test_app_clients};

#[tokio::test]
async fn graph_launch_propagates_storage_failures_without_dispatch() {
    for scenario in ["missing-row", "closed-pool", "conflicting-snapshot"] {
        // Arrange
        let (mut app, pool, _directory) = app_with_pool().await;
        let mut snapshot = graph();
        match scenario {
            "missing-row" => app
                .services
                .db()
                .sessions()
                .delete_session("sess")
                .await
                .expect("remove row"),
            "closed-pool" => pool.close().await,
            _ => {
                app.services
                    .db()
                    .graphs()
                    .save_graph(&snapshot, None)
                    .await
                    .expect("saved snapshot");
                snapshot.nodes[0].objective.push_str("conflicting");
            }
        }

        // Act
        let result = app
            .start_api_execution_graph(StartExecutionGraphRequest {
                graph: snapshot,
                provider_call_limits: BTreeMap::from([("calls".into(), 1)]),
            })
            .await;

        // Assert
        assert!(result.is_err(), "{scenario}");
        assert_eq!(app.services.graph_drivers.lock().expect("drivers").len(), 0);
        app.services.wait_for_cleanup_tasks(None).await;
    }
}

#[tokio::test]
async fn acceptance_and_handoff_rejections_reply_without_advancing_work() {
    for closed in [false, true] {
        // Arrange
        let (mut app, pool, _directory) = app_with_pool().await;
        app.services
            .db()
            .graphs()
            .save_graph(&graph(), None)
            .await
            .expect("snapshot");
        let reference = GraphResultRef {
            execution: run_request().dispatch.record.execution,
            graph_id: "graph".into(),
            graph_revision: NonZeroU64::MIN,
            id: "unvalidated".into(),
            node_id: "first".into(),
            output_name: "response".into(),
            schema: ProtocolRequestProfile::SessionTurn,
            version: NonZeroU64::MIN,
        };
        if closed {
            pool.close().await;
        }
        let wake = app.services.graph_wake.subscribe();

        // Act / Assert: only durable acceptance may wake dependents.
        assert!(
            app.accept_api_execution_graph_result(
                reference,
                crate::app::command_gateway::CommandInitiator::SessionApi
            )
            .await
            .is_err()
        );
        assert!(!wake.has_changed().expect("acceptance wake"));
        let mut request = run_request();
        if !closed {
            request.dispatch.record.execution = GraphExecutionRef::UtilityRun {
                run_id: "utility".into(),
            };
        }
        let (admitted_tx, admitted_rx) = oneshot::channel();
        let (reply_tx, reply_rx) = oneshot::channel();
        app.enqueue_graph_node(request, CancellationToken::new(), admitted_tx, reply_tx)
            .await;
        admitted_rx.await.expect("handoff rejection acknowledged");
        let error = reply_rx
            .await
            .expect("failure reply")
            .expect_err("rejected handoff")
            .to_string();
        assert!(error.contains(if closed {
            "closed"
        } else {
            "requires a task attempt"
        }));
        app.services.wait_for_cleanup_tasks(None).await;
    }
}

#[tokio::test]
async fn fresh_graph_utilities_use_the_worker_and_keep_task_history_empty() {
    // Arrange
    let mut provider = MockAppServerClient::new();
    provider
        .expect_run_isolated_turn()
        .once()
        .returning(|request, _| {
            request
                .provider_call_budget
                .expect("captured budget")
                .consume()
                .expect("provider credit");
            Box::pin(async {
                Ok(AppServerTurnResponse {
                    assistant_message: r#"{"answer":"fresh response"}"#.into(),
                    context_reset: false,
                    pid: None,
                    provider_conversation_id: None,
                    usage: ag_contracts::TurnUsage::default(),
                })
            })
        });
    provider
        .expect_shutdown_session()
        .returning(|_| Box::pin(async {}));
    let clients = test_app_clients().with_app_server_client_override(Arc::new(provider));
    let (mut app, _directory) = new_test_app_with_clients(clients).await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let mut snapshot = graph();
    snapshot.nodes.truncate(1);
    snapshot.nodes[0].execution.context = GraphContext::Fresh;
    snapshot.nodes[0].execution.response_profile = ProtocolRequestProfile::UtilityPrompt;
    snapshot.nodes[0].outputs[0].schema = ProtocolRequestProfile::UtilityPrompt;
    snapshot.nodes[0].request.attachments.clear();
    let service = app.session_service();

    // Act
    app.drive_session_request(service.start_execution_graph(StartExecutionGraphRequest {
        graph: snapshot,
        provider_call_limits: BTreeMap::from([("calls".into(), 1)]),
    }))
    .await
    .expect("fresh launch");
    let result = app
        .drive_session_request(wait_result(
            app.services.db().clone(),
            app.services.graph_wake.subscribe(),
            "first",
        ))
        .await;

    // Assert
    assert!(matches!(
        result.result.reference.execution,
        GraphExecutionRef::UtilityRun { .. }
    ));
    assert!(result.body.contains("fresh response"));
    assert_eq!(
        app.services
            .db()
            .tasks()
            .list_tasks("sess")
            .await
            .expect("tasks")
            .len(),
        0
    );
    app.services.stop_graph_drivers(Some("other-session"));
    assert_eq!(
        app.services
            .graph_drivers
            .lock()
            .expect("retained driver")
            .len(),
        1
    );
    app.services.wait_for_cleanup_tasks(None).await;
    // The provider charge outlives the driver, so a relaunch after restart
    // finds the budget spent instead of replenished.
    let saved = app
        .services
        .db()
        .graphs()
        .load_graph("graph", None)
        .await
        .expect("graph")
        .expect("saved graph");
    assert_eq!(
        app.services
            .db()
            .graphs()
            .launch_graph(&saved, &BTreeMap::from([("calls".into(), 1)]))
            .await
            .expect("relaunch"),
        BTreeMap::from([("calls".into(), 0)])
    );
}

#[tokio::test]
async fn paused_graph_drivers_resume_or_cancel_without_dispatching_early() {
    for scenario in ["resume", "cancel-paused", "already-canceled"] {
        // Arrange
        let (mut app, _directory) = new_test_app().await;
        seed_session(&mut app.sessions, app.services.db()).await;
        app.services
            .db()
            .sessions()
            .update_session_status_with_timing_at("sess", "Question", 0)
            .await
            .expect("paused session");
        assert_eq!(app.services.graph_session_permission("sess").await, None);
        let snapshot = graph();
        app.services
            .db()
            .graphs()
            .save_graph(&snapshot, None)
            .await
            .expect("snapshot");
        let checks = Arc::new(AtomicUsize::new(0));
        let runner = Arc::new(UnsupportedRunner {
            checks: checks.clone(),
        });
        let executor = GraphExecutor::new(
            app.services.db().graph_dispatch(),
            app.services.graph_resources.clone(),
            runner,
        );
        let cancellation = CancellationToken::new();
        if scenario == "already-canceled" {
            cancellation.cancel();
        }
        let mut reads = 0;
        let session = driver_session();
        let driver =
            app.services
                .drive_graph(&snapshot, &cancellation, &executor, &session, || {
                    reads += 1;
                    future::ready((reads > 1).then_some(PermissionMode::ReadOnly))
                });
        tokio::pin!(driver);

        // Act
        if scenario != "already-canceled" {
            let paused = tokio::select! {
                biased;
                _ = &mut driver => false,
                () = future::ready(()) => true,
            };
            assert!(paused, "scripted readiness must reach the driver's wait");
            assert_eq!(checks.load(Ordering::Relaxed), 0);
            if scenario == "resume" {
                app.services.wake_graphs();
            } else {
                cancellation.cancel();
            }
        }
        let settled = driver.await;
        app.services.wait_for_cleanup_tasks(None).await;
        assert!(!settled, "{scenario}: the graph never settled");

        // Assert
        assert_eq!(
            checks.load(Ordering::Relaxed),
            usize::from(scenario == "resume")
        );
    }
}

#[tokio::test]
async fn graph_lifecycle_storage_errors_do_not_signal_or_admit_work() {
    // Arrange
    let (mut app, pool, _directory) = app_with_pool().await;
    let control = GraphControlRequest {
        graph_id: "graph".into(),
        revision: NonZeroU64::MIN,
    };
    let continuation = ContinueGraphNodeRequest {
        action_id: uuid::Uuid::new_v4().to_string(),
        execution: run_request().dispatch.record.execution,
        graph_id: "graph".into(),
        kind: GraphNodeContinuation::Retry,
        node_id: "first".into(),
        revision: NonZeroU64::MIN,
    };
    let wake = app.services.graph_wake.subscribe();
    pool.close().await;

    // Act
    let results = [
        app.services
            .execution_graph_progress("graph")
            .await
            .map(|_| ()),
        app.cancel_api_execution_graph(control.clone()).await,
        app.resume_api_execution_graph(ResumeExecutionGraphRequest {
            graph: control.clone(),
        })
        .await,
        app.extend_api_execution_graph_budget(budget_extension(control))
            .await,
        app.continue_api_execution_graph_node(continuation).await,
    ];

    // Assert
    for result in results {
        assert!(
            result
                .expect_err("closed storage")
                .to_string()
                .contains("closed")
        );
    }
    assert!(!wake.has_changed().expect("unchanged wake"));
    assert_eq!(app.services.graph_drivers.lock().expect("drivers").len(), 0);
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn graph_lifecycle_direct_progress_exposes_budget_exhaustion_and_cancellation() {
    // Arrange
    let (mut app, _pool, _directory) = app_with_pool().await;
    let mut snapshot = graph();
    snapshot.nodes.truncate(1);
    app.start_api_execution_graph(StartExecutionGraphRequest {
        graph: snapshot,
        provider_call_limits: BTreeMap::from([("calls".into(), 0)]),
    })
    .await
    .expect("launch without credit");

    // Act
    let progress = app
        .services
        .execution_graph_progress("graph")
        .await
        .expect("progress")
        .expect("graph");
    let control = GraphControlRequest {
        graph_id: "graph".into(),
        revision: NonZeroU64::MIN,
    };
    app.cancel_api_execution_graph(control.clone())
        .await
        .expect("cancel");
    let extended = app
        .extend_api_execution_graph_budget(budget_extension(control))
        .await;

    // Assert
    assert!(
        extended
            .expect_err("canceled graph")
            .to_string()
            .contains("Canceled graphs cannot gain provider calls")
    );
    assert_eq!(progress.status, ExecutionGraphStatus::Blocked);
    assert!(
        progress.nodes[0]
            .blocked
            .contains(&GraphBlockedReason::BudgetExhausted("calls".into()))
    );
    let cancelled = app.services.graph_drivers.lock().expect("driver")["graph"]
        .cancellation
        .is_cancelled();
    assert!(cancelled);
    app.services.wait_for_cleanup_tasks(None).await;
}

/// Adds one call to the `calls` budget of the graph `control` names.
fn budget_extension(control: GraphControlRequest) -> ExtendGraphBudgetRequest {
    ExtendGraphBudgetRequest {
        action_id: uuid::Uuid::new_v4().to_string(),
        additional_calls: 1,
        budget_id: "calls".into(),
        graph: control,
    }
}

#[tokio::test]
async fn graph_lifecycle_progress_preserves_dispatchable_and_queued_work() {
    for scenario in ["unstarted", "available-budget", "no-budget", "queued"] {
        // Arrange
        let (mut app, _pool, _directory) = app_with_pool().await;
        let mut snapshot = graph();
        snapshot.nodes.truncate(1);
        let node = &mut snapshot.nodes[0];
        node.execution.context = GraphContext::Fresh;
        node.execution.response_profile = ProtocolRequestProfile::UtilityPrompt;
        node.outputs[0].schema = ProtocolRequestProfile::UtilityPrompt;
        node.request.attachments.clear();
        if scenario == "no-budget" {
            node.execution.shared_budget_id = None;
        }
        let environment = app
            .services
            .graph_resources
            .environment(&node.env_id)
            .write_owned()
            .await;
        if scenario == "unstarted" {
            app.services
                .db()
                .graphs()
                .save_graph(&snapshot, None)
                .await
                .expect("saved graph");
        } else {
            app.start_api_execution_graph(StartExecutionGraphRequest {
                graph: snapshot,
                provider_call_limits: BTreeMap::from([(
                    "calls".into(),
                    usize::from(scenario != "queued"),
                )]),
            })
            .await
            .expect("active driver");
        }
        if scenario == "queued" {
            let receipt = app
                .services
                .db()
                .graph_dispatch()
                .claim(
                    "graph",
                    NonZeroU64::MIN,
                    "first",
                    &uuid::Uuid::new_v4().to_string(),
                    &GraphEnvLocation::Folder("workspace".into()),
                )
                .await
                .expect("queued claim");
            assert!(matches!(receipt, ag_worker::GraphAdmission::Claimed(_)));
        }

        // Act
        let progress = app
            .services
            .execution_graph_progress("graph")
            .await
            .expect("progress")
            .expect("graph");
        app.cancel_api_execution_graph(GraphControlRequest {
            graph_id: "graph".into(),
            revision: NonZeroU64::MIN,
        })
        .await
        .expect("cancel with or without a driver");
        let cancelled = app
            .services
            .execution_graph_progress("graph")
            .await
            .expect("cancelled progress")
            .expect("graph");

        // Assert
        let expected_status = if scenario == "unstarted" {
            ExecutionGraphStatus::Paused
        } else {
            ExecutionGraphStatus::Running
        };
        assert_eq!(progress.status, expected_status, "{scenario}");
        assert_eq!(
            progress.nodes[0].status,
            if scenario == "queued" {
                GraphNodeStatus::Queued
            } else {
                GraphNodeStatus::Pending
            }
        );
        assert!(
            !progress.nodes[0]
                .blocked
                .iter()
                .any(|reason| matches!(reason, GraphBlockedReason::BudgetExhausted(_)))
        );
        assert_eq!(cancelled.status, ExecutionGraphStatus::Cancelled);
        drop(environment);
        app.services.wait_for_cleanup_tasks(None).await;
    }
}

#[tokio::test]
async fn session_environment_write_is_exclusive_while_a_lease_is_held() {
    // Arrange
    let (app, _directory) = new_test_app().await;
    let lease = app
        .services
        .try_environment_write("session-env")
        .expect("first writer");

    // Act
    let busy = app.services.try_environment_write("session-env");
    drop(lease);
    let released = app.services.try_environment_write("session-env");

    // Assert
    assert!(
        matches!(busy, Err(crate::app::SessionError::Workflow(ref message)) if message == "Session Env is busy")
    );
    assert!(released.is_ok());
}

async fn app_with_pool() -> (App, SqlitePool, tempfile::TempDir) {
    let directory = tempfile::tempdir().expect("app directory");
    let database = Database::in_memory().await.expect("database");
    let pool = database.pool().clone();
    let mut app = App::new_with_clients(
        directory.path().into(),
        directory.path().into(),
        None,
        database,
        test_app_clients(),
    )
    .await
    .expect("app");
    seed_session(&mut app.sessions, app.services.db()).await;

    (app, pool, directory)
}

struct UnsupportedRunner {
    checks: Arc<AtomicUsize>,
}

#[async_trait]
impl GraphNodeRunner for UnsupportedRunner {
    fn supports(&self, _node: &GraphNode) -> bool {
        self.checks.fetch_add(1, Ordering::Relaxed);

        false
    }

    async fn run(&self, _request: GraphRunRequest) -> Result<String, OneShotError> {
        Err(OneShotError::new("unsupported runner cannot execute"))
    }
}

#[tokio::test]
async fn resume_reports_an_unreadable_provider_call_ledger() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let mut repository = MockGraphRepository::new();
    repository
        .expect_load_graph()
        .once()
        .return_once(|_, _| Ok(Some(graph())));
    repository.expect_budget_limits().once().return_once(|_| {
        Err(DbError::InvalidData {
            entity: "execution graph",
            reason: "ledger unavailable".into(),
        })
    });
    app.services.set_graph_repository(Arc::new(repository));

    // Act
    let result = app
        .resume_api_execution_graph(ResumeExecutionGraphRequest {
            graph: GraphControlRequest {
                graph_id: "graph".into(),
                revision: NonZeroU64::MIN,
            },
        })
        .await;

    // Assert
    assert!(
        result
            .expect_err("ledger read failure")
            .to_string()
            .contains("ledger unavailable")
    );
}

/// Places every node in a workspace, counting each placement, and never
/// has room for a new Env.
struct NoRoomEnvs(Arc<AtomicUsize>);

#[async_trait]
impl ag_worker::GraphEnvResolver for NoRoomEnvs {
    async fn locate(
        &self,
        _graph_id: &str,
        _node: &GraphNode,
    ) -> Result<Option<GraphEnvLocation>, OneShotError> {
        self.0.fetch_add(1, Ordering::SeqCst);

        Ok(Some(GraphEnvLocation::Folder("workspace".into())))
    }

    async fn prepare(
        &self,
        _dispatch: &ag_worker::GraphDispatch,
        _location: &GraphEnvLocation,
    ) -> Result<(), OneShotError> {
        Ok(())
    }

    fn admit_new_env(
        &self,
        _node: &GraphNode,
        _demand: &ag_worker::GraphEnvDemand,
    ) -> Result<(), GraphBlockedReason> {
        Err(GraphBlockedReason::DiskSpace {
            free: 1,
            needed: 2,
            unmeasured: 0,
        })
    }
}

/// Runner that supports every node and is never reached.
struct IdleRunner;

#[async_trait]
impl GraphNodeRunner for IdleRunner {
    fn supports(&self, _node: &GraphNode) -> bool {
        true
    }

    async fn run(&self, _request: GraphRunRequest) -> Result<String, OneShotError> {
        Err(OneShotError::new("a node without room never runs"))
    }
}

#[tokio::test]
async fn a_graph_waiting_for_disk_space_tells_the_session_once_and_only_rescans() {
    // Arrange: `first` would create its own worktree, which the volume has
    // no room for; any Git command would fail the test.
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let mut snapshot = graph();
    snapshot.nodes.truncate(1);
    let node = &mut snapshot.nodes[0];
    node.env_id = ag_session::EnvId::TaskWorktree(ag_session::TaskWorktreeId::for_node(
        &"sess".into(),
        "graph",
        "first",
    ));
    node.definition.read_only = false;
    node.execution.workspace_access = ag_session::GraphWorkspaceAccess::ExclusiveWrite;
    node.execution.post_processing = ag_session::GraphPostProcessing::SessionWorkflow;
    node.execution.shared_budget_id = None;
    app.services
        .db()
        .graphs()
        .save_graph(&snapshot, None)
        .await
        .expect("snapshot");
    let executor = GraphExecutor::new(
        app.services.db().graph_dispatch(),
        app.services.graph_resources.clone(),
        Arc::new(IdleRunner),
    );
    app.services
        .set_git_client(Arc::new(ag_git::MockGitClient::new()));
    let locates = Arc::new(AtomicUsize::new(0));
    let mut session = driver_session();
    session.environments = Arc::new(NoRoomEnvs(Arc::clone(&locates)));
    session.disk_rescan =
        crate::app::execution_graph::disk_rescan_every(std::time::Duration::from_millis(5));
    let cancellation = CancellationToken::new();
    let versions = app.services.session_update_versions();
    let version = || {
        versions
            .lock()
            .expect("versions")
            .get("sess")
            .copied()
            .unwrap_or_default()
    };
    let before = version();
    let driver = app
        .services
        .drive_graph(&snapshot, &cancellation, &executor, &session, || {
            future::ready(Some(PermissionMode::AutoEdit))
        });
    tokio::pin!(driver);

    // Act: the pass leaves `first` waiting; a short rescan only places the
    // node again, until it has done so twice more.
    let told = tokio::time::timeout(std::time::Duration::from_secs(4), async {
        loop {
            tokio::select! {
                biased;
                _ = &mut driver => return false,
                () = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
            }
            if version() > before && locates.load(Ordering::SeqCst) >= 3 {
                return true;
            }
        }
    })
    .await
    .expect("the driver rescans");
    let waits = executor.resource_waits();
    cancellation.cancel();
    let settled = driver.await;

    // Assert
    assert!(
        told,
        "the session hears its graph waits, and the driver rescans"
    );
    let notice = session
        .transcript
        .lock()
        .expect("transcript")
        .replay_text()
        .unwrap_or_default();
    assert_eq!(
        notice.matches("waits for disk space").count(),
        1,
        "one notice"
    );
    assert!(notice.contains("press f in this session's graph view"));
    assert_eq!(
        waits,
        [(
            "first".to_string(),
            GraphBlockedReason::DiskSpace {
                free: 1,
                needed: 2,
                unmeasured: 0,
            }
        )]
    );
    assert!(!settled);
}
