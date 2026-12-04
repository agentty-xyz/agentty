//! Options, focus, and key handling of the remote confirmation prompt.

use ag_git::RemoteAddresses;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

use super::{RemoteChoice, RemoteConfirmation, RemoteConfirmationDecision, RemoteConfirmedAction};
use crate::domain::session::SessionId;

/// Addresses fetched from and pushed to `url`.
fn addresses(url: &str) -> RemoteAddresses {
    RemoteAddresses {
        fetch_url: url.to_string(),
        push_urls: vec![url.to_string()],
    }
}

/// A prompt for a session holding `shown`, in a project confirming `project`.
fn prompt(
    shown: Option<&str>,
    project: Option<&str>,
    can_keep_project: bool,
) -> RemoteConfirmation {
    let prompt = RemoteConfirmation::new(
        SessionId::from("session-1"),
        (shown.map(addresses), project.map(addresses)),
        can_keep_project,
        RemoteConfirmedAction::Sync,
    );
    prompt.mark_shown(true);

    prompt
}

/// A key press without modifiers.
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// The keys of the prompt's options, in order.
fn option_keys(prompt: &RemoteConfirmation) -> Vec<char> {
    prompt.options().iter().map(|option| option.key).collect()
}

#[test]
fn a_first_confirmation_offers_use_and_cancel_with_focus_on_cancel() {
    // Arrange
    let prompt = prompt(Some("https://example.com/r.git"), None, false);

    // Act
    let keys = option_keys(&prompt);

    // Assert
    assert_eq!(keys, ['y', 'n']);
    assert_eq!(prompt.focus(), 1);
    assert_eq!(prompt.options()[0].label, "Use");
}

#[test]
fn a_drift_offers_the_new_address_the_projects_and_cancel() {
    // Arrange
    let prompt = prompt(
        Some("https://example.com/new.git"),
        Some("https://example.com/old.git"),
        true,
    );

    // Act
    let options = prompt.options();

    // Assert
    assert_eq!(option_keys(&prompt), ['y', 'k', 'n']);
    assert_eq!(options[0].label, "Use for project");
    assert_eq!(options[1].choice, Some(RemoteChoice::KeepProject));
    assert_eq!(prompt.focus(), 2);
}

#[test]
fn a_session_that_published_cannot_take_the_projects_remote() {
    // Arrange
    let prompt = prompt(
        Some("https://example.com/new.git"),
        Some("https://example.com/old.git"),
        false,
    );

    // Act
    let mut prompt = prompt;
    let kept = prompt.handle_key(key(KeyCode::Char('k')));

    // Assert
    assert_eq!(option_keys(&prompt), ['y', 'n']);
    assert_eq!(kept, RemoteConfirmationDecision::Stay);
}

#[test]
fn a_session_without_a_record_is_offered_only_the_projects_remote() {
    // Arrange
    let mut prompt = prompt(None, Some("https://example.com/old.git"), true);

    // Act
    let use_shown = prompt.handle_key(key(KeyCode::Char('k')));
    let take_project = prompt.handle_key(key(KeyCode::Char('y')));

    // Assert
    assert_eq!(option_keys(&prompt), ['y', 'n']);
    assert_eq!(use_shown, RemoteConfirmationDecision::Stay);
    assert_eq!(
        take_project,
        RemoteConfirmationDecision::Choose(RemoteChoice::KeepProject)
    );
}

#[test]
fn letters_choose_and_n_or_escape_cancel() {
    // Arrange
    let drift = || {
        prompt(
            Some("https://example.com/new.git"),
            Some("https://example.com/old.git"),
            true,
        )
    };

    // Act
    let results = [
        drift().handle_key(key(KeyCode::Char('y'))),
        drift().handle_key(key(KeyCode::Char('Y'))),
        drift().handle_key(key(KeyCode::Char('k'))),
        drift().handle_key(key(KeyCode::Char('n'))),
        drift().handle_key(key(KeyCode::Esc)),
        drift().handle_key(key(KeyCode::Char('x'))),
        drift().handle_key(key(KeyCode::Up)),
    ];

    // Assert
    assert_eq!(
        results,
        [
            RemoteConfirmationDecision::Choose(RemoteChoice::UseShown),
            RemoteConfirmationDecision::Choose(RemoteChoice::UseShown),
            RemoteConfirmationDecision::Choose(RemoteChoice::KeepProject),
            RemoteConfirmationDecision::Cancel,
            RemoteConfirmationDecision::Cancel,
            RemoteConfirmationDecision::Stay,
            RemoteConfirmationDecision::Stay,
        ]
    );
}

