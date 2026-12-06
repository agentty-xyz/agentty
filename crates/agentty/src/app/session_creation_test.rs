//! Pending session creation tests covering saved prompts, workspace
//! preparation, retries, cancellation, and fork handoffs.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ag_git::{GitError, MockGitClient};
use ag_session::{CreateSessionMode, CreateSessionRequest, SessionError};
use ag_telemetry::KeyValue;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use opentelemetry::trace::SpanId;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::{Notify, oneshot};

use super::PendingSessionCreation;
use crate::app::command_gateway::{
    CommandDelivery, CommandInitiator, SessionCommand, SessionMutation,
};
use crate::app::prompt_intent::{PromptSessionMode, PromptSubmission, PromptWorkflowOutcome};
use crate::app::test_support::add_listed_project;
use crate::app::{App, SessionManager, SessionQuery, SessionRuntimeCommand};
use crate::domain::session::Status;
use crate::domain::turn_prompt::{TurnPrompt, TurnPromptAttachment};
use crate::infra::db::SessionPreparationState;
use crate::presentation::app_mode::AppMode;
use crate::runtime::PresentationState;
use crate::test_support::telemetry::{assert_span_attributes, capture_spans, finished_span};
use crate::ui::style::ColorSupport;

/// Pauses worktree setup at its injected Git boundary until released.
async fn delayed_creation_app(repo_lookups: usize) -> (App, tempfile::TempDir, Arc<Notify>) {
    delayed_creation_app_with_attempts(repo_lookups, 1).await
}

/// Fails each released checkout attempt while retaining one app and store.
async fn delayed_creation_app_with_attempts(
    repo_lookups: usize,
    attempts: usize,
) -> (App, tempfile::TempDir, Arc<Notify>) {
    let (mut app, directory) = crate::test_support::new_git_test_app().await;
    let release = Arc::new(Notify::new());
    let mut git = MockGitClient::new();
    git.expect_find_git_repo_root()
        .times(repo_lookups)
        .returning(|path| Box::pin(async move { Some(path) }));
    crate::test_support::expect_no_origin(&mut git);
    git.expect_create_worktree().times(attempts).returning({
        let release = Arc::clone(&release);
        move |_, _, _, _| {
            let release = Arc::clone(&release);

            Box::pin(async move {
                release.notified().await;

                Err(GitError::CommandFailed {
                    command: "git worktree add".to_string(),
                    stderr: "delayed creation failed".to_string(),
                })
            })
        }
    });
    app.services.set_git_client(Arc::new(git));

    (app, directory, release)
}

fn regular_request(app: &App) -> CreateSessionRequest {
    CreateSessionRequest {
        inherit_from_session_id: None,
        mode: CreateSessionMode::Regular,
        project_id: app.active_project_id(),
    }
}

async fn finish_creation(app: &mut App) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !app.pending_session_creations.is_empty() {
            let event = app.next_app_event().await.expect("creation completion");
            app.apply_app_events(event).await;
        }
    })
    .await
    .expect("creation must finish");
}

#[tokio::test]
async fn events_pumped_while_a_creation_is_pending_advance_the_remote_revision() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    app.sessions
        .push_session(crate::test_support::session_fixture(
            "session-1",
            Status::Review,
        ));
    let mut revisions = crate::app::test_support::start_fake_remote_control(&mut app).await;
    let initial_revision = *revisions.borrow_and_update();
    // A pending creation makes the request's own loop apply app events.
    app.pending_session_creations.insert(
        "pending".to_string(),
        PendingSessionCreation {
            project_id: app.active_project_id(),
            response_tx: None,
            session_id: None,
        },
    );
    // A setting changed in the terminal, whose event publishes nothing.
    app.services
        .emit_app_event(crate::app::AppEvent::SessionReasoningLevelUpdated {
            reasoning_level: crate::domain::agent::ReasoningLevel::Low,
            session_id: "session-1".into(),
        });

    // Act: the request finishes only once the revision advances.
    let request = async move {
        revisions
            .changed()
            .await
            .expect("revision sender should live");

        *revisions.borrow_and_update()
    };
    let advanced_revision =
        tokio::time::timeout(Duration::from_secs(5), app.drive_session_request(request))
            .await
            .expect("the pumped event should advance the revision");

    // Assert
    assert_eq!(advanced_revision, initial_revision + 1);
}

#[tokio::test]
async fn saved_submission_routes_preserve_the_first_prompt() {
    // Arrange
    let (mut app, _directory, release) = delayed_creation_app(1).await;
    let request = regular_request(&app);
    app.start_session_creation(request, None).await;
    let id = app.sessions.sessions()[0].id.clone();
    let prompt = TurnPrompt::from_text("first submission".to_string());

    // Act
    app.start_session(&id, prompt.clone()).await.expect("save");
    assert!(app.reply(&id, prompt.clone()).await);
    assert!(!app.reply(&id, "replacement").await);
    app.start_staged_session(&id)
        .await
        .expect("setup already running");
    let accepted = app
        .submit_prompt(PromptSubmission {
            prompt: prompt.clone(),
            session_id: id.clone(),
            session_mode: PromptSessionMode::NewRegular,
        })
        .await;
    let rejected = app
        .submit_prompt(PromptSubmission {
            prompt: TurnPrompt::from_text("replacement".to_string()),
            session_id: id.clone(),
            session_mode: PromptSessionMode::NewRegular,
        })
        .await;
    release.notify_one();
    finish_creation(&mut app).await;

    // Assert
    assert!(matches!(
        accepted,
        PromptWorkflowOutcome::ShowSession { .. }
    ));
    assert_eq!(rejected, PromptWorkflowOutcome::KeepPrompt);
    assert!(
        app.services
            .db()
            .sessions()
            .preparation_prompt_operation_status(&id)
            .await
            .expect("operation")
            .is_none()
    );
}

