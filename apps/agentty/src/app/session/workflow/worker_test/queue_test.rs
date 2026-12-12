//! Queued message scheduling, clearing, and turn telemetry tests for the
//! session worker.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use ag_contracts::{
    ActivityEvent, ActivityKind, ActivityStatus, AgentError, AgentRequestKind, MockAgentChannel,
    OneShotError, TurnEvent, TurnResult,
};
use ag_forge as forge;
use ag_git::{DiffStats, MockGitClient};
use ag_protocol::AgentResponse;
use ag_telemetry::{KeyValue, Span, TraceContextExt as _};
use ag_worker::{MockRunClient, RunClient, SessionRunClient, WorkerHost as _};
use opentelemetry::global;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use tempfile::{TempDir, tempdir};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::super::{
    ScheduledSessionCommand, ScheduledSessionWork, SessionCommand, SessionWorkerContext,
    SessionWorkerHost, SessionWorkerService, TurnMetadata,
};
use super::support::{
    apply_worker_turn_result, auto_commit_run_client, empty_transcript,
    preparation_test_worker_context, queue_helper_context, queue_saved_draft_prompt,
    queue_test_context, queued_message, resume_command, successful_turn_result,
    test_graph_resources,
};
use crate::analytics::{TurnOutcome, TurnSelection};
use crate::app::AppEvent;
use crate::app::cargo_cache::CargoCacheWarmer;
use crate::app::graph_activity::GraphActivityRegistry;
use crate::app::service::test_support::accepting_session_commands;
use crate::app::service::{HarnessModels, WorkHold};
use crate::app::session::SessionError;
use crate::app::session::workflow::steering::SteeringDeliveries;
use crate::domain::agent::{AgentKind, AgentModel, AgentSelection};
use crate::domain::session::{QueuedMessage, Status};
use crate::domain::turn_prompt::TurnPrompt;
use crate::infra::db::AppRepositories;
use crate::infra::fs;
use crate::test_support::telemetry::TRACER_PROVIDER_LOCK;

#[tokio::test]
async fn abandoned_foreground_gate_releases_its_writer_before_waking_graph_drivers() {
    // Arrange
    let context = queue_helper_context(Arc::default()).await;
    let resources = test_graph_resources();
    let environment = resources.environment(&ag_session::EnvId::SessionWorktree(
        context.session_id.clone(),
    ));
    let (wake, mut awakened) = watch::channel(0);
    let host = SessionWorkerHost {
        context,
        graph_resources: resources,
        graph_wake: wake,
        message_traces: Arc::default(),
        run_client: auto_commit_run_client(),
        steerable_turn: Arc::default(),
        steering_deliveries: Arc::default(),
        work_hold: WorkHold::default(),
    };
    let (ready, ready_rx) = oneshot::channel();
    let mut command = ScheduledSessionCommand::immediate(resume_command("not-persisted"));
    command.ready_rx = Some(ready_rx);
    let work = host.execute(ScheduledSessionWork::Command(command));
    tokio::pin!(work);
    let waiting = tokio::select! {
        biased;
        () = &mut work => false,
        () = std::future::ready(()) => true,
    };
    assert!(waiting);
    assert!(environment.try_read().is_err());

    // Act
    drop(ready);
    work.await;
    awakened
        .changed()
        .await
        .expect("failed gate wakes waiting graphs");

    // Assert
    assert!(
        environment.try_write().is_ok(),
        "writer releases before notification"
    );
    assert!(!awakened.has_changed().expect("one release notification"));
}

#[tokio::test]
async fn queued_prompts_wait_while_a_restart_holds_new_work() {
    // Arrange
    let (app, _base_dir) = crate::test_support::new_git_test_app().await;
    let queue = Arc::new(Mutex::new(VecDeque::from([queued_message(1, "Later")])));
    let host = SessionWorkerHost {
        context: queue_helper_context(Arc::clone(&queue)).await,
        graph_resources: test_graph_resources(),
        graph_wake: watch::channel(0).0,
        message_traces: Arc::default(),
        run_client: auto_commit_run_client(),
        steerable_turn: Arc::default(),
        steering_deliveries: Arc::default(),
        work_hold: app.services.work_hold(),
    };
    app.services.hold_new_work();

    // Act
    let held_order = ag_worker::WorkQueue::message_order(&host);
    let held_message = ag_worker::WorkQueue::pop_message(&host);
    app.services.release_new_work();
    let released_order = ag_worker::WorkQueue::message_order(&host);
    let released_message = ag_worker::WorkQueue::pop_message(&host);

    // Assert
    assert_eq!(held_order, None);
    assert!(held_message.is_none());
    assert_eq!(released_order, Some(1));
    assert!(released_message.is_some());
    assert!(queue.lock().expect("queue").is_empty());
}

