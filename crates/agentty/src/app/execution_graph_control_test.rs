//! Withdrawing a node that never started and cancelling one running node
//! through the session API, while the rest of the graph keeps running.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ag_protocol::ProtocolRequestProfile;
use ag_session::{
    CancelGraphNodeRequest, EnvId, ExecutionGraphProgress, ExecutionGraphStatus,
    GraphBlockedReason, GraphCompletionGate, GraphContext, GraphControlRequest, GraphDependency,
    GraphExecutionRef, GraphNodeStatus, GraphWorkspaceAccess, StartExecutionGraphRequest,
    TaskAttemptStatus, WithdrawGraphNodeRequest,
};
use tokio::sync::Semaphore;

use super::{graph, node, reader_app, reader_turn_result, seed_session, wait_result};
use crate::app::App;
use crate::test_support::new_test_app;

#[tokio::test]
async fn withdrawing_a_waiting_node_lets_the_live_driver_complete_the_graph() {
    // Arrange: `second` waits for the user to accept `first`'s output.
    let (mut app, _directory) = reader_app(|| Box::pin(async { Ok(reader_turn_result()) })).await;
    let mut snapshot = graph();
    let mut second = node("second");
    second.dependencies.push(GraphDependency {
        node_id: "first".into(),
        gate: GraphCompletionGate::ResultAccepted {
            output_name: "response".into(),
        },
    });
    snapshot.nodes = vec![node("first"), second];
    let revision = snapshot.revision;
    let service = app.session_service();
    app.drive_session_request(service.start_execution_graph(StartExecutionGraphRequest {
        graph: snapshot,
        provider_call_limits: BTreeMap::from([("calls".into(), 2)]),
    }))
    .await
    .expect("launch");
    app.drive_session_request(wait_result(
        app.services.db().clone(),
        app.services.graph_wake.subscribe(),
        "first",
    ))
    .await;
    assert!(app.services.has_live_graph_driver("graph"));

    // Act
    app.drive_session_request(
        service.withdraw_execution_graph_node(WithdrawGraphNodeRequest {
            action_id: "withdraw-second".into(),
            actor: "user".into(),
            graph: GraphControlRequest {
                graph_id: "graph".into(),
                revision,
            },
            node_id: "second".into(),
        }),
    )
    .await
    .expect("withdraw");
    wait_until_driver_stops(&app).await;

    // Assert: the chat says a reply no longer approves `first`'s output.
    let completed = progress(&app).await;
    assert_eq!(completed.status, ExecutionGraphStatus::Completed);
    assert_eq!(completed.nodes[1].status, GraphNodeStatus::Withdrawn);
    let messages = app
        .services
        .db()
        .sessions()
        .load_session_messages("sess")
        .await
        .expect("messages");
    assert!(
        messages.iter().any(|message| {
            message.content.starts_with("`first` of `")
                && message.content.contains("` no longer awaits your approval")
        }),
        "{messages:?}"
    );
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn focused_review_graphs_refuse_node_withdrawal_and_cancellation() {
    // Arrange: only its review workflow drives a focused-review graph.
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let mut review = graph();
    let mut fragment = node("fragment");
    fragment.execution.context = GraphContext::Fresh;
    fragment.execution.response_profile = ProtocolRequestProfile::FocusedReview;
    fragment.execution.workspace_access = GraphWorkspaceAccess::BackgroundRead;
    fragment.outputs[0].schema = ProtocolRequestProfile::FocusedReview;
    review.nodes = vec![fragment];
    app.services
        .db()
        .graphs()
        .save_graph(&review, None)
        .await
        .expect("save review graph");
    let control = GraphControlRequest {
        graph_id: "graph".into(),
        revision: review.revision,
    };

    // Act
    let withdrawn = app
        .withdraw_api_execution_graph_node(WithdrawGraphNodeRequest {
            action_id: "withdraw-fragment".into(),
            actor: "user".into(),
            graph: control.clone(),
            node_id: "fragment".into(),
        })
        .await;
    let cancelled = app
        .cancel_api_execution_graph_node(CancelGraphNodeRequest {
            execution: GraphExecutionRef::UtilityRun {
                run_id: "run".into(),
            },
            graph: control,
            node_id: "fragment".into(),
        })
        .await;

    // Assert
    for refused in [withdrawn, cancelled] {
        assert!(
            refused
                .expect_err("focused review")
                .to_string()
                .contains("Focused-review graphs follow their review")
        );
    }
    assert_eq!(
        progress(&app).await.nodes[0].status,
        GraphNodeStatus::Pending
    );
}

#[tokio::test]
async fn a_cancellation_already_flagged_while_the_node_runs_changes_nothing() {
    // Arrange: the reader's turn runs until it is interrupted, and its
    // operation already carries a cancel flag, as a redelivered request
    // finds it.
    let started = Arc::new(Semaphore::new(0));
    let turn_started = started.clone();
    let (mut app, _directory) = reader_app(move || {
        turn_started.add_permits(1);
        Box::pin(std::future::pending())
    })
    .await;
    let snapshot = graph();
    let control = GraphControlRequest {
        graph_id: "graph".into(),
        revision: snapshot.revision,
    };
    let service = app.session_service();
    app.drive_session_request(service.start_execution_graph(StartExecutionGraphRequest {
        graph: snapshot,
        provider_call_limits: BTreeMap::from([("calls".into(), 1)]),
    }))
    .await
    .expect("launch");
    app.drive_session_request(started.acquire())
        .await
        .expect("the reader runs")
        .forget();
    let read = progress(&app).await.nodes.remove(0);
    let request = CancelGraphNodeRequest {
        execution: read.executions[0].clone(),
        graph: control.clone(),
        node_id: read.node_id.clone(),
    };
    let flagged = app
        .services
        .db()
        .graphs()
        .cancel_node(&request)
        .await
        .expect("flag")
        .expect("first flag");

    // Act
    let repeated = app
        .drive_session_request(service.cancel_execution_graph_node(request))
        .await;
    let still_running = progress(&app).await.nodes[0].status;
    app.sessions.cancel_agent_task_attempt(&flagged);
    wait_until_canceled(&mut app, &format!("task-{}", read.node_id)).await;

    // Assert
    assert_eq!(repeated, Ok(()));
    assert_eq!(still_running, GraphNodeStatus::Running);
    app.drive_session_request(service.cancel_execution_graph(control))
        .await
        .expect("stop the driver");
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn cancelling_a_running_writer_ends_it_and_releases_the_worktree() {
    // Arrange: the writer's turn runs on the session worker until it is
    // canceled.
    let started = Arc::new(Semaphore::new(0));
    let turn_started = started.clone();
    let (mut app, _directory) = reader_app(move || {
        turn_started.add_permits(1);
        Box::pin(std::future::pending())
    })
    .await;
    let mut snapshot = graph();
    let mut writer = node("write");
    writer.definition.read_only = false;
    writer.execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    snapshot.nodes = vec![writer];
    let control = GraphControlRequest {
        graph_id: "graph".into(),
        revision: snapshot.revision,
    };
    let service = app.session_service();
    app.drive_session_request(service.start_execution_graph(StartExecutionGraphRequest {
        graph: snapshot,
        provider_call_limits: BTreeMap::from([("calls".into(), 1)]),
    }))
    .await
    .expect("launch");
    app.drive_session_request(started.acquire())
        .await
        .expect("the writer runs")
        .forget();
    let write = progress(&app).await.nodes.remove(0);
    let workspace = app
        .services
        .graph_resources
        .environment(&EnvId::SessionWorktree("sess".into()));
    let held = workspace.try_write().is_err();

    // Act
    app.drive_session_request(service.cancel_execution_graph_node(CancelGraphNodeRequest {
        execution: write.executions[0].clone(),
        graph: control.clone(),
        node_id: "write".into(),
    }))
    .await
    .expect("cancel writer");
    wait_until_canceled(&mut app, "task-write").await;

    // Assert
    assert!(held, "the running writer holds the session worktree");
    assert_eq!(
        progress(&app).await.nodes[0].status,
        GraphNodeStatus::Cancelled
    );
    let services = app.services.clone();
    app.drive_session_request(tokio::time::timeout(Duration::from_secs(5), async {
        while services.try_environment_write("sess").is_err() {
            tokio::task::yield_now().await;
        }
    }))
    .await
    .expect("the canceled writer releases the session worktree");
    app.drive_session_request(service.cancel_execution_graph(control))
        .await
        .expect("stop the driver");
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn cancelling_one_running_reader_keeps_its_sibling_and_blocks_its_dependent() {
    // Arrange: both readers stay in their turns until released one at a
    // time; `third` waits for `first` to succeed.
    let (started, release) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
    let (mut app, _directory) = held_readers_app(&started, &release).await;
    let mut snapshot = graph();
    let mut third = node("third");
    third.dependencies.push(GraphDependency {
        node_id: "first".into(),
        gate: GraphCompletionGate::ExecutionSucceeded,
    });
    snapshot.nodes = vec![node("first"), node("second"), third];
    let control = GraphControlRequest {
        graph_id: "graph".into(),
        revision: snapshot.revision,
    };
    let service = app.session_service();
    app.drive_session_request(service.start_execution_graph(StartExecutionGraphRequest {
        graph: snapshot,
        provider_call_limits: BTreeMap::from([("calls".into(), 3)]),
    }))
    .await
    .expect("launch");
    app.drive_session_request(started.acquire_many(2))
        .await
        .expect("both readers started")
        .forget();
    let first = progress(&app).await.nodes.remove(0);

    // Act
    let request = CancelGraphNodeRequest {
        execution: first.executions[0].clone(),
        graph: control.clone(),
        node_id: "first".into(),
    };
    app.drive_session_request(service.cancel_execution_graph_node(request))
        .await
        .expect("cancel node");
    wait_until_canceled(&mut app, "task-first").await;
    let while_sibling_runs = progress(&app).await;
    release.add_permits(1);
    app.drive_session_request(wait_result(
        app.services.db().clone(),
        app.services.graph_wake.subscribe(),
        "second",
    ))
    .await;
    let services = app.services.clone();
    app.drive_session_request(tokio::time::timeout(Duration::from_secs(5), async {
        while services.try_environment_write("sess").is_err() {
            tokio::task::yield_now().await;
        }
    }))
    .await
    .expect("settled nodes release their Env leases");

    // Assert
    assert_eq!(
        while_sibling_runs.nodes[0].status,
        GraphNodeStatus::Cancelled
    );
    assert_eq!(while_sibling_runs.nodes[1].status, GraphNodeStatus::Running);
    let settled = progress(&app).await;
    assert_eq!(settled.status, ExecutionGraphStatus::Failed);
    assert_eq!(settled.nodes[1].status, GraphNodeStatus::Succeeded);
    assert_eq!(settled.nodes[2].status, GraphNodeStatus::Pending);
    assert!(
        settled.nodes[2]
            .blocked
            .contains(&GraphBlockedReason::Dependency {
                gate: GraphCompletionGate::ExecutionSucceeded,
                node_id: "first".into(),
            })
    );
    app.drive_session_request(service.cancel_execution_graph(control))
        .await
        .expect("stop the driver");
    app.services.wait_for_cleanup_tasks(None).await;
}

/// Builds an app whose graph reader turns each add a permit to `started`,
/// then stay in their turn until they take one from `release`.
async fn held_readers_app(
    started: &Arc<Semaphore>,
    release: &Arc<Semaphore>,
) -> (App, tempfile::TempDir) {
    let (started, release) = (started.clone(), release.clone());

    reader_app(move || {
        let (started, release) = (started.clone(), release.clone());
        Box::pin(async move {
            started.add_permits(1);
            release.acquire().await.expect("release").forget();

            Ok(reader_turn_result())
        })
    })
    .await
}

/// Reads the live progress of the fixture's `graph`.
async fn progress(app: &App) -> ExecutionGraphProgress {
    app.services
        .execution_graph_progress("graph")
        .await
        .expect("progress")
        .expect("graph")
}

/// Waits, while driving the foreground, until the first attempt of task
/// `task_id` settles as canceled.
async fn wait_until_canceled(app: &mut App, task_id: &str) {
    let db = app.services.db().clone();
    app.drive_session_request(tokio::time::timeout(Duration::from_secs(5), async {
        while db
            .tasks()
            .load_task(task_id)
            .await
            .expect("task")
            .expect("present")
            .attempts[0]
            .status
            != TaskAttemptStatus::Canceled
        {
            tokio::task::yield_now().await;
        }
    }))
    .await
    .expect("the node's execution ends as canceled");
}

/// Waits until the graph's driver no longer dispatches.
async fn wait_until_driver_stops(app: &App) {
    let drivers = app.services.graph_drivers.clone();
    tokio::time::timeout(Duration::from_secs(5), async {
        while drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get("graph")
            .is_some_and(super::super::GraphDriver::is_live)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the driver completes the graph");
}
