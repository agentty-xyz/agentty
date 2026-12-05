//! Rendering of the question that asks to allow publishing node branches.

use ag_forge::ForgeKind;
use ag_session::CommitIdentity;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::NodePublishConsentOverlay;
use crate::domain::session::SessionId;
use crate::presentation::node_publish_consent::{
    NodePublishChoice, NodePublishConsentDecision, NodePublishConsentPrompt,
};
use crate::ui::Component;

/// The question for the repository at `address`.
fn prompt(address: &str) -> NodePublishConsentPrompt {
    NodePublishConsentPrompt::new(
        SessionId::from("sess"),
        ForgeKind::GitHub,
        ("origin", address),
        CommitIdentity {
            name: "Ada".into(),
            email: "ada@example.com".into(),
        },
    )
}

/// Renders `prompt` in a terminal `width` columns wide and `height` rows
/// tall, and returns its rows as one text.
fn rendered(prompt: &NodePublishConsentPrompt, (width, height): (u16, u16)) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    terminal
        .draw(|frame| {
            let area = frame.area();
            NodePublishConsentOverlay::new(prompt).render(frame, area);
        })
        .expect("draw");

    terminal
        .backend()
        .buffer()
        .content()
        .chunks(usize::from(width))
        .map(|row| {
            row.iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_roomy_terminal_shows_the_whole_question_and_both_answers_and_lets_the_user_answer() {
    // Arrange
    let mut question = prompt("https://github.com/acme/repo");

    // Act
    let shown = rendered(&question, (100, 24));
    let decision = question.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));

    // Assert
    for expected in [
        "Publish node branches to GitHub?",
        "https://github.com/acme/repo?",
        "Ada <ada@example.com>",
        "draft pull request",
        "`gh`.",
        "y Yes",
        "n No",
        "Esc Later",
    ] {
        assert!(shown.contains(expected), "{expected} in\n{shown}");
    }
    assert_eq!(
        decision,
        NodePublishConsentDecision::Choose(NodePublishChoice::Allow)
    );
}

#[test]
fn a_terminal_too_small_for_the_question_asks_for_more_room_and_only_closes() {
    // Arrange
    let mut question = prompt(&format!(
        "https://github.com/acme/{}",
        "long-name/".repeat(20)
    ));

    // Act
    let shown = rendered(&question, (52, 9));
    let answer = question.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    let close = question.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    // Assert
    assert!(shown.contains("Enlarge the terminal"), "{shown}");
    assert!(shown.contains("Esc Close"), "{shown}");
    assert!(!shown.contains("y Yes"), "{shown}");
    assert_eq!(answer, NodePublishConsentDecision::Stay);
    assert_eq!(close, NodePublishConsentDecision::Later);
}

#[test]
fn moving_the_focus_keeps_both_answers_on_screen() {
    // Arrange
    let mut question = prompt("https://github.com/acme/repo");
    question.mark_shown(true);

    // Act
    question.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    let shown = rendered(&question, (100, 24));

    // Assert
    assert!(question.focus_allow());
    assert!(shown.contains("y Yes") && shown.contains("n No"), "{shown}");
}