#[tokio::test]
/// Verifies that the scheduler clears every queued prompt once the
/// running queued turn returns `StoppedByUser`, matching the `Ctrl+C`
/// expectation that cancellation drops pending follow-ups together with
/// the active turn.
async fn test_process_queued_message_clears_queue_when_user_stops_running_turn() {
    // Arrange
    let mut mock_channel = MockAgentChannel::new();
    mock_channel
        .expect_run_turn()
        .times(1)
        .returning(|_, _, _| {
            Box::pin(async {
                Err(AgentError::InterruptedByUser(
                    "[Stopped] Session interrupted by user.".to_string(),
                ))
            })
        });
    mock_channel
        .expect_shutdown_session()
        .returning(|_| Box::pin(async { Ok(()) }));
    let queued = VecDeque::from([
        queued_message(0, "queued first"),
        queued_message(1, "queued second"),
    ]);
    let (context, _db, queue_handle, _base_dir) =
        queue_test_context(mock_channel, queued, Status::InProgress).await;

    // Act
    let run_client = auto_commit_run_client();
    let message = context
        .pop_queued_message()
        .expect("queued message should be available");
    let turn_result =
        SessionWorkerService::process_queued_message(&context, &run_client, message, false).await;
    SessionWorkerService::clear_queued_messages_after_stop(&context, turn_result.as_ref()).await;

    // Assert — first prompt was dispatched, the stopped result propagated,
    // and the remaining queued prompt was cleared.
    assert!(matches!(
        turn_result,
        Some(Err(SessionError::StoppedByUser(_)))
    ));
    let queue = queue_handle.lock().expect("queue lock");
    assert!(queue.is_empty(), "queue should be cleared on Ctrl+C");
}

#[tokio::test]
/// Verifies completed turns leave auto-push idle while queued follow-up
/// messages are waiting to run.
async fn test_apply_turn_result_skips_background_push_while_messages_are_queued() {
    // Arrange
    let base_dir = tempdir().expect("failed to create temp dir");
    let db = AppRepositories::in_memory().await.expect("db should open");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to upsert project");
    db.sessions()
        .insert_session(
            "sess1",
            "gemini-3.8-flash",
            "main",
            "InProgress",
            project_id,
        )
        .await
        .expect("failed to insert session");
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
    let session_agent = AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash);
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_is_worktree_clean()
        .times(1)
        .returning(|_| Box::pin(async { Ok(true) }));
    mock_git_client.expect_push_session_branch().never();
    let context = SessionWorkerContext {
        sync_mcp: super::super::SessionSyncMcp::default(),
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        graph_activity: GraphActivityRegistry::default(),
        orchestration: crate::app::orchestrator_brief::TurnOrchestration::unorchestrated(),
        delegation: ag_contracts::Delegation::Off,
        harness_models: HarnessModels::default(),
        branch_operation_lock: Arc::new(tokio::sync::Mutex::new(())),
        cancel_token: Arc::new(Mutex::new(CancellationToken::new())),
        cargo_cache: CargoCacheWarmer::default(),
        session_commands: accepting_session_commands(),
        session_run: SessionRunClient::from_channel(
            "sess1".to_string(),
            Arc::new(MockAgentChannel::new()),
        ),
        child_pid: Arc::new(Mutex::new(None)),
        clock: Arc::new(crate::infra::clock::RealClock),
        db: db.clone(),
        agentty_root: base_dir.path().to_path_buf(),
        folder: base_dir.path().join("sess1"),
        fs_client: Arc::new(fs::MockFsClient::new()),
        git_client: Arc::new(mock_git_client),
        transcript: empty_transcript(),
        queued_messages: Arc::new(Mutex::new(VecDeque::from([queued_message(
            0,
            "queued follow-up",
        )]))),
        queued_message_save_lock: Arc::default(),
        review_request_client: Arc::new(forge::MockReviewRequestClient::new()),

        session_update_versions: Arc::default(),
        session_id: "sess1".into(),
        session_agent: AgentSelection::new(
            crate::domain::agent::AgentKind::Antigravity,
            AgentModel::Gemini38Flash,
        ),
        status: Arc::new(Mutex::new(Status::InProgress)),
    };
    let turn_result = Ok(TurnResult {
        assistant_message: AgentResponse {
            graph_directives: Vec::new(),
            notes: Vec::new(),
            answer: "Implemented the change.".to_string(),
            questions: Vec::new(),
            review_comment_outcomes: Vec::new(),
        },
        context_reset: false,
        harness_report: None,
        provider_conversation_id: None,
        usage: ag_contracts::TurnUsage::default(),
    });

    // Act
    let turn_metadata = TurnMetadata {
        published_upstream_ref: Some("origin/wt/session-id".to_string()),
        reads_only: false,
        generated_turn: None,
        is_user_message: false,
        forwards_prompt: false,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent,
    };
    let status = apply_worker_turn_result(&context, turn_metadata, turn_result)
        .await
        .expect("turn result should succeed");
    let mut emitted_sync_event = false;
    while let Ok(event) = app_event_rx.try_recv() {
        if matches!(event, AppEvent::PublishedBranchSyncUpdated { .. }) {
            emitted_sync_event = true;
        }
    }

    // Assert
    assert_eq!(status, Status::Review);
    assert!(
        !emitted_sync_event,
        "queued follow-up messages should suppress post-turn auto-push events"
    );
}

#[tokio::test]
async fn test_pop_queued_message_returns_messages_in_submission_order() {
    // Arrange
    let queue = Arc::new(Mutex::new(VecDeque::from([
        queued_message(0, "first"),
        queued_message(1, "second"),
    ])));
    let context = queue_helper_context(Arc::clone(&queue)).await;

    // Act
    let first_pop = context.pop_queued_message();
    let second_pop = context.pop_queued_message();
    let empty_pop = context.pop_queued_message();

    // Assert
    assert_eq!(first_pop.expect("first prompt").transcript_text(), "first");
    assert_eq!(
        second_pop.expect("second prompt").transcript_text(),
        "second"
    );
    assert!(empty_pop.is_none());
    assert!(queue.lock().expect("queue lock").is_empty());
}