#[tokio::test]
async fn staged_prompt_cannot_be_replaced_while_workspace_is_pending() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let id = app.create_draft_session().await.expect("draft");
    app.stage_draft_message(&id, "saved draft")
        .await
        .expect("stage");
    app.services
        .db()
        .sessions()
        .insert_session_preparation(&id, "main")
        .await
        .expect("prepare");
    app.queue_preparation_prompt(&id, &TurnPrompt::from_text("saved draft".to_string()))
        .await
        .expect("queue");

    // Act
    let replacement = app.stage_draft_message(&id, "replacement").await;
    let submitted = app
        .submit_prompt(PromptSubmission {
            prompt: TurnPrompt::from_text("replacement".to_string()),
            session_id: id.clone().into(),
            session_mode: PromptSessionMode::NewDraft,
        })
        .await;
    let premature = app
        .sessions
        .start_session(&app.services, &id, "premature")
        .await;

    // Assert
    assert!(replacement.is_err());
    assert_eq!(submitted, PromptWorkflowOutcome::KeepPrompt);
    assert!(
        premature
            .expect_err("not ready")
            .to_string()
            .contains("not ready")
    );
    assert_eq!(
        app.sessions.session_for_id(&id).expect("draft").prompt,
        "saved draft"
    );
}

#[tokio::test]
async fn failed_setup_retries_the_saved_prompt_without_a_second_checkout() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let id = app.create_session().await.expect("session");
    app.services
        .db()
        .sessions()
        .update_session_preparation(&id, SessionPreparationState::Failed, Some("interrupted"))
        .await
        .expect("fail");

    // Act
    app.start_session(&id, "retry saved prompt")
        .await
        .expect("retry");
    finish_creation(&mut app).await;
    let preparation = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let preparation = app
                .services
                .db()
                .sessions()
                .load_session_preparation(&id)
                .await
                .expect("load")
                .expect("preparation");
            if preparation.prompt.is_none() {
                break preparation;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("worker must accept the saved prompt");

    // Assert
    assert_eq!(preparation.state, SessionPreparationState::Ready);
    assert!(preparation.prompt.is_none());
    assert!(
        app.services
            .db()
            .sessions()
            .preparation_prompt_operation_status(&id)
            .await
            .expect("operation")
            .is_some()
    );
    assert!(
        app.sessions
            .session_for_id(&id)
            .expect("session")
            .folder
            .is_dir()
    );
}

#[tokio::test]
async fn reservation_failure_returns_an_error_without_starting_checkout() {
    // Arrange
    let (mut app, _directory, pool) = crate::test_support::new_git_test_app_with_pool().await;
    sqlx::query(
        "CREATE TRIGGER reject_reservation BEFORE INSERT ON session_preparation BEGIN SELECT \
         RAISE(ABORT, 'reservation rejected'); END",
    )
    .execute(&pool)
    .await
    .expect("trigger");
    let (sender, receiver) = oneshot::channel();
    let request = regular_request(&app);

    // Act
    app.start_session_creation(request, Some(sender)).await;
    let result = receiver.await.expect("response");

    // Assert
    assert!(
        result
            .expect_err("reservation")
            .to_string()
            .contains("reservation rejected")
    );
    assert!(app.sessions.sessions().is_empty());
    assert!(app.pending_session_creations.is_empty());
}

#[tokio::test]
async fn preparation_prompt_save_rejects_a_concurrent_cancellation() {
    // Arrange
    let (mut app, _directory, pool) = crate::test_support::new_git_test_app_with_pool().await;
    let id = app.create_session().await.expect("session");
    app.services
        .db()
        .sessions()
        .update_session_preparation(&id, SessionPreparationState::Preparing, None)
        .await
        .expect("prepare");
    sqlx::query(
        "CREATE TRIGGER cancel_submission BEFORE UPDATE OF prompt ON session_preparation WHEN \
         NEW.prompt IS NOT NULL BEGIN UPDATE session_preparation SET state = 'canceled' WHERE \
         session_id = NEW.session_id; SELECT RAISE(IGNORE); END",
    )
    .execute(&pool)
    .await
    .expect("trigger");

    // Act
    let result = app
        .queue_preparation_prompt(&id, &TurnPrompt::from_text("unsent".to_string()))
        .await;

    // Assert
    assert!(
        result
            .expect_err("canceled")
            .to_string()
            .contains("canceled")
    );
    assert!(
        app.services
            .db()
            .sessions()
            .load_session_preparation(&id)
            .await
            .expect("load")
            .expect("preparation")
            .prompt
            .is_none()
    );
}

#[tokio::test]
async fn preparation_prompt_save_rejects_a_prompt_that_cannot_be_serialized() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let id = app.create_session().await.expect("session");
    app.services
        .db()
        .sessions()
        .update_session_preparation(&id, SessionPreparationState::Preparing, None)
        .await
        .expect("prepare");
    let prompt = TurnPrompt {
        attachments: vec![TurnPromptAttachment {
            local_image_path: PathBuf::from(OsStr::from_bytes(b"image-\xff.png")),
            placeholder: "[Image #1]".to_string(),
        }],
        ..TurnPrompt::from_text("[Image #1]".to_string())
    };

    // Act
    let result = app.queue_preparation_prompt(&id, &prompt).await;

    // Assert
    assert!(
        result
            .expect_err("unserializable prompt")
            .to_string()
            .contains("invalid UTF-8")
    );
}

