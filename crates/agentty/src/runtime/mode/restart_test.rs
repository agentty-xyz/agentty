//! Restart confirmation, restart-when-idle, cancel, and refusal tests.

use std::sync::Arc;
use std::time::Instant;

use super::{confirm, confirm_when_idle, open, poll};
use crate::app::restart::RunningWork;
use crate::app::task::MockVersionTaskRunner;
use crate::app::{App, UpdateStatus};
use crate::domain::session::{QueuedMessage, Status};
use crate::domain::turn_prompt::TurnPrompt;
use crate::presentation::app_mode::{AppMode, ConfirmationIntent};
use crate::runtime::EventResult;

/// Builds an app with one session in `status` and `update_status`.
async fn app_with_session(
    status: Status,
    update_status: Option<UpdateStatus>,
) -> (App, tempfile::TempDir) {
    let (mut app, base_dir) = crate::test_support::new_git_test_app().await;
    app.create_session()
        .await
        .expect("failed to create session");
    app.sessions.sessions_mut()[0].status = status;
    app.update_status = update_status;
    app.mode = AppMode::List;

    (app, base_dir)
}

/// Returns the installed-update status for `v9.0.0`.
fn installed() -> UpdateStatus {
    UpdateStatus::Complete {
        version: "v9.0.0".to_string(),
    }
}

/// Returns the refusal popup's message, or an empty one for any other mode.
fn refusal_message(mode: &AppMode) -> &str {
    match mode {
        AppMode::SyncBlockedPopup { message, title, .. } if title == "Restart unavailable" => {
            message
        }
        _ => "",
    }
}

/// Returns the restart-when-idle confirmation's message, or an empty one
/// for any other mode.
fn when_idle_message(mode: &AppMode) -> &str {
    match mode {
        AppMode::Confirmation {
            confirmation_intent: ConfirmationIntent::RestartWhenIdle,
            confirmation_message,
            confirmation_title,
            ..
        } if confirmation_title == "Restart When Idle" => confirmation_message,
        _ => "",
    }
}

#[tokio::test]
async fn open_asks_before_restarting_when_only_questions_wait() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::Question, Some(installed())).await;

    // Act
    open(&mut app).await;

    // Assert
    assert!(matches!(
        app.mode,
        AppMode::Confirmation {
            confirmation_intent: ConfirmationIntent::Restart,
            ref confirmation_message,
            ..
        } if confirmation_message == "Restart into v9.0.0?"
    ));
}

#[tokio::test]
async fn open_offers_to_restart_once_running_turns_end() {
    for (queued, says) in [
        (0, " "),
        (1, " 1 prompt is queued now. "),
        (2, " 2 prompts are queued now. "),
    ] {
        // Arrange
        let (mut app, _base_dir) = app_with_session(Status::InProgress, Some(installed())).await;
        let session = &mut app.sessions.sessions_mut()[0];
        session.title = Some("Fix login".to_string());
        session.queued_messages = (1..=queued)
            .map(|order| QueuedMessage::new(order, TurnPrompt::from_text("Later".to_string())))
            .collect();

        // Act
        open(&mut app).await;

        // Assert: the restart drops queued prompts, and says how many wait.
        assert_eq!(
            when_idle_message(&app.mode),
            format!(
                "Still running: the turn in \"Fix login\". Restart into v9.0.0 once this work \
                 ends? Until then, nothing new starts and follow-ups wait in their queue, which \
                 the restart drops.{says}Press R again to cancel."
            )
        );
    }
}

#[tokio::test]
async fn open_offers_to_restart_once_an_install_ends() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(
        Status::Draft,
        Some(UpdateStatus::InProgress {
            version: "v9.1.0".to_string(),
        }),
    )
    .await;

    // Act
    open(&mut app).await;

    // Assert
    assert!(
        when_idle_message(&app.mode)
            .starts_with("Still running: the install of v9.1.0. Restart into v9.1.0")
    );
}

#[tokio::test]
async fn open_refuses_when_running_work_cannot_be_checked() {
    // Arrange
    let (mut app, _base_dir, pool) = crate::test_support::new_git_test_app_with_pool().await;
    app.update_status = Some(installed());
    app.mode = AppMode::List;
    pool.close().await;

    // Act
    open(&mut app).await;

    // Assert
    let message = refusal_message(&app.mode);
    assert!(message.starts_with("Agentty could not check for running work"));
    assert!(message.ends_with("Press R to try again."));
}

#[tokio::test]
async fn open_tells_npx_runs_to_run_npx_again() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(
        Status::Review,
        Some(UpdateStatus::NpxRun {
            version: "v9.0.0".to_string(),
        }),
    )
    .await;

    // Act
    open(&mut app).await;

    // Assert
    assert_eq!(
        refusal_message(&app.mode),
        "This Agentty runs through npx, which cannot restart in place. Quit and run the npx \
         command again to use v9.0.0."
    );
    assert!(!app.is_restart_requested());
}

