//! Key routing of the question that asks to allow publishing node branches.

use ag_forge::ForgeKind;
use ag_session::CommitIdentity;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::handle;
use crate::domain::session::SessionId;
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode};
use crate::presentation::node_publish_consent::NodePublishConsentPrompt;
use crate::presentation::session_document::SessionDocumentRestore;
use crate::runtime::EventResult;
use crate::test_support;

/// The question over the session view of `session_id`.
fn question_mode(session_id: &str) -> AppMode {
    let prompt = NodePublishConsentPrompt::new(
        SessionId::from(session_id),
        ForgeKind::GitHub,
        ("origin", "https://github.com/acme/repo"),
        CommitIdentity {
            name: "Ada".into(),
            email: "ada@example.com".into(),
        },
    );
    prompt.mark_shown(true);

    AppMode::NodePublishConsent {
        prompt: Box::new(prompt),
        restore: SessionDocumentRestore::View(ConfirmationViewMode {
            scroll_offset: Some(2),
            session_id: SessionId::from(session_id),
        }),
    }
}

/// A key press without modifiers.
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[tokio::test]
async fn an_unrelated_key_keeps_the_question_open() {
    // Arrange
    let (mut app, _directory) = test_support::new_test_app().await;
    app.mode = question_mode("session-1");

    // Act
    let result = handle(&mut app, key(KeyCode::Char('x'))).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(matches!(app.mode, AppMode::NodePublishConsent { .. }));
}

#[tokio::test]
async fn escape_closes_the_question_and_restores_the_session_view() {
    // Arrange
    let (mut app, _directory) = test_support::new_test_app().await;
    app.mode = question_mode("session-1");

    // Act
    let result = handle(&mut app, key(KeyCode::Esc)).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(matches!(
        &app.mode,
        AppMode::View { session_id, scroll_offset: Some(2) } if session_id == "session-1"
    ));
}

#[tokio::test]
async fn an_answer_closes_the_question_even_when_nothing_could_be_recorded() {
    for code in [KeyCode::Char('y'), KeyCode::Char('n')] {
        // Arrange
        let (mut app, _directory) = test_support::new_test_app().await;
        app.mode = question_mode("missing-session");

        // Act
        handle(&mut app, key(code)).await;

        // Assert
        assert!(matches!(app.mode, AppMode::View { .. }), "{code:?}");
    }
}

#[tokio::test]
async fn a_key_outside_the_question_leaves_the_mode_unchanged() {
    // Arrange
    let (mut app, _directory) = test_support::new_test_app().await;
    app.mode = AppMode::List;

    // Act
    let result = handle(&mut app, key(KeyCode::Char('y'))).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(matches!(app.mode, AppMode::List));
}
