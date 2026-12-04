//! The questions the host asks before a session publishes, the choices that
//! answer them, and the actions they hold back.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use ag_git::{GitClient, RealGitClient, RemoteAddresses, SessionPushExpectation};
use ag_session::SessionError;

use super::{CONFIRM_ON_THE_HOST, RemoteQuestion, confirm_remote, remote_question};
use crate::app::command_gateway::{CommandDelivery, CommandInitiator, ReviewRequestCommand};
use crate::app::node_pull_request::{SessionRemoteRecord, session_remote, session_remote_record};
use crate::domain::session::{PublishBranchAction, SessionId};
use crate::infra::db::{AppRepositories, SessionRemote};
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode};
use crate::presentation::remote_confirmation::{
    RemoteChoice, RemoteConfirmation, RemoteConfirmationDecision, RemoteConfirmedAction,
};
use crate::test_support::{new_git_test_app, new_git_test_app_with_pool};

/// The time every confirmation of these tests is stamped with.
const NOW: i64 = 1_700_000_000;

/// The address the project confirmed.
const PROJECT_URL: &str = "https://example.com/team/repo.git";

/// An address another session's agent wrote.
const HOSTILE_URL: &str = "https://example.com/planted/repo.git";

/// The addresses of an `origin` fetched and pushed at `url`.
fn addresses(url: &str) -> RemoteAddresses {
    RemoteAddresses {
        fetch_url: url.to_string(),
        push_urls: vec![url.to_string()],
    }
}

/// `url`'s addresses as the store keeps them.
fn stored(url: &str) -> SessionRemote {
    SessionRemote {
        fetch_url: url.to_string(),
        push_urls: vec![url.to_string()],
    }
}

/// A store with the project at `/tmp/project` and the sessions `ids`, none
/// holding a remote.
async fn database_with_sessions(ids: &[&str]) -> (AppRepositories, i64) {
    let db = AppRepositories::in_memory().await.expect("database");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("project");
    for id in ids {
        db.sessions()
            .insert_session(
                id,
                ag_session::test_support::CODEX_MODEL_ID,
                "main",
                "Review",
                project_id,
            )
            .await
            .expect("session");
    }

    (db, project_id)
}

/// Records `url` unconfirmed for `session_id`.
async fn record_unconfirmed(db: &AppRepositories, session_id: &str, url: &str) {
    db.sessions()
        .record_session_remote(session_id, &stored(url), None)
        .await
        .expect("record");
}

/// Makes `url` the confirmed remote of the project through the session
/// `confirming`, which holds it.
async fn confirm_project(db: &AppRepositories, confirming: &str, url: &str) {
    record_unconfirmed(db, confirming, url).await;
    assert!(
        db.sessions()
            .confirm_project_remote(confirming, (&stored(url), None), NOW)
            .await
            .expect("confirm")
    );
}

/// Marks `session_id` as having pushed its branch.
async fn mark_published(db: &AppRepositories, session_id: &str) {
    db.sessions()
        .record_session_published_push(session_id, "origin/wt/branch", "abc")
        .await
        .expect("published");
}

#[tokio::test]
async fn a_confirmed_or_unavailable_remote_asks_nothing() {
    // Arrange
    let (db, _) = database_with_sessions(&["confirmed", "unavailable"]).await;
    db.sessions()
        .record_session_remote("confirmed", &stored(PROJECT_URL), Some(NOW))
        .await
        .expect("record");
    db.sessions()
        .record_session_remote_unavailable("unavailable", "no remote")
        .await
        .expect("reason");

    // Act
    let questions = [
        remote_question(&db, "confirmed", NOW).await.expect("read"),
        remote_question(&db, "unavailable", NOW)
            .await
            .expect("read"),
        remote_question(&db, "missing", NOW).await.expect("read"),
    ];

    // Assert
    assert_eq!(questions, [None, None, None]);
}

#[tokio::test]
async fn unconfirmed_addresses_with_no_confirmed_project_remote_ask_for_them() {
    // Arrange
    let (db, _) = database_with_sessions(&["session-a"]).await;
    record_unconfirmed(&db, "session-a", HOSTILE_URL).await;

    // Act
    let question = remote_question(&db, "session-a", NOW).await.expect("read");

    // Assert
    assert_eq!(
        question,
        Some(RemoteQuestion {
            can_keep_project: false,
            project: None,
            shown: Some(addresses(HOSTILE_URL)),
        })
    );
}