#[tokio::test]
async fn workspace_preparation_refresh_tracks_unloaded_sessions_and_ignores_read_failures() {
    // Arrange
    let (mut app, _directory, pool) = crate::test_support::new_git_test_app_with_pool().await;

    // Act
    app.refresh_workspace_preparation("unloaded-session").await;
    sqlx::query("DROP TABLE session_preparation")
        .execute(&pool)
        .await
        .expect("preparation reads should fail");
    app.refresh_workspace_preparation("unreadable-session")
        .await;

    // Assert
    // The active page keeps what it learned for sessions it loads later.
    for session_id in ["unloaded-session", "unreadable-session"] {
        app.sessions
            .push_session(crate::test_support::session_fixture(
                session_id,
                crate::domain::session::Status::Draft,
            ));
    }
    assert_eq!(
        app.sessions.session_worktree_available("unloaded-session"),
        Some(false)
    );
    assert_eq!(
        app.sessions
            .session_worktree_available("unreadable-session"),
        None
    );
}

#[tokio::test]
async fn incremental_registration_is_idempotent_and_rejects_missing_metadata() {
    // Arrange
    let (mut app, _directory, pool) = crate::test_support::new_git_test_app_with_pool().await;
    let id = app.create_session().await.expect("session");

    // Act
    app.sessions
        .register_created_session(&app.services, &id, &app.projects)
        .await
        .expect("existing");
    app.services
        .db()
        .sessions()
        .update_session_preparation(&id, SessionPreparationState::Failed, Some("interrupted"))
        .await
        .expect("fail");
    app.refresh_sessions_now().await;
    app.refresh_sessions_now().await;
    let notice = app
        .sessions
        .session_for_id(&id)
        .expect("session")
        .transient_messages
        .get(crate::domain::transient_message::TransientMessageSlot::WorkspacePreparation)
        .cloned();
    app.sessions.state_mut().replace_sessions(Vec::new());
    sqlx::query("DELETE FROM session WHERE id = ?")
        .bind(&id)
        .execute(&pool)
        .await
        .expect("metadata");
    let missing = app
        .sessions
        .register_created_session(&app.services, &id, &app.projects)
        .await;

    // Assert
    assert!(notice.is_some());
    assert!(matches!(
        missing,
        Err(crate::app::session::SessionError::NotFound)
    ));
    assert!(app.sessions.sessions().is_empty());
}

/// Reserves a session of `project_id` whose workspace is ready and whose
/// saved first prompt cannot be read, so dispatching it fails at once
/// without starting a turn, which shows that the dispatch ran.
async fn reserve_ready_session_with_unreadable_prompt(app: &mut App, project_id: i64) -> String {
    let settings = app
        .sessions
        .resolve_session_creation_settings(&app.services, project_id, None)
        .await
        .expect("settings");
    let session_id = SessionManager::reserve_session(&app.services, project_id, "main", settings)
        .await
        .expect("reserve");
    app.services
        .db()
        .sessions()
        .save_preparation_prompt(&session_id, "invalid json")
        .await
        .expect("save");
    app.services
        .db()
        .sessions()
        .update_session_preparation(&session_id, SessionPreparationState::Ready, None)
        .await
        .expect("ready");

    session_id
}

/// Registers the new session `session_id` of `project_id` and completes
/// its creation as workspace setup does.
async fn finish_reserved_creation(app: &mut App, project_id: i64, session_id: &str) {
    app.finish_api_session_creation(session_id).await;
    app.pending_session_creations.insert(
        session_id.to_string(),
        PendingSessionCreation {
            project_id,
            response_tx: None,
            session_id: Some(session_id.to_string()),
        },
    );
    app.complete_session_creation(session_id, Ok(session_id.to_string()))
        .await;
}

#[tokio::test]
async fn a_new_session_of_a_viewed_project_joins_its_page_and_dispatches_its_saved_prompt() {
    // Arrange
    let (mut app, directory) = crate::test_support::new_test_app().await;
    let viewed_project_id = add_listed_project(&mut app, &directory, "viewed").await;
    let unloaded_project_id = add_listed_project(&mut app, &directory, "unloaded").await;
    app.ensure_project_page(viewed_project_id)
        .await
        .expect("listed page should load");
    let viewed_session_id =
        reserve_ready_session_with_unreadable_prompt(&mut app, viewed_project_id).await;
    let unloaded_session_id =
        reserve_ready_session_with_unreadable_prompt(&mut app, unloaded_project_id).await;

    // Act
    finish_reserved_creation(&mut app, viewed_project_id, &viewed_session_id).await;
    finish_reserved_creation(&mut app, unloaded_project_id, &unloaded_session_id).await;
    let viewed_page_session_ids = app
        .sessions
        .state()
        .viewed_page(viewed_project_id)
        .map(|page| {
            page.sessions()
                .iter()
                .map(|session| session.id.to_string())
                .collect::<Vec<_>>()
        });
    let is_unloaded_session_loaded = app.sessions.session_for_id(&unloaded_session_id).is_some();
    let waiting_state = preparation_state(&app, &unloaded_session_id).await;
    app.ensure_project_page(unloaded_project_id)
        .await
        .expect("listed page should load");

    // Assert
    assert_eq!(
        viewed_page_session_ids,
        Some(vec![viewed_session_id.clone()])
    );
    assert_eq!(
        preparation_state(&app, &viewed_session_id).await,
        SessionPreparationState::Failed
    );
    // A session of a project with no loaded page waits for that page, then
    // joins it and has its prompt dispatched once it loads.
    assert!(!is_unloaded_session_loaded);
    assert_eq!(waiting_state, SessionPreparationState::Ready);
    assert!(app.sessions.session_for_id(&unloaded_session_id).is_some());
    assert_eq!(
        preparation_state(&app, &unloaded_session_id).await,
        SessionPreparationState::Failed
    );
    assert!(app.sessions.sessions().is_empty());
    assert!(matches!(app.mode, AppMode::List));
}

