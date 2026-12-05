//! Restart confirmation and refusal tests.

use super::{confirm, open};
use crate::app::{App, UpdateStatus};
use crate::domain::session::Status;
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
async fn open_refuses_while_a_turn_runs() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::InProgress, Some(installed())).await;

    // Act
    open(&mut app).await;

    // Assert
    assert_eq!(
        refusal_message(&app.mode),
        "A session, project sync, or agent run is still running. Press R again once it finishes; \
         a restart now would interrupt it."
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
async fn open_counts_every_running_session_in_the_refusal() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::Draft, Some(installed())).await;
    app.create_session()
        .await
        .expect("failed to create second session");
    for (session, status) in app
        .sessions
        .sessions_mut()
        .iter_mut()
        .zip([Status::Rebasing, Status::Merging])
    {
        session.status = status;
    }

    // Act
    open(&mut app).await;

    // Assert
    assert!(
        refusal_message(&app.mode)
            .starts_with("2 sessions, project syncs, or agent runs are still running.")
    );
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
async fn confirm_refuses_work_that_started_after_the_question() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::AgentReview, Some(installed())).await;

    // Act
    let result = confirm(&mut app).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(!app.is_restart_requested());
    assert!(refusal_message(&app.mode).starts_with("A session, project sync, or agent run"));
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
async fn confirm_refuses_once_a_newer_update_started_installing() {
    // Arrange
    let (mut app, _base_dir) = app_with_session(Status::Draft, Some(installed())).await;
    app.update_status = Some(UpdateStatus::InProgress {
        version: "v9.1.0".to_string(),
    });

    // Act
    let result = confirm(&mut app).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(!app.is_restart_requested());
    assert_eq!(
        refusal_message(&app.mode),
        "The update to v9.1.0 is installing. Press R again once it finishes; a restart now would \
         cut it short."
    );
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
