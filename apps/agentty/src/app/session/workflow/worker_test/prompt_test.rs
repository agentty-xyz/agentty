//! First-prompt handoff tests covering attachment cleanup, retries, and
//! restart recovery.

use std::sync::Arc;
use std::time::Duration;

use ag_contracts::{AgentRequestKind, MockAgentChannel};
use tokio::sync::mpsc;

use super::super::{SessionCommand, SessionWorkerService};
use super::support::{
    assert_first_prompt_remains_retryable, assert_first_prompt_was_accepted,
    assert_preparation_publication_failure_is_retryable, inject_handoff_failure,
    managed_first_prompt, resume_command, successful_turn_result,
};
use crate::app::test_support::TestSessionRunFactory;
use crate::domain::session::Status;
use crate::domain::turn_prompt::TurnPrompt;
use crate::test_support::enable_tracing_log_fallback;

#[tokio::test]
async fn test_preparation_marker_failure_preserves_prompt_and_never_runs_the_agent() {
    // Arrange, Act, Assert
    for trigger in [
        "CREATE TRIGGER reject_transfer BEFORE UPDATE OF prompt ON session_preparation WHEN \
         NEW.prompt IS NULL BEGIN SELECT RAISE(ABORT, 'transfer rejected'); END",
        "CREATE TRIGGER reject_transcript BEFORE INSERT ON session_message BEGIN SELECT \
         RAISE(ABORT, 'transcript rejected'); END",
        "CREATE TRIGGER reject_draft_clear BEFORE UPDATE OF is_draft ON session WHEN NEW.is_draft \
         = 0 BEGIN SELECT RAISE(ABORT, 'draft clear rejected'); END",
    ] {
        assert_preparation_publication_failure_is_retryable(trigger).await;
    }
}

#[tokio::test]
async fn test_unsaved_first_prompt_cleans_attachments_when_handoff_fails() {
    // Arrange
    let (mut app, _directory, pool) = crate::test_support::new_git_test_app_with_pool().await;
    let session_id = app.create_session().await.expect("session");
    let (_images, prompt) = managed_first_prompt(&app);
    let image_path = prompt.attachments[0].local_image_path.clone();
    sqlx::query(
        "CREATE TRIGGER reject_start BEFORE INSERT ON session_operation BEGIN SELECT RAISE(ABORT, \
         'handoff rejected'); END",
    )
    .execute(&pool)
    .await
    .expect("reject operation insertion");

    // Act
    let result = app.start_session(&session_id, prompt).await;

    // Assert
    assert!(
        result
            .expect_err("handoff should fail")
            .to_string()
            .contains("handoff rejected")
    );
    assert!(
        !image_path.exists(),
        "unsaved attachments have no retry owner"
    );
    assert_eq!(
        app.sessions
            .session_for_id(&session_id)
            .expect("session")
            .status,
        Status::Draft
    );
}

#[tokio::test]
async fn test_saved_first_prompt_retries_failed_handoffs_without_losing_attachments() {
    for (initial_status, reject_delivery) in [
        (Status::Draft, false),
        (Status::Draft, true),
        (Status::Review, false),
        (Status::Review, true),
    ] {
        // Arrange
        let (mut app, _directory, pool) = crate::test_support::new_git_test_app_with_pool().await;
        let session_id = app.create_session().await.expect("session");
        crate::test_support::set_session_status_for_test(&mut app, &session_id, initial_status);
        app.services
            .db()
            .sessions()
            .update_session_status_with_timing_at(&session_id, &initial_status.to_string(), 0)
            .await
            .expect("persist status");
        let (_images, prompt) = managed_first_prompt(&app);
        let prompt_json = serde_json::to_string(&prompt).expect("prompt JSON");
        app.services
            .db()
            .sessions()
            .save_preparation_prompt(&session_id, &prompt_json)
            .await
            .expect("save prompt");
        let rejected_receiver =
            inject_handoff_failure(&mut app, &pool, &session_id, reject_delivery).await;

        // Act
        app.retry_workspace_preparation(&session_id, "session.create")
            .await
            .expect("first attempt");
        crate::test_support::finish_session_creation_tasks(&mut app).await;

        // Assert
        assert_first_prompt_remains_retryable(&app, &pool, &session_id, &prompt, initial_status)
            .await;
        if let Some(mut receiver) = rejected_receiver {
            if initial_status == Status::Draft {
                let rejected = receiver.try_recv().expect("gated command");
                assert!(rejected.ready_rx.expect("gate").await.is_err());
            } else {
                assert!(receiver.try_recv().is_err());
            }
            sqlx::query("DROP TRIGGER reject_start")
                .execute(&pool)
                .await
                .expect("restore persistence");
        }

        // Act: retry through the same setup action used by the UI.
        let (sender, mut receiver) = mpsc::unbounded_channel();
        app.sessions.worker_service_mut().workers.insert(
            session_id.clone().into(),
            ag_worker::test_session_worker_handle(Arc::default(), sender, Arc::default()),
        );
        app.retry_workspace_preparation(&session_id, "session.create")
            .await
            .expect("retry");
        crate::test_support::finish_session_creation_tasks(&mut app).await;
        let accepted = receiver.try_recv().expect("accepted first turn");

        // Assert
        if let Some(ready_rx) = accepted.ready_rx {
            ready_rx.await.expect("foreground released worker");
        }
        let expected_kind = if initial_status == Status::Draft {
            AgentRequestKind::SessionStart
        } else {
            AgentRequestKind::SessionResume
        };
        assert!(matches!(accepted.command, SessionCommand::Run {
                request_kind, prompt: accepted_prompt, ..
            } if accepted_prompt == prompt && request_kind == expected_kind));
        assert!(
            receiver.try_recv().is_err(),
            "retry queues exactly one turn"
        );
        assert_first_prompt_was_accepted(&app, &session_id, &prompt, initial_status).await;
    }
}

