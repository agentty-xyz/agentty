//! Execution graph driver relaunch, capacity reuse, and wakeup unit tests.

use std::collections::{BTreeMap, HashMap};
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_contracts::{OneShotError, ProviderCallBudget};
use ag_protocol::ProtocolRequestProfile;
use ag_session::{
    ExecutionGraph, ExecutionGraphStatus, GraphBlockedReason, GraphCompletionGate, GraphContext,
    GraphDependency, GraphExecutionRef, GraphNode, GraphNodeStatus, GraphPostProcessing,
    StartExecutionGraphRequest,
};
use ag_worker::{
    GraphAdmission, GraphDispatch, GraphDispatchRepository, GraphEnvLocation, GraphExecutionRecord,
    GraphExecutor, GraphNodeRunner, GraphRunRequest, RunRepository, RunState,
};
use async_trait::async_trait;
use tokio::sync::{Notify, mpsc, watch};
use tokio_util::sync::CancellationToken;

use super::{driver_session, graph, seed_session};
use crate::app::execution_graph::{
    GraphDriverRegistration, GraphDriverSession, GraphNodeLeases, SessionStatusGraphRunner,
};
use crate::app::test_support::start_fake_remote_control;
use crate::app::{App, AppServices};
use crate::domain::graph_resource::GraphWriterLimit;
use crate::domain::session::Status;
use crate::infra::db::GRAPH_NODE_ACTIVITY_OPERATION_KIND;
use crate::presentation::setting::SettingsOperation;

#[tokio::test]
async fn explicit_relaunch_preserves_failed_receipts_and_remaining_budget() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let mut snapshot = utility_graph("restart", &["failure", "waiting"]);
    let first = &mut snapshot.nodes[0];
    first.definition.read_only = false;
    first.execution.workspace_access = ag_session::GraphWorkspaceAccess::ExclusiveWrite;
    first.execution.context = GraphContext::TaskConversation {
        task_id: "failed-task".into(),
    };
    first.execution.response_profile = ProtocolRequestProfile::SessionTurn;
    for node in &mut snapshot.nodes {
        node.execution.shared_budget_id = Some("calls".into());
    }
    app.services
        .db()
        .graphs()
        .save_graph(&snapshot, None)
        .await
        .expect("graph");
    let budget = ProviderCallBudget::new(2);
    let (started, mut observed) = mpsc::unbounded_channel();
    let runner = Arc::new(RestartRunner {
        release: Notify::new(),
        runs: app.services.db().runs(),
        started,
    });
    let request = StartExecutionGraphRequest {
        graph: snapshot,
        provider_call_limits: BTreeMap::from([("calls".into(), 2)]),
    };
    let executor = GraphExecutor::new(
        app.services.db().graph_dispatch(),
        Arc::new(
            app.services
                .graph_resources
                .with_budgets(HashMap::from([("calls".into(), budget.clone())])),
        ),
        runner.clone(),
    );
    app.services.spawn_graph_driver(
        request.clone(),
        CancellationToken::new(),
        executor,
        driver_session(),
    );
    assert_eq!(observed.recv().await, Some(("failure".into(), 1)));

    // Act: active redelivery does not create another driver. The failed node
    // does not replay failed work or refill the independent peer's budget.
    app.start_api_execution_graph(request.clone())
        .await
        .expect("active redelivery");
    runner.release.notify_one();
    app.start_api_execution_graph(request)
        .await
        .expect("restart stopped launch");
    let second = tokio::time::timeout(Duration::from_secs(5), observed.recv())
        .await
        .expect("restarted node");

    // Assert: exactly the original two credits are used; failed work is never
    // reopened or replayed by restarting dispatch.
    assert_eq!(second, Some(("waiting".into(), 0)));
    assert_eq!(budget.remaining(), 0);
    app.services.wait_for_cleanup_tasks(None).await;
    let task = app
        .services
        .db()
        .tasks()
        .load_task("failed-task")
        .await
        .expect("task")
        .expect("present");
    assert_eq!(task.attempts.len(), 1);
    assert_eq!(
        task.attempts[0].status,
        ag_session::TaskAttemptStatus::Failed
    );
    assert!(observed.try_recv().is_err());
}