#[tokio::test]
async fn test_clear_queued_messages_drops_all_pending_prompts() {
    // Arrange
    let queue = Arc::new(Mutex::new(VecDeque::from([
        queued_message(0, "alpha"),
        queued_message(1, "beta"),
    ])));
    let context = queue_helper_context(Arc::clone(&queue)).await;

    // Act
    context.clear_queued_messages().await;

    // Assert
    assert!(queue.lock().expect("queue lock").is_empty());
}

#[tokio::test]
async fn test_clear_queued_messages_updates_shared_queue_state() {
    // Arrange
    let queue = Arc::new(Mutex::new(VecDeque::from([queued_message(
        0,
        "queued reply",
    )])));
    let context = queue_helper_context(Arc::clone(&queue)).await;

    // Act
    let has_queued_before_clear = !queue.lock().expect("queue lock").is_empty();
    context.clear_queued_messages().await;
    let has_queued_after_clear = !queue.lock().expect("queue lock").is_empty();

    // Assert
    assert!(has_queued_before_clear);
    assert!(!has_queued_after_clear);
}

#[tokio::test]
async fn test_repeat_staged_start_preserves_queued_first_prompt_acceptance() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let (draft_id, mut receiver) = queue_saved_draft_prompt(&mut app).await;
    let original = app
        .services
        .db()
        .sessions()
        .load_session_preparation(&draft_id)
        .await
        .expect("load")
        .expect("preparation");

    // Act: repeat the public start action and the direct retry while
    // the first command remains queued and the session remains Draft.
    let repeated_start = app.start_staged_session(&draft_id).await;
    let repeated_retry = app
        .retry_workspace_preparation(&draft_id, "session.create")
        .await;
    let after_retry = app
        .services
        .db()
        .sessions()
        .load_session_preparation(&draft_id)
        .await
        .expect("load")
        .expect("preparation");

    // Assert
    assert!(repeated_start.is_err());
    assert!(
        repeated_retry
            .expect_err("queued retry")
            .to_string()
            .contains("already queued")
    );
    assert_eq!(
        original.state,
        crate::infra::db::SessionPreparationState::Ready
    );
    assert!(original.prompt.is_some());
    assert_eq!(after_retry.state, original.state);
    assert_eq!(after_retry.prompt, original.prompt);
    assert_eq!(after_retry.error, original.error);
    assert!(!app.sessions.can_start_staged_session(&draft_id));

    // Act: the original worker can still atomically accept its saved
    // prompt after both rejected repeats.
    let mut command = receiver.try_recv().expect("original command");
    command
        .ready_rx
        .take()
        .expect("gate")
        .await
        .expect("released");
    let context = preparation_test_worker_context(&app, &draft_id);
    let accepted = SessionWorkerService::begin_preparation_prompt(
        &context,
        command.command.operation_id(),
        "saved draft prompt",
    )
    .await
    .expect("accept original");
    let after_acceptance = app
        .services
        .db()
        .sessions()
        .load_session_preparation(&draft_id)
        .await
        .expect("load")
        .expect("preparation");

    // Assert
    assert!(accepted);
    assert!(after_acceptance.prompt.is_none());
    assert!(
        receiver.try_recv().is_err(),
        "only the original turn was queued"
    );
    assert_eq!(
        app.services
            .db()
            .sessions()
            .load_session_messages(&draft_id)
            .await
            .expect("messages")
            .len(),
        1
    );
}

#[tokio::test]
async fn test_next_scheduled_work_pauses_queued_work_for_question() {
    // Arrange
    let queued = VecDeque::from([queued_message(1, "queued reply")]);
    let (context, _db, queue_handle, _base_dir) =
        queue_test_context(MockAgentChannel::new(), queued, Status::Question).await;
    let mut pending_commands = VecDeque::from([ScheduledSessionCommand::queued(
        SessionCommand::Rebase {
            base_branch: "main".to_string(),
            operation_id: "queued-rebase".to_string(),
        },
        0,
    )]);
    let mut review_command = resume_command("queued-review-comments");
    if let SessionCommand::Run { turn_metadata, .. } = &mut review_command {
        turn_metadata.review_comment_thread_ids = vec!["thread-42".to_string()];
    }
    pending_commands.push_back(ScheduledSessionCommand::queued(review_command, 2));

    // Act
    let paused_work = ag_worker::next_work(&context, &mut pending_commands);
    pending_commands.push_back(ScheduledSessionCommand::queued(
        resume_command("question-answer"),
        3,
    ));
    let answer_work = ag_worker::next_work(&context, &mut pending_commands);

    // Assert
    assert!(paused_work.is_none());
    assert!(matches!(
        answer_work,
        Some(ScheduledSessionWork::Command(command))
            if command.queued_order == Some(3)
                && matches!(
                    &command.command,
                    SessionCommand::Run { operation_id, .. }
                        if operation_id == "question-answer"
                )
    ));
    assert_eq!(pending_commands.len(), 2);
    assert_eq!(queue_handle.lock().expect("queue lock").len(), 1);

    // Act: answering clarification resumes the original submission order.
    *context.status.lock().expect("status lock") = Status::Review;
    let sync = ag_worker::next_work(&context, &mut pending_commands);
    let chat = ag_worker::next_work(&context, &mut pending_commands);
    let review = ag_worker::next_work(&context, &mut pending_commands);

    // Assert
    assert!(
        matches!(sync, Some(ScheduledSessionWork::Command(command)) if command.queued_order == Some(0))
    );
    assert!(
        matches!(chat, Some(ScheduledSessionWork::Message(message)) if message.transcript_text() == "queued reply")
    );
    assert!(
        matches!(review, Some(ScheduledSessionWork::Command(command)) if command.queued_order == Some(2))
    );
}

