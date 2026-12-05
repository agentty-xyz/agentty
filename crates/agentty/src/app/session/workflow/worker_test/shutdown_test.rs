//! Session worker shutdown tests covering active turns, paused queues, and
//! queued message traces.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use ag_contracts::{AgentError, MockAgentChannel};
use ag_telemetry::{KeyValue, QueuedTrace};
use ag_worker::WorkerHost as _;
use opentelemetry::global;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use tokio::sync::{Notify, mpsc, oneshot};

use super::super::{
    ScheduledSessionCommand, SessionCommand, SessionWorkerHandle, SessionWorkerHost,
};
use super::support::{
    auto_commit_run_client, insert_in_progress_test_session, queue_test_context, queued_message,
    queued_review_request_command, resume_command, test_graph_resources,
};
use crate::app::AppEvent;
use crate::app::service::WorkHold;
use crate::domain::session::Status;
use crate::infra::db::AppRepositories;
use crate::test_support::telemetry::TRACER_PROVIDER_LOCK;

#[tokio::test]
async fn app_cleanup_waits_for_active_turn_and_cancels_paused_queue_traces() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let (app, _app_directory) = crate::test_support::new_test_app().await;
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let channel = interrupted_channel(Arc::clone(&started), Arc::clone(&release));
    let (context, db, queue, _directory) =
        queue_test_context(channel, VecDeque::new(), Status::InProgress).await;
    let command = resume_command("shutdown-active-operation");
    db.operations()
        .insert_session_operation(command.operation_id(), "sess1", command.kind())
        .await
        .expect("active operation");
    let message_traces = Arc::new(Mutex::new(HashMap::from([(
        (context.session_id.clone(), 1),
        QueuedTrace::new("shutdown.queued.message", Vec::new()),
    )])));
    let worker = SessionWorkerHandle::spawn(
        SessionWorkerHost {
            graph_resources: test_graph_resources(),
            graph_wake: tokio::sync::watch::channel(0).0,
            context,
            message_traces: Arc::clone(&message_traces),
            run_client: auto_commit_run_client(),
            steerable_turn: Arc::default(),
            steering_deliveries: Arc::default(),
            work_hold: WorkHold::default(),
        },
        Arc::default(),
    );
    app.services.track_session_worker("sess1", worker.task());
    assert!(
        worker
            .submit(ScheduledSessionCommand::immediate(command))
            .is_ok()
    );
    started.notified().await;
    queue
        .lock()
        .expect("queue")
        .push_back(queued_message(1, "waiting prompt"));
    let queued_command = resume_command("shutdown-queued-operation");
    db.operations()
        .insert_session_operation(
            queued_command.operation_id(),
            "sess1",
            queued_command.kind(),
        )
        .await
        .expect("queued operation");
    assert!(
        worker
            .submit(ScheduledSessionCommand::queued(queued_command, 2))
            .is_ok()
    );

    // Act
    let mut cleanup = Box::pin(app.services.wait_for_cleanup_tasks(None));
    let cleaned_up = tokio::select! {
        () = &mut cleanup => true,
        () = tokio::task::yield_now() => false,
    };
    assert!(!cleaned_up, "cleanup returned before the active turn");
    release.notify_one();
    cleanup.await;

    // Assert
    assert!(worker.task().is_finished());
    assert!(message_traces.lock().expect("traces").is_empty());
    let spans = exporter.get_finished_spans().expect("spans");
    for operation_id in ["shutdown-active-operation", "shutdown-queued-operation"] {
        let span = spans
            .iter()
            .find(|span| {
                span.name == "session.turn"
                    && span
                        .attributes
                        .contains(&KeyValue::new("agentty.operation.id", operation_id))
            })
            .expect("settled operation root");
        assert!(
            span.attributes
                .contains(&KeyValue::new("agentty.outcome", "canceled"))
        );
    }
    let canceled = KeyValue::new("agentty.outcome", "canceled");
    assert!(spans.iter().any(|span| {
        span.name == "shutdown.queued.message" && span.attributes.contains(&canceled)
    }));
    assert!(
        db.operations()
            .load_unfinished_session_operations()
            .await
            .expect("operations")
            .is_empty()
    );
}