#[tokio::test]
async fn a_restart_holding_new_work_parks_the_driver_until_it_is_cancelled() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let mut snapshot = utility_graph("held", &["held"]);
    snapshot.nodes[0].execution.shared_budget_id = Some("calls".into());
    app.services
        .db()
        .graphs()
        .save_graph(&snapshot, None)
        .await
        .expect("graph");
    let (started, mut observed) = mpsc::unbounded_channel();
    let runner = Arc::new(RestartRunner {
        release: Notify::new(),
        runs: app.services.db().runs(),
        started,
    });
    let executor = GraphExecutor::new(
        app.services.db().graph_dispatch(),
        Arc::new(app.services.graph_resources.with_budgets(HashMap::from([(
            "calls".into(),
            ProviderCallBudget::new(1),
        )]))),
        runner,
    );
    app.services.hold_new_work();
    app.services.spawn_graph_driver(
        StartExecutionGraphRequest {
            graph: snapshot,
            provider_call_limits: BTreeMap::from([("calls".into(), 1)]),
        },
        CancellationToken::new(),
        executor,
        driver_session(),
    );

    // Act
    let held = tokio::time::timeout(Duration::from_millis(200), observed.recv()).await;
    app.services.release_new_work();
    let released = tokio::time::timeout(Duration::from_secs(5), observed.recv())
        .await
        .expect("node starts once the gate reopens");

    // Assert
    assert!(held.is_err(), "no node starts while new work is held");
    assert_eq!(released, Some(("held".into(), 0)));
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn a_restart_holding_new_work_stops_a_running_pass_from_starting_more_nodes() {
    // Arrange: `second` waits for `first`, so one dispatch pass would run
    // both.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let mut snapshot = utility_graph("held-pass", &["first", "second"]);
    snapshot.nodes[1].dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "first".into(),
    });
    app.services
        .db()
        .graphs()
        .save_graph(&snapshot, None)
        .await
        .expect("graph");
    let status = Arc::clone(
        &app.sessions
            .session_handles_or_err("sess")
            .expect("handles")
            .status,
    );
    let (started, mut started_rx) = mpsc::unbounded_channel();
    let runner = Arc::new(StaggeredRunner {
        fast_fails: false,
        fast_release: Notify::new(),
        runs: app.services.db().runs(),
        slow_release: Notify::new(),
        started,
    });
    app.services
        .launch_graph_driver(
            StartExecutionGraphRequest {
                graph: snapshot,
                provider_call_limits: BTreeMap::new(),
            },
            CancellationToken::new(),
            runner.clone(),
            status,
            driver_session(),
        )
        .await
        .expect("launch");
    let first = started_rx.recv().await;

    // Act: the hold starts while `first` runs; `first` then settles.
    app.services.hold_new_work();
    runner.slow_release.notify_one();
    let held = tokio::time::timeout(Duration::from_millis(300), started_rx.recv()).await;
    app.services.release_new_work();
    let released = tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
        .await
        .expect("second node starts once the hold ends");
    runner.slow_release.notify_one();

    // Assert
    assert_eq!(first.as_deref(), Some("first"));
    assert!(held.is_err(), "no node starts while new work is held");
    assert_eq!(released.as_deref(), Some("second"));
    let services = app.services.clone();
    tokio::time::timeout(Duration::from_secs(5), async move {
        while !services.live_session_work_graphs("sess").is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("finished graph stops its driver");
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn waiting_graph_reuses_released_capacity_before_another_wave_finishes() {
    for fast_fails in [false, true] {
        // Arrange
        let (mut app, _directory) = crate::test_support::new_test_app().await;
        seed_session(&mut app.sessions, app.services.db()).await;
        let first = utility_graph(
            "busy",
            &[
                "fast", "slow-1", "slow-2", "slow-3", "slow-4", "slow-5", "slow-6", "slow-7",
            ],
        );
        let second = utility_graph("waiting", &["waiting"]);
        let (started, mut started_rx) = mpsc::unbounded_channel();
        let runner = Arc::new(StaggeredRunner {
            fast_fails,
            fast_release: Notify::new(),
            runs: app.services.db().runs(),
            slow_release: Notify::new(),
            started,
        });
        let (scanned, mut scanned_rx) = mpsc::unbounded_channel();
        for snapshot in [first, second] {
            app.services
                .db()
                .graphs()
                .save_graph(&snapshot, None)
                .await
                .expect("save graph");
            let repository = Arc::new(ObservedRepository {
                inner: app.services.db().graph_dispatch(),
                scanned: scanned.clone(),
            });
            spawn_driver(&app.services, snapshot.clone(), repository, runner.clone());
            if snapshot.id == "busy" {
                for _ in 0..8 {
                    assert_ne!(
                        started_rx.recv().await.expect("busy node started"),
                        "waiting"
                    );
                }
            }
        }
        loop {
            if scanned_rx.recv().await.expect("driver scan") == "waiting" {
                break;
            }
        }
        assert!(
            started_rx.try_recv().is_err(),
            "all eight slots are occupied"
        );

        // Act: only the fast utility settles; seven unrelated peers stay
        // blocked.
        runner.fast_release.notify_one();
        let next = tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .expect("released capacity wakes the waiting graph")
            .expect("waiting node starts");

        // Assert
        assert_eq!(next, "waiting");
        runner.slow_release.notify_waiters();
        app.services.wait_for_cleanup_tasks(None).await;
    }
}

#[tokio::test]
async fn unclaimed_checks_wake_resource_blocked_drivers_without_external_events() {
    for (existing, environment_contention) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        // Arrange
        let (mut app, _directory) = crate::test_support::new_test_app().await;
        seed_session(&mut app.sessions, app.services.db()).await;
        let (entered, mut entered_rx) = mpsc::unbounded_channel();
        let (release, released) = watch::channel(false);
        let repository = Arc::new(UnclaimedRepository {
            entered,
            existing,
            inner: app.services.db().graph_dispatch(),
            released,
        });
        let (started, mut started_rx) = mpsc::unbounded_channel();
        let runner = Arc::new(StaggeredRunner {
            fast_fails: false,
            fast_release: Notify::new(),
            runs: app.services.db().runs(),
            slow_release: Notify::new(),
            started,
        });
        let checking_count = if environment_contention { 1 } else { 8 };
        for index in 0..checking_count {
            let mut snapshot = utility_graph(&format!("checking-{index}"), &["check"]);
            if environment_contention {
                snapshot.nodes[0].definition.read_only = false;
                snapshot.nodes[0].execution.workspace_access =
                    ag_session::GraphWorkspaceAccess::ExclusiveWrite;
            }
            app.services
                .db()
                .graphs()
                .save_graph(&snapshot, None)
                .await
                .expect("save checker");
            spawn_driver(&app.services, snapshot, repository.clone(), runner.clone());
        }
        for _ in 0..checking_count {
            entered_rx.recv().await.expect("check holds a permit");
        }
        let snapshot = utility_graph("waiting", &["waiting"]);
        app.services
            .db()
            .graphs()
            .save_graph(&snapshot, None)
            .await
            .expect("save waiting graph");
        let (scanned, mut scanned_rx) = mpsc::unbounded_channel();
        spawn_driver(
            &app.services,
            snapshot,
            Arc::new(ObservedRepository {
                inner: app.services.db().graph_dispatch(),
                scanned,
            }),
            runner,
        );
        assert_eq!(scanned_rx.recv().await.as_deref(), Some("waiting"));
        assert!(started_rx.try_recv().is_err());

        // Act: no check admits a node or broadcasts settlement. In the Env
        // case seven capacity slots remain free throughout the contention.
        release.send_replace(true);
        let started = tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .expect("unclaimed resource returns wake the waiting driver");

        // Assert
        assert_eq!(started.as_deref(), Some("waiting"));
        app.services.wait_for_cleanup_tasks(None).await;
    }
}

#[tokio::test]
async fn live_driver_changes_advance_the_remote_revision_once_each() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    let mut revisions = start_fake_remote_control(&mut app).await;
    let mut budgeted = utility_graph("budgeted", &["first", "second"]);
    for node in &mut budgeted.nodes {
        node.execution.shared_budget_id = Some("calls".into());
    }
    let budget = ProviderCallBudget::new(1);
    let (started, _started_rx) = mpsc::unbounded_channel();
    let executor = Arc::new(GraphExecutor::new(
        app.services.db().graph_dispatch(),
        Arc::new(
            app.services
                .graph_resources
                .with_budgets(HashMap::from([("calls".into(), budget.clone())])),
        ),
        Arc::new(StaggeredRunner {
            fast_fails: false,
            fast_release: Notify::new(),
            runs: app.services.db().runs(),
            slow_release: Notify::new(),
            started,
        }),
    ));
    // A second live driver, so reports are ordered by graph.
    let _unbudgeted = GraphDriverRegistration::register(
        &app.services.graph_drivers,
        &utility_graph("unbudgeted", &["only"]),
        Arc::clone(&executor),
    );
    // Each step ends with the check the foreground cycle makes.
    let mut revision = move |app: &mut App| {
        app.publish_reported_state_changes();

        *revisions.borrow_and_update()
    };
    let initial_revision = revision(&mut app);

    // Act
    let registration =
        GraphDriverRegistration::register(&app.services.graph_drivers, &budgeted, executor);
    let after_register = revision(&mut app);
    let unchanged = revision(&mut app);
    budget.consume().expect("the budget has one call");
    let after_exhausted = revision(&mut app);
    budget.extend(1);
    let after_extended = revision(&mut app);
    registration.cancellation.cancel();
    let after_cancel = revision(&mut app);
    drop(registration);
    let after_unregister = revision(&mut app);

    // Assert
    assert_eq!(after_register, initial_revision + 1);
    assert_eq!(unchanged, after_register);
    assert_eq!(after_exhausted, after_register + 1);
    assert_eq!(after_extended, after_exhausted + 1);
    // A cancelled driver reports what no driver reports.
    assert_eq!(after_cancel, after_extended + 1);
    assert_eq!(after_unregister, after_cancel);
}