/// Returns the stored workspace-preparation state of `session_id`.
async fn preparation_state(app: &App, session_id: &str) -> SessionPreparationState {
    app.services
        .db()
        .sessions()
        .load_session_preparation(session_id)
        .await
        .expect("load")
        .expect("preparation")
        .state
}

#[tokio::test]
async fn prepared_fork_reply_uses_one_durable_handoff() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let source = app.create_session().await.expect("source");
    crate::test_support::set_session_status_for_test(&mut app, &source, Status::Review);
    let id = app
        .sessions
        .fork_session(&app.services, &source)
        .await
        .expect("fork");
    app.sessions
        .register_created_session(&app.services, &id, &app.projects)
        .await
        .expect("register");
    let prompt = TurnPrompt::from_text("continue frozen history".to_string());
    app.services
        .db()
        .sessions()
        .save_preparation_prompt(&id, &serde_json::to_string(&prompt).expect("json"))
        .await
        .expect("save");

    // Act
    app.run_prepared_prompt(&id).await.expect("reply");
    app.run_prepared_prompt(&id).await.expect("acknowledged");
    app.run_prepared_prompt("missing").await.expect("deleted");

    // Assert
    assert!(
        app.services
            .db()
            .sessions()
            .preparation_prompt_operation_status(&id)
            .await
            .expect("operation")
            .is_some()
    );
    assert!(
        app.services
            .db()
            .sessions()
            .load_session_preparation(&id)
            .await
            .expect("load")
            .expect("preparation")
            .prompt
            .is_none()
    );
}

#[tokio::test]
async fn failed_fork_handoff_retains_prompt_for_retry() {
    // Arrange
    let (mut app, _directory, pool) = crate::test_support::new_git_test_app_with_pool().await;
    let id = app.create_session().await.expect("session");
    crate::test_support::set_session_status_for_test(&mut app, &id, Status::Review);
    let prompt = TurnPrompt::from_text("retained reply".to_string());
    app.services
        .db()
        .sessions()
        .save_preparation_prompt(&id, &serde_json::to_string(&prompt).expect("json"))
        .await
        .expect("save");
    sqlx::query(
        "CREATE TRIGGER reject_handoff BEFORE INSERT ON session_operation BEGIN SELECT \
         RAISE(ABORT, 'handoff rejected'); END",
    )
    .execute(&pool)
    .await
    .expect("trigger");

    // Act
    let rejected = app.run_prepared_prompt(&id).await;
    crate::test_support::set_session_status_for_test(&mut app, &id, Status::Done);
    let finished = app.run_prepared_prompt(&id).await;

    // Assert
    assert!(
        rejected
            .expect_err("handoff")
            .to_string()
            .contains("Could not start")
    );
    assert!(
        finished
            .expect_err("finished")
            .to_string()
            .contains("existing turn")
    );
    assert!(
        app.services
            .db()
            .sessions()
            .load_session_preparation(&id)
            .await
            .expect("load")
            .expect("preparation")
            .prompt
            .is_some()
    );
}

#[tokio::test]
async fn prepared_draft_prompt_rechecks_staged_draft_readiness() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let id = app.create_draft_session().await.expect("draft");
    app.stage_draft_message(&id, "child prompt")
        .await
        .expect("stage");
    app.services
        .db()
        .sessions()
        .insert_session_preparation(&id, "main")
        .await
        .expect("prepare");
    app.queue_preparation_prompt(&id, &TurnPrompt::from_text("child prompt".to_string()))
        .await
        .expect("save");
    app.services
        .db()
        .sessions()
        .update_session_preparation(&id, SessionPreparationState::Ready, None)
        .await
        .expect("ready");
    app.sessions
        .state_mut()
        .session_mut_for_id(&id)
        .expect("draft session")
        .prompt
        .clear();

    // Act
    let result = app.run_prepared_prompt(&id).await;

    // Assert
    assert!(
        result
            .expect_err("draft is no longer staged")
            .to_string()
            .contains("no longer ready to start")
    );
    assert!(
        app.services
            .db()
            .sessions()
            .preparation_prompt_operation_status(&id)
            .await
            .expect("operation")
            .is_none()
    );
}

#[tokio::test]
async fn ready_staged_draft_keeps_the_existing_ready_workspace() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let id = app.create_draft_session().await.expect("draft");
    app.stage_draft_message(&id, "ready draft")
        .await
        .expect("stage");
    app.services
        .db()
        .sessions()
        .insert_session_preparation(&id, "main")
        .await
        .expect("prepare");
    SessionManager::prepare_reserved_session(&app.services, &id)
        .await
        .expect("checkout");

    // Act
    app.start_staged_session(&id).await.expect("start");

    // Assert
    assert!(app.pending_session_creations.is_empty());
    assert_eq!(
        app.sessions.session_for_id(&id).expect("session").prompt,
        "ready draft"
    );
}