#[tokio::test]
async fn unconfirmed_addresses_equal_to_the_projects_remote_confirm_without_asking() {
    // Arrange
    let (db, _) = database_with_sessions(&["confirming", "session-a"]).await;
    confirm_project(&db, "confirming", PROJECT_URL).await;
    record_unconfirmed(&db, "session-a", PROJECT_URL).await;
    mark_published(&db, "session-a").await;

    // Act
    let question = remote_question(&db, "session-a", NOW + 5)
        .await
        .expect("read");
    let record = session_remote_record(&db, "session-a").await.expect("read");

    // Assert
    assert_eq!(question, None);
    assert_eq!(
        record,
        SessionRemoteRecord::Recorded(addresses(PROJECT_URL))
    );
}

#[tokio::test]
async fn a_drift_offers_the_projects_remote_until_the_session_has_published() {
    // Arrange
    let (db, _) = database_with_sessions(&["confirming", "idle", "pushed"]).await;
    confirm_project(&db, "confirming", PROJECT_URL).await;
    for id in ["idle", "pushed"] {
        record_unconfirmed(&db, id, HOSTILE_URL).await;
    }
    mark_published(&db, "pushed").await;

    // Act
    let idle = remote_question(&db, "idle", NOW).await.expect("read");
    let pushed = remote_question(&db, "pushed", NOW).await.expect("read");

    // Assert
    let expected = |can_keep_project| {
        Some(RemoteQuestion {
            can_keep_project,
            project: Some(addresses(PROJECT_URL)),
            shown: Some(addresses(HOSTILE_URL)),
        })
    };
    assert_eq!(idle, expected(true));
    assert_eq!(pushed, expected(false));
}

#[tokio::test]
async fn a_session_without_a_record_is_offered_the_projects_remote_when_it_may_take_it() {
    // Arrange
    let (db, _) = database_with_sessions(&["confirming", "legacy", "pushed", "lonely"]).await;
    mark_published(&db, "pushed").await;
    let before_confirmation = remote_question(&db, "lonely", NOW).await.expect("read");
    confirm_project(&db, "confirming", PROJECT_URL).await;

    // Act
    let legacy = remote_question(&db, "legacy", NOW).await.expect("read");
    let pushed = remote_question(&db, "pushed", NOW).await.expect("read");

    // Assert
    assert_eq!(before_confirmation, None);
    assert_eq!(
        legacy,
        Some(RemoteQuestion {
            can_keep_project: true,
            project: Some(addresses(PROJECT_URL)),
            shown: None,
        })
    );
    assert_eq!(pushed, None);
}

#[tokio::test]
async fn using_what_was_shown_confirms_it_for_the_session_and_the_project() {
    // Arrange
    let (db, project_id) = database_with_sessions(&["session-a", "other-idle"]).await;
    record_unconfirmed(&db, "session-a", HOSTILE_URL).await;
    record_unconfirmed(&db, "other-idle", PROJECT_URL).await;
    let question = remote_question(&db, "session-a", NOW).await.expect("read");

    // Act
    let result = confirm_remote(
        &db,
        "session-a",
        &question.expect("question"),
        (RemoteChoice::UseShown, NOW),
    )
    .await;

    // Assert
    assert!(result.expect("store"));
    assert_eq!(
        session_remote_record(&db, "session-a").await.expect("read"),
        SessionRemoteRecord::Recorded(addresses(HOSTILE_URL))
    );
    assert_eq!(
        session_remote_record(&db, "other-idle")
            .await
            .expect("read"),
        SessionRemoteRecord::Recorded(addresses(HOSTILE_URL))
    );
    assert_eq!(
        db.projects()
            .load_project_remote(project_id)
            .await
            .expect("read")
            .map(|row| row.remote),
        Some(stored(HOSTILE_URL))
    );
}

#[tokio::test]
async fn keeping_the_projects_remote_gives_it_to_the_session_and_leaves_the_project_alone() {
    // Arrange
    let (db, _) = database_with_sessions(&["confirming", "poisoned", "legacy"]).await;
    confirm_project(&db, "confirming", PROJECT_URL).await;
    record_unconfirmed(&db, "poisoned", HOSTILE_URL).await;
    let drift = remote_question(&db, "poisoned", NOW).await.expect("read");
    let legacy = remote_question(&db, "legacy", NOW).await.expect("read");

    // Act
    let kept = confirm_remote(
        &db,
        "poisoned",
        &drift.expect("question"),
        (RemoteChoice::KeepProject, NOW),
    )
    .await;
    let adopted = confirm_remote(
        &db,
        "legacy",
        &legacy.expect("question"),
        (RemoteChoice::KeepProject, NOW),
    )
    .await;

    // Assert
    assert!(kept.expect("store") && adopted.expect("store"));
    for id in ["poisoned", "legacy"] {
        assert_eq!(
            session_remote_record(&db, id).await.expect("read"),
            SessionRemoteRecord::Recorded(addresses(PROJECT_URL)),
            "{id}"
        );
    }
}

