//! Key routing of the prompt that confirms where a project publishes.

use ag_git::RemoteAddresses;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::handle;
use crate::domain::session::SessionId;
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode};
use crate::presentation::remote_confirmation::{
    RemoteConfirmation, RemoteConfirmedAction, RemotePrompt,
};
use crate::runtime::EventResult;
use crate::test_support;

/// The address the prompt shows.
const SHOWN_URL: &str = "https://example.com/team/repo.git";

/// The prompt over a session with `shown` recorded, holding back a sync.
fn confirmation_mode(session_id: &str) -> AppMode {
    let confirmation = RemoteConfirmation::new(
        SessionId::from(session_id),
        (
            Some(RemoteAddresses {
                fetch_url: SHOWN_URL.to_string(),
                push_urls: vec![SHOWN_URL.to_string()],
            }),
            None,
        ),
        false,
        RemoteConfirmedAction::Sync,
    );
    confirmation.mark_shown(true);

    AppMode::RemoteConfirmation {
        confirmation: Box::new(confirmation),
        restore_view: ConfirmationViewMode {
            scroll_offset: Some(2),
            session_id: SessionId::from(session_id),
        },
    }
}

/// A key press without modifiers.
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[tokio::test]
async fn an_unrelated_key_keeps_the_prompt_open() {
    // Arrange
    let (mut app, _directory) = test_support::new_test_app().await;
    app.mode = confirmation_mode("session-1");

    // Act
    let result = handle(&mut app, key(KeyCode::Char('x'))).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(matches!(app.mode, AppMode::RemoteConfirmation { .. }));
}

#[tokio::test]
async fn n_and_escape_close_the_prompt_and_restore_the_session_view() {
    for code in [KeyCode::Char('n'), KeyCode::Esc] {
        // Arrange
        let (mut app, _directory) = test_support::new_test_app().await;
        app.mode = confirmation_mode("session-1");

        // Act
        let result = handle(&mut app, key(code)).await;

        // Assert
        assert!(matches!(result, EventResult::Continue));
        assert!(
            matches!(
                &app.mode,
                AppMode::View { session_id, scroll_offset: Some(2) } if session_id == "session-1"
            ),
            "{code:?}"
        );
    }
}

#[tokio::test]
async fn a_choice_that_cannot_be_confirmed_reports_it() {
    // Arrange
    let (mut app, _directory) = test_support::new_test_app().await;
    app.mode = confirmation_mode("missing-session");

    // Act
    handle(&mut app, key(KeyCode::Char('y'))).await;

    // Assert
    assert!(matches!(
        &app.mode,
        AppMode::ViewInfoPopup { title, .. } if title == "Remote not confirmed"
    ));
}

#[tokio::test]
async fn a_key_outside_the_prompt_leaves_the_mode_unchanged() {
    // Arrange
    let (mut app, _directory) = test_support::new_test_app().await;
    app.mode = AppMode::List;

    // Act
    let result = handle(&mut app, key(KeyCode::Char('y'))).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(matches!(app.mode, AppMode::List));
}

/// The prompt over the active project of `app` with `shown` recorded,
/// holding back a sync of its branch.
fn project_mode(project_id: i64) -> AppMode {
    let prompt = RemotePrompt::for_project((
        Some(RemoteAddresses {
            fetch_url: SHOWN_URL.to_string(),
            push_urls: vec![SHOWN_URL.to_string()],
        }),
        None,
    ));
    prompt.mark_shown(true);

    AppMode::ProjectRemoteConfirmation {
        project_id,
        prompt: Box::new(prompt),
    }
}

#[tokio::test]
async fn the_project_prompt_stays_on_an_unrelated_key_and_closes_on_cancel() {
    // Arrange
    let (mut app, _directory) = test_support::new_test_app().await;
    let project_id = app.active_project_id();
    app.mode = project_mode(project_id);

    // Act
    handle(&mut app, key(KeyCode::Char('x'))).await;
    let staying = matches!(app.mode, AppMode::ProjectRemoteConfirmation { .. });
    handle(&mut app, key(KeyCode::Esc)).await;

    // Assert
    assert!(staying);
    assert!(matches!(app.mode, AppMode::List));
}

#[tokio::test]
async fn confirming_the_project_prompt_confirms_the_address_for_the_project() {
    // Arrange
    let (mut app, _directory) = test_support::new_git_test_app().await;
    let project_id = app.active_project_id();
    app.mode = project_mode(project_id);

    // Act
    handle(&mut app, key(KeyCode::Char('y'))).await;

    // Assert
    assert!(!matches!(
        app.mode,
        AppMode::ProjectRemoteConfirmation { .. }
    ));
    assert!(
        app.services
            .db()
            .projects()
            .load_project_remote(project_id)
            .await
            .expect("read")
            .is_some_and(|row| row.remote.fetch_url == SHOWN_URL)
    );
}