#[tokio::test]
async fn open_does_nothing_without_an_installed_update() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::Review, None).await;

    // Act
    open(&mut app).await;

    // Assert
    assert!(matches!(app.mode, AppMode::List));
}

#[tokio::test]
async fn open_cancels_a_pending_restart_and_clears_a_cancel_notice() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::InProgress, Some(installed())).await;
    app.start_pending_restart("v9.0.0".to_string(), RunningWork::default());

    // Act
    open(&mut app).await;
    let cancelled_pending = app.restart_pending.is_none();
    let reopened = !app.services.work_hold().is_held();
    app.restart_cancel_notice = Some("The installed update is gone.".to_string());
    app.sessions.sessions_mut()[0].status = Status::Review;
    open(&mut app).await;

    // Assert
    assert!(cancelled_pending);
    assert!(reopened);
    assert!(matches!(app.mode, AppMode::Confirmation { .. }));
    assert_eq!(app.restart_cancel_notice, None);
}

#[tokio::test]
async fn confirm_requests_the_restart_and_quits_the_loop() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::Draft, Some(installed())).await;

    // Act
    let result = confirm(&mut app).await;

    // Assert
    assert!(matches!(result, EventResult::Quit));
    assert!(app.is_restart_requested());
    assert!(matches!(app.mode, AppMode::List));
}

#[tokio::test]
async fn confirm_offers_to_wait_for_work_that_started_after_the_question() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::AgentReview, Some(installed())).await;

    // Act
    let result = confirm(&mut app).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(!app.is_restart_requested());
    assert!(when_idle_message(&app.mode).starts_with("Still running: the turn in \"No title\"."));
}

#[tokio::test]
async fn confirm_refuses_while_the_update_task_checks() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::Draft, Some(installed())).await;
    let checking = app.update_gate.hold().expect("open gate");

    // Act
    let result = confirm(&mut app).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(!app.is_restart_requested());
    assert_eq!(
        refusal_message(&app.mode),
        "Agentty is checking for an update. Press R again in a moment."
    );
    drop(checking);
}

#[tokio::test]
async fn confirm_returns_to_the_list_when_the_update_is_gone() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::Review, None).await;

    // Act
    let result = confirm(&mut app).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(matches!(app.mode, AppMode::List));
}

#[tokio::test]
async fn confirm_refuses_when_running_work_cannot_be_checked() {
    // Arrange
    let (mut app, _base_dir, pool) = crate::test_support::new_git_test_app_with_pool().await;
    app.update_status = Some(installed());
    pool.close().await;

    // Act
    let result = confirm(&mut app).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(refusal_message(&app.mode).starts_with("Agentty could not check for running work"));
}

#[tokio::test]
async fn confirm_when_idle_holds_new_work_while_the_turn_runs() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::InProgress, Some(installed())).await;

    // Act
    confirm_when_idle(&mut app).await;

    // Assert
    assert!(matches!(app.mode, AppMode::List));
    assert!(app.services.work_hold().is_held());
    assert_eq!(
        app.restart_notice().as_deref(),
        Some("Restart into v9.0.0 waits for the turn in \"No title\" — new turns wait; R cancels")
    );
}

#[tokio::test]
async fn confirm_when_idle_after_work_ended_restarts_at_the_next_poll() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::Review, Some(installed())).await;
    let mut runner = MockVersionTaskRunner::new();
    runner
        .expect_installed_version_tag()
        .returning(|| Some("v9.0.0".to_string()));
    app.version_task_runner = Arc::new(runner);

    // Act
    confirm_when_idle(&mut app).await;
    let result = poll(&mut app, Instant::now()).await;

    // Assert
    assert!(matches!(result, EventResult::Quit));
    assert!(app.is_restart_requested());
}

#[tokio::test]
async fn confirm_when_idle_refuses_once_the_update_became_an_npx_run() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(
        Status::InProgress,
        Some(UpdateStatus::NpxRun {
            version: "v9.0.0".to_string(),
        }),
    )
    .await;

    // Act
    confirm_when_idle(&mut app).await;

    // Assert
    assert!(refusal_message(&app.mode).starts_with("This Agentty runs through npx"));
    assert!(app.restart_pending.is_none());
}

#[tokio::test]
async fn confirm_when_idle_closes_quietly_once_the_update_is_gone() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::InProgress, None).await;

    // Act
    confirm_when_idle(&mut app).await;

    // Assert
    assert!(matches!(app.mode, AppMode::List));
    assert!(app.restart_pending.is_none());
    assert!(!app.services.work_hold().is_held());
}

#[tokio::test]
async fn poll_keeps_the_loop_running_while_work_runs() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::InProgress, Some(installed())).await;
    confirm_when_idle(&mut app).await;

    // Act
    let result = poll(&mut app, Instant::now()).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(!app.is_restart_requested());
}