#[tokio::test]
async fn a_choice_made_on_addresses_that_changed_confirms_nothing() {
    // Arrange
    let (db, project_id) = database_with_sessions(&["confirming", "session-a"]).await;
    confirm_project(&db, "confirming", PROJECT_URL).await;
    record_unconfirmed(&db, "session-a", HOSTILE_URL).await;
    let question = remote_question(&db, "session-a", NOW)
        .await
        .expect("read")
        .expect("question");
    let stale = RemoteQuestion {
        shown: Some(addresses("https://example.com/other/repo.git")),
        ..question.clone()
    };
    let cannot_keep = RemoteQuestion {
        can_keep_project: false,
        ..question.clone()
    };

    // Act
    let results = [
        confirm_remote(&db, "session-a", &stale, (RemoteChoice::UseShown, NOW)).await,
        confirm_remote(&db, "session-a", &stale, (RemoteChoice::KeepProject, NOW)).await,
        confirm_remote(
            &db,
            "session-a",
            &cannot_keep,
            (RemoteChoice::KeepProject, NOW),
        )
        .await,
    ];

    // Assert
    for result in results {
        assert!(!result.expect("store"));
    }
    assert_eq!(
        session_remote_record(&db, "session-a").await.expect("read"),
        SessionRemoteRecord::Unconfirmed(addresses(HOSTILE_URL))
    );
    assert_eq!(
        db.projects()
            .load_project_remote(project_id)
            .await
            .expect("read")
            .map(|row| row.remote),
        Some(stored(PROJECT_URL))
    );
}

#[tokio::test]
async fn using_what_was_shown_leaves_a_project_remote_confirmed_since_untouched() {
    // Arrange
    let (db, project_id) = database_with_sessions(&["confirming", "session-a"]).await;
    record_unconfirmed(&db, "session-a", HOSTILE_URL).await;
    mark_published(&db, "session-a").await;
    let no_project_remote = remote_question(&db, "session-a", NOW)
        .await
        .expect("read")
        .expect("question");
    confirm_project(&db, "confirming", PROJECT_URL).await;
    let project_remote = remote_question(&db, "session-a", NOW)
        .await
        .expect("read")
        .expect("question");
    let newer_url = "https://example.com/newer/repo.git";
    assert!(
        db.projects()
            .replace_project_remote(
                project_id,
                Some(stored(PROJECT_URL)),
                &stored(newer_url),
                NOW
            )
            .await
            .expect("replace")
    );

    // Act
    let results = [
        confirm_remote(
            &db,
            "session-a",
            &no_project_remote,
            (RemoteChoice::UseShown, NOW),
        )
        .await,
        confirm_remote(
            &db,
            "session-a",
            &project_remote,
            (RemoteChoice::UseShown, NOW),
        )
        .await,
    ];

    // Assert
    for result in results {
        assert!(!result.expect("store"));
    }
    assert_eq!(
        db.projects()
            .load_project_remote(project_id)
            .await
            .expect("read")
            .map(|row| row.remote),
        Some(stored(newer_url))
    );
}

/// A prompt row for `session_id` before `then` goes on, as the session view
/// restores it.
fn restore_view(session_id: &str) -> ConfirmationViewMode {
    ConfirmationViewMode {
        scroll_offset: Some(3),
        session_id: SessionId::from(session_id),
    }
}

/// A new session of `app`, recorded unconfirmed at [`HOSTILE_URL`].
async fn unconfirmed_session(app: &mut crate::app::App) -> String {
    let session_id = app.create_session().await.expect("session");
    record_unconfirmed(app.services.db(), &session_id, HOSTILE_URL).await;

    session_id
}

#[tokio::test]
async fn an_action_that_needs_the_remote_opens_the_prompt_and_waits() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let session_id = unconfirmed_session(&mut app).await;

    // Act
    let may_go_on = app
        .confirm_remote_before(
            &restore_view(&session_id),
            &session_id,
            RemoteConfirmedAction::Sync,
        )
        .await;

    // Assert
    assert!(!may_go_on);
    assert!(matches!(
        &app.mode,
        AppMode::RemoteConfirmation { confirmation, restore_view }
            if confirmation.session_id == session_id.as_str()
                && confirmation.shown == Some(addresses(HOSTILE_URL))
                && confirmation.project.is_none()
                && confirmation.then == RemoteConfirmedAction::Sync
                && confirmation.focus() == 1
                && restore_view.scroll_offset == Some(3)
    ));
}