#[tokio::test]
async fn forcing_a_paused_worker_releases_its_shared_message_traces() {
    // Arrange
    let (context, _db, _queue, _directory) = queue_test_context(
        MockAgentChannel::new(),
        VecDeque::from([queued_message(1, "paused")]),
        Status::Question,
    )
    .await;
    let key = (context.session_id.clone(), 1);
    let message_traces = Arc::new(Mutex::new(HashMap::from([
        (
            key.clone(),
            QueuedTrace::new("test.forced.paused", Vec::new()),
        ),
        (
            ("other".into(), 2),
            QueuedTrace::new("test.other.paused", Vec::new()),
        ),
    ])));
    let worker = SessionWorkerHandle::spawn(
        SessionWorkerHost {
            graph_resources: test_graph_resources(),
            graph_wake: tokio::sync::watch::channel(0).0,
            context,
            message_traces: Arc::clone(&message_traces),
            run_client: auto_commit_run_client(),
            steerable_turn: Arc::default(),
            steering_deliveries: Arc::default(),
            work_hold: WorkHold::default(),
        },
        Arc::default(),
    );

    // Act
    worker.task().force_shutdown().await;

    // Assert
    let traces = message_traces.lock().expect("traces");
    assert!(!traces.contains_key(&key));
    assert_eq!(traces.len(), 1);
}

#[tokio::test]
async fn shutdown_releases_only_the_stopped_sessions_queued_traces() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let mut channel = MockAgentChannel::new();
    channel
        .expect_shutdown_session()
        .once()
        .returning(|_| Box::pin(async { Ok(()) }));
    let (context, _db, _queue, _directory) =
        queue_test_context(channel, VecDeque::new(), Status::Question).await;
    let stopped_key = (context.session_id.clone(), 1);
    let other_key = ("other-session".into(), 2);
    let message_traces = Arc::new(Mutex::new(HashMap::from([
        (
            stopped_key.clone(),
            QueuedTrace::new("test.stopped.turn", Vec::new()),
        ),
        (
            other_key.clone(),
            QueuedTrace::new("test.other.turn", Vec::new()),
        ),
    ])));
    let host = SessionWorkerHost {
        graph_resources: test_graph_resources(),
        graph_wake: tokio::sync::watch::channel(0).0,
        context,
        message_traces: Arc::clone(&message_traces),
        run_client: auto_commit_run_client(),
        steerable_turn: Arc::default(),
        steering_deliveries: Arc::default(),
        work_hold: WorkHold::default(),
    };

    // Act
    host.shutdown().await;

    // Assert
    let traces = message_traces.lock().expect("message traces");
    assert!(!traces.contains_key(&stopped_key));
    assert!(traces.contains_key(&other_key));
    let spans = exporter.get_finished_spans().expect("spans");
    let stopped = spans
        .iter()
        .find(|span| span.name == "test.stopped.turn")
        .expect("canceled queued trace");
    assert!(
        stopped
            .attributes
            .contains(&KeyValue::new("agentty.outcome", "canceled"))
    );
    assert!(!spans.iter().any(|span| span.name == "test.other.turn"));
}

#[tokio::test]
async fn worker_tracked_after_work_stopped_shuts_down_at_once() {
    // Arrange
    let (app, _app_directory) = crate::test_support::new_test_app().await;
    let mut channel = MockAgentChannel::new();
    channel
        .expect_shutdown_session()
        .returning(|_| Box::pin(async { Ok(()) }));
    let (context, _db, _queue, _directory) =
        queue_test_context(channel, VecDeque::new(), Status::Review).await;
    let worker = SessionWorkerHandle::spawn(
        SessionWorkerHost {
            graph_resources: test_graph_resources(),
            graph_wake: tokio::sync::watch::channel(0).0,
            context,
            message_traces: Arc::default(),
            run_client: auto_commit_run_client(),
            steerable_turn: Arc::default(),
            steering_deliveries: Arc::default(),
            work_hold: WorkHold::default(),
        },
        Arc::default(),
    );
    app.services.stop_accepting_work();

    // Act
    app.services.track_session_worker("sess1", worker.task());
    let finished = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !worker.task().is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await;

    // Assert
    assert!(finished.is_ok(), "the late worker kept running");
}