/// Prompts restored after a restart stay queued while other work for the
/// session runs, and run in their order once the user's next message
/// releases them.
#[tokio::test]
async fn test_restored_prompts_wait_for_release_while_other_work_runs() {
    // Arrange
    let queued = VecDeque::from([
        QueuedMessage::restored(0, TurnPrompt::from_text("restored".to_string())),
        QueuedMessage::restored(1, TurnPrompt::from_text("also restored".to_string())),
    ]);
    let (context, _db, queue_handle, _base_dir) =
        queue_test_context(MockAgentChannel::new(), queued, Status::Review).await;
    let mut commands = VecDeque::from([
        ScheduledSessionCommand::queued(
            SessionCommand::Rebase {
                base_branch: "main".to_string(),
                operation_id: "queued-rebase".to_string(),
            },
            2,
        ),
        ScheduledSessionCommand::immediate(resume_command("review-request")),
    ]);

    // Act
    let sync = ag_worker::next_work(&context, &mut commands);
    let review = ag_worker::next_work(&context, &mut commands);
    let held = ag_worker::next_work(&context, &mut commands);
    queue_handle
        .lock()
        .expect("queue lock")
        .iter_mut()
        .for_each(QueuedMessage::release);
    let first = ag_worker::next_work(&context, &mut commands);
    let second = ag_worker::next_work(&context, &mut commands);

    // Assert
    assert!(
        matches!(sync, Some(ScheduledSessionWork::Command(command)) if command.queued_order == Some(2))
    );
    assert!(
        matches!(review, Some(ScheduledSessionWork::Command(command)) if command.command.operation_id() == "review-request")
    );
    assert!(held.is_none());
    assert!(
        matches!(first, Some(ScheduledSessionWork::Message(message)) if message.transcript_text() == "restored")
    );
    assert!(
        matches!(second, Some(ScheduledSessionWork::Message(message)) if message.transcript_text() == "also restored")
    );
}

#[tokio::test]
async fn review_commands_wait_for_question_answers_even_when_immediate() {
    for queued in [false, true] {
        // Arrange
        let (context, _db, _queue, _directory) =
            queue_test_context(MockAgentChannel::new(), VecDeque::new(), Status::Question).await;
        let mut review = resume_command("review-comments");
        if let SessionCommand::Run { turn_metadata, .. } = &mut review {
            turn_metadata.review_comment_thread_ids = vec!["thread-42".to_string()];
        }
        let scheduled = if queued {
            ScheduledSessionCommand::queued(review, 0)
        } else {
            ScheduledSessionCommand::immediate(review)
        };
        let mut commands = VecDeque::from([scheduled]);

        // Act
        let paused = ag_worker::next_work(&context, &mut commands);
        commands.push_back(ScheduledSessionCommand::immediate(resume_command("answer")));
        let answer = ag_worker::next_work(&context, &mut commands);

        // Assert
        assert!(paused.is_none());
        assert!(
            matches!(answer, Some(ScheduledSessionWork::Command(command))
            if command.command.operation_id() == "answer")
        );
        assert_eq!(commands.len(), 1);

        // Act: completing the answer releases the pending review batch.
        *context.status.lock().expect("status lock") = Status::Review;
        let review = ag_worker::next_work(&context, &mut commands);

        // Assert
        assert!(
            matches!(review, Some(ScheduledSessionWork::Command(command))
            if command.command.operation_id() == "review-comments")
        );
    }
}

