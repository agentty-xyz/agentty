//! Message queue workflow tests covering poisoned queues, follow-up reply
//! context, enqueue events, and worker failures.

use std::sync::Arc;

use ag_forge as forge;
use ag_git as git;

use super::super::{
    BuildSessionCommandInput, ReplyEligibility, ReplyEnqueueOptions, ReplyEnqueueOutcome,
};
use super::support::{
    database_with_session, session_manager_with_one_session, test_services,
    test_services_with_event_receiver, test_session,
};
use crate::app::{AppEvent, AppServices, SessionManager};
use crate::domain::session::{QueuedMessage, Status};
use crate::domain::session_message::SessionMessageKind;
use crate::domain::turn_prompt::TurnPrompt;
use crate::test_support::poison_lock;

#[tokio::test]
async fn retracting_from_a_poisoned_queue_preserves_its_pending_message() {
    // Arrange
    let session = test_session("", Status::InProgress, None, "");
    let database = database_with_session(&session).await;
    let mut manager = session_manager_with_one_session(session);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let queue = Arc::clone(
        &manager
            .session_handles()
            .get("session-id")
            .expect("handles")
            .queued_messages,
    );
    queue
        .lock()
        .expect("queue")
        .push_back(QueuedMessage::new(0, "pending".into()));
    let poisoned = std::panic::catch_unwind(|| {
        let _guard = queue.lock().expect("queue");
        std::panic::resume_unwind(Box::new("poison queue"));
    });
    assert!(poisoned.is_err());

    // Act
    let removed = manager.pop_last_queued_message(&services, "session-id");

    // Assert
    assert!(removed.is_none());
    let error = queue.lock().expect_err("queue stays poisoned");
    assert_eq!(error.get_ref().len(), 1);
    assert_eq!(error.get_ref()[0].transcript_text(), "pending");
}

#[test]
/// Ensures follow-up replies keep the existing title unchanged.
fn test_prepare_reply_context_follow_up_keeps_existing_title() {
    // Arrange
    let session = test_session(
        "Initial prompt",
        Status::Review,
        Some("Initial prompt"),
        "existing output",
    );
    let mut session_manager = session_manager_with_one_session(session);
    let prompt = TurnPrompt::from_text("Follow-up prompt".to_string());

    // Act
    let context = session_manager
        .prepare_reply_context("session-id", &prompt, false, ReplyEligibility::Standard)
        .expect("reply context should be available");

    // Assert
    assert_eq!(context.0, None);
    assert!(!context.1);
    assert_eq!(context.2, "session-id");
    assert_eq!(context.3, None);
    assert_eq!(session_manager.sessions()[0].prompt, "Initial prompt");
    assert_eq!(
        session_manager.sessions()[0].title,
        Some("Initial prompt".to_string())
    );
}

#[tokio::test]
/// Verifies `enqueue_message()` emits a single targeted
/// [`AppEvent::SessionUpdated`] for the touched session and never falls
/// back to [`AppEvent::RefreshSessions`]. The targeted event lets the
/// reducer re-sync only the affected snapshot from handles instead of
/// paying for a full DB-backed reload, which is the contract that makes
/// queued chat rows appear without a perceptible delay.
async fn test_enqueue_message_emits_session_updated_event_only() {
    // Arrange
    let session = test_session("Prompt", Status::InProgress, Some("Title"), "");
    let database = database_with_session(&session).await;
    let mut session_manager = session_manager_with_one_session(session);
    let (services, mut event_rx) = test_services_with_event_receiver(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );

    // Act
    session_manager
        .enqueue_message(&services, "session-id", "queued reply")
        .expect("enqueue_message should succeed for InProgress session");

    // Assert
    let emitted_event = event_rx
        .try_recv()
        .expect("expected SessionUpdated event from enqueue_message");
    assert!(
        matches!(
            &emitted_event,
            AppEvent::SessionUpdated { session_id, .. }
                if AsRef::<str>::as_ref(session_id) == "session-id"
        ),
        "enqueue_message must emit SessionUpdated, got {emitted_event:?}"
    );
    assert!(
        event_rx.try_recv().is_err(),
        "enqueue_message must not emit additional events (especially not RefreshSessions) so the \
         reducer skips the full DB-backed reload"
    );
}

#[tokio::test]
/// Ensures queueing into a poisoned queue drops the message instead of
/// failing the foreground.
async fn test_enqueue_message_skips_a_poisoned_queue() {
    // Arrange
    let session = test_session("Prompt", Status::InProgress, Some("Title"), "");
    let database = database_with_session(&session).await;
    let mut session_manager = session_manager_with_one_session(session);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let queue = Arc::clone(
        &session_manager
            .session_handles()
            .get("session-id")
            .expect("handles")
            .queued_messages,
    );
    poison_lock(Arc::clone(&queue));

    // Act
    let result = session_manager.enqueue_message(&services, "session-id", "queued reply");

    // Assert
    assert!(result.is_ok());
    assert!(
        queue
            .lock()
            .expect_err("queue stays poisoned")
            .get_ref()
            .is_empty()
    );
}