#[tokio::test]
async fn only_live_graphs_doing_session_work_hold_automatic_review() {
    // Arrange: a host-driven graph, as focused review registers one.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let host_graph = utility_graph("host", &["waiting"]);
    let (started, _started_rx) = mpsc::unbounded_channel();
    let host_executor = GraphExecutor::new(
        app.services.db().graph_dispatch(),
        Arc::new(app.services.graph_resources.with_budgets(HashMap::new())),
        Arc::new(StaggeredRunner {
            fast_fails: false,
            fast_release: Notify::new(),
            runs: app.services.db().runs(),
            slow_release: Notify::new(),
            started,
        }),
    );
    let _host_driver = GraphDriverRegistration::register(
        &app.services.graph_drivers,
        &host_graph,
        Arc::new(host_executor),
    );
    let holds_with_only_a_host_graph = app.services.graph_holds_automatic_review("sess").await;

    // Act
    let finish = spawn_working_graph(&app).await;
    let holds_while_working = [
        app.services.graph_holds_automatic_review("sess").await,
        app.services
            .graph_holds_automatic_review("other-session")
            .await,
    ];
    finish();
    let services = app.services.clone();
    tokio::time::timeout(Duration::from_secs(5), async move {
        while !services.live_session_work_graphs("sess").is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("finished graph stops its driver");
    let holds_after_finishing = app.services.graph_holds_automatic_review("sess").await;

    // Assert
    assert!(!holds_with_only_a_host_graph);
    assert_eq!(holds_while_working, [true, false]);
    assert!(!holds_after_finishing);
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn running_graph_nodes_hold_the_session_in_progress_until_the_graph_settles() {
    // Arrange: `second` waits for `first`, so one dispatch pass runs both.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let mut snapshot = utility_graph("status", &["first", "second"]);
    snapshot.nodes[1].dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "first".into(),
    });
    app.services
        .db()
        .graphs()
        .save_graph(&snapshot, None)
        .await
        .expect("graph");
    let status = Arc::clone(
        &app.sessions
            .session_handles_or_err("sess")
            .expect("handles")
            .status,
    );
    let (started, mut started_rx) = mpsc::unbounded_channel();
    let runner = Arc::new(StaggeredRunner {
        fast_fails: false,
        fast_release: Notify::new(),
        runs: app.services.db().runs(),
        slow_release: Notify::new(),
        started,
    });
    let leases = GraphNodeLeases::default();
    let executor = GraphExecutor::new(
        app.services.db().graph_dispatch(),
        Arc::new(app.services.graph_resources.with_budgets(HashMap::new())),
        Arc::new(SessionStatusGraphRunner {
            leases: leases.clone(),
            runner: runner.clone(),
            services: app.services.clone(),
            session_id: "sess".into(),
            status: Arc::clone(&status),
        }),
    );

    // Act
    app.services.spawn_graph_driver(
        StartExecutionGraphRequest {
            graph: snapshot,
            provider_call_limits: BTreeMap::new(),
        },
        CancellationToken::new(),
        executor,
        GraphDriverSession {
            disk_rescan: crate::app::execution_graph::disk_rescan_every(
                crate::app::session::DISK_WAIT_RESCAN,
            ),
            leases,
            ..driver_session()
        },
    );
    started_rx.recv().await.expect("first node started");
    let while_first_runs = observe_session(&app, &status).await;
    runner.slow_release.notify_one();
    started_rx.recv().await.expect("second node started");
    let while_second_runs = observe_session(&app, &status).await;
    runner.slow_release.notify_one();
    let services = app.services.clone();
    tokio::time::timeout(Duration::from_secs(5), async move {
        while !services.live_session_work_graphs("sess").is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("finished graph stops its driver");
    app.services.wait_for_cleanup_tasks(None).await;
    let after_graph = observe_session(&app, &status).await;

    // Assert: `first` keeps its lease while `second` runs, so the session
    // never returns to `Review` between them.
    assert_eq!(
        while_first_runs,
        (Status::InProgress, "InProgress".into(), 1)
    );
    assert_eq!(
        while_second_runs,
        (Status::InProgress, "InProgress".into(), 2)
    );
    assert_eq!(after_graph, (Status::Review, "Review".into(), 0));
}

#[tokio::test]
async fn each_settled_node_updates_the_session_before_the_dispatch_pass_ends() {
    // Arrange: `second` waits for `first`, so one dispatch pass runs both.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let mut snapshot = utility_graph("waves", &["first", "second"]);
    snapshot.nodes[1].dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "first".into(),
    });
    app.services
        .db()
        .graphs()
        .save_graph(&snapshot, None)
        .await
        .expect("graph");
    let (started, mut started_rx) = mpsc::unbounded_channel();
    let runner = Arc::new(StaggeredRunner {
        fast_fails: false,
        fast_release: Notify::new(),
        runs: app.services.db().runs(),
        slow_release: Notify::new(),
        started,
    });
    let versions = app.services.session_update_versions();
    let version = move || {
        versions
            .lock()
            .expect("versions")
            .get("sess")
            .copied()
            .unwrap_or_default()
    };
    spawn_driver(
        &app.services,
        snapshot,
        app.services.db().graph_dispatch(),
        runner.clone(),
    );
    started_rx.recv().await.expect("first node started");
    let before_settling = version();

    // Act
    runner.slow_release.notify_one();
    started_rx.recv().await.expect("second node started");
    let updated = tokio::time::timeout(Duration::from_secs(5), async {
        while version() == before_settling {
            tokio::task::yield_now().await;
        }
    })
    .await;
    runner.slow_release.notify_one();

    // Assert: the update arrives while `second` still runs in the same pass.
    updated.expect("settling `first` must update the session");
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn a_writer_waiting_for_its_busy_workspace_reports_that_instead_of_a_writer_slot() {
    // Arrange: one writer slot; `second` shares `first`'s session worktree,
    // and `after` also waits for `first`.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    app.apply_settings_operation(SettingsOperation::GraphWriterLimit(
        GraphWriterLimit::Fixed(NonZeroUsize::MIN),
    ))
    .await;
    let mut snapshot = utility_graph("writers", &["first", "second", "after"]);
    for node in &mut snapshot.nodes {
        node.definition.read_only = false;
        node.execution.context = GraphContext::TaskConversation {
            task_id: format!("task-{}", node.id),
        };
        node.execution.response_profile = ProtocolRequestProfile::SessionTurn;
        node.execution.workspace_access = ag_session::GraphWorkspaceAccess::ExclusiveWrite;
    }
    snapshot.nodes[2].dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "first".into(),
    });
    app.services
        .db()
        .graphs()
        .save_graph(&snapshot, None)
        .await
        .expect("graph");
    let (started, mut started_rx) = mpsc::unbounded_channel();
    let runner = Arc::new(WriterRunner {
        release: Notify::new(),
        started,
    });
    spawn_driver(
        &app.services,
        snapshot,
        app.services.db().graph_dispatch(),
        runner.clone(),
    );
    assert_eq!(started_rx.recv().await.as_deref(), Some("first"));

    // Act
    let progress = app
        .services
        .execution_graph_progress("writers")
        .await
        .expect("progress")
        .expect("graph");

    // Assert: the workspace refuses `second` before the writer pool is
    // asked, so it neither takes nor waits for a slot.
    let blocked = |node_id: &str| {
        progress
            .nodes
            .iter()
            .find(|node| node.node_id == node_id)
            .map(|node| (node.status, node.blocked.clone()))
            .expect("node progress")
    };
    let waits_for_a_slot = |reasons: &[GraphBlockedReason]| {
        reasons
            .iter()
            .any(|reason| matches!(reason, GraphBlockedReason::WriterCapacity { .. }))
    };
    let (second_status, second_blocked) = blocked("second");
    assert_eq!(second_status, GraphNodeStatus::Pending);
    assert!(
        second_blocked.contains(&GraphBlockedReason::EnvironmentBusy),
        "{second_blocked:?}"
    );
    assert!(!waits_for_a_slot(&second_blocked), "{second_blocked:?}");
    assert!(!waits_for_a_slot(&blocked("after").1));
    assert_eq!(progress.status, ExecutionGraphStatus::Running);
    runner.release.notify_one();
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn a_session_waiting_for_the_writer_slot_runs_before_another_sessions_next_writer() {
    // Arrange: one writer slot; `sess` runs `first` then `second`, and the
    // `other` session's writer waits for the slot while `first` runs.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let project = app
        .services
        .db()
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    app.services
        .db()
        .sessions()
        .insert_session("other", "gpt-6.1-sol", "main", "Review", project)
        .await
        .expect("other session");
    app.apply_settings_operation(SettingsOperation::GraphWriterLimit(
        GraphWriterLimit::Fixed(NonZeroUsize::MIN),
    ))
    .await;
    let mut chain = writer_graph("chain", "sess", &["first", "second"]);
    chain.nodes[1].dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "first".into(),
    });
    let queued = writer_graph("queued", "other", &["other"]);
    for graph in [&chain, &queued] {
        app.services
            .db()
            .graphs()
            .save_graph(graph, None)
            .await
            .expect("graph");
    }
    let (started, mut started_rx) = mpsc::unbounded_channel();
    let runner = Arc::new(ReleasedRunner {
        runs: app.services.db().runs(),
        started,
    });
    spawn_driver(
        &app.services,
        chain,
        app.services.db().graph_dispatch(),
        runner.clone(),
    );
    let next_start = async |started_rx: &mut mpsc::UnboundedReceiver<_>| {
        tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .expect("a writer starts in time")
            .expect("runner alive")
    };
    let (first, release_first) = next_start(&mut started_rx).await;
    let held = Arc::new(HeldRescan {
        hold: std::sync::atomic::AtomicBool::new(false),
        repository: app.services.db().graph_dispatch(),
        resume: Notify::new(),
    });
    spawn_session_driver(&app.services, queued, "other", held.clone(), runner);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !waits_for_a_writer(&app, "queued", "other").await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the other session waits for the slot");
    // The other driver's next scan waits until the chain has asked for
    // `second`, so the chain sees the free slot first.
    held.hold.store(true, std::sync::atomic::Ordering::SeqCst);

    // Act: `first` settles, so `second` is ready as the slot frees.
    release_first.send(()).expect("first finishes");
    let second_waits = tokio::time::timeout(Duration::from_secs(5), async {
        while !waits_for_a_writer(&app, "chain", "second").await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .is_ok();
    held.resume.notify_one();
    let (served, release_served) = next_start(&mut started_rx).await;
    release_served.send(()).expect("served writer finishes");
    let (last, release_last) = next_start(&mut started_rx).await;
    release_last.send(()).expect("last writer finishes");
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(first, "first");
    assert_eq!(served, "other", "the earlier waiter is served first");
    assert!(second_waits);
    assert_eq!(last, "second");
}

#[tokio::test]
async fn a_session_that_stops_dispatching_gives_its_writer_queue_place_to_the_next() {
    // Arrange: one writer slot held by `sess`; `parked` and then `other`
    // wait for it.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let db = app.services.db().clone();
    let project = db
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    for session_id in ["parked", "other"] {
        db.sessions()
            .insert_session(session_id, "gpt-6.1-sol", "main", "Review", project)
            .await
            .expect("session");
    }
    app.apply_settings_operation(SettingsOperation::GraphWriterLimit(
        GraphWriterLimit::Fixed(NonZeroUsize::MIN),
    ))
    .await;
    let holding = writer_graph("holding", "sess", &["holder"]);
    let parked = writer_graph("parked", "parked", &["parked"]);
    let queued = writer_graph("queued", "other", &["other"]);
    for graph in [&holding, &parked, &queued] {
        db.graphs().save_graph(graph, None).await.expect("graph");
    }
    let (started, mut started_rx) = mpsc::unbounded_channel();
    let runner = Arc::new(ReleasedRunner {
        runs: db.runs(),
        started,
    });
    let next_start = async |started_rx: &mut mpsc::UnboundedReceiver<_>| {
        tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .expect("a writer starts in time")
            .expect("runner alive")
    };
    spawn_driver(&app.services, holding, db.graph_dispatch(), runner.clone());
    let (_, release_holder) = next_start(&mut started_rx).await;
    for (graph, session_id, node_id) in [(parked, "parked", "parked"), (queued, "other", "other")] {
        let graph_id = graph.id.clone();
        spawn_session_driver(
            &app.services,
            graph,
            session_id,
            db.graph_dispatch(),
            runner.clone(),
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while !waits_for_a_writer(&app, &graph_id, node_id).await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the session waits for the slot");
    }

    // Act: the first waiting session stops dispatching, then the slot frees.
    db.sessions()
        .update_session_status_with_timing_at("parked", "Question", 0)
        .await
        .expect("question");
    app.services.wake_graphs();
    release_holder.send(()).expect("holder finishes");
    let (served, release_served) = next_start(&mut started_rx).await;
    release_served.send(()).expect("served writer finishes");
    db.sessions()
        .update_session_status_with_timing_at("parked", "Review", 0)
        .await
        .expect("answered");
    app.services.wake_graphs();
    let (resumed, release_resumed) = next_start(&mut started_rx).await;
    release_resumed.send(()).expect("resumed writer finishes");
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(served, "other", "a parked session holds no queue place");
    assert_eq!(resumed, "parked");
}

#[tokio::test]
async fn an_aborted_driver_gives_its_writer_queue_place_to_the_next() {
    // Arrange: one writer slot; an untracked pass of `sess` holds it, the
    // `parked` session's driver queues first, then an untracked `other`.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let db = app.services.db().clone();
    let project = db
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    for session_id in ["parked", "other"] {
        db.sessions()
            .insert_session(session_id, "gpt-6.1-sol", "main", "Review", project)
            .await
            .expect("session");
    }
    app.apply_settings_operation(SettingsOperation::GraphWriterLimit(
        GraphWriterLimit::Fixed(NonZeroUsize::MIN),
    ))
    .await;
    let holding = writer_graph("holding", "sess", &["holder"]);
    let parked = writer_graph("parked", "parked", &["parked"]);
    let queued = writer_graph("queued", "other", &["other"]);
    for graph in [&holding, &parked, &queued] {
        db.graphs().save_graph(graph, None).await.expect("graph");
    }
    let (started, mut started_rx) = mpsc::unbounded_channel();
    let runner = Arc::new(ReleasedRunner {
        runs: db.runs(),
        started,
    });
    let untracked = || {
        Arc::new(GraphExecutor::new(
            db.graph_dispatch(),
            Arc::new(app.services.graph_resources.with_budgets(HashMap::new())),
            runner.clone(),
        ))
    };
    // One pass of `graph` by `executor`, outside any tracked driver task.
    let pass = |executor: &Arc<GraphExecutor>, graph: &ExecutionGraph| {
        let executor = Arc::clone(executor);
        let graph_id = graph.id.clone();
        let environments = crate::app::execution_graph::SessionWorktreeEnvs::resolver(
            graph.session_id.clone(),
            std::path::PathBuf::from(graph.session_id.as_str()),
        );

        tokio::spawn(async move {
            executor
                .run_ready(
                    &graph_id,
                    NonZeroU64::MIN,
                    &environments,
                    ag_contracts::PermissionMode::AutoEdit,
                )
                .await
        })
    };
    let within = Duration::from_secs(5);
    let holder = untracked();
    let holder_pass = pass(&holder, &holding);
    let (_, release_holder) = tokio::time::timeout(within, started_rx.recv())
        .await
        .expect("holder starts")
        .expect("runner alive");
    spawn_session_driver(
        &app.services,
        parked,
        "parked",
        db.graph_dispatch(),
        runner.clone(),
    );
    tokio::time::timeout(within, async {
        while !waits_for_a_writer(&app, "parked", "parked").await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the parked session waits for the slot");
    let other = untracked();
    pass(&other, &queued)
        .await
        .expect("pass")
        .expect("other queues");

    // Act: the queued driver's task is aborted, then the slot frees.
    app.services.abort_cleanup_tasks().await;
    release_holder.send(()).expect("holder finishes");
    let woken = tokio::time::timeout(within, other.capacity_released())
        .await
        .is_ok();
    let other_pass = pass(&other, &queued);
    let served = tokio::time::timeout(within, started_rx.recv()).await;

    // Assert
    assert!(woken, "the aborted driver held the head of the queue");
    let (served, release_served) = served.expect("other starts").expect("runner alive");
    release_served.send(()).expect("other finishes");
    assert_eq!(served, "other");
    holder_pass.await.expect("pass").expect("holder admitted");
    other_pass.await.expect("pass").expect("other admitted");
}

/// Writer utility graph `id` of session `session_id` with `nodes`, whose
/// utility runs can succeed, so a dependent writer becomes ready.
fn writer_graph(id: &str, session_id: &str, nodes: &[&str]) -> ExecutionGraph {
    let mut snapshot = utility_graph(id, nodes);
    snapshot.session_id = session_id.into();
    for node in &mut snapshot.nodes {
        node.env_id = ag_session::EnvId::SessionWorktree(session_id.into());
        node.definition.read_only = false;
        node.execution.workspace_access = ag_session::GraphWorkspaceAccess::ExclusiveWrite;
    }

    snapshot
}

/// Whether node `node_id` of graph `graph_id` waits for a writer slot.
async fn waits_for_a_writer(app: &App, graph_id: &str, node_id: &str) -> bool {
    let progress = app
        .services
        .execution_graph_progress(graph_id)
        .await
        .expect("progress")
        .expect("graph");

    progress.nodes.iter().any(|node| {
        node.node_id == node_id
            && node
                .blocked
                .iter()
                .any(|reason| matches!(reason, GraphBlockedReason::WriterCapacity { .. }))
    })
}

/// Starts the driver of `snapshot` in session `session_id`'s worktree over
/// `repository`.
fn spawn_session_driver(
    services: &AppServices,
    snapshot: ExecutionGraph,
    session_id: &str,
    repository: Arc<dyn GraphDispatchRepository>,
    runner: Arc<dyn GraphNodeRunner>,
) {
    let executor = GraphExecutor::new(
        repository,
        Arc::new(services.graph_resources.with_budgets(HashMap::new())),
        runner,
    );
    services.spawn_graph_driver(
        StartExecutionGraphRequest {
            graph: snapshot,
            provider_call_limits: BTreeMap::new(),
        },
        CancellationToken::new(),
        executor,
        GraphDriverSession {
            disk_rescan: crate::app::execution_graph::disk_rescan_every(
                crate::app::session::DISK_WAIT_RESCAN,
            ),
            environments: crate::app::execution_graph::SessionWorktreeEnvs::resolver(
                session_id.into(),
                std::path::PathBuf::from(session_id),
            ),
            leases: GraphNodeLeases::default(),
            transcript: Arc::new(Mutex::new(
                crate::domain::session_message::SessionTranscript::ephemeral(Vec::new()),
            )),
        },
    );
}

/// Storage dispatch whose next graph load, once `hold` is set, waits for
/// `resume`, holding back the driver's next scan.
struct HeldRescan {
    hold: std::sync::atomic::AtomicBool,
    repository: Arc<dyn GraphDispatchRepository>,
    resume: Notify,
}

#[async_trait]
impl GraphDispatchRepository for HeldRescan {
    async fn graph(&self, id: &str, revision: NonZeroU64) -> Result<ExecutionGraph, OneShotError> {
        if self.hold.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.resume.notified().await;
        }

        self.repository.graph(id, revision).await
    }

    async fn claim(
        &self,
        graph_id: &str,
        revision: NonZeroU64,
        node_id: &str,
        execution_id: &str,
        location: &GraphEnvLocation,
    ) -> Result<GraphAdmission, OneShotError> {
        self.repository
            .claim(graph_id, revision, node_id, execution_id, location)
            .await
    }

    async fn claim_gated(
        &self,
        graph_id: &str,
        revision: NonZeroU64,
        node_id: &str,
        execution_id: &str,
        location: &GraphEnvLocation,
        gate: Arc<dyn ag_worker::GraphAdmissionGate>,
    ) -> Result<GraphAdmission, OneShotError> {
        self.repository
            .claim_gated(graph_id, revision, node_id, execution_id, location, gate)
            .await
    }

    async fn finish(&self, dispatch: &GraphDispatch, body: &str) -> Result<(), OneShotError> {
        self.repository.finish(dispatch, body).await
    }

    async fn fail(&self, record: &GraphExecutionRecord, error: &str) -> Result<(), OneShotError> {
        self.repository.fail(record, error).await
    }
}

/// Runs writer utility nodes, each until the test releases it, reporting
/// its start with the release, and completes their runs.
struct ReleasedRunner {
    runs: Arc<dyn RunRepository>,
    started: mpsc::UnboundedSender<(String, tokio::sync::oneshot::Sender<()>)>,
}

#[async_trait]
impl GraphNodeRunner for ReleasedRunner {
    fn supports(&self, _node: &GraphNode) -> bool {
        true
    }

    async fn run(&self, request: GraphRunRequest) -> Result<String, OneShotError> {
        let (release, released) = tokio::sync::oneshot::channel();
        self.started
            .send((request.dispatch.node.id, release))
            .expect("observe start");
        let _ = released.await;
        let GraphExecutionRef::UtilityRun { run_id } = request.dispatch.record.execution else {
            return Err(OneShotError::new("expected utility run"));
        };
        self.runs
            .transition(&run_id, RunState::Completed, None)
            .await?;

        Ok(serde_json::json!({"answer": "done"}).to_string())
    }
}

/// Runs writer task nodes that manage their own Env: `first` until
/// released, then every node fails at once.
struct WriterRunner {
    release: Notify,
    started: mpsc::UnboundedSender<String>,
}

#[async_trait]
impl GraphNodeRunner for WriterRunner {
    fn supports(&self, _node: &GraphNode) -> bool {
        true
    }

    fn manages_environment(&self, _node: &GraphNode) -> bool {
        true
    }

    async fn run(&self, request: GraphRunRequest) -> Result<String, OneShotError> {
        let id = request.dispatch.node.id;
        self.started.send(id.clone()).expect("observe start");
        if id == "first" {
            self.release.notified().await;
        }

        Err(OneShotError::new("writer stopped"))
    }
}

/// Returns the session's in-memory and stored status with its unfinished
/// graph node leases.
async fn observe_session(app: &App, status: &Mutex<Status>) -> (Status, String, usize) {
    let stored = app
        .services
        .db()
        .sessions()
        .load_session("sess")
        .await
        .expect("session")
        .expect("stored session")
        .status;
    let leases = app
        .services
        .db()
        .operations()
        .load_unfinished_session_operations()
        .await
        .expect("operations")
        .into_iter()
        .filter(|operation| operation.kind == GRAPH_NODE_ACTIVITY_OPERATION_KIND)
        .count();

    (*status.lock().expect("status"), stored, leases)
}

#[tokio::test]
async fn settling_node_projects_running_until_its_response_is_stored() {
    // Arrange: the node's run is terminal, and its settlement waits before
    // storing the graph response.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let release = spawn_settling_graph(&app).await;

    // Act
    let settling = app
        .services
        .execution_graph_progress("working")
        .await
        .expect("progress")
        .expect("graph");
    release();
    let services = app.services.clone();
    tokio::time::timeout(Duration::from_secs(5), async move {
        while !services.live_session_work_graphs("sess").is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("finished graph stops its driver");
    let settled = app
        .services
        .execution_graph_progress("working")
        .await
        .expect("progress")
        .expect("graph");

    // Assert
    assert_eq!(settling.status, ExecutionGraphStatus::Running);
    assert_eq!(settling.nodes[0].status, GraphNodeStatus::Running);
    assert_eq!(settling.nodes[0].last_error, None);
    assert_eq!(settled.status, ExecutionGraphStatus::Completed);
    app.services.wait_for_cleanup_tasks(None).await;
}

/// Starts a live one-node graph that does `sess`'s own work and waits until
/// its run is terminal while settlement has not stored the response yet.
/// Calling the returned release lets settlement finish, which completes the
/// graph.
pub(in crate::app) async fn spawn_settling_graph(app: &App) -> impl FnOnce() + use<> {
    let snapshot = utility_graph("working", &["fast"]);
    app.services
        .db()
        .graphs()
        .save_graph(&snapshot, None)
        .await
        .expect("save working graph");
    let (started, _started_rx) = mpsc::unbounded_channel();
    let runner = Arc::new(StaggeredRunner {
        fast_fails: false,
        fast_release: Notify::new(),
        runs: app.services.db().runs(),
        slow_release: Notify::new(),
        started,
    });
    runner.fast_release.notify_one();
    let (settling, mut settling_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    spawn_driver(
        &app.services,
        snapshot,
        Arc::new(SettlingRepository {
            inner: app.services.db().graph_dispatch(),
            release: release.clone(),
            settling,
        }),
        runner,
    );
    settling_rx.recv().await.expect("node settles");

    move || release.notify_one()
}

/// Starts a live one-node graph that does `sess`'s own work, as an approved
/// launch runs it, and waits until its node is running. Calling the returned
/// release lets the node finish, which completes the graph.
pub(in crate::app) async fn spawn_working_graph(app: &App) -> impl FnOnce() + use<> {
    spawn_session_work_graph(app, false).await
}

/// Like [`spawn_working_graph`], but the released node fails. The graph is
/// then failed while its driver stays live for a retry.
pub(in crate::app) async fn spawn_failing_graph(app: &App) -> impl FnOnce() + use<> {
    spawn_session_work_graph(app, true).await
}

async fn spawn_session_work_graph(app: &App, fast_fails: bool) -> impl FnOnce() + use<> {
    let snapshot = utility_graph("working", &["fast"]);
    app.services
        .db()
        .graphs()
        .save_graph(&snapshot, None)
        .await
        .expect("save working graph");
    let (started, mut started_rx) = mpsc::unbounded_channel();
    let runner = Arc::new(StaggeredRunner {
        fast_fails,
        fast_release: Notify::new(),
        runs: app.services.db().runs(),
        slow_release: Notify::new(),
        started,
    });
    spawn_driver(
        &app.services,
        snapshot,
        app.services.db().graph_dispatch(),
        runner.clone(),
    );
    started_rx.recv().await.expect("working node started");

    move || runner.fast_release.notify_one()
}

fn spawn_driver(
    services: &AppServices,
    snapshot: ExecutionGraph,
    repository: Arc<dyn GraphDispatchRepository>,
    runner: Arc<dyn GraphNodeRunner>,
) {
    let executor = GraphExecutor::new(
        repository,
        Arc::new(services.graph_resources.with_budgets(HashMap::new())),
        runner,
    );
    services.spawn_graph_driver(
        StartExecutionGraphRequest {
            graph: snapshot,
            provider_call_limits: BTreeMap::new(),
        },
        CancellationToken::new(),
        executor,
        driver_session(),
    );
}

fn utility_graph(id: &str, nodes: &[&str]) -> ExecutionGraph {
    let mut graph = graph();
    let mut template = graph.nodes.remove(0);
    template.execution.context = GraphContext::Fresh;
    template.execution.post_processing = GraphPostProcessing::None;
    template.execution.response_profile = ProtocolRequestProfile::UtilityPrompt;
    template.execution.shared_budget_id = None;
    template.request.attachments.clear();
    template.outputs.clear();
    graph.id = id.into();
    graph.nodes = nodes
        .iter()
        .map(|id| {
            let mut node = template.clone();
            node.id = (*id).into();

            node
        })
        .collect();

    graph
}

struct StaggeredRunner {
    fast_fails: bool,
    fast_release: Notify,
    runs: Arc<dyn RunRepository>,
    slow_release: Notify,
    started: mpsc::UnboundedSender<String>,
}

struct RestartRunner {
    release: Notify,
    runs: Arc<dyn RunRepository>,
    started: mpsc::UnboundedSender<(String, usize)>,
}

#[async_trait]
impl GraphNodeRunner for RestartRunner {
    fn supports(&self, _node: &GraphNode) -> bool {
        true
    }

    async fn run(&self, request: GraphRunRequest) -> Result<String, OneShotError> {
        let budget = request.provider_call_budget.expect("captured budget");
        budget.consume()?;
        let id = request.dispatch.node.id;
        self.started
            .send((id.clone(), budget.remaining()))
            .expect("observed node");
        if id == "failure" {
            self.release.notified().await;

            return Err(OneShotError::new("provider failed"));
        }
        let GraphExecutionRef::UtilityRun { run_id } = request.dispatch.record.execution else {
            return Err(OneShotError::new("expected utility run"));
        };
        self.runs
            .transition(&run_id, RunState::Completed, None)
            .await?;

        Ok(serde_json::json!({"answer": "done"}).to_string())
    }
}

#[async_trait]
impl GraphNodeRunner for StaggeredRunner {
    fn supports(&self, _node: &GraphNode) -> bool {
        true
    }

    async fn run(&self, request: GraphRunRequest) -> Result<String, OneShotError> {
        let id = request.dispatch.node.id;
        self.started.send(id.clone()).expect("observe start");
        if id == "fast" {
            self.fast_release.notified().await;
            if self.fast_fails {
                return Err(OneShotError::new("fast utility failed"));
            }
        } else if id != "waiting" {
            self.slow_release.notified().await;
        }
        let GraphExecutionRef::UtilityRun { run_id } = request.dispatch.record.execution else {
            return Err(OneShotError::new("expected utility run"));
        };
        self.runs
            .transition(&run_id, RunState::Completed, None)
            .await?;

        Ok(serde_json::json!({"answer": "done"}).to_string())
    }
}

struct ObservedRepository {
    inner: Arc<dyn GraphDispatchRepository>,
    scanned: mpsc::UnboundedSender<String>,
}

#[async_trait]
impl GraphDispatchRepository for ObservedRepository {
    async fn graph(&self, id: &str, revision: NonZeroU64) -> Result<ExecutionGraph, OneShotError> {
        let graph = self.inner.graph(id, revision).await?;
        // Sending and returning do not yield: a full-capacity scan then reaches
        // the driver's wake wait before the test can release a busy node.
        self.scanned.send(id.into()).expect("observe scan");

        Ok(graph)
    }

    async fn claim(
        &self,
        graph_id: &str,
        revision: NonZeroU64,
        node_id: &str,
        execution_id: &str,
        location: &GraphEnvLocation,
    ) -> Result<GraphAdmission, OneShotError> {
        self.inner
            .claim(graph_id, revision, node_id, execution_id, location)
            .await
    }

    async fn finish(&self, dispatch: &GraphDispatch, body: &str) -> Result<(), OneShotError> {
        self.inner.finish(dispatch, body).await
    }

    async fn fail(&self, record: &GraphExecutionRecord, error: &str) -> Result<(), OneShotError> {
        self.inner.fail(record, error).await
    }
}

/// Delays each settlement until `release`, after reporting it on `settling`.
struct SettlingRepository {
    inner: Arc<dyn GraphDispatchRepository>,
    release: Arc<Notify>,
    settling: mpsc::UnboundedSender<()>,
}

#[async_trait]
impl GraphDispatchRepository for SettlingRepository {
    async fn graph(&self, id: &str, revision: NonZeroU64) -> Result<ExecutionGraph, OneShotError> {
        self.inner.graph(id, revision).await
    }

    async fn claim(
        &self,
        graph_id: &str,
        revision: NonZeroU64,
        node_id: &str,
        execution_id: &str,
        location: &GraphEnvLocation,
    ) -> Result<GraphAdmission, OneShotError> {
        self.inner
            .claim(graph_id, revision, node_id, execution_id, location)
            .await
    }

    async fn finish(&self, dispatch: &GraphDispatch, body: &str) -> Result<(), OneShotError> {
        self.settling.send(()).expect("observe settlement");
        self.release.notified().await;

        self.inner.finish(dispatch, body).await
    }

    async fn fail(&self, record: &GraphExecutionRecord, error: &str) -> Result<(), OneShotError> {
        self.inner.fail(record, error).await
    }
}

struct UnclaimedRepository {
    entered: mpsc::UnboundedSender<()>,
    existing: bool,
    inner: Arc<dyn GraphDispatchRepository>,
    released: watch::Receiver<bool>,
}

#[async_trait]
impl GraphDispatchRepository for UnclaimedRepository {
    async fn graph(&self, id: &str, revision: NonZeroU64) -> Result<ExecutionGraph, OneShotError> {
        self.inner.graph(id, revision).await
    }

    async fn claim(
        &self,
        graph_id: &str,
        revision: NonZeroU64,
        node_id: &str,
        _execution_id: &str,
        _location: &GraphEnvLocation,
    ) -> Result<GraphAdmission, OneShotError> {
        self.entered.send(()).expect("observe claim check");
        let mut released = self.released.clone();
        released
            .wait_for(|released| *released)
            .await
            .expect("release checks");

        Ok(if self.existing {
            GraphAdmission::Existing(GraphExecutionRecord {
                execution: GraphExecutionRef::UtilityRun {
                    run_id: "existing-run".into(),
                },
                graph_id: graph_id.into(),
                graph_revision: revision,
                inputs: Vec::new(),
                node_id: node_id.into(),
            })
        } else {
            GraphAdmission::Blocked
        })
    }

    async fn finish(&self, _dispatch: &GraphDispatch, _body: &str) -> Result<(), OneShotError> {
        Err(OneShotError::new("unclaimed checks cannot finish"))
    }

    async fn fail(&self, _record: &GraphExecutionRecord, _error: &str) -> Result<(), OneShotError> {
        Err(OneShotError::new("unclaimed checks cannot settle"))
    }
}