#[tokio::test]
async fn an_action_goes_on_when_nothing_is_asked() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let session_id = app.create_session().await.expect("session");

    // Act
    let may_go_on = app
        .confirm_remote_before(
            &restore_view(&session_id),
            &session_id,
            RemoteConfirmedAction::Sync,
        )
        .await;

    // Assert
    assert!(may_go_on);
    assert!(matches!(app.mode, AppMode::List));
}

/// The prompt of `session_id` over `then`, as `confirm_remote_before` builds
/// it.
fn prompt(session_id: &str, then: RemoteConfirmedAction) -> Box<RemoteConfirmation> {
    Box::new(RemoteConfirmation::new(
        SessionId::from(session_id),
        (Some(addresses(HOSTILE_URL)), None),
        false,
        then,
    ))
}

#[tokio::test]
async fn staying_keeps_the_prompt_and_cancelling_restores_the_view_without_the_action() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let session_id = unconfirmed_session(&mut app).await;

    // Act
    app.apply_remote_confirmation_decision(
        RemoteConfirmationDecision::Stay,
        prompt(&session_id, RemoteConfirmedAction::Sync),
        restore_view(&session_id),
    )
    .await;
    let staying = matches!(app.mode, AppMode::RemoteConfirmation { .. });
    app.apply_remote_confirmation_decision(
        RemoteConfirmationDecision::Cancel,
        prompt(&session_id, RemoteConfirmedAction::Sync),
        restore_view(&session_id),
    )
    .await;

    // Assert
    assert!(staying);
    assert!(matches!(
        app.mode,
        AppMode::View {
            scroll_offset: Some(3),
            ..
        }
    ));
    assert_eq!(
        session_remote_record(app.services.db(), &session_id)
            .await
            .expect("read"),
        SessionRemoteRecord::Unconfirmed(addresses(HOSTILE_URL))
    );
}

#[tokio::test]
async fn a_choice_made_on_a_stale_prompt_opens_it_again_with_the_current_addresses() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let session_id = unconfirmed_session(&mut app).await;
    let mut stale = prompt(&session_id, RemoteConfirmedAction::Sync);
    stale.shown = Some(addresses("https://example.com/other/repo.git"));

    // Act
    app.apply_remote_confirmation_decision(
        RemoteConfirmationDecision::Choose(RemoteChoice::UseShown),
        stale,
        restore_view(&session_id),
    )
    .await;

    // Assert
    assert!(matches!(
        &app.mode,
        AppMode::RemoteConfirmation { confirmation, restore_view }
            if confirmation.session_id == session_id.as_str()
                && confirmation.shown == Some(addresses(HOSTILE_URL))
                && confirmation.then == RemoteConfirmedAction::Sync
                && confirmation.notice.is_some_and(|notice| notice.contains("The remote changed"))
                && confirmation.focus() == 1
                && restore_view.scroll_offset == Some(3)
    ));
    assert_eq!(
        session_remote_record(app.services.db(), &session_id)
            .await
            .expect("read"),
        SessionRemoteRecord::Unconfirmed(addresses(HOSTILE_URL))
    );
}

#[tokio::test]
async fn a_choice_made_after_the_project_remote_changed_confirms_nothing_and_asks_again() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let session_id = unconfirmed_session(&mut app).await;
    mark_published(app.services.db(), &session_id).await;
    let confirming = app.create_session().await.expect("session");
    let confirmed_at = app.remote_confirmation_time();
    let first = remote_question(app.services.db(), &session_id, confirmed_at)
        .await
        .expect("read")
        .expect("question");
    confirm_project(app.services.db(), &confirming, PROJECT_URL).await;

    // Act
    app.apply_remote_confirmation_decision(
        RemoteConfirmationDecision::Choose(RemoteChoice::UseShown),
        Box::new(RemoteConfirmation::new(
            SessionId::from(session_id.as_str()),
            (first.shown, first.project),
            first.can_keep_project,
            RemoteConfirmedAction::Sync,
        )),
        restore_view(&session_id),
    )
    .await;

    // Assert
    assert!(matches!(
        &app.mode,
        AppMode::RemoteConfirmation { confirmation, .. }
            if confirmation.shown == Some(addresses(HOSTILE_URL))
                && confirmation.project == Some(addresses(PROJECT_URL))
                && !confirmation.can_keep_project
                && confirmation.notice.is_some()
    ));
    assert_eq!(
        session_remote_record(app.services.db(), &session_id)
            .await
            .expect("read"),
        SessionRemoteRecord::Unconfirmed(addresses(HOSTILE_URL))
    );
}

