//! Platform tab rendering tests for each sign-in and account state.

use ratatui::text::Line;

use super::{PlatformPage, hint_lines};
use crate::presentation::platform::{
    PlatformAccess, PlatformAccountView, PlatformSignInView, PlatformState, PlatformTabView,
    PlatformView, SyncProjectRow,
};
use crate::ui::render::Page;

/// Returns a platform view in `state`.
fn platform(state: PlatformState) -> PlatformView {
    PlatformView {
        state,
        ..PlatformView::new("https://platform.example".to_string())
    }
}

/// Returns a signed-in platform view with `access`.
fn signed_in(access: PlatformAccess) -> PlatformView {
    platform(PlatformState::SignedIn(PlatformAccountView {
        access,
        ..PlatformAccountView::checking(Some("octocat".to_string()))
    }))
}

/// Renders the page on a `width` by `height` terminal and returns its text.
fn rendered_text(platform: &PlatformView, width: u16, height: u16) -> String {
    rendered_text_with(platform, SyncProjectRow::default(), width, height)
}

/// Renders the page like [`rendered_text`], with the active project's
/// `sync_project`.
fn rendered_text_with(
    platform: &PlatformView,
    sync_project: SyncProjectRow<'_>,
    width: u16,
    height: u16,
) -> String {
    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let mut page = PlatformPage::new(PlatformTabView {
        platform,
        sync_project,
    });
    terminal
        .draw(|frame| {
            let area = frame.area();
            page.render(frame, area);
        })
        .expect("failed to draw");
    let buffer = terminal.backend().buffer();

    (0..height)
        .map(|row| {
            (0..width)
                .map(|column| buffer[(column, row)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn signed_out_page_explains_what_signing_in_gives_and_offers_it() {
    // Arrange
    let view = platform(PlatformState::SignedOut {
        notice: Some("Signed out.".to_string()),
    });

    // Act
    let text = rendered_text(&view, 200, 30);

    // Assert
    assert!(text.contains("Agentty Platform"));
    assert!(text.contains("Address https://platform.example"));
    assert!(text.contains("Account Signed out"));
    assert!(text.contains("Sign in to use the platform's Sync"));
    assert!(text.contains("start no task"));
    assert!(text.contains("Signed out."));
    assert!(text.contains("Enter: sign in"));
}

#[test]
fn signing_in_page_shows_the_code_the_page_and_its_actions() {
    // Arrange
    let requesting = platform(PlatformState::Requesting);
    let sign_in = PlatformSignInView {
        link: "https://platform.example/device?user_code=BCDF-GHJK".to_string(),
        notice: Some("Link copied.".to_string()),
        user_code: "BCDF-GHJK".to_string(),
    };
    let waiting = platform(PlatformState::SigningIn(sign_in.clone()));
    let not_copied = platform(PlatformState::SigningIn(PlatformSignInView {
        notice: None,
        ..sign_in
    }));

    // Act
    let requesting = rendered_text(&requesting, 200, 30);
    let waiting = rendered_text(&waiting, 200, 30);
    let not_copied = rendered_text(&not_copied, 200, 30);

    // Assert
    assert!(requesting.contains("Signing in..."));
    assert!(requesting.contains("Enter: cancel"));
    assert!(waiting.contains("Code    BCDF-GHJK"));
    assert!(waiting.contains("Open    https://platform.example/device?user_code=BCDF-GHJK"));
    assert!(waiting.contains("Link copied."));
    assert!(waiting.contains("o: open page | c: copy link | Enter: cancel"));
    assert!(!not_copied.contains("Link copied."));
}

#[test]
fn signing_out_page_offers_no_sign_in_until_the_platform_answers() {
    // Arrange
    let quiet = platform(PlatformState::SigningOut { notice: None });
    let warned = platform(PlatformState::SigningOut {
        notice: Some("The saved sign-in could not be removed.".to_string()),
    });

    // Act
    let quiet = rendered_text(&quiet, 200, 30);
    let warned = rendered_text(&warned, 200, 30);

    // Assert
    assert!(quiet.contains("Account Signing out..."));
    assert!(!quiet.contains("Enter: sign in"));
    assert!(warned.contains("The saved sign-in could not be removed."));
}

#[test]
fn signed_in_page_says_what_the_account_may_use_in_plain_words() {
    // Arrange
    let cases = [
        (PlatformAccess::Admitted, "Sync    Off", true),
        (PlatformAccess::Checking, "Checking the account...", false),
        (
            PlatformAccess::Waitlisted,
            "on the platform's waitlist",
            true,
        ),
        (
            PlatformAccess::Unavailable {
                message: "Could not reach the platform.".to_string(),
            },
            "Could not reach the platform.",
            true,
        ),
    ];
    let checking = platform(PlatformState::SignedIn(PlatformAccountView::checking(None)));
    let checking_text = rendered_text(&checking, 200, 30);

    for (access, expected, has_answered) in cases {
        // Act
        let text = rendered_text(&signed_in(access), 200, 30);

        // Assert.
        assert!(text.contains("Account octocat"));
        assert!(text.contains(expected));
        assert_eq!(text.contains("Enter: check again"), has_answered);
        assert!(text.contains("l: sign out"));
    }
    assert!(checking_text.contains("Account Signed in"));
}

#[test]
fn the_account_shows_in_one_line_whether_the_platform_records_first_messages() {
    // Arrange
    let account = |sync| {
        platform(PlatformState::SignedIn(PlatformAccountView {
            sync,
            ..PlatformAccountView::checking(Some("octocat".to_string()))
        }))
    };

    // Act
    let on = rendered_text(&account(true), 200, 30);
    let off = rendered_text(&account(false), 200, 30);

    // Assert
    assert!(on.contains("Sync    On"));
    assert!(off.contains("Sync    Off"));
    assert!(!off.contains("Project"));
}

#[test]
fn the_sync_project_row_shows_the_choice_of_the_active_project() {
    // Arrange
    let account = platform(PlatformState::SignedIn(PlatformAccountView {
        sync: true,
        ..PlatformAccountView::checking(Some("octocat".to_string()))
    }));
    let rows = [
        (
            SyncProjectRow {
                key: None,
                is_stale: false,
                project_name: "agentty",
            },
            "Project None",
            "Sessions of agentty start no task on the platform. Press p to choose its Sync \
             project.",
        ),
        (
            SyncProjectRow {
                key: Some("notes"),
                is_stale: false,
                project_name: "agentty",
            },
            "Project notes",
            "Sessions of agentty record their work in this Sync project. Press p to change it.",
        ),
        (
            SyncProjectRow {
                key: Some("gone"),
                is_stale: true,
                project_name: "agentty",
            },
            "Project gone (unavailable)",
            "so sessions of agentty start no task. Press p to choose another Sync project.",
        ),
    ];

    for (row, value, hint) in rows {
        // Act
        let text = rendered_text_with(&account, row, 200, 30);
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");

        // Assert
        assert!(text.contains(value), "{value} in {text}");
        assert!(text.contains(hint), "{hint} in {text}");
    }
}

#[test]
fn key_hints_break_only_between_hints() {
    // Arrange
    let hints = ["p: sync project", "l: sign out", "Enter: check"].map(String::from);
    let texts =
        |lines: &[Line<'_>]| -> Vec<String> { lines.iter().map(ToString::to_string).collect() };

    // Act
    let one_row = texts(&hint_lines(&hints, 200));
    let wrapped = texts(&hint_lines(&hints, 30));
    let too_narrow = texts(&hint_lines(&hints, 5));

    // Assert
    assert_eq!(one_row, ["p: sync project | l: sign out | Enter: check"]);
    assert_eq!(wrapped, ["p: sync project | l: sign out", "Enter: check"]);
    assert_eq!(too_narrow, hints);
}
