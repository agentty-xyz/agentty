//! Rendering of the prompt that confirms where a project publishes.

use ag_git::RemoteAddresses;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::RemoteConfirmationOverlay;
use crate::domain::session::SessionId;
use crate::presentation::remote_confirmation::{
    RemoteChoice, RemoteConfirmation, RemoteConfirmationDecision, RemoteConfirmedAction,
    RemotePrompt,
};
use crate::ui::Component;

/// Addresses fetched from and pushed to `url`.
fn addresses(url: &str) -> RemoteAddresses {
    RemoteAddresses {
        fetch_url: url.to_string(),
        push_urls: vec![url.to_string()],
    }
}

/// Renders the prompt in a terminal `width` columns wide and `height` rows
/// tall, and returns its rows without the trailing blanks.
fn rendered(
    shown: Option<RemoteAddresses>,
    project: Option<RemoteAddresses>,
    (width, height): (u16, u16),
) -> Vec<String> {
    let confirmation = RemoteConfirmation::new(
        SessionId::from("session-1"),
        (shown, project),
        true,
        RemoteConfirmedAction::Sync,
    );
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    terminal
        .draw(|frame| {
            let area = frame.area();
            RemoteConfirmationOverlay::new(&confirmation).render(frame, area);
        })
        .expect("draw");
    let buffer = terminal.backend().buffer();

    buffer
        .content()
        .chunks(usize::from(width))
        .map(|row| {
            row.iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

/// Renders the prompt of the project's own checkout in a terminal 100
/// columns wide and 24 rows tall, as one text.
fn project_prompt_text(shown: Option<RemoteAddresses>, project: Option<RemoteAddresses>) -> String {
    let prompt = RemotePrompt::for_project((shown, project));
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
    terminal
        .draw(|frame| {
            let area = frame.area();
            RemoteConfirmationOverlay::new(&prompt).render(frame, area);
        })
        .expect("draw");

    terminal
        .backend()
        .buffer()
        .content()
        .chunks(100)
        .map(|row| {
            row.iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The rendered rows joined into one text.
fn text(rows: &[String]) -> String {
    rows.join("\n")
}

#[test]
fn a_prompt_that_opened_again_says_so_before_the_addresses() {
    // Arrange
    let confirmation = RemoteConfirmation::new(
        SessionId::from("session-1"),
        (Some(addresses("https://example.com/team/repo.git")), None),
        false,
        RemoteConfirmedAction::Sync,
    )
    .with_notice("The remote changed; nothing was confirmed.");
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            RemoteConfirmationOverlay::new(&confirmation).render(frame, area);
        })
        .expect("draw");

    // Assert
    let rows: Vec<String> = terminal
        .backend()
        .buffer()
        .content()
        .chunks(100)
        .map(|row| {
            row.iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
        })
        .collect();
    let notice_row = rows
        .iter()
        .position(|row| row.contains("The remote changed; nothing was confirmed."))
        .expect("notice");
    let fetch_row = rows
        .iter()
        .position(|row| row.contains("fetch: https://example.com/team/repo.git"))
        .expect("address");
    assert!(notice_row < fetch_row, "{rows:#?}");
}

#[test]
fn a_first_confirmation_shows_both_addresses_and_the_warning_about_agents() {
    // Arrange
    let shown = RemoteAddresses {
        fetch_url: "https://example.com/team/repo.git".to_string(),
        push_urls: vec![
            "https://example.com/team/repo.git".to_string(),
            "https://example.com/mirror/repo.git".to_string(),
        ],
    };

    // Act
    let text = text(&rendered(Some(shown), None, (100, 24)));

    // Assert
    assert!(
        text.contains("Confirm where this project publishes"),
        "{text}"
    );
    assert!(
        text.contains("fetch: https://example.com/team/repo.git"),
        "{text}"
    );
    assert!(
        text.contains("push: https://example.com/team/repo.git"),
        "{text}"
    );
    assert!(
        text.contains("push: https://example.com/mirror/repo.git"),
        "{text}"
    );
    assert!(
        text.contains("Agents can change `origin`; confirm only an address you recognize."),
        "{text}"
    );
    assert!(!text.contains("hooks"), "{text}");
    assert!(text.contains(" y Use "), "{text}");
    assert!(text.contains(" n Cancel "), "{text}");
    assert!(!text.contains(" k "), "{text}");
}

#[test]
fn a_local_path_or_loopback_address_warns_that_a_push_runs_its_hooks() {
    for url in ["/srv/mirror.git", "ssh://git@localhost/r.git"] {
        // Arrange, Act
        let text = text(&rendered(Some(addresses(url)), None, (100, 24)));

        // Assert
        assert!(
            text.contains("A push to a local path or loopback address runs that repository's")
                && text.contains("hooks on this machine."),
            "{url}: {text}"
        );
    }
}

#[test]
fn a_drift_shows_the_projects_remote_beside_the_new_addresses_and_offers_keeping_it() {
    // Arrange
    let shown = addresses("https://example.com/new.git");
    let project = addresses("https://example.com/old.git");

    // Act
    let text = text(&rendered(Some(shown), Some(project), (100, 24)));

    // Assert
    assert!(
        text.contains("fetch: https://example.com/new.git"),
        "{text}"
    );
    assert!(
        text.contains("This project's confirmed remote is another:"),
        "{text}"
    );
    assert!(
        text.contains("fetch: https://example.com/old.git"),
        "{text}"
    );
    assert!(text.contains(" y Use for project "), "{text}");
    assert!(text.contains(" k Keep project's "), "{text}");
    assert!(text.contains(" n Cancel "), "{text}");
}

#[test]
fn a_session_without_a_record_shows_only_the_projects_remote() {
    // Arrange, Act
    let text = text(&rendered(
        None,
        Some(addresses("https://example.com/old.git")),
        (100, 24),
    ));

    // Assert
    assert!(text.contains("recorded no remote"), "{text}");
    assert!(
        text.contains("fetch: https://example.com/old.git"),
        "{text}"
    );
    assert!(text.contains(" y Use project's "), "{text}");
    assert!(!text.contains(" k "), "{text}");
}

#[test]
fn a_long_or_hostile_address_is_wrapped_in_full_without_credentials_or_escapes() {
    // Arrange
    let segment = "abcdefghij".repeat(12);
    let shown = addresses(&format!(
        "https://user:secret-token@example.com/\u{1b}[2J{segment}/repo.git"
    ));

    // Act
    let rows = rendered(Some(shown), None, (80, 30));
    let text = text(&rows);

    // Assert
    assert!(!text.contains("secret-token"), "{text}");
    assert!(!text.contains('\u{1b}'), "{text}");
    assert!(text.contains("<redacted>@example.com"), "{text}");
    let joined: String = rows
        .iter()
        .flat_map(|row| row.chars())
        .filter(|character| !matches!(character, '│' | ' ' | '╭' | '╮' | '╰' | '╯' | '─'))
        .collect();
    assert!(
        joined.contains(&segment),
        "the long segment is kept whole: {text}"
    );
    assert!(text.contains(" n Cancel "), "{text}");
}

#[test]
fn a_prompt_without_any_address_still_warns_about_agents_and_offers_cancel() {
    // Arrange, Act
    let text = text(&rendered(None, None, (100, 24)));

    // Assert
    assert!(text.contains("Agents can change `origin`"), "{text}");
    assert!(text.contains(" n Cancel "), "{text}");
}

#[test]
fn a_terminal_too_small_for_the_addresses_asks_for_a_larger_one_and_offers_only_cancel() {
    // Arrange
    let confirmation = RemoteConfirmation::new(
        SessionId::from("session-1"),
        (
            Some(addresses(&format!(
                "https://example.com/{}.git",
                "a".repeat(400)
            ))),
            None,
        ),
        false,
        RemoteConfirmedAction::Sync,
    );
    let mut terminal = Terminal::new(TestBackend::new(60, 14)).expect("terminal");

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            RemoteConfirmationOverlay::new(&confirmation).render(frame, area);
        })
        .expect("draw");
    let small = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect::<String>();
    let small_decision = confirmation
        .clone()
        .handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    let mut roomy = Terminal::new(TestBackend::new(120, 40)).expect("terminal");
    roomy
        .draw(|frame| {
            let area = frame.area();
            RemoteConfirmationOverlay::new(&confirmation).render(frame, area);
        })
        .expect("draw");
    let roomy_decision = confirmation
        .clone()
        .handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));

    // Assert
    assert!(small.contains("Enlarge the terminal"), "{small}");
    assert!(small.contains(" n Cancel "), "{small}");
    assert!(!small.contains(" y Use "), "{small}");
    assert_eq!(small_decision, RemoteConfirmationDecision::Stay);
    assert_eq!(
        roomy_decision,
        RemoteConfirmationDecision::Choose(RemoteChoice::UseShown)
    );
}

#[test]
fn the_prompt_of_a_project_names_its_branch_sync_and_the_address_it_would_use() {
    // Arrange, Act
    let text = project_prompt_text(Some(addresses("https://example.com/new.git")), None);

    // Assert
    assert!(
        text.contains("This project's branch sync will pull from and push to:"),
        "{text}"
    );
    assert!(!text.contains("This session will"), "{text}");
    assert!(
        text.contains("fetch: https://example.com/new.git"),
        "{text}"
    );
}

#[test]
fn the_prompt_of_a_project_without_an_origin_says_so_and_shows_the_confirmed_remote() {
    // Arrange, Act
    let text = project_prompt_text(None, Some(addresses("https://example.com/old.git")));

    // Assert
    assert!(text.contains("has no `origin` remote"), "{text}");
    assert!(!text.contains("recorded no remote"), "{text}");
    assert!(
        text.contains("fetch: https://example.com/old.git"),
        "{text}"
    );
}