#[tokio::test]
async fn deletion_during_preparation_cancels_before_cleanup() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let first = app.create_session().await.expect("session");
    let second = app.create_session().await.expect("session");
    for id in [&first, &second] {
        app.services
            .db()
            .sessions()
            .update_session_preparation(id, SessionPreparationState::Preparing, None)
            .await
            .expect("preparing");
        app.refresh_workspace_preparation(id).await;
    }

    // Act
    let index = app
        .sessions
        .sessions()
        .iter()
        .position(|session| session.id == first);
    app.sessions.select_session_index(index);
    app.delete_selected_session_deferred_cleanup().await;
    let index = app
        .sessions
        .sessions()
        .iter()
        .position(|session| session.id == second);
    app.sessions.select_session_index(index);
    app.sessions
        .delete_selected_session_deferred_cleanup(&app.projects, &app.services)
        .await;

    // Assert
    for id in [&first, &second] {
        assert!(
            app.services
                .db()
                .sessions()
                .load_session(id)
                .await
                .expect("load")
                .is_some()
        );
        assert_eq!(
            app.services
                .db()
                .sessions()
                .load_session_preparation(id)
                .await
                .expect("load")
                .expect("preparation")
                .state,
            SessionPreparationState::Canceled
        );
    }
}

#[tokio::test]
async fn failed_cancellation_does_not_delete_a_preparing_session() {
    // Arrange
    let (mut app, _directory, pool) = crate::test_support::new_git_test_app_with_pool().await;
    let id = app.create_session().await.expect("session");
    app.services
        .db()
        .sessions()
        .update_session_preparation(&id, SessionPreparationState::Preparing, None)
        .await
        .expect("preparing");
    app.refresh_workspace_preparation(&id).await;
    sqlx::query(
        "CREATE TRIGGER reject_cancellation BEFORE UPDATE OF state ON session_preparation BEGIN \
         SELECT RAISE(ABORT, 'cancel rejected'); END",
    )
    .execute(&pool)
    .await
    .expect("trigger");

    // Act
    app.sessions
        .delete_selected_session_deferred_cleanup(&app.projects, &app.services)
        .await;

    // Assert
    assert!(
        app.services
            .db()
            .sessions()
            .load_session(&id)
            .await
            .expect("load")
            .is_some()
    );
    assert!(app.sessions.session_for_id(&id).is_some());
}

#[tokio::test]
async fn late_ready_completion_cannot_dispatch_a_canceled_prompt() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let id = app.create_session().await.expect("session");
    let prompt = TurnPrompt::from_text("never dispatch".to_string());
    app.services
        .db()
        .sessions()
        .save_preparation_prompt(&id, &serde_json::to_string(&prompt).expect("json"))
        .await
        .expect("save");
    app.services
        .db()
        .sessions()
        .update_session_preparation(&id, SessionPreparationState::Canceled, None)
        .await
        .expect("cancel");

    // Act
    app.dispatch_prepared_prompt(&id).await;

    // Assert
    assert!(
        app.services
            .db()
            .sessions()
            .preparation_prompt_operation_status(&id)
            .await
            .expect("operation")
            .is_none()
    );
    assert!(
        app.services
            .db()
            .sessions()
            .load_session_preparation(&id)
            .await
            .expect("load")
            .expect("preparation")
            .prompt
            .is_some()
    );
}

#[tokio::test]
async fn delayed_creation_allows_input_and_rendering_without_stealing_navigation() {
    // Arrange
    let (mut app, _directory, release) = delayed_creation_app(1).await;
    let request = regular_request(&app);
    let presentation = PresentationState::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal");

    // Act
    tokio::time::timeout(
        Duration::from_secs(1),
        app.start_session_creation(request, None),
    )
    .await
    .expect("creation must return before Git finishes");
    assert!(matches!(app.mode, AppMode::Prompt { .. }));
    app.mode = AppMode::List;
    crate::runtime::mode::list::handle(
        &mut app,
        KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
    )
    .await
    .expect("help input");
    terminal
        .draw(|frame| {
            presentation.render(
                &app.view_snapshot(),
                frame,
                ColorSupport::Enabled,
                Instant::now(),
            );
        })
        .expect("draw help");

    // Assert
    assert!(matches!(app.mode, AppMode::Help { .. }));
    assert_eq!(app.pending_session_creations.len(), 1);
    assert!(
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .any(|cell| cell.symbol() == "?")
    );
    release.notify_one();
    finish_creation(&mut app).await;
    assert!(matches!(app.mode, AppMode::Help { .. }));
}

