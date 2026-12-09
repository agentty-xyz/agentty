//! What the question that asks to allow publishing node branches says, and
//! what its keys do.

use ag_forge::ForgeKind;
use ag_session::CommitIdentity;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::{NodePublishChoice, NodePublishConsentDecision, NodePublishConsentPrompt};
use crate::domain::session::SessionId;

/// The question for `forge` about the repository at `address`, as a person
/// named `name` with `email`, written out in full.
fn prompt(
    forge: ForgeKind,
    address: &str,
    (name, email): (&str, &str),
) -> NodePublishConsentPrompt {
    let prompt = NodePublishConsentPrompt::new(
        SessionId::from("sess"),
        forge,
        ("origin", address),
        CommitIdentity {
            name: name.into(),
            email: email.into(),
        },
    );
    prompt.mark_shown(true);

    prompt
}

/// A key press without modifiers.
fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn the_question_names_the_remote_its_address_the_identity_and_the_forges_own_words() {
    // Arrange
    let github = prompt(
        ForgeKind::GitHub,
        "https://github.com/acme/repo",
        ("Ada Lovelace", "ada@example.com"),
    );
    let gitlab = prompt(
        ForgeKind::GitLab,
        "https://gitlab.com/group/project",
        ("Ada Lovelace", "ada@example.com"),
    );

    // Act
    let texts = [github.paragraphs(), gitlab.paragraphs()];
    let titles = [github.title(), gitlab.title()];

    // Assert
    assert_eq!(
        texts[0],
        [
            "Publish this session's node branches to `origin` at https://github.com/acme/repo?",
            "Agentty will push each finished node's branch there, as commits by Ada Lovelace \
             <ada@example.com>, and open a draft pull request for it with `gh`.",
            "Nothing is pushed until you answer yes. Agents can change `origin`; allow only a \
             repository you recognize.",
        ]
    );
    assert_eq!(
        texts[1],
        [
            "Publish this session's node branches to `origin` at https://gitlab.com/group/project?",
            "Agentty will push each finished node's branch there, as commits by Ada Lovelace \
             <ada@example.com>, and open a draft merge request for it with `glab`.",
            "Nothing is pushed until you answer yes. Agents can change `origin`; allow only a \
             repository you recognize.",
        ]
    );
    assert_eq!(
        titles,
        [
            "Publish node branches to GitHub?",
            "Publish node branches to GitLab?"
        ]
    );
}

#[test]
fn hostile_names_are_written_out_and_cannot_rewrite_the_question() {
    // Arrange
    let hostile = prompt(
        ForgeKind::GitHub,
        "https://github.com/acme/\u{1b}[2Jrepo\u{202e}gpj.\u{200b}\n/x",
        ("Ada\u{1b}[31m\u{202e}", "ada@example.com\r\nSecond line"),
    );

    // Act
    let text = hostile.paragraphs().join("\n");

    // Assert
    assert!(!text.chars().any(|character| {
        character != '\n'
            && (character.is_control() || ('\u{200b}'..='\u{200f}').contains(&character))
    }));
    assert!(!text.contains('\u{202e}'));
    assert_eq!(text.lines().count(), 3, "{text}");
    for expected in [
        "https://github.com/acme/\\u{1b}[2Jrepo\\u{202e}gpj.\\u{200b}\\u{a}/x",
        "Ada\\u{1b}[31m\\u{202e} <ada@example.com\\u{d}\\u{a}Second line>",
    ] {
        assert!(text.contains(expected), "{expected} in {text}");
    }
}

#[test]
fn the_notices_say_what_was_decided_in_the_same_written_out_words() {
    // Arrange
    let allowed = prompt(
        ForgeKind::GitLab,
        "https://token@gitlab.com/group/\u{1b}project",
        ("Ada", "ada@example.com"),
    );

    // Act
    let (on, off) = (
        allowed.allowed_notice(),
        NodePublishConsentPrompt::declined_notice(),
    );

    // Assert
    assert_eq!(
        on,
        "Publishing node branches to `origin` at https://<redacted>@gitlab.com/group/\\u{1b}project \
         is on, under Ada <ada@example.com>."
    );
    assert_eq!(
        off,
        "Publishing is off for this session's node branches. Press P in the graph view to turn it \
         on."
    );
}