#[test]
fn enter_picks_the_focused_option_which_starts_on_cancel() {
    // Arrange
    let mut prompt = prompt(
        Some("https://example.com/new.git"),
        Some("https://example.com/old.git"),
        true,
    );

    // Act
    let on_cancel = prompt.handle_key(key(KeyCode::Enter));
    let forward = prompt.handle_key(key(KeyCode::Tab));
    let wrapped_focus = prompt.focus();
    let on_use = prompt.handle_key(key(KeyCode::Enter));
    prompt.handle_key(key(KeyCode::Right));
    let on_keep = prompt.handle_key(key(KeyCode::Enter));
    prompt.handle_key(key(KeyCode::Left));
    prompt.handle_key(key(KeyCode::BackTab));
    let back_focus = prompt.focus();

    // Assert
    assert_eq!(on_cancel, RemoteConfirmationDecision::Cancel);
    assert_eq!(forward, RemoteConfirmationDecision::Stay);
    assert_eq!(wrapped_focus, 0);
    assert_eq!(
        on_use,
        RemoteConfirmationDecision::Choose(RemoteChoice::UseShown)
    );
    assert_eq!(
        on_keep,
        RemoteConfirmationDecision::Choose(RemoteChoice::KeepProject)
    );
    assert_eq!(back_focus, 2);
}

#[test]
fn a_held_down_repeated_or_modified_key_confirms_nothing() {
    // Arrange
    let mut prompt = prompt(Some("https://example.com/r.git"), None, false);
    let event = |modifiers, kind| KeyEvent {
        code: KeyCode::Char('y'),
        modifiers,
        kind,
        state: KeyEventState::NONE,
    };

    // Act
    let results = [
        prompt.handle_key(event(KeyModifiers::NONE, KeyEventKind::Repeat)),
        prompt.handle_key(event(KeyModifiers::NONE, KeyEventKind::Release)),
        prompt.handle_key(event(KeyModifiers::CONTROL, KeyEventKind::Press)),
        prompt.handle_key(event(KeyModifiers::ALT, KeyEventKind::Press)),
        prompt.handle_key(event(KeyModifiers::SHIFT, KeyEventKind::Press)),
    ];

    // Assert
    assert_eq!(
        results,
        [
            RemoteConfirmationDecision::Stay,
            RemoteConfirmationDecision::Stay,
            RemoteConfirmationDecision::Stay,
            RemoteConfirmationDecision::Stay,
            RemoteConfirmationDecision::Choose(RemoteChoice::UseShown),
        ]
    );
}

#[test]
fn until_a_frame_showed_everything_only_cancel_works() {
    // Arrange
    let unseen = || {
        let prompt = prompt(Some("https://example.com/r.git"), None, false);
        prompt.mark_shown(false);

        prompt
    };

    // Act
    let results = [
        unseen().handle_key(key(KeyCode::Char('y'))),
        unseen().handle_key(key(KeyCode::Enter)),
        unseen().handle_key(key(KeyCode::Tab)),
        unseen().handle_key(key(KeyCode::Char('n'))),
        unseen().handle_key(key(KeyCode::Char('N'))),
        unseen().handle_key(key(KeyCode::Esc)),
    ];

    // Assert
    assert_eq!(
        results,
        [
            RemoteConfirmationDecision::Stay,
            RemoteConfirmationDecision::Stay,
            RemoteConfirmationDecision::Stay,
            RemoteConfirmationDecision::Cancel,
            RemoteConfirmationDecision::Cancel,
            RemoteConfirmationDecision::Cancel,
        ]
    );
}

#[test]
fn two_prompts_are_equal_only_when_they_were_shown_alike() {
    // Arrange
    let shown = prompt(Some("https://example.com/r.git"), None, false);
    let same = shown.clone();
    let unseen = shown.clone();
    unseen.mark_shown(false);

    // Act, Assert
    assert_eq!(shown, same);
    assert_ne!(shown, unseen);
}