#[tokio::test]
async fn test_first_prompt_handoff_preserves_a_terminal_status() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let session_id = app.create_session().await.expect("session");
    crate::test_support::set_session_status_for_test(&mut app, &session_id, Status::Done);
    let (sender, mut receiver) = mpsc::unbounded_channel();
    app.sessions.worker_service_mut().workers.insert(
        session_id.clone().into(),
        ag_worker::test_session_worker_handle(Arc::default(), sender, Arc::default()),
    );
    enable_tracing_log_fallback();

    // Act: a terminal state must not be overwritten by foreground setup.
    app.sessions
        .start_session(&app.services, &session_id, "late first prompt")
        .await
        .expect("handoff");
    let command = receiver.try_recv().expect("queued command");
    command.ready_rx.expect("gate").await.expect("released");
    app.sessions.sync_from_handles();

    // Assert
    assert_eq!(
        app.sessions
            .session_for_id(&session_id)
            .expect("session")
            .status,
        Status::Done
    );
}

#[tokio::test]
async fn test_draft_first_prompt_handoff_survives_a_rejected_draft_flag_clear() {
    // Arrange
    let (mut app, _directory, pool) = crate::test_support::new_git_test_app_with_pool().await;
    let session_id = app.create_draft_session().await.expect("draft session");
    sqlx::query(
        "CREATE TRIGGER reject_draft_clear BEFORE UPDATE OF is_draft ON session WHEN NEW.is_draft \
         = 0 BEGIN SELECT RAISE(ABORT, 'draft clear rejected'); END",
    )
    .execute(&pool)
    .await
    .expect("failure trigger");
    let (sender, mut receiver) = mpsc::unbounded_channel();
    app.sessions.worker_service_mut().workers.insert(
        session_id.clone().into(),
        ag_worker::test_session_worker_handle(Arc::default(), sender, Arc::default()),
    );
    enable_tracing_log_fallback();

    // Act
    app.sessions
        .start_session(&app.services, &session_id, "first prompt")
        .await
        .expect("handoff");
    let command = receiver.try_recv().expect("queued command");
    command.ready_rx.expect("gate").await.expect("released");

    // Assert: the turn still starts while the session keeps its draft flag.
    assert!(
        app.sessions
            .session_for_id(&session_id)
            .expect("session")
            .is_draft
    );
}