#[tokio::test]
/// Ensures queued and retracted chat prompts reach the store by the time
/// shutdown has waited for background work, oldest first.
async fn test_queued_and_retracted_prompts_reach_the_store() {
    // Arrange
    let session = test_session("Prompt", Status::InProgress, Some("Title"), "");
    let database = database_with_session(&session).await;
    let mut session_manager = session_manager_with_one_session(session);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    for prompt in ["first", "second", "third"] {
        session_manager
            .enqueue_message(&services, "session-id", prompt)
            .expect("enqueue_message should succeed for InProgress session");
    }
    services.wait_for_cleanup_tasks(None).await;
    let queued = database
        .pending_inputs()
        .load_queued_messages("session-id")
        .await
        .expect("saved queue");

    // Act
    let retracted = session_manager.pop_last_queued_message(&services, "session-id");
    services.wait_for_cleanup_tasks(None).await;

    // Assert
    let prompt_texts = |saved: Vec<String>| {
        saved
            .iter()
            .map(|prompt| {
                serde_json::from_str::<TurnPrompt>(prompt)
                    .expect("saved prompt")
                    .text
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(prompt_texts(queued), ["first", "second", "third"]);
    assert_eq!(
        retracted.map(|message| message.transcript_text().to_string()),
        Some("third".to_string())
    );
    assert_eq!(
        prompt_texts(
            database
                .pending_inputs()
                .load_queued_messages("session-id")
                .await
                .expect("saved queue")
        ),
        ["first", "second"]
    );
}

/// Ensures the user's next message releases the prompts restored after a
/// restart, which stay ahead of it, in every status that queues it behind
/// them.
#[tokio::test]
async fn test_next_message_releases_restored_prompts_ahead_of_it() {
    for status in [Status::Review, Status::Watching, Status::AgentReview] {
        // Arrange
        let (mut session_manager, services) = manager_with_restored_prompt(status).await;

        // Act
        session_manager
            .enqueue_message(&services, "session-id", "next")
            .expect("enqueue_message should succeed");

        // Assert
        assert_eq!(
            queued_texts_and_holds(&session_manager),
            [("restored".to_string(), false), ("next".to_string(), false)],
            "{status:?}"
        );
    }
}

/// Ensures a review-comment reply, such as one sent from Diff mode, releases
/// the prompts restored after a restart so they run ahead of it.
#[tokio::test]
async fn test_review_comment_reply_releases_restored_prompts() {
    // Arrange
    let (mut session_manager, services) = manager_with_restored_prompt(Status::Watching).await;

    // Act
    session_manager
        .reply_to_review_comments(
            &services,
            "session-id",
            "review reply",
            vec!["thread-42".to_string()],
        )
        .await;

    // Assert
    assert!(
        queued_texts_and_holds(&session_manager)
            .iter()
            .all(|(_, is_held)| !is_held)
    );
}

/// Builds a manager whose only session, in `status`, holds one prompt
/// restored after a restart, with services over its store.
async fn manager_with_restored_prompt(status: Status) -> (SessionManager, AppServices) {
    let session = test_session("Prompt", status, Some("Title"), "");
    let database = database_with_session(&session).await;
    let session_manager = session_manager_with_one_session(session);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let handles = session_manager
        .session_handles()
        .get("session-id")
        .expect("handles");
    let order = handles.next_queued_work_order();
    handles
        .queued_messages
        .lock()
        .expect("queue")
        .push_back(QueuedMessage::restored(
            order,
            TurnPrompt::from_text("restored".to_string()),
        ));

    (session_manager, services)
}

/// Returns each queued prompt's text and whether it is held.
fn queued_texts_and_holds(session_manager: &SessionManager) -> Vec<(String, bool)> {
    session_manager
        .session_handles()
        .get("session-id")
        .expect("handles")
        .queued_message_snapshot()
        .iter()
        .map(|message| (message.transcript_text().to_string(), message.is_held()))
        .collect()
}

#[tokio::test]
/// Ensures a normal reply enqueue failure remains visible in the durable
/// workflow transcript.
async fn test_enqueue_reply_command_reports_worker_failure_in_transcript() {
    // Arrange
    let session = test_session("Initial prompt", Status::Review, Some("Title"), "");
    let session_agent = session.agent;
    let database = database_with_session(&session).await;
    let mut session_manager = session_manager_with_one_session(session);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let transcript = Arc::clone(
        &session_manager
            .session_handles_or_err("session-id")
            .expect("session handles should exist")
            .transcript,
    );
    let prompt = TurnPrompt::from_text("Continue".to_string());
    let command = SessionManager::build_session_command(BuildSessionCommandInput {
        orchestrator: None,
        author: super::super::PromptAuthor::User,
        generated_turn: None,
        is_first_message: false,
        operation_id: None,
        prompt: prompt.clone(),
        published_upstream_ref: None,
        replay_transcript: None,
        review_comment_thread_ids: Vec::new(),
        session_agent,
    });

    // Act
    let outcome = session_manager
        .enqueue_reply_command(
            &services,
            &transcript,
            "session-id",
            &prompt,
            command,
            ReplyEnqueueOptions {
                eligibility: ReplyEligibility::Standard,
                idempotent: false,
                report_failure_in_transcript: true,
                joins_worker_queue: true,
                task: None,
            },
        )
        .await;
    let messages = database
        .sessions()
        .load_session_messages("session-id")
        .await
        .expect("failed to load workflow transcript");

    // Assert
    assert!(outcome == ReplyEnqueueOutcome::Failed);
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0].kind,
        SessionMessageKind::WorkflowNotice.to_string()
    );
    assert!(
        messages[0]
            .content
            .contains("active session worker is unavailable")
    );
}