#[tokio::test]
async fn delayed_api_creation_allows_other_commands_before_answering() {
    // Arrange
    let (mut app, _directory, release) = delayed_creation_app(1).await;
    let (response_tx, mut response_rx) = oneshot::channel();
    let request = regular_request(&app);
    let (lookup_tx, lookup_rx) = oneshot::channel();

    // Act
    tokio::time::timeout(
        Duration::from_secs(1),
        app.apply_session_runtime_command(SessionRuntimeCommand::Mutation(SessionCommand::new(
            CommandInitiator::SessionApi,
            CommandDelivery::Create {
                request,
                response_tx: Some(response_tx),
            },
        ))),
    )
    .await
    .expect("command must return before Git finishes");
    app.apply_session_runtime_command(SessionRuntimeCommand::Session {
        initiator: CommandInitiator::SessionApi,
        query: SessionQuery::Get {
            response_tx: lookup_tx,
        },
        session_id: "missing".into(),
    })
    .await;

    // Assert
    assert!(
        lookup_rx
            .await
            .expect("lookup response")
            .expect("lookup")
            .is_none()
    );
    assert!(matches!(
        response_rx.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert!(matches!(app.mode, AppMode::List));
    release.notify_one();
    finish_creation(&mut app).await;
    let session_id = response_rx
        .await
        .expect("creation response")
        .expect("reserved session");
    let preparation = app
        .services
        .db()
        .sessions()
        .load_session_preparation(&session_id)
        .await
        .expect("load")
        .expect("row");
    assert_eq!(preparation.state, SessionPreparationState::Failed);
    assert!(
        preparation
            .error
            .expect("setup error")
            .contains("delayed creation failed")
    );
    assert!(app.sessions.session_for_id(&session_id).is_some());
}

#[tokio::test]
async fn failed_api_setup_retries_its_reserved_session_through_the_first_message() {
    // Arrange
    let (mut app, _directory, release) = delayed_creation_app_with_attempts(2, 2).await;
    let (response_tx, response_rx) = oneshot::channel();
    let request = regular_request(&app);

    // Act
    app.apply_session_runtime_command(SessionRuntimeCommand::Mutation(SessionCommand::new(
        CommandInitiator::SessionApi,
        CommandDelivery::Create {
            request,
            response_tx: Some(response_tx),
        },
    )))
    .await;
    release.notify_one();
    finish_creation(&mut app).await;
    let session_id = response_rx
        .await
        .expect("response")
        .expect("reserved session");
    let (response_tx, response_rx) = oneshot::channel();
    app.apply_session_runtime_command(SessionRuntimeCommand::Mutation(SessionCommand::new(
        CommandInitiator::SessionApi,
        CommandDelivery::Admission {
            request: SessionMutation::SendMessage {
                images: Vec::new(),
                message: "retry this session".to_string(),
                session_id: session_id.clone(),
            },
            response_tx: Some(response_tx),
        },
    )))
    .await;
    response_rx
        .await
        .expect("message response")
        .expect("saved message");
    release.notify_one();
    finish_creation(&mut app).await;
    let preparations = app
        .services
        .db()
        .sessions()
        .load_session_preparations(app.active_project_id())
        .await
        .expect("preparations");

    // Assert
    assert_eq!(preparations.len(), 1);
    assert_eq!(preparations[0].session_id, session_id.as_str());
    assert_eq!(preparations[0].state, SessionPreparationState::Failed);
    let prompt: TurnPrompt =
        serde_json::from_str(preparations[0].prompt.as_deref().expect("saved prompt"))
            .expect("prompt");
    assert_eq!(prompt.text, "retry this session");
    assert_eq!(app.sessions.sessions().len(), 1);
}

#[tokio::test]
async fn cancellation_cleans_a_workspace_that_finishes_at_the_cancel_transition() {
    // Arrange
    let (mut app, directory, pool) = crate::test_support::new_git_test_app_with_pool().await;
    let session_id = app.create_session().await.expect("session");
    let folder = app
        .sessions
        .session_for_id(&session_id)
        .expect("session")
        .folder
        .clone();
    app.services
        .db()
        .sessions()
        .update_session_preparation(&session_id, SessionPreparationState::Preparing, None)
        .await
        .expect("preparing");
    app.refresh_workspace_preparation(&session_id).await;
    sqlx::query(
        "CREATE TRIGGER finish_before_cancel BEFORE UPDATE OF state ON session_preparation WHEN \
         OLD.state = 'preparing' AND NEW.state = 'canceled' BEGIN UPDATE session_preparation SET \
         state = 'ready' WHERE session_id = OLD.session_id; SELECT RAISE(IGNORE); END",
    )
    .execute(&pool)
    .await
    .expect("completion race");

    // Act
    app.cancel_session(&session_id).await.expect("cancel");
    app.wait_for_background_cleanup_tasks().await;
    let preparation = app
        .services
        .db()
        .sessions()
        .load_session_preparation(&session_id)
        .await
        .expect("load")
        .expect("row");
    let branch = app
        .services
        .git_client()
        .ref_hash(
            directory.path().to_path_buf(),
            crate::app::session::session_branch(&session_id),
        )
        .await;

    // Assert
    assert_eq!(preparation.state, SessionPreparationState::Canceled);
    assert!(!folder.exists());
    assert!(branch.is_err());
}

#[tokio::test]
async fn completion_preserves_composer_input_and_saved_prompt_on_failure() {
    // Arrange
    let (mut app, _directory, release) = delayed_creation_app(1).await;
    let request = regular_request(&app);
    app.start_session_creation(request, None).await;
    let session_id = app.sessions.sessions()[0].id.clone();
    if let AppMode::Prompt { input, .. } = &mut app.mode {
        input.reset_text("still typing".to_string());
    }
    let prompt = TurnPrompt::from_text("saved early".to_string());

    // Act
    assert!(
        app.queue_preparation_prompt(&session_id, &prompt)
            .await
            .expect("queue")
    );
    assert!(
        app.queue_preparation_prompt(&session_id, &prompt)
            .await
            .expect("duplicate")
    );
    let other_prompt = TurnPrompt::from_text("do not overwrite".to_string());
    assert!(
        app.queue_preparation_prompt(&session_id, &other_prompt)
            .await
            .is_err()
    );
    release.notify_one();
    finish_creation(&mut app).await;
    let preparation = app
        .services
        .db()
        .sessions()
        .load_session_preparation(&session_id)
        .await
        .expect("load")
        .expect("preparation");

    // Assert
    assert_eq!(preparation.state, SessionPreparationState::Failed);
    assert_eq!(
        serde_json::from_str::<TurnPrompt>(&preparation.prompt.expect("saved")).expect("decode"),
        prompt
    );
    assert!(matches!(&app.mode, AppMode::Prompt { input, .. } if input.text() == "still typing"));
    assert!(app.sessions.session_for_id(&session_id).is_some());
}

#[tokio::test]
async fn recovered_handoff_never_replays_an_already_accepted_turn() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let session_id = app.create_session().await.expect("session");
    let prompt = TurnPrompt::from_text("saved prompt".to_string());
    app.services
        .db()
        .sessions()
        .save_preparation_prompt(
            &session_id,
            &serde_json::to_string(&prompt).expect("serialize"),
        )
        .await
        .expect("save");
    let operation_id = format!("workspace:{session_id}");
    app.services
        .db()
        .operations()
        .insert_session_operation(&operation_id, &session_id, "run")
        .await
        .expect("accepted turn");

    // Act
    app.run_prepared_prompt(&session_id)
        .await
        .expect("recover queued handoff");
    assert!(
        app.services
            .db()
            .sessions()
            .load_session_preparation(&session_id)
            .await
            .expect("load queued prompt")
            .expect("preparation")
            .prompt
            .is_some()
    );
    app.services
        .db()
        .sessions()
        .save_preparation_prompt(
            &session_id,
            &serde_json::to_string(&prompt).expect("serialize"),
        )
        .await
        .expect("simulate interrupted acknowledgement");
    app.services
        .db()
        .operations()
        .mark_session_operation_done(&operation_id)
        .await
        .expect("complete turn");
    app.run_prepared_prompt(&session_id)
        .await
        .expect("acknowledge prior turn");
    app.services
        .db()
        .sessions()
        .save_preparation_prompt(
            &session_id,
            &serde_json::to_string(&prompt).expect("serialize"),
        )
        .await
        .expect("simulate acknowledgement retry with an existing transcript");
    app.run_prepared_prompt(&session_id)
        .await
        .expect("recover without duplicating the existing transcript");
    let preparation = app
        .services
        .db()
        .sessions()
        .load_session_preparation(&session_id)
        .await
        .expect("load")
        .expect("row");
    let messages = app
        .services
        .db()
        .sessions()
        .load_session_messages(&session_id)
        .await
        .expect("messages");

    // Assert
    assert!(preparation.prompt.is_none());
    let user_prompts: Vec<_> = messages
        .iter()
        .filter(|message| message.kind == "user_prompt")
        .map(|message| message.content.as_str())
        .collect();
    assert_eq!(user_prompts, vec![prompt.transcript_text().as_str()]);
}

#[tokio::test]
async fn invalid_saved_prompt_is_retained_with_retry_feedback() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let session_id = app.create_session().await.expect("session");
    app.services
        .db()
        .sessions()
        .save_preparation_prompt(&session_id, "invalid json")
        .await
        .expect("save corrupt payload");

    // Act
    app.resume_ready_workspace_prompts(app.active_project_id())
        .await;
    let preparation = app
        .services
        .db()
        .sessions()
        .load_session_preparation(&session_id)
        .await
        .expect("load")
        .expect("row");

    // Assert
    assert_eq!(preparation.state, SessionPreparationState::Failed);
    assert_eq!(preparation.prompt.as_deref(), Some("invalid json"));
    assert!(preparation.error.is_some());
    assert!(
        app.sessions
            .session_for_id(&session_id)
            .expect("session")
            .transient_messages
            .get(crate::domain::transient_message::TransientMessageSlot::WorkspacePreparation)
            .is_some()
    );
}