#[tokio::test]
async fn test_restart_retains_unreleased_first_prompt_and_reclaims_its_operation() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let session_id = app.create_session().await.expect("session");
    let (_images, prompt) = managed_first_prompt(&app);
    app.services
        .db()
        .sessions()
        .save_preparation_prompt(&session_id, &serde_json::to_string(&prompt).expect("JSON"))
        .await
        .expect("save");
    let mut command = resume_command(&format!("workspace:{session_id}"));
    if let SessionCommand::Run { request_kind, .. } = &mut command {
        *request_kind = AgentRequestKind::SessionStart;
    }
    let gate = app
        .sessions
        .enqueue_gated_session_command(&app.services, &session_id, command)
        .await
        .expect("queue behind gate");
    app.services
        .db()
        .sessions()
        .update_session_status_with_timing_at(&session_id, "InProgress", 0)
        .await
        .expect("legacy foreground status");

    // Act: restart after persistence, before releasing the worker gate.
    drop(gate);
    app.services
        .db()
        .sessions()
        .recover_session_preparations()
        .await
        .expect("recover saved prompt");
    SessionWorkerService::fail_unfinished_operations_from_previous_run_at(
        app.services.db(),
        app.services.base_path(),
        app.services.git_client(),
        123,
    )
    .await
    .expect("recover operations");
    let row = app
        .services
        .db()
        .sessions()
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("session");
    let preparation = app
        .services
        .db()
        .sessions()
        .load_session_preparation(&session_id)
        .await
        .expect("load")
        .expect("preparation");

    // Assert
    assert_eq!(row.status, "Draft");
    assert!(preparation.prompt.is_some());
    assert!(prompt.attachments[0].local_image_path.exists());
    app.services
        .db()
        .sessions()
        .reclaim_preparation_prompt_operation(&session_id)
        .await
        .expect("reclaim unstarted handoff");
    assert!(
        app.services
            .db()
            .sessions()
            .preparation_prompt_operation_status(&session_id)
            .await
            .expect("operation")
            .is_none()
    );
}

#[tokio::test]
async fn test_saved_first_prompt_posts_auto_address_notice_after_the_prompt() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let session_id = app.create_draft_session().await.expect("draft");
    let prompt = TurnPrompt::from_text("saved first prompt".to_string());
    app.stage_draft_message(&session_id, prompt.text.as_str())
        .await
        .expect("stage");
    app.services
        .db()
        .sessions()
        .insert_session_preparation(&session_id, "main")
        .await
        .expect("prepare");
    app.services
        .db()
        .sessions()
        .save_preparation_prompt(&session_id, &serde_json::to_string(&prompt).expect("JSON"))
        .await
        .expect("save");
    let mut channel = MockAgentChannel::new();
    channel
        .expect_run_turn()
        .returning(|_, _, _| Box::pin(async { Ok(successful_turn_result("done")) }));
    TestSessionRunFactory::install(&mut app.services).register(&session_id, Arc::new(channel));

    // Act
    app.retry_workspace_preparation(&session_id, "session.create")
        .await
        .expect("submit");
    crate::test_support::finish_session_creation_tasks(&mut app).await;
    let messages = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let messages = app
                .services
                .db()
                .sessions()
                .load_session_messages(&session_id)
                .await
                .expect("messages");
            // The turn's answer follows the notice, so the worker is past
            // posting it.
            if messages
                .iter()
                .any(|message| message.content.contains("[Auto Address]"))
                && messages.iter().any(|message| message.content == "done")
            {
                break messages;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("worker posts the notice");

    // Assert
    let prompt_index = messages
        .iter()
        .position(|message| message.kind == "user_prompt")
        .expect("prompt is recorded");
    let notice_index = messages
        .iter()
        .position(|message| message.content.contains("[Auto Address]"))
        .expect("notice is recorded");
    assert!(prompt_index < notice_index, "{messages:?}");
}

#[tokio::test]
async fn a_forks_saved_reply_runs_without_an_auto_address_notice() {
    // Arrange: a fork whose saved reply resumes the copied conversation.
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let session_id = super::support::prepare_fork_with_saved_reply(&mut app).await;
    let mut channel = MockAgentChannel::new();
    channel
        .expect_run_turn()
        .returning(|_, _, _| Box::pin(async { Ok(successful_turn_result("done")) }));
    TestSessionRunFactory::install(&mut app.services).register(&session_id, Arc::new(channel));

    // Act
    app.retry_workspace_preparation(&session_id, "session.fork")
        .await
        .expect("retry");
    crate::test_support::finish_session_creation_tasks(&mut app).await;
    let messages = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let messages = app
                .services
                .db()
                .sessions()
                .load_session_messages(&session_id)
                .await
                .expect("messages");
            if messages.iter().any(|message| message.content == "done") {
                break messages;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the saved reply runs");

    // Assert: the reply is recorded, and only a session's first prompt
    // says that review comments are addressed automatically.
    assert!(
        messages
            .iter()
            .any(|message| message.content == "Continue the copied conversation")
    );
    assert!(
        !messages
            .iter()
            .any(|message| message.content.contains("[Auto Address]"))
    );
}