#[tokio::test]
async fn a_choice_that_no_longer_holds_and_leaves_nothing_to_ask_shows_why() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let session_id = unconfirmed_session(&mut app).await;
    let confirmed_at = app.remote_confirmation_time();
    app.services
        .db()
        .sessions()
        .confirm_session_remote(&session_id, &stored(HOSTILE_URL), confirmed_at)
        .await
        .expect("confirm");
    let mut stale = prompt(&session_id, RemoteConfirmedAction::Sync);
    stale.shown = Some(addresses("https://example.com/other/repo.git"));

    // Act
    app.apply_remote_confirmation_decision(
        RemoteConfirmationDecision::Choose(RemoteChoice::UseShown),
        stale,
        restore_view(&session_id),
    )
    .await;

    // Assert
    assert!(matches!(
        &app.mode,
        AppMode::ViewInfoPopup { title, message, .. }
            if title == "Remote not confirmed" && message.contains("The remote changed")
    ));
}

#[tokio::test]
async fn a_choice_made_after_the_shown_addresses_were_confirmed_elsewhere_goes_on() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let session_id = unconfirmed_session(&mut app).await;
    let confirming = app.create_session().await.expect("session");
    confirm_project(app.services.db(), &confirming, HOSTILE_URL).await;
    let mut stale = prompt(&session_id, RemoteConfirmedAction::Sync);
    stale.project = None;

    // Act
    app.apply_remote_confirmation_decision(
        RemoteConfirmationDecision::Choose(RemoteChoice::UseShown),
        stale,
        restore_view(&session_id),
    )
    .await;

    // Assert
    assert_eq!(
        session_remote_record(app.services.db(), &session_id)
            .await
            .expect("read"),
        SessionRemoteRecord::Recorded(addresses(HOSTILE_URL))
    );
    let output = app
        .services
        .db()
        .sessions()
        .load_session_messages(&session_id)
        .await
        .expect("transcript");
    assert!(
        output
            .iter()
            .any(|message| message.content.contains("[Sync Error]")),
        "the held-back sync ran and its refusal is in the transcript"
    );
    assert!(matches!(app.mode, AppMode::View { .. }));
}

#[tokio::test]
async fn a_choice_that_cannot_be_asked_again_shows_the_error() {
    // Arrange
    let (mut app, _directory, pool) = new_git_test_app_with_pool().await;
    let session_id = unconfirmed_session(&mut app).await;
    pool.close().await;

    // Act
    app.apply_remote_confirmation_decision(
        RemoteConfirmationDecision::Choose(RemoteChoice::KeepProject),
        prompt(&session_id, RemoteConfirmedAction::Sync),
        restore_view(&session_id),
    )
    .await;

    // Assert
    assert!(matches!(
        &app.mode,
        AppMode::ViewInfoPopup { title, message, .. }
            if title == "Remote not confirmed" && !message.contains("The remote changed")
    ));
}

#[tokio::test]
async fn a_choice_that_cannot_be_written_shows_the_error_and_runs_nothing() {
    // Arrange
    let (mut app, _directory, pool) = new_git_test_app_with_pool().await;
    let session_id = unconfirmed_session(&mut app).await;
    pool.close().await;

    // Act
    app.apply_remote_confirmation_decision(
        RemoteConfirmationDecision::Choose(RemoteChoice::UseShown),
        prompt(&session_id, RemoteConfirmedAction::Sync),
        restore_view(&session_id),
    )
    .await;

    // Assert
    assert!(matches!(
        &app.mode,
        AppMode::ViewInfoPopup { title, message, .. }
            if title == "Remote not confirmed" && !message.contains("The remote changed")
    ));
}