#[tokio::test]
async fn background_creation_traces_workspace_preparation_under_a_session_create_root() {
    // Arrange
    let (_provider_guard, exporter) = capture_spans().await;
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let request = regular_request(&app);

    // Act
    app.start_session_creation(request, None).await;
    let session_id = app.sessions.sessions()[0].id.clone();
    finish_creation(&mut app).await;

    // Assert
    let root = finished_span(&exporter, "session.create", SpanId::INVALID);
    assert_span_attributes(
        &root,
        "completed",
        &[KeyValue::new("agentty.session.id", session_id.to_string())],
    );
    let preparation = finished_span(&exporter, "workspace.prepare", root.span_context.span_id());
    assert_span_attributes(&preparation, "completed", &[]);
}

#[tokio::test]
async fn canceled_checkout_ends_its_session_create_root_as_canceled() {
    // Arrange
    let (_provider_guard, exporter) = capture_spans().await;
    let (mut app, _directory, release) = delayed_creation_app(2).await;
    let request = regular_request(&app);
    app.start_session_creation(request, None).await;
    let session_id = app.sessions.sessions()[0].id.clone();

    // Act
    app.cancel_session(&session_id)
        .await
        .expect("cancel preparation");
    release.notify_one();
    finish_creation(&mut app).await;

    // Assert
    let root = finished_span(&exporter, "session.create", SpanId::INVALID);
    assert_span_attributes(
        &root,
        "canceled",
        &[KeyValue::new("agentty.session.id", session_id.to_string())],
    );
}