#[test]
fn an_answer_is_stored_for_exactly_what_the_question_showed() {
    // Arrange
    let question = prompt(
        ForgeKind::GitHub,
        "https://github.com/acme/repo",
        ("Ada", "ada@example.com"),
    );

    // Act
    let allowed = question.decision(NodePublishChoice::Allow, 42);
    let declined = question.decision(NodePublishChoice::Decline, 43);

    // Assert
    assert_eq!(
        (
            allowed.session_id.as_str(),
            allowed.remote_name.as_str(),
            allowed.repository_url.as_str(),
            allowed.is_enabled,
            allowed
                .identity
                .as_ref()
                .map(|identity| identity.email.as_str()),
            allowed.decided_at
        ),
        (
            "sess",
            "origin",
            "https://github.com/acme/repo",
            true,
            Some("ada@example.com"),
            42
        )
    );
    assert!(!declined.is_enabled);
    assert_eq!(declined.decided_at, 43);
}

#[test]
fn keys_answer_move_the_focus_or_close_and_the_question_starts_on_no() {
    // Arrange
    let cases = [
        (
            KeyCode::Char('y'),
            NodePublishConsentDecision::Choose(NodePublishChoice::Allow),
        ),
        (
            KeyCode::Char('Y'),
            NodePublishConsentDecision::Choose(NodePublishChoice::Allow),
        ),
        (
            KeyCode::Char('n'),
            NodePublishConsentDecision::Choose(NodePublishChoice::Decline),
        ),
        (
            KeyCode::Char('N'),
            NodePublishConsentDecision::Choose(NodePublishChoice::Decline),
        ),
        (
            KeyCode::Enter,
            NodePublishConsentDecision::Choose(NodePublishChoice::Decline),
        ),
        (KeyCode::Esc, NodePublishConsentDecision::Later),
        (KeyCode::Char('x'), NodePublishConsentDecision::Stay),
        (KeyCode::Down, NodePublishConsentDecision::Stay),
    ];

    for (code, expected) in cases {
        // Act
        let mut question = prompt(
            ForgeKind::GitHub,
            "https://github.com/acme/repo",
            ("A", "a@b.c"),
        );
        let decision = question.handle_key(press(code));

        // Assert
        assert_eq!(decision, expected, "{code:?}");
        assert!(!question.focus_allow());
    }
}

#[test]
fn the_arrows_and_tab_move_the_focus_and_enter_picks_the_focused_option() {
    for code in [
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Left,
        KeyCode::Right,
    ] {
        // Arrange
        let mut question = prompt(
            ForgeKind::GitHub,
            "https://github.com/acme/repo",
            ("A", "a@b.c"),
        );

        // Act
        let moved = question.handle_key(press(code));
        let allowed = question.handle_key(press(KeyCode::Enter));
        let back = question.handle_key(press(code));
        let declined = question.handle_key(press(KeyCode::Enter));

        // Assert
        assert_eq!(moved, NodePublishConsentDecision::Stay);
        assert_eq!(
            allowed,
            NodePublishConsentDecision::Choose(NodePublishChoice::Allow)
        );
        assert_eq!(back, NodePublishConsentDecision::Stay);
        assert_eq!(
            declined,
            NodePublishConsentDecision::Choose(NodePublishChoice::Decline)
        );
    }
}

#[test]
fn a_release_a_repeat_or_a_shortcut_never_answers() {
    // Arrange
    let mut question = prompt(
        ForgeKind::GitHub,
        "https://github.com/acme/repo",
        ("A", "a@b.c"),
    );
    let mut release = press(KeyCode::Char('y'));
    release.kind = KeyEventKind::Release;
    let mut repeat = press(KeyCode::Char('y'));
    repeat.kind = KeyEventKind::Repeat;

    // Act
    let decisions = [
        question.handle_key(release),
        question.handle_key(repeat),
        question.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL)),
        question.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT)),
    ];

    // Assert
    assert_eq!(decisions, [NodePublishConsentDecision::Stay; 4]);
}

#[test]
fn until_a_frame_showed_everything_only_closing_works() {
    // Arrange
    let question = NodePublishConsentPrompt::new(
        SessionId::from("sess"),
        ForgeKind::GitHub,
        ("origin", "https://github.com/acme/repo"),
        CommitIdentity {
            name: "A".into(),
            email: "a@b.c".into(),
        },
    );
    let mut unseen = question.clone();
    let mut seen = question;
    seen.mark_shown(true);

    // Act
    let before = [
        KeyCode::Char('y'),
        KeyCode::Char('n'),
        KeyCode::Enter,
        KeyCode::Esc,
    ]
    .map(|code| unseen.handle_key(press(code)));
    let after = seen.handle_key(press(KeyCode::Char('y')));

    // Assert
    assert_eq!(
        before,
        [
            NodePublishConsentDecision::Stay,
            NodePublishConsentDecision::Stay,
            NodePublishConsentDecision::Stay,
            NodePublishConsentDecision::Later,
        ]
    );
    assert_eq!(
        after,
        NodePublishConsentDecision::Choose(NodePublishChoice::Allow)
    );
}