#[tokio::test]
async fn test_queued_saved_draft_blocks_start_until_worker_rejects_acceptance() {
    // Arrange
    let (mut app, _directory, pool) = crate::test_support::new_git_test_app_with_pool().await;

    // Act: pause the worker after foreground enqueue, before acceptance.
    let (draft_id, receiver) = queue_saved_draft_prompt(&mut app).await;
    let repeated_start = app
        .sessions
        .start_staged_session(&app.services, &draft_id)
        .await;

    // Assert: the draft cannot start again while its saved prompt is queued.
    assert_eq!(
        app.sessions
            .session_for_id(&draft_id)
            .expect("draft")
            .status,
        Status::Draft
    );
    assert!(!app.sessions.can_start_staged_session(&draft_id));
    assert!(
        repeated_start
            .expect_err("queued draft start")
            .to_string()
            .contains("Session workspace preparation is already queued")
    );

    // Act: let the real worker reject the durable transfer.
    sqlx::query(
        "CREATE TRIGGER reject_transfer BEFORE UPDATE OF prompt ON session_preparation WHEN \
         NEW.prompt IS NULL BEGIN SELECT RAISE(ABORT, 'transfer rejected'); END",
    )
    .execute(&pool)
    .await
    .expect("reject acceptance");
    super::support::spawn_session_worker(
        preparation_test_worker_context(&app, &draft_id),
        auto_commit_run_client(),
        Arc::default(),
        receiver,
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while app
            .sessions
            .worker_service
            .has_preparation_reservation(&draft_id)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("worker releases reservation");

    // Assert: rejection releases the start without consuming the prompt.
    assert!(app.sessions.can_start_staged_session(&draft_id));
    let preparation = app
        .services
        .db()
        .sessions()
        .load_session_preparation(&draft_id)
        .await
        .expect("load")
        .expect("preparation");
    assert_eq!(
        preparation.state,
        crate::infra::db::SessionPreparationState::Failed
    );
    assert!(preparation.prompt.is_some());
    assert!(
        app.sessions
            .session_for_id(&draft_id)
            .expect("draft")
            .is_draft_session()
    );
    assert_eq!(
        app.services
            .db()
            .sessions()
            .load_session_messages(&draft_id)
            .await
            .expect("messages"),
        []
    );
}

#[tokio::test]
async fn test_clear_queued_messages_tolerates_a_poisoned_queue() {
    // Arrange
    let queue = Arc::new(Mutex::new(VecDeque::from([queued_message(1, "pending")])));
    let context = queue_helper_context(Arc::clone(&queue)).await;
    let poisoned = std::panic::catch_unwind(|| {
        let _guard = queue.lock().expect("queue lock");
        std::panic::resume_unwind(Box::new("poison queue"));
    });
    assert!(poisoned.is_err());

    // Act
    context.clear_queued_messages().await;

    // Assert
    assert_eq!(
        queue
            .lock()
            .expect_err("queue stays poisoned")
            .get_ref()
            .len(),
        1
    );
}

#[tokio::test]
async fn worker_turn_telemetry_tracks_success_and_interruption_but_excludes_failures_and_utilities()
{
    for (request_kind, provider_result, expected_outcome) in [
        (
            AgentRequestKind::SessionStart,
            Ok(successful_turn_result("private answer")),
            Some(TurnOutcome::Finished),
        ),
        (
            AgentRequestKind::SessionResume,
            Err(AgentError::InterruptedByUser("private stop reason".into())),
            Some(TurnOutcome::Interrupted),
        ),
        (
            AgentRequestKind::SessionResume,
            Err(AgentError::Backend("private error".into())),
            None,
        ),
        (
            AgentRequestKind::UtilityPrompt,
            Ok(successful_turn_result("private answer")),
            None,
        ),
    ] {
        // Arrange
        let mut channel = MockAgentChannel::new();
        channel
            .expect_run_turn()
            .times(1)
            .return_once(move |_, _, _| Box::pin(async move { provider_result }));
        let (mut context, db, _queue, _directory) =
            queue_test_context(channel, VecDeque::new(), Status::InProgress).await;
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        context.app_event_tx = event_tx;
        let expected_agent = AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeSonnet55);
        let expected_turn = TurnSelection {
            agent: expected_agent,
        };
        let command = SessionCommand::Run {
            operation_id: "telemetry-turn".into(),
            request_kind: request_kind.clone(),
            replay_transcript: None,
            prompt: "private prompt".into(),
            turn_metadata: TurnMetadata {
                published_upstream_ref: None,
                reads_only: false,
                generated_turn: None,
                is_user_message: false,
                forwards_prompt: false,
                orchestrator: None,
                review_comment_thread_ids: Vec::new(),
                session_agent: expected_agent,
            },
        };
        db.operations()
            .insert_session_operation("telemetry-turn", &context.session_id, command.kind())
            .await
            .expect("operation");

        // Act
        let result = SessionWorkerService::process_session_command(
            &context,
            &auto_commit_run_client(),
            command,
        )
        .await;
        let mut starts = Vec::new();
        let mut ends = Vec::new();
        while let Ok(event) = event_rx.try_recv() {
            match event {
                AppEvent::SessionTurnStarted { session_id, turn } => {
                    starts.push((turn, session_id));
                }
                AppEvent::SessionTurnEnded {
                    outcome,
                    session_id,
                    turn,
                } => ends.push((turn, outcome, session_id)),
                _ => {}
            }
        }

        // Assert
        assert!(result.is_some());
        if request_kind == AgentRequestKind::UtilityPrompt {
            assert_eq!(starts, Vec::new());
            assert_eq!(ends, Vec::new());
        } else {
            assert_eq!(starts, vec![(expected_turn, context.session_id.clone())]);
            // A failed turn ends without an outcome.
            assert_eq!(
                ends,
                vec![(expected_turn, expected_outcome, context.session_id.clone())]
            );
        }
    }
}

#[tokio::test]
async fn turn_telemetry_reports_interruption_during_auto_commit() {
    // Arrange
    let (mut context, db, _directory, run_client) = auto_commit_cancellation_context().await;
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    context.app_event_tx = event_tx;
    let command = resume_command("auto-commit-cancellation");
    let expected_turn = TurnSelection {
        agent: AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeSonnet55),
    };
    db.operations()
        .insert_session_operation(
            "auto-commit-cancellation",
            &context.session_id,
            command.kind(),
        )
        .await
        .expect("operation");

    // Act
    let result =
        SessionWorkerService::process_session_command(&context, &run_client, command).await;
    let ends = std::iter::from_fn(|| event_rx.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::SessionTurnEnded { outcome, turn, .. } => Some((turn, outcome)),
            _ => None,
        })
        .collect::<Vec<_>>();

    // Assert
    assert!(
        matches!(result, Some(Ok(()))),
        "auto-commit cancellation is swallowed by post-processing"
    );
    assert!(
        context
            .cancel_token
            .lock()
            .expect("turn cancellation token")
            .is_cancelled()
    );
    assert_eq!(ends, vec![(expected_turn, Some(TurnOutcome::Interrupted))]);
}