#[tokio::test]
async fn fork_checkout_runs_under_a_session_fork_root() {
    // Arrange
    let (_provider_guard, exporter) = capture_spans().await;
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let source_id = app.create_session().await.expect("source");
    crate::test_support::set_session_status_for_test(&mut app, &source_id, Status::Review);

    // Act
    let fork_id = app.fork_session(&source_id).await.expect("fork");
    crate::test_support::finish_session_creation_tasks(&mut app).await;

    // Assert
    let root = finished_span(&exporter, "session.fork", SpanId::INVALID);
    assert_span_attributes(
        &root,
        "completed",
        &[KeyValue::new("agentty.session.id", fork_id)],
    );
    finished_span(&exporter, "workspace.prepare", root.span_context.span_id());
}

#[tokio::test]
async fn cancellation_during_checkout_prevents_saved_prompt_dispatch() {
    // Arrange
    let (mut app, _directory, release) = delayed_creation_app(2).await;
    let request = regular_request(&app);
    app.start_session_creation(request, None).await;
    let session_id = app.sessions.sessions()[0].id.clone();
    let prompt = TurnPrompt::from_text("do not launch after cancel".to_string());
    app.queue_preparation_prompt(&session_id, &prompt)
        .await
        .expect("save prompt");

    // Act
    app.cancel_session(&session_id)
        .await
        .expect("cancel preparation");
    release.notify_one();
    finish_creation(&mut app).await;
    app.wait_for_background_cleanup_tasks().await;
    let preparation = app
        .services
        .db()
        .sessions()
        .load_session_preparation(&session_id)
        .await
        .expect("load")
        .expect("row");
    let operation = app
        .services
        .db()
        .sessions()
        .preparation_prompt_operation_status(&session_id)
        .await
        .expect("handoff lookup");

    // Assert
    assert_eq!(preparation.state, SessionPreparationState::Canceled);
    assert!(operation.is_none());
    assert!(app.pending_session_creations.is_empty());
}

#[tokio::test]
async fn canceled_preparation_rejects_retry_and_late_submissions() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let session_id = app.create_session().await.expect("session");
    let prompt = TurnPrompt::from_text("late prompt".to_string());
    app.services
        .db()
        .sessions()
        .update_session_preparation(&session_id, SessionPreparationState::Canceled, None)
        .await
        .expect("cancel");

    // Act
    let submission = app.queue_preparation_prompt(&session_id, &prompt).await;
    let retry = app
        .retry_workspace_preparation(&session_id, "session.create")
        .await;
    app.refresh_workspace_preparation(&session_id).await;

    // Assert
    assert!(
        submission
            .expect_err("canceled submission")
            .to_string()
            .contains("canceled")
    );
    assert!(
        retry
            .expect_err("canceled retry")
            .to_string()
            .contains("canceled")
    );
    assert!(app.pending_session_creations.is_empty());
}

#[tokio::test]
async fn creation_rejection_preserves_typed_api_error_even_when_caller_disconnects() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    let (response_tx, response_rx) = oneshot::channel();
    let request = CreateSessionRequest {
        inherit_from_session_id: Some("missing".into()),
        ..regular_request(&app)
    };

    // Act
    app.start_session_creation(request, Some(response_tx)).await;
    let result = response_rx.await.expect("creation response");
    let (response_tx, response_rx) = oneshot::channel();
    drop(response_rx);
    app.pending_session_creations.insert(
        "disconnected".to_string(),
        PendingSessionCreation {
            project_id: app.active_project_id(),
            session_id: None,
            response_tx: Some(response_tx),
        },
    );
    app.complete_session_creation("disconnected", Err(SessionError::NotFound))
        .await;

    // Assert
    assert_eq!(result, Err(SessionError::NotFound));
    assert!(app.pending_session_creations.is_empty());
}

#[tokio::test]
async fn claimed_sync_session_persistence_rejects_false_rows_and_rolls_back_on_error() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    let project_id = app.active_project_id();
    let settings = app
        .sessions
        .resolve_session_creation_settings(&app.services, project_id, None)
        .await
        .expect("settings");
    let session_id = SessionManager::reserve_session(&app.services, project_id, "main", settings)
        .await
        .expect("reserve session");
    let db = app.services.db();
    let start = crate::infra::platform::SyncStart {
        claim_id: crate::infra::platform::ClaimId::new("clm_rollback".to_string()),
        created: false,
        in_progress: Vec::new(),
        task: crate::infra::platform::SyncTask {
            context: None,
            milestone: None,
            number: 14,
            project: "agentty".to_string(),
            title: "Rollback test".to_string(),
            url: None,
        },
    };
    db.platform_tasks()
        .begin_platform_task(crate::infra::db::NewPlatformTask {
            brief: "Existing",
            platform_url: "https://platform.example",
            session_id: &session_id,
            title: "Existing",
        })
        .await
        .expect("seed existing task row");

    // Act
    let persist_err =
        super::persist_claimed_sync_session(db, &session_id, "https://platform.example", &start)
            .await
            .expect_err("duplicate task row should fail persistence");
    let rolled_back = super::rollback_failed_session::<()>(db, &session_id, Err(persist_err)).await;

    // Assert
    assert!(rolled_back.is_err());
    assert!(
        db.sessions()
            .load_session_project_id(&session_id)
            .await
            .expect("load session")
            .is_none()
    );
}
