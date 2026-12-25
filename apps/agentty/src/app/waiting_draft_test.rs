//! Tests that a draft's saved first prompt starts whatever reloads the
//! session list while its workspace is set up.

use super::PendingSessionCreation;
use crate::app::test_support::add_listed_project;
use crate::app::{App, AppEvent, SessionManager};
use crate::domain::session::Status;
use crate::domain::turn_prompt::TurnPrompt;
use crate::infra::db::{SessionPreparationRow, SessionPreparationState};
use crate::presentation::app_mode::AppMode;

/// First prompt every draft of this suite saves.
const FIRST_PROMPT: &str = "explain the parser";

/// Creates a draft whose saved first prompt waits for its workspace while the
/// terminal shows the session list. No worker owns the setup, so a test
/// decides when it completes.
async fn waiting_draft(app: &mut App) -> String {
    app.mode = AppMode::List;
    let session_id = app.create_draft_session().await.expect("draft");
    app.stage_draft_message(&session_id, FIRST_PROMPT)
        .await
        .expect("stage");
    app.services
        .db()
        .sessions()
        .insert_session_preparation(&session_id, "main")
        .await
        .expect("prepare");
    let is_saved = app
        .queue_preparation_prompt(
            &session_id,
            &TurnPrompt::from_text(FIRST_PROMPT.to_string()),
        )
        .await
        .expect("save");
    assert!(is_saved);

    session_id
}

/// Applies a generated title to the draft as its background task does.
async fn deliver_generated_title(app: &mut App, session_id: &str) {
    let sessions = app.services.db().sessions();
    let generation = sessions
        .begin_session_title_generation(session_id, false)
        .await
        .expect("claim title")
        .expect("title generation");
    let is_applied = sessions
        .update_session_title_for_generation(session_id, generation, "Parser overview")
        .await
        .expect("title");
    assert!(is_applied);
    app.apply_app_events(AppEvent::RefreshSessions).await;
}

/// Sets the draft's workspace up and delivers its completion.
async fn complete_workspace(app: &mut App, session_id: &str) {
    SessionManager::prepare_reserved_session(&app.services, session_id)
        .await
        .expect("workspace");
    app.pending_session_creations.insert(
        session_id.to_string(),
        PendingSessionCreation {
            project_id: app.active_project_id(),
            response_tx: None,
            session_id: Some(session_id.to_string()),
        },
    );
    app.complete_session_creation(session_id, Ok(session_id.to_string()))
        .await;
}

async fn load_preparation(app: &App, session_id: &str) -> SessionPreparationRow {
    app.services
        .db()
        .sessions()
        .load_session_preparation(session_id)
        .await
        .expect("load")
        .expect("preparation")
}

/// Asserts that the session's worker accepts the saved first prompt, which
/// acknowledges it in the store.
async fn assert_first_prompt_starts(app: &App, session_id: &str) {
    let preparation = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let preparation = load_preparation(app, session_id).await;
            if preparation.prompt.is_none() || preparation.state == SessionPreparationState::Failed
            {
                break preparation;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the saved prompt must be handed off");

    assert_eq!(preparation.error, None);
    assert_eq!(preparation.state, SessionPreparationState::Ready);
    assert_eq!(preparation.prompt, None);
}

#[tokio::test]
async fn a_first_prompt_starts_when_the_generated_title_arrives_before_the_workspace() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let session_id = waiting_draft(&mut app).await;

    // Act
    deliver_generated_title(&mut app, &session_id).await;
    let reloaded = app.sessions.session_for_id(&session_id).expect("draft");
    let title = reloaded.title.clone();
    let waiting_prompt = reloaded.prompt.clone();
    complete_workspace(&mut app, &session_id).await;

    // Assert
    assert_first_prompt_starts(&app, &session_id).await;
    assert_eq!(title.as_deref(), Some("Parser overview"));
    assert_eq!(waiting_prompt, FIRST_PROMPT);
}

#[tokio::test]
async fn a_first_prompt_starts_when_the_generated_title_arrives_after_the_workspace() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_git_test_app().await;
    let session_id = waiting_draft(&mut app).await;

    // Act
    complete_workspace(&mut app, &session_id).await;
    deliver_generated_title(&mut app, &session_id).await;

    // Assert
    assert_first_prompt_starts(&app, &session_id).await;
    let reloaded = app.sessions.session_for_id(&session_id).expect("draft");
    assert_eq!(reloaded.title.as_deref(), Some("Parser overview"));
}

#[tokio::test]
async fn a_draft_first_prompt_starts_when_the_user_returns_to_its_project() {
    // Arrange
    let (mut app, directory) = crate::test_support::new_git_test_app().await;
    let project_id = app.active_project_id();
    let other_project_id = add_listed_project(&mut app, &directory, "other").await;
    let session_id = waiting_draft(&mut app).await;

    // Act
    app.switch_project(other_project_id)
        .await
        .expect("open the other project");
    complete_workspace(&mut app, &session_id).await;
    let state_while_away = load_preparation(&app, &session_id).await.state;
    app.switch_project(project_id).await.expect("return");

    // Assert
    assert_eq!(state_while_away, SessionPreparationState::Ready);
    assert_first_prompt_starts(&app, &session_id).await;
}

#[tokio::test]
async fn a_failed_staged_draft_query_keeps_the_loaded_session_list() {
    // Arrange
    let (mut app, _directory, pool) = crate::test_support::new_git_test_app_with_pool().await;
    let session_id = waiting_draft(&mut app).await;
    // Only the staged draft query reads this column during a list load.
    sqlx::query("ALTER TABLE session DROP COLUMN draft_attachments")
        .execute(&pool)
        .await
        .expect("break the staged draft query");

    // Act
    app.apply_app_events(AppEvent::RefreshSessions).await;

    // Assert
    let session = app.sessions.session_for_id(&session_id).expect("draft");
    assert_eq!(session.status, Status::Draft);
    assert_eq!(session.prompt, FIRST_PROMPT);
}

#[tokio::test]
async fn an_unreadable_staged_draft_does_not_empty_its_project() {
    // Arrange
    let (mut app, directory, pool) = crate::test_support::new_git_test_app_with_pool().await;
    let project_id = app.active_project_id();
    let other_project_id = add_listed_project(&mut app, &directory, "other").await;
    let unreadable_id = waiting_draft(&mut app).await;
    let readable_id = waiting_draft(&mut app).await;
    sqlx::query("UPDATE session SET draft_attachments = X'FF' WHERE id = ?")
        .bind(&unreadable_id)
        .execute(&pool)
        .await
        .expect("corrupt attachments");

    // Act
    app.switch_project(other_project_id)
        .await
        .expect("open the other project");
    app.switch_project(project_id).await.expect("return");

    // Assert
    let readable = app.sessions.session_for_id(&readable_id).expect("readable");
    assert_eq!(readable.prompt, FIRST_PROMPT);
    assert!(app.sessions.session_for_id(&unreadable_id).is_some());
}