#[tokio::test]
async fn root_span_reports_cancellation_during_successful_post_processing() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider);
    let (context, db, _directory, run_client) = auto_commit_cancellation_context().await;
    let command = resume_command("root-auto-commit-cancellation");
    db.operations()
        .insert_session_operation(command.operation_id(), &context.session_id, command.kind())
        .await
        .expect("operation");
    let host = SessionWorkerHost {
        graph_resources: test_graph_resources(),
        graph_wake: tokio::sync::watch::channel(0).0,
        context,
        message_traces: Arc::default(),
        run_client,
        steerable_turn: Arc::default(),
        steering_deliveries: Arc::default(),
        work_hold: WorkHold::default(),
    };

    // Act
    host.execute(ScheduledSessionWork::Command(
        ScheduledSessionCommand::immediate(command),
    ))
    .await;

    // Assert
    let spans = exporter.get_finished_spans().expect("finished spans");
    let turn = spans
        .iter()
        .find(|span| {
            span.name == "session.turn"
                && span.attributes.contains(&KeyValue::new(
                    "agentty.operation.id",
                    "root-auto-commit-cancellation",
                ))
        })
        .expect("turn root");
    assert!(
        turn.attributes
            .contains(&KeyValue::new("agentty.outcome", "canceled"))
    );
    let postprocess = spans
        .iter()
        .find(|span| {
            span.name == "postprocess"
                && span.span_context.trace_id() == turn.span_context.trace_id()
        })
        .expect("post-processing");
    assert!(
        postprocess
            .attributes
            .contains(&KeyValue::new("agentty.outcome", "completed"))
    );
}

#[tokio::test]
async fn each_session_turn_reaches_its_agent_named_after_its_operation() {
    // Arrange
    let host_request_ids = Arc::new(Mutex::new(Vec::new()));
    let mut channel = MockAgentChannel::new();
    channel.expect_run_turn().times(2).returning({
        let host_request_ids = Arc::clone(&host_request_ids);

        move |_, request, _| {
            host_request_ids
                .lock()
                .expect("host request IDs")
                .push(request.continuation.host_request_id().map(str::to_string));

            Box::pin(async { Ok(successful_turn_result("finished")) })
        }
    });
    let (context, db, _queue, _directory) =
        queue_test_context(channel, VecDeque::new(), Status::InProgress).await;
    let commands = ["first-operation", "second-operation"].map(resume_command);
    for command in &commands {
        db.operations()
            .insert_session_operation(command.operation_id(), &context.session_id, command.kind())
            .await
            .expect("operation");
    }
    let host = SessionWorkerHost {
        graph_resources: test_graph_resources(),
        graph_wake: tokio::sync::watch::channel(0).0,
        context,
        message_traces: Arc::default(),
        run_client: auto_commit_run_client(),
        steerable_turn: Arc::default(),
        steering_deliveries: Arc::default(),
        work_hold: WorkHold::default(),
    };

    // Act
    for command in commands {
        host.execute(ScheduledSessionWork::Command(
            ScheduledSessionCommand::immediate(command),
        ))
        .await;
    }

    // Assert
    assert_eq!(
        *host_request_ids.lock().expect("host request IDs"),
        [
            Some("first-operation:0".to_string()),
            Some("second-operation:0".to_string()),
        ]
    );
}

#[tokio::test]
async fn chat_turn_is_steerable_only_while_it_runs() {
    // Arrange
    let steerable_turn = Arc::new(AtomicBool::new(false));
    let steerable_during_turn = Arc::new(AtomicBool::new(false));
    let mut channel = MockAgentChannel::new();
    channel.expect_run_turn().once().returning({
        let steerable_turn = Arc::clone(&steerable_turn);
        let steerable_during_turn = Arc::clone(&steerable_during_turn);

        move |_, _, _| {
            steerable_during_turn.store(steerable_turn.load(Ordering::Acquire), Ordering::Release);

            Box::pin(async { Ok(successful_turn_result("finished queued work")) })
        }
    });
    let (context, _db, _queue, _directory) =
        queue_test_context(channel, VecDeque::new(), Status::InProgress).await;
    let host = SessionWorkerHost {
        graph_resources: test_graph_resources(),
        graph_wake: tokio::sync::watch::channel(0).0,
        context,
        message_traces: Arc::default(),
        run_client: auto_commit_run_client(),
        steerable_turn: Arc::clone(&steerable_turn),
        steering_deliveries: Arc::default(),
        work_hold: WorkHold::default(),
    };

    // Act
    host.execute(ScheduledSessionWork::Message(queued_message(
        0,
        "queued prompt",
    )))
    .await;

    // Assert
    assert!(steerable_during_turn.load(Ordering::Acquire));
    assert!(!steerable_turn.load(Ordering::Acquire));
}