#[tokio::test]
async fn closed_worker_settles_paused_operations_and_notifies_callers() {
    for tracking_failure in [false, true] {
        // Arrange
        let mut channel = MockAgentChannel::new();
        channel
            .expect_shutdown_session()
            .once()
            .returning(|_| Box::pin(async { Ok(()) }));
        let (mut context, _db, queue, _directory) = queue_test_context(
            channel,
            VecDeque::from([queued_message(3, "waiting prompt")]),
            Status::Question,
        )
        .await;
        let (db, pool) = AppRepositories::in_memory_with_pool()
            .await
            .expect("database");
        insert_in_progress_test_session(&db).await;
        context.db = db.clone();
        for (id, kind) in [
            ("op-review-request", "create_review_request"),
            ("op-rebase", "rebase"),
        ] {
            db.operations()
                .insert_session_operation(id, "sess1", kind)
                .await
                .expect("accepted operation");
        }
        if tracking_failure {
            sqlx::query(
                "CREATE TRIGGER reject_cancel BEFORE UPDATE OF status ON session_operation WHEN \
                 NEW.status = 'canceled' BEGIN SELECT RAISE(ABORT, 'tracking unavailable'); END",
            )
            .execute(&pool)
            .await
            .expect("inject tracking failure");
        }
        let (response_tx, response_rx) = oneshot::channel();
        let mut review = queued_review_request_command(context.folder.clone());
        if let SessionCommand::CreateReviewRequest { response, .. } = &mut review {
            *response = Some(Arc::new(Mutex::new(Some(response_tx))));
        }
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        context.app_event_tx = event_tx;
        let host = SessionWorkerHost {
            graph_resources: test_graph_resources(),
            graph_wake: tokio::sync::watch::channel(0).0,
            message_traces: Arc::default(),
            context,
            run_client: auto_commit_run_client(),
            steerable_turn: Arc::default(),
            steering_deliveries: Arc::default(),
            work_hold: WorkHold::default(),
        };
        let (sender, receiver) = mpsc::unbounded_channel();
        assert!(
            sender
                .send(ScheduledSessionCommand::queued(review, 1))
                .is_ok()
        );
        assert!(
            sender
                .send(ScheduledSessionCommand::queued(
                    SessionCommand::Rebase {
                        operation_id: "op-rebase".into(),
                        base_branch: "main".into()
                    },
                    2
                ))
                .is_ok()
        );
        drop(sender);

        // Act
        ag_worker::run(host, Arc::new(Notify::new()), receiver).await;
        let response = response_rx.await.expect("caller notified");
        let operations = db
            .operations()
            .load_unfinished_session_operations()
            .await
            .expect("operation records");
        let events: Vec<_> = std::iter::from_fn(|| event_rx.try_recv().ok()).collect();

        // Assert
        assert!(response.is_err());
        assert_eq!(operations.len(), if tracking_failure { 2 } else { 0 });
        assert!(queue.lock().expect("queue").is_empty());
        assert!(matches!(
            events.as_slice(),
            [
                AppEvent::BranchPublishActionResolved { .. },
                AppEvent::SessionQueuedSyncResolved { .. },
                AppEvent::SessionUpdated { .. }
            ]
        ));
    }
}

fn interrupted_channel(started: Arc<Notify>, release: Arc<Notify>) -> MockAgentChannel {
    let mut channel = MockAgentChannel::new();
    channel.expect_run_turn().once().returning(move |_, _, _| {
        let started = Arc::clone(&started);
        let release = Arc::clone(&release);
        Box::pin(async move {
            started.notify_one();
            release.notified().await;
            Err(AgentError::InterruptedByUser("exit".into()))
        })
    });
    channel
        .expect_shutdown_session()
        .times(1..)
        .returning(|_| Box::pin(async { Ok(()) }));

    channel
}