#[tokio::test]
async fn confirming_goes_on_with_the_action_the_prompt_held_back() {
    for (case, then) in [
        (
            "push",
            RemoteConfirmedAction::Push {
                remote_branch_name: Some("topic".to_string()),
            },
        ),
        (
            "review request",
            RemoteConfirmedAction::PublishReviewRequest {
                is_branch_pushed: false,
                remote_branch_name: None,
            },
        ),
        ("sync", RemoteConfirmedAction::Sync),
        (
            "merge",
            RemoteConfirmedAction::MergeReviewRequest { bypass: false },
        ),
    ] {
        // Arrange
        let (mut app, _directory) = new_git_test_app().await;
        let session_id = unconfirmed_session(&mut app).await;

        // Act
        app.apply_remote_confirmation_decision(
            RemoteConfirmationDecision::Choose(RemoteChoice::UseShown),
            prompt(&session_id, then),
            restore_view(&session_id),
        )
        .await;

        // Assert
        assert_eq!(
            session_remote_record(app.services.db(), &session_id)
                .await
                .expect("read"),
            SessionRemoteRecord::Recorded(addresses(HOSTILE_URL)),
            "{case}"
        );
        match case {
            "push" => {
                let label = app.sessions.state().sessions()[0]
                    .transient_messages
                    .get(crate::domain::transient_message::TransientMessageSlot::BranchPublish)
                    .map(|message| message.body.text());
                assert_eq!(label, Some("Pushing branch..."), "{case}");
            }
            "sync" => {
                let output = app
                    .services
                    .db()
                    .sessions()
                    .load_session_messages(&session_id)
                    .await
                    .expect("transcript");
                assert!(
                    output
                        .iter()
                        .any(|message| message.content.contains("[Sync Error]")),
                    "{case}: the sync ran and its refusal is in the transcript"
                );
            }
            "review request" => assert!(
                matches!(app.mode, AppMode::Confirmation { .. }),
                "{case}: the watch question follows"
            ),
            _ => {
                let output = app
                    .services
                    .db()
                    .sessions()
                    .load_session_messages(&session_id)
                    .await
                    .expect("transcript");
                assert!(
                    output
                        .iter()
                        .any(|message| message.content.contains("[Merge Error]")),
                    "{case}: the refused merge is reported in the transcript"
                );
            }
        }
    }
}

#[tokio::test]
async fn publishing_asks_before_any_push_or_review_request_leaves_the_machine() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let session_id = unconfirmed_session(&mut app).await;
    let view = restore_view(&session_id);
    let mut asked = Vec::new();
    let held = |mode: &AppMode| match mode {
        AppMode::RemoteConfirmation { confirmation, .. } => Some(confirmation.then.clone()),
        _ => None,
    };

    // Act
    app.start_publish_branch_action(
        view.clone(),
        &session_id,
        PublishBranchAction::Push,
        Some("topic".to_string()),
    )
    .await;
    asked.push(held(&app.mode));
    app.mode = AppMode::List;
    app.start_review_request_publish(view.clone(), &session_id, None)
        .await;
    asked.push(held(&app.mode));
    app.mode = AppMode::List;
    app.submit_review_request_publish(view, Some("review/topic".to_string()), true)
        .await;
    asked.push(held(&app.mode));

    // Assert
    assert_eq!(
        asked,
        [
            Some(RemoteConfirmedAction::Push {
                remote_branch_name: Some("topic".to_string())
            }),
            Some(RemoteConfirmedAction::PublishReviewRequest {
                is_branch_pushed: false,
                remote_branch_name: None
            }),
            Some(RemoteConfirmedAction::PublishReviewRequest {
                is_branch_pushed: true,
                remote_branch_name: Some("review/topic".to_string())
            }),
        ]
    );
}

#[tokio::test]
async fn a_merge_the_host_refuses_is_reported_in_the_transcript() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let session_id = app.create_session().await.expect("session");

    // Act
    app.merge_review_request_reporting_rejection(&SessionId::from(session_id.as_str()), false)
        .await;
    let messages = app
        .services
        .db()
        .sessions()
        .load_session_messages(&session_id)
        .await
        .expect("transcript");

    // Assert
    assert!(
        messages
            .iter()
            .any(|message| message.content.contains("[Merge Error]")),
        "{messages:?}"
    );
}

#[tokio::test]
async fn a_sync_asks_first_only_when_it_fetches_the_base_from_the_remote() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let session_id = unconfirmed_session(&mut app).await;
    let view = restore_view(&session_id);

    // Act
    app.rebase_session_confirming_remote(view.clone(), &session_id)
        .await;
    let unpublished = matches!(app.mode, AppMode::RemoteConfirmation { .. });
    app.sessions.sessions_mut()[0].published_upstream_ref = Some("origin/wt/topic".to_string());
    app.rebase_session_confirming_remote(view, &session_id)
        .await;
    let published = matches!(app.mode, AppMode::RemoteConfirmation { .. });

    // Assert
    assert!(!unpublished);
    assert!(published);
}