#[tokio::test]
async fn chat_turn_execution_waits_for_its_steering_deliveries() {
    // Arrange: a delivery taken during the turn has not settled when the
    // turn ends.
    let steerable_turn = Arc::new(AtomicBool::new(false));
    let turn_ran = Arc::new(AtomicBool::new(false));
    let steering_deliveries = Arc::<SteeringDeliveries>::default();
    let delivery = steering_deliveries.begin();
    let mut channel = MockAgentChannel::new();
    channel.expect_run_turn().once().returning({
        let turn_ran = Arc::clone(&turn_ran);

        move |_, _, _| {
            turn_ran.store(true, Ordering::Release);

            Box::pin(async { Ok(successful_turn_result("finished queued work")) })
        }
    });
    let (context, _db, _queue, _directory) =
        queue_test_context(channel, VecDeque::new(), Status::InProgress).await;
    let host = SessionWorkerHost {
        graph_resources: test_graph_resources(),
        graph_wake: tokio::sync::watch::channel(0).0,
        context,
        message_traces: Arc::default(),
        run_client: auto_commit_run_client(),
        steerable_turn: Arc::clone(&steerable_turn),
        steering_deliveries,
        work_hold: WorkHold::default(),
    };

    // Act
    let execution = tokio::spawn(async move {
        host.execute(ScheduledSessionWork::Message(queued_message(
            0,
            "queued prompt",
        )))
        .await;
    });
    for _ in 0..200 {
        if turn_ran.load(Ordering::Acquire) && !steerable_turn.load(Ordering::Acquire) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let turn_ended = turn_ran.load(Ordering::Acquire) && !steerable_turn.load(Ordering::Acquire);
    let finished_with_delivery_in_flight = execution.is_finished();
    drop(delivery);
    execution.await.expect("execution task");

    // Assert: the worker selects more work only after the execution returns.
    assert!(turn_ended);
    assert!(!finished_with_delivery_in_flight);
}

#[tokio::test]
async fn untracked_queued_message_gets_a_completed_turn_trace() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let mut channel = MockAgentChannel::new();
    channel.expect_run_turn().once().returning(|_, _, _| {
        Box::pin(async { Ok(successful_turn_result("finished queued work")) })
    });
    let (context, db, _queue, _directory) =
        queue_test_context(channel, VecDeque::new(), Status::InProgress).await;
    let host = SessionWorkerHost {
        graph_resources: test_graph_resources(),
        graph_wake: tokio::sync::watch::channel(0).0,
        context,
        message_traces: Arc::default(),
        run_client: auto_commit_run_client(),
        steerable_turn: Arc::default(),
        steering_deliveries: Arc::default(),
        work_hold: WorkHold::default(),
    };
    let initiator = Span::root("test.untracked.message", Vec::new());
    let initiating_trace_id = initiator.context().span().span_context().trace_id();

    // Act
    initiator
        .scope(host.execute(ScheduledSessionWork::Message(queued_message(
            0,
            "queued prompt",
        ))))
        .await;

    // Assert
    assert!(
        db.operations()
            .load_unfinished_session_operations()
            .await
            .expect("operations")
            .is_empty()
    );
    assert!(
        host.message_traces
            .lock()
            .expect("message traces")
            .is_empty()
    );
    let spans = exporter.get_finished_spans().expect("spans");
    let turn = spans
        .iter()
        .find(|span| {
            span.name == "session.turn"
                && span
                    .links
                    .links
                    .iter()
                    .any(|link| link.span_context.trace_id() == initiating_trace_id)
        })
        .expect("fallback turn linked to its initiator");
    assert!(
        turn.attributes
            .contains(&KeyValue::new("agentty.session.id", "sess1"))
    );
    assert!(
        turn.attributes
            .contains(&KeyValue::new("agentty.outcome", "completed"))
    );
    assert!(
        spans
            .iter()
            .any(|span| span.name == "agent.run"
                && span.parent_span_id == turn.span_context.span_id())
    );
}

#[tokio::test]
async fn chat_turn_projects_its_edits_before_auto_commit_starts() {
    // Arrange
    let mut channel = MockAgentChannel::new();
    channel.expect_run_turn().once().returning(|_, _, events| {
        let _ = events.send(TurnEvent::Activity(ActivityEvent {
            attempt_id: "attempt".into(),
            exit_code: Some(0),
            facts: Box::default(),
            id: "edit".into(),
            input: None,
            kind: ActivityKind::FileChange,
            name: "write".into(),
            observed_at: SystemTime::UNIX_EPOCH,
            output: None,
            parent_id: None,
            status: ActivityStatus::Completed,
        }));

        Box::pin(async { Ok(successful_turn_result("Edited the file.")) })
    });
    let (mut context, db, _queue, _directory) =
        queue_test_context(channel, VecDeque::new(), Status::InProgress).await;
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    context.app_event_tx = event_tx;
    let commit_started = Arc::new(Notify::new());
    let commit_release = Arc::new(Notify::new());
    let mut git = MockGitClient::new();
    git.expect_detect_git_info()
        .once()
        .returning(|_| Box::pin(async { Some("wt/sess1".into()) }));
    git.expect_main_checkout_working_tree()
        .once()
        .returning(|_| Box::pin(async { Ok(None) }));
    // Once for the reported edit and once during finalization.
    git.expect_diff_stats().times(2).returning(|_, _| {
        Box::pin(async {
            Ok(DiffStats {
                added_lines: 5,
                deleted_lines: 2,
                has_changes: true,
            })
        })
    });
    let started = Arc::clone(&commit_started);
    let release = Arc::clone(&commit_release);
    git.expect_is_worktree_clean().once().returning(move |_| {
        let started = Arc::clone(&started);
        let release = Arc::clone(&release);

        Box::pin(async move {
            started.notify_one();
            release.notified().await;

            Ok(true)
        })
    });
    context.git_client = Arc::new(git);
    let command = resume_command("projected-edit");
    db.operations()
        .insert_session_operation("projected-edit", &context.session_id, command.kind())
        .await
        .expect("operation");
    let run_client = auto_commit_run_client();

    // Act
    let run = SessionWorkerService::process_session_command(&context, &run_client, command);
    tokio::pin!(run);
    let finished_early = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            result = &mut run => Some(result),
            () = commit_started.notified() => None,
        }
    })
    .await
    .expect("auto-commit started");
    let row = db
        .sessions()
        .load_session(&context.session_id)
        .await
        .expect("session")
        .expect("present");
    let projected = std::iter::from_fn(|| event_rx.try_recv().ok())
        .any(|event| matches!(event, AppEvent::SessionDiffStatsUpdated { .. }));
    commit_release.notify_one();
    let result = run.await;

    // Assert
    assert!(finished_early.is_none(), "turn ended before auto-commit");
    assert_eq!((row.added_lines, row.deleted_lines), (5, 2));
    assert!(
        projected,
        "diff stats were not projected before auto-commit"
    );
    assert!(matches!(result, Some(Ok(()))));
}

