//! Asking the user to allow publishing a session's node branches: when the
//! question opens, how often, and what each answer records and says.

use std::path::PathBuf;
use std::sync::Arc;

use ag_forge::RealReviewRequestClient;
use ag_session::{ForgeKind, NodePublishWait};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::NOTHING_TO_DECIDE;
use crate::app::App;
use crate::app::graph_view::tests::{
    inspector, inspector_notice, press, render_inspector, replay, seed_parked_owner,
    session_transcript,
};
use crate::presentation::app_mode::AppMode;
use crate::runtime::mode::node_publish_consent;
use crate::test_support::new_test_app;

const GITHUB: &str = "https://github.com/acme/repo";

/// Where the session's recorded remote points, if anywhere.
#[derive(Clone, Copy)]
enum Remote {
    At(&'static str),
    Unrecorded,
}

/// Git that has `identity` as its global commit identity, if any.
fn git_with(identity: Option<(&str, &str)>) -> ag_git::MockGitClient {
    let identity = identity.map(|(name, email)| ag_git::CommitIdentity {
        name: name.into(),
        email: email.into(),
    });
    let mut git = ag_git::MockGitClient::new();
    git.expect_global_commit_identity().returning(move || {
        let identity = identity.clone();

        Box::pin(async move { Ok(identity) })
    });

    git
}

/// An app with the session `sess` and its graph seeded, its remote recorded
/// as `remote`, and its node worktrees waiting for `wait`. Git still reads
/// the seeded repository, so an inspector can be loaded; see
/// [`give_identity`].
async fn waiting(remote: Remote, wait: NodePublishWait) -> (App, tempfile::TempDir) {
    let (mut app, directory) = new_test_app().await;
    seed_parked_owner(&mut app, directory.path()).await;
    if let Remote::At(url) = remote {
        app.services
            .db()
            .sessions()
            .record_session_remote(
                "sess",
                &crate::infra::db::SessionRemote {
                    fetch_url: url.to_string(),
                    push_urls: vec![url.to_string()],
                },
                Some(1_700_000_000),
            )
            .await
            .expect("remote");
        // The remote is the recorded one, so it counts as confirmed.
        app.services
            .db()
            .sessions()
            .confirm_session_remote(
                "sess",
                &crate::infra::db::SessionRemote {
                    fetch_url: url.to_string(),
                    push_urls: vec![url.to_string()],
                },
                1_700_000_001,
            )
            .await
            .expect("confirmed");
    }
    app.services
        .set_review_request_client(Arc::new(RealReviewRequestClient::in_scratch_root(
            PathBuf::from("/dev/null/agentty-test-home/tmp/forge"),
        )));
    app.services
        .node_publish_statuses
        .hold_session("sess", wait);

    (app, directory)
}

/// Has `identity` be Git's global commit identity in `app`.
fn give_identity(app: &mut App, identity: Option<(&str, &str)>) {
    app.services.set_git_client(Arc::new(git_with(identity)));
}

/// The session view of `sess`.
fn view_mode() -> AppMode {
    AppMode::View {
        session_id: "sess".into(),
        scroll_offset: Some(3),
    }
}

/// Presses `code` in the open question of `app`.
async fn answer(app: &mut App, code: KeyCode) {
    node_publish_consent::handle(app, KeyEvent::new(code, KeyModifiers::NONE)).await;
}

/// What the question of `app` names, or `None` when none is open.
fn named(app: &App) -> Option<(ForgeKind, String, String)> {
    match &app.mode {
        AppMode::NodePublishConsent { prompt, .. } => Some((
            prompt.forge,
            prompt.repository_url.clone(),
            prompt.identity.email.clone(),
        )),
        _ => None,
    }
}

/// Lets a frame show the question of `app`, as the runtime does before it
/// reads a key.
fn show_question(app: &App) {
    if let AppMode::NodePublishConsent { prompt, .. } = &app.mode {
        prompt.mark_shown(true);
    }
}

const ADA: Option<(&str, &str)> = Some(("Ada", "ada@example.com"));
const GITHUB_REMOTE: Remote = Remote::At("https://github.com/acme/repo.git");

#[tokio::test]
async fn a_session_in_view_that_waits_for_the_decision_is_asked_once_per_process() {
    // Arrange
    let (mut app, _directory) = waiting(GITHUB_REMOTE, NodePublishWait::AwaitingConsent).await;
    give_identity(&mut app, ADA);
    app.mode = view_mode();

    // Act
    app.ask_node_publish_consent_if_due().await;
    let asked = named(&app);
    show_question(&app);
    answer(&mut app, KeyCode::Esc).await;
    let closed = matches!(
        &app.mode,
        AppMode::View { session_id, scroll_offset: Some(3) } if session_id == "sess"
    );
    app.ask_node_publish_consent_if_due().await;

    // Assert
    assert_eq!(
        asked,
        Some((
            ForgeKind::GitHub,
            GITHUB.to_string(),
            "ada@example.com".to_string()
        ))
    );
    assert!(closed);
    assert!(
        matches!(app.mode, AppMode::View { .. }),
        "the question is asked once per process"
    );
}

#[tokio::test]
async fn the_question_waits_while_the_user_is_elsewhere_or_nothing_waits_for_a_decision() {
    // Arrange
    let (mut elsewhere, _first) = waiting(GITHUB_REMOTE, NodePublishWait::AwaitingConsent).await;
    give_identity(&mut elsewhere, ADA);
    elsewhere.mode = AppMode::List;
    let (mut declined, _second) = waiting(GITHUB_REMOTE, NodePublishWait::Declined).await;
    give_identity(&mut declined, ADA);
    declined.mode = view_mode();

    // Act
    elsewhere.ask_node_publish_consent_if_due().await;
    let left_alone = matches!(elsewhere.mode, AppMode::List);
    elsewhere.mode = view_mode();
    elsewhere.ask_node_publish_consent_if_due().await;
    declined.ask_node_publish_consent_if_due().await;

    // Assert
    assert!(left_alone);
    assert!(named(&elsewhere).is_some(), "asked once it is shown");
    assert!(matches!(declined.mode, AppMode::View { .. }));
}

#[tokio::test]
async fn the_graph_view_is_asked_over_and_comes_back_after_the_question() {
    // Arrange
    let (mut app, _directory) = waiting(GITHUB_REMOTE, NodePublishWait::AwaitingConsent).await;
    app.mode = AppMode::ExecutionGraph(Box::new(inspector(&app).await));
    give_identity(&mut app, ADA);

    // Act
    app.ask_node_publish_consent_if_due().await;
    let asked = named(&app).is_some();
    show_question(&app);
    answer(&mut app, KeyCode::Esc).await;

    // Assert
    assert!(asked);
    assert!(matches!(app.mode, AppMode::ExecutionGraph(_)));
}

#[tokio::test]
async fn yes_records_what_the_question_showed_and_says_so_in_the_chat() {
    // Arrange
    let (mut app, _directory) = waiting(GITHUB_REMOTE, NodePublishWait::AwaitingConsent).await;
    give_identity(&mut app, ADA);
    app.mode = view_mode();
    app.ask_node_publish_consent_if_due().await;
    show_question(&app);

    // Act
    answer(&mut app, KeyCode::Char('y')).await;
    let stored = app
        .services
        .db()
        .node_pull_requests()
        .load_session_node_publish("sess")
        .await
        .expect("read")
        .expect("a decision");
    let chat = replay(&session_transcript(&app));

    // Assert
    assert!(matches!(app.mode, AppMode::View { .. }));
    assert_eq!(
        (
            stored.is_enabled,
            stored.remote_name.as_str(),
            stored.repository_url.as_str(),
            stored
                .identity
                .as_ref()
                .map(|identity| identity.name.as_str()),
        ),
        (true, "origin", GITHUB, Some("Ada"))
    );
    assert!(
        chat.contains(
            "[Pull Request] Publishing node branches to `origin` at https://github.com/acme/repo \
             is on, under Ada <ada@example.com>."
        ),
        "{chat}"
    );
}

#[tokio::test]
async fn no_records_the_refusal_and_says_publishing_is_off() {
    // Arrange
    let (mut app, _directory) = waiting(
        Remote::At("https://gitlab.com/group/project.git"),
        NodePublishWait::AwaitingConsent,
    )
    .await;
    give_identity(&mut app, ADA);
    app.mode = view_mode();
    app.ask_node_publish_consent_if_due().await;
    show_question(&app);

    // Act
    answer(&mut app, KeyCode::Char('n')).await;
    let stored = app
        .services
        .db()
        .node_pull_requests()
        .load_session_node_publish("sess")
        .await
        .expect("read")
        .expect("a decision");
    let chat = replay(&session_transcript(&app));

    // Assert
    assert!(!stored.is_enabled);
    assert_eq!(stored.repository_url, "https://gitlab.com/group/project");
    assert!(
        chat.contains("[Pull Request] Publishing is off for this session's node branches."),
        "{chat}"
    );
}

#[tokio::test]
async fn a_question_that_cannot_name_what_it_asks_about_says_why_once_and_opens_nothing() {
    let cases = [
        (GITHUB_REMOTE, None, "Git has no commit name and email"),
        (
            Remote::At("https://git.example.com/acme/repo.git"),
            ADA,
            "cannot name the repository",
        ),
        (Remote::Unrecorded, ADA, "cannot name the repository"),
    ];
    for (remote, identity, said) in cases {
        // Arrange
        let (mut app, _directory) = waiting(remote, NodePublishWait::AwaitingConsent).await;
        give_identity(&mut app, identity);
        app.mode = view_mode();

        // Act
        app.ask_node_publish_consent_if_due().await;
        app.ask_node_publish_consent_if_due().await;
        let chat = replay(&session_transcript(&app));

        // Assert
        assert!(matches!(app.mode, AppMode::View { .. }));
        assert_eq!(chat.matches(said).count(), 1, "{said} in {chat}");
    }
}

#[tokio::test]
async fn p_in_the_graph_view_asks_again_when_publishing_is_off_or_the_remote_moved() {
    for wait in [NodePublishWait::Declined, NodePublishWait::NotConsented] {
        // Arrange
        let (mut app, _directory) = waiting(GITHUB_REMOTE, wait).await;
        app.mode = AppMode::ExecutionGraph(Box::new(inspector(&app).await));
        give_identity(&mut app, ADA);

        // Act
        press(&mut app, KeyCode::Char('P')).await;
        let asked = named(&app).is_some();
        show_question(&app);
        answer(&mut app, KeyCode::Esc).await;

        // Assert
        assert!(asked);
        assert!(matches!(app.mode, AppMode::ExecutionGraph(_)));
    }
}

#[tokio::test]
async fn p_says_so_when_nothing_waits_for_a_decision_or_the_question_cannot_open() {
    // Arrange
    let (mut app, _directory) = waiting(GITHUB_REMOTE, NodePublishWait::AwaitingConsent).await;
    app.mode = AppMode::ExecutionGraph(Box::new(inspector(&app).await));
    give_identity(&mut app, None);

    // Act
    press(&mut app, KeyCode::Char('P')).await;
    let without_identity = inspector_notice(&app);
    app.services
        .node_publish_statuses
        .hold_session("sess", NodePublishWait::WorktreeNotReady);
    press(&mut app, KeyCode::Char('P')).await;
    let nothing = inspector_notice(&app);

    // Assert
    assert!(without_identity.contains("Git has no commit name and email"));
    assert_eq!(nothing, NOTHING_TO_DECIDE);
}

#[tokio::test]
async fn a_node_waiting_for_the_decision_shows_it_with_the_key_that_opens_it() {
    // Arrange
    let (mut app, _directory) = waiting(GITHUB_REMOTE, NodePublishWait::AwaitingConsent).await;
    let waiting_view = inspector(&app).await;
    app.services
        .node_publish_statuses
        .hold_session("sess", NodePublishWait::WorktreeNotReady);
    let other_view = inspector(&app).await;
    app.mode = AppMode::ExecutionGraph(Box::new(waiting_view.clone()));

    // Act
    let shown = render_inspector(&app);

    // Assert
    assert_eq!(
        waiting_view.publish_hold.as_deref(),
        Some("waits for your OK to publish (P)")
    );
    assert_eq!(other_view.publish_hold, None);
    assert!(
        shown.contains("waits for your OK to publish (P)"),
        "{shown}"
    );
    assert!(shown.contains("P publish node branches"), "{shown}");
}

#[tokio::test]
async fn the_question_stays_closed_while_the_graph_is_typed_in_or_measuring() {
    // Arrange
    let (mut typing, _first) = waiting(GITHUB_REMOTE, NodePublishWait::AwaitingConsent).await;
    let mut view = inspector(&typing).await;
    give_identity(&mut typing, ADA);
    view.editor = Some(crate::presentation::execution_graph::GraphEditor {
        input: crate::domain::input::InputState::with_text("cancel".into()),
        kind: crate::presentation::execution_graph::GraphEditKind::Cancel,
        needs_reconciliation: false,
    });
    typing.mode = AppMode::ExecutionGraph(Box::new(view));
    let (mut measuring, _second) = waiting(GITHUB_REMOTE, NodePublishWait::AwaitingConsent).await;
    let mut view = inspector(&measuring).await;
    give_identity(&mut measuring, ADA);
    view.reclaim_loading = true;
    measuring.mode = AppMode::ExecutionGraph(Box::new(view));

    // Act
    typing.ask_node_publish_consent_if_due().await;
    measuring.ask_node_publish_consent_if_due().await;
    press(&mut measuring, KeyCode::Char('P')).await;
    let said = inspector_notice(&measuring);

    // Assert
    assert!(matches!(&typing.mode, AppMode::ExecutionGraph(view) if view.editor.is_some()));
    assert!(matches!(&measuring.mode, AppMode::ExecutionGraph(view) if view.reclaim_loading));
    assert!(said.contains("measuring"), "{said}");
    assert!(
        typing.services.node_publish_statuses.mark_asked("sess"),
        "a question that could not open is not spent"
    );
}

#[tokio::test]
async fn an_answer_in_the_graph_view_changes_what_its_rows_say_until_it_reloads() {
    for (key, hold) in [
        ('y', None),
        ('n', Some("publishing is off (P)".to_string())),
    ] {
        // Arrange
        let (mut app, _directory) = waiting(GITHUB_REMOTE, NodePublishWait::AwaitingConsent).await;
        app.mode = AppMode::ExecutionGraph(Box::new(inspector(&app).await));
        give_identity(&mut app, ADA);
        press(&mut app, KeyCode::Char('P')).await;
        show_question(&app);

        // Act
        answer(&mut app, KeyCode::Char(key)).await;

        // Assert
        assert!(
            matches!(&app.mode, AppMode::ExecutionGraph(view) if view.publish_hold == hold),
            "{key}"
        );
    }
}