/// Publishes `delivery` for `session_id` as `initiator` and returns what the
/// host answered.
async fn admitted_as(
    app: &mut crate::app::App,
    initiator: CommandInitiator,
    delivery: CommandDelivery,
) -> Result<(), SessionError> {
    app.admit_session_command(crate::app::command_gateway::SessionCommand::new(
        initiator, delivery,
    ))
    .await
}

#[tokio::test]
async fn callers_that_cannot_ask_the_user_are_refused_until_the_host_confirmed() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let session_id = unconfirmed_session(&mut app).await;
    let session = SessionId::from(session_id.as_str());
    let mut results = Vec::new();

    // Act
    for initiator in [CommandInitiator::Remote, CommandInitiator::SessionApi] {
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();
        let publish = CommandDelivery::Review {
            request: ReviewRequestCommand::new(session.clone(), None),
            response_tx: Some(response_tx),
        };
        results.push(admitted_as(&mut app, initiator, publish).await.err());
        results.push(response_rx.await.expect("answered").err());
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();
        let merge = CommandDelivery::ReviewRequestMerge {
            bypass: false,
            response_tx: Some(response_tx),
            session_id: session.clone(),
        };
        results.push(admitted_as(&mut app, initiator, merge).await.err());
        results.push(response_rx.await.expect("answered").err());
    }

    // Assert
    let refused = Some(SessionError::Operation(CONFIRM_ON_THE_HOST.to_string()));
    assert_eq!(results[1], refused);
    assert_eq!(results[3], refused);
    assert_eq!(results[5], refused);
    assert_eq!(results[7], refused);
    assert!(app.remote_needs_confirmation(&session_id).await);
}

#[tokio::test]
async fn the_terminal_is_not_refused_by_the_admission_check_and_confirmed_sessions_are_not_either()
{
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let unconfirmed = unconfirmed_session(&mut app).await;
    let confirmed = app.create_session().await.expect("session");
    app.services
        .db()
        .sessions()
        .record_session_remote(&confirmed, &stored(HOSTILE_URL), Some(NOW))
        .await
        .expect("confirmed record");
    let refused = Err(SessionError::Operation(CONFIRM_ON_THE_HOST.to_string()));
    let mut answers = Vec::new();

    // Act
    for (initiator, session_id) in [
        (CommandInitiator::SessionView, &unconfirmed),
        (CommandInitiator::Remote, &confirmed),
        (CommandInitiator::SessionApi, &confirmed),
    ] {
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();
        let delivered = admitted_as(
            &mut app,
            initiator,
            CommandDelivery::Review {
                request: ReviewRequestCommand::new(SessionId::from(session_id.as_str()), None),
                response_tx: Some(response_tx),
            },
        )
        .await;
        answers.push(delivered);
        answers.push(
            response_rx
                .await
                .map_or(Ok(()), |answer| answer.map(|_| ())),
        );
    }

    // Assert
    for answer in answers {
        assert_ne!(answer, refused);
    }
}

/// Runs `git` in `directory` as the tests' author, ignoring every global and
/// system configuration.
fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(arguments)
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    String::from_utf8(output.stdout).expect("UTF-8")
}

/// The repositories a poisoning of one session leaves behind.
struct Poisoning {
    db: AppRepositories,
    directory: tempfile::TempDir,
    evil: PathBuf,
    good: PathBuf,
    marker: PathBuf,
    project: PathBuf,
    worktree: PathBuf,
}

impl Poisoning {
    /// The project confirms `good`, and a session started after another
    /// session's agent pointed `origin` at `evil`, a bare repository whose
    /// `pre-receive` hook marks that it ran, holds `evil` unconfirmed.
    async fn start() -> Self {
        let directory = tempfile::tempdir().expect("directory");
        let root = directory.path().canonicalize().expect("root");
        let good = root.join("good.git");
        let evil = root.join("evil.git");
        let project = root.join("project");
        let worktree = root.join("worktree-b");
        let marker = root.join("hook-ran");
        for bare in [&good, &evil] {
            std::fs::create_dir_all(bare).expect("bare folder");
            git(bare, &["init", "-q", "--bare", "-b", "main"]);
        }
        let hook = evil.join("hooks/pre-receive");
        std::fs::create_dir_all(hook.parent().expect("hooks")).expect("hooks folder");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).expect("hook");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
            .expect("executable hook");
        std::fs::create_dir_all(&project).expect("project folder");
        git(&project, &["init", "-q", "-b", "main"]);
        git(&project, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(
            &project,
            &["remote", "add", "origin", good.to_str().expect("UTF-8")],
        );
        git(
            &project,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt/b",
                worktree.to_str().expect("UTF-8"),
            ],
        );
        std::fs::write(worktree.join("change.txt"), "work\n").expect("change");
        git(&worktree, &["add", "change.txt"]);
        git(&worktree, &["commit", "-q", "-m", "Change"]);
        let db = AppRepositories::in_memory().await.expect("database");
        let project_id = db
            .projects()
            .upsert_project(project.to_str().expect("UTF-8"), Some("main".to_string()))
            .await
            .expect("project");
        for id in ["session-a", "session-b"] {
            db.sessions()
                .insert_session(
                    id,
                    ag_session::test_support::CODEX_MODEL_ID,
                    "main",
                    "Review",
                    project_id,
                )
                .await
                .expect("session");
        }
        let good_url = good.to_str().expect("UTF-8");
        let evil_url = evil.to_str().expect("UTF-8");
        confirm_project(&db, "session-a", good_url).await;
        record_unconfirmed(&db, "session-b", evil_url).await;