async fn auto_commit_cancellation_context() -> (
    SessionWorkerContext,
    AppRepositories,
    TempDir,
    Arc<dyn RunClient>,
) {
    let mut channel = MockAgentChannel::new();
    channel.expect_run_turn().once().returning(|_, _, _| {
        Box::pin(async { Ok(successful_turn_result("Completed provider work.")) })
    });
    let (mut context, db, _queue, directory) =
        queue_test_context(channel, VecDeque::new(), Status::InProgress).await;
    let mut git = MockGitClient::new();
    git.expect_detect_git_info()
        .once()
        .returning(|_| Box::pin(async { Some("wt/sess1".into()) }));
    git.expect_main_checkout_working_tree()
        .once()
        .returning(|_| Box::pin(async { Ok(None) }));
    git.expect_is_worktree_clean()
        .once()
        .returning(|_| Box::pin(async { Ok(false) }));
    git.expect_diff_stats().once().returning(|_, _| {
        Box::pin(async {
            Ok(DiffStats {
                added_lines: 0,
                deleted_lines: 0,
                has_changes: true,
            })
        })
    });
    git.expect_diff()
        .once()
        .returning(|_, _| Box::pin(async { Ok("diff --git a/a.rs b/a.rs".into()) }));
    git.expect_has_commits_since()
        .once()
        .returning(|_, _| Box::pin(async { Ok(false) }));
    git.expect_commit_all_preserving_single_commit().never();
    context.git_client = Arc::new(git);
    let cancellation = Arc::clone(&context.cancel_token);
    let mut run_client = MockRunClient::new();
    run_client.expect_submit().times(2).returning(move |_| {
        cancellation
            .lock()
            .expect("turn cancellation token")
            .cancel();

        Err(OneShotError::new("[Stopped] Agent run canceled"))
    });
    let run_client: Arc<dyn RunClient> = Arc::new(run_client);

    (context, db, directory, run_client)
}

#[tokio::test]
/// Verifies a queued message whose `reply` operation cannot be recorded
/// does not run, since nothing would count it as the session's work, and
/// that the chat shows the message and why.
async fn test_process_queued_message_that_cannot_record_its_operation_does_not_run() {
    // Arrange: the session row is gone, so its operation cannot reference it.
    let mut mock_channel = MockAgentChannel::new();
    mock_channel.expect_run_turn().never();
    let queued = VecDeque::from([queued_message(0, "queued first")]);
    let (context, db, _queue_handle, _base_dir) =
        queue_test_context(mock_channel, queued, Status::Review).await;
    db.sessions()
        .delete_session("sess1")
        .await
        .expect("delete the session");

    // Act
    let run_client = auto_commit_run_client();
    let message = context
        .pop_queued_message()
        .expect("queued message should be available");
    let turn_result =
        SessionWorkerService::process_queued_message(&context, &run_client, message, false).await;

    // Assert
    assert!(turn_result.is_none());
    let transcript = context
        .transcript
        .lock()
        .expect("transcript")
        .replay_text()
        .unwrap_or_default();
    assert!(transcript.contains("queued first"));
    assert!(transcript.contains("[Queue Error] The queued message could not start"));
}

#[tokio::test]
/// Verifies that a queued message the worker drains as a read-only
/// orchestrator turn records that kind and runs read-only.
async fn a_queued_message_drained_as_a_read_only_orchestrator_turn_records_its_kind() {
    // Arrange: the agent records how the turn ran and what its operation
    // was stored as, then the user stops it.
    let seen = Arc::new(Mutex::new(None));
    let (context, db, _queue_handle, _base_dir) = queue_test_context(
        MockAgentChannel::new(),
        VecDeque::from([queued_message(0, "What is running?")]),
        Status::InProgress,
    )
    .await;
    let mut mock_channel = MockAgentChannel::new();
    let (seen_by_agent, operations) = (Arc::clone(&seen), db.clone());
    mock_channel
        .expect_run_turn()
        .times(1)
        .returning(move |_, request, _| {
            let (seen, operations) = (Arc::clone(&seen_by_agent), operations.clone());
            Box::pin(async move {
                let kinds = operations
                    .operations()
                    .load_unfinished_session_operations()
                    .await
                    .expect("operations")
                    .into_iter()
                    .map(|operation| operation.kind)
                    .collect::<Vec<_>>();
                *seen.lock().expect("seen") = Some((request.permission_mode, kinds));

                Err(AgentError::InterruptedByUser(
                    "[Stopped] Session interrupted by user.".to_string(),
                ))
            })
        });
    mock_channel
        .expect_shutdown_session()
        .returning(|_| Box::pin(async { Ok(()) }));
    let context = SessionWorkerContext {
        sync_mcp: super::super::SessionSyncMcp::default(),
        session_run: SessionRunClient::from_channel("sess1".to_string(), Arc::new(mock_channel)),
        ..context
    };
    let message = context
        .pop_queued_message()
        .expect("queued message should be available");

    // Act
    let _ = SessionWorkerService::process_queued_message(
        &context,
        &auto_commit_run_client(),
        message,
        true,
    )
    .await;

    // Assert
    assert_eq!(
        *seen.lock().expect("seen"),
        Some((
            ag_contracts::PermissionMode::ReadOnly,
            vec!["orchestrator_turn".to_string()]
        ))
    );
}