        Self {
            db,
            directory,
            evil,
            good,
            marker,
            project,
            worktree,
        }
    }

    /// Pushes session B's branch to the addresses the host recorded for it.
    async fn push_session_b(&self) -> Result<(), String> {
        let remote = session_remote(&self.db, "session-b")
            .await
            .map_err(|error| error.to_string())?;
        RealGitClient
            .push_session_branch(
                self.worktree.clone(),
                self.project.join(".git"),
                remote,
                "wt/b".to_string(),
                SessionPushExpectation::Absent,
            )
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// The branches `repository`, a bare repository, holds.
    fn branches(&self, repository: &Path) -> String {
        let _ = &self.directory;

        git(repository, &["for-each-ref", "--format=%(refname)"])
    }
}

#[tokio::test]
async fn keeping_the_projects_remote_pushes_to_it_and_never_runs_the_planted_hook() {
    // Arrange
    let poisoning = Poisoning::start().await;
    let question = remote_question(&poisoning.db, "session-b", NOW)
        .await
        .expect("read")
        .expect("the planted address is asked about");
    let refused_before = poisoning.push_session_b().await;

    // Act
    confirm_remote(
        &poisoning.db,
        "session-b",
        &question,
        (RemoteChoice::KeepProject, NOW),
    )
    .await
    .expect("confirmed");
    let pushed = poisoning.push_session_b().await;

    // Assert
    assert!(
        refused_before
            .expect_err("unconfirmed")
            .contains("confirm the remote first")
    );
    assert_eq!(pushed, Ok(()));
    assert_eq!(
        poisoning.branches(&poisoning.good).trim(),
        "refs/heads/wt/b"
    );
    assert_eq!(poisoning.branches(&poisoning.evil).trim(), "");
    assert!(!poisoning.marker.exists(), "the planted hook never ran");
}

#[tokio::test]
async fn cancelling_the_question_pushes_nothing_anywhere() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let poisoning = Poisoning::start().await;
    let question = remote_question(&poisoning.db, "session-b", NOW)
        .await
        .expect("read");
    let held = RemoteConfirmedAction::Push {
        remote_branch_name: None,
    };

    // Act
    app.apply_remote_confirmation_decision(
        RemoteConfirmationDecision::Cancel,
        prompt("session-b", held),
        restore_view("session-b"),
    )
    .await;
    let pushed = poisoning.push_session_b().await;

    // Assert
    assert!(question.is_some_and(|question| question.can_keep_project));
    assert!(matches!(app.mode, AppMode::View { .. }));
    assert!(pushed.is_err());
    assert_eq!(poisoning.branches(&poisoning.good).trim(), "");
    assert_eq!(poisoning.branches(&poisoning.evil).trim(), "");
    assert!(!poisoning.marker.exists(), "the planted hook never ran");
}

#[tokio::test]
async fn using_the_planted_address_is_the_users_choice_to_make_and_then_it_pushes_there() {
    // Arrange
    let poisoning = Poisoning::start().await;
    let question = remote_question(&poisoning.db, "session-b", NOW)
        .await
        .expect("read")
        .expect("question");

    // Act
    confirm_remote(
        &poisoning.db,
        "session-b",
        &question,
        (RemoteChoice::UseShown, NOW),
    )
    .await
    .expect("confirmed");
    let pushed = poisoning.push_session_b().await;

    // Assert
    assert_eq!(pushed, Ok(()));
    assert_eq!(
        poisoning.branches(&poisoning.evil).trim(),
        "refs/heads/wt/b"
    );
    assert!(poisoning.marker.exists(), "the user confirmed that address");
}
