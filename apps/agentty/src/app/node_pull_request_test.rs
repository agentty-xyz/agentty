//! The publishing run of a session: one at a time, once more when asked
//! meanwhile, and started after a pass only for graphs with worktrees of
//! their own.

use std::num::NonZeroU64;
use std::sync::{Arc, PoisonError};

use ag_session::{EnvId, ExecutionGraph, NodePublishProblem, NodePublishWait, TaskWorktreeId};

use super::{NodePublishStatus, NodePublishStatuses, RunEnd, SessionNodePublishStatus};
use crate::test_support::new_test_app;

const SESSION: &str = "a1b2c3d4-session";

impl NodePublishStatuses {
    /// Stores `wait` as what the last run found for every worktree of
    /// `session_id`, as a run that stopped at the user's decision does.
    pub(crate) fn hold_session(&self, session_id: &str, wait: NodePublishWait) {
        self.begin(session_id);
        self.finish(
            session_id,
            SessionNodePublishStatus::Session(NodePublishStatus::Wait(wait)),
        );
    }

    /// Returns what the runs of `session_id` found.
    pub(crate) fn found(&self, session_id: &str) -> Option<SessionNodePublishStatus> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session_id)
            .map(|run| run.found.clone())
    }
}

#[test]
fn a_session_runs_once_at_a_time_and_once_more_when_asked_meanwhile() {
    // Arrange
    let statuses = NodePublishStatuses::default();
    let found =
        SessionNodePublishStatus::Session(NodePublishStatus::Wait(NodePublishWait::Declined));

    // Act
    let first = statuses.begin(SESSION);
    let asked_twice = [statuses.begin(SESSION), statuses.begin(SESSION)];
    let again = statuses.finish(SESSION, SessionNodePublishStatus::default());
    let done = statuses.finish(SESSION, found.clone());
    let next = statuses.begin(SESSION);

    // Assert
    assert_eq!(first, Some(SessionNodePublishStatus::default()));
    assert_eq!(asked_twice, [None, None]);
    assert!(again);
    assert!(!done);
    assert_eq!(next, Some(found.clone()));
    assert_eq!(statuses.found(SESSION), Some(found));
}

#[test]
fn a_run_that_unwinds_leaves_a_failed_read_and_the_session_free() {
    // Arrange
    let statuses = NodePublishStatuses::default();
    statuses.begin(SESSION);
    let run = RunEnd {
        session_id: SESSION,
        statuses: Some(&statuses),
    };

    // Act
    drop(run);

    // Assert
    assert_eq!(
        statuses.begin(SESSION),
        Some(SessionNodePublishStatus::Session(NodePublishStatus::Wait(
            NodePublishWait::ReadFailed
        )))
    );
}

#[test]
fn only_a_wait_that_holds_the_whole_session_back_is_its_wait() {
    // Arrange
    let statuses = NodePublishStatuses::default();
    statuses.hold_session("waiting", NodePublishWait::AwaitingConsent);
    statuses.begin("problem");
    statuses.finish(
        "problem",
        SessionNodePublishStatus::Session(NodePublishStatus::Problem(
            NodePublishProblem::RemoteNotRecorded,
        )),
    );
    statuses.begin("worktrees");
    statuses.finish(
        "worktrees",
        SessionNodePublishStatus::Worktrees(std::collections::HashMap::new()),
    );

    // Act
    let found = ["waiting", "problem", "worktrees", "unknown"].map(|id| statuses.session_wait(id));

    // Assert
    assert_eq!(
        found,
        [Some(NodePublishWait::AwaitingConsent), None, None, None]
    );
}

#[test]
fn the_user_is_asked_once_per_session_and_process() {
    // Arrange
    let statuses = NodePublishStatuses::default();

    // Act
    let first = statuses.mark_asked("sess");
    let again = statuses.mark_asked("sess");
    let other = statuses.mark_asked("other");

    // Assert
    assert_eq!((first, again, other), (true, false, true));
}

#[tokio::test]
async fn requests_during_a_run_make_exactly_one_more_run() {
    // Arrange: each run reads the remote's address once.
    let (mut app, _directory) = new_test_app().await;
    record_unsupported_remote(&app).await;
    app.services.set_git_client(Arc::new(remote_read_times(2)));
    app.services.set_review_request_client(Arc::new(forge()));

    // Act
    for _ in 0..3 {
        app.services.check_node_publishing(SESSION);
    }
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(
        app.services.node_publish_statuses.found(SESSION),
        Some(SessionNodePublishStatus::Session(NodePublishStatus::Wait(
            NodePublishWait::ForgeNotSupported
        )))
    );
}

#[tokio::test]
async fn a_publishing_check_of_a_session_without_a_record_stops_and_records_nothing() {
    // Arrange: the session started before the record, or recorded why it has
    // none.
    for (case, reason) in [
        ("legacy", None),
        ("failed", Some("could not read `origin`")),
    ] {
        let (mut app, _directory) = new_test_app().await;
        let db = app.services.db();
        let project_id = db
            .projects()
            .upsert_project("/tmp/project", Some("main".to_string()))
            .await
            .expect("project");
        db.sessions()
            .insert_session(
                SESSION,
                ag_session::test_support::CODEX_MODEL_ID,
                "main",
                "Review",
                project_id,
            )
            .await
            .expect("session");
        if let Some(reason) = reason {
            db.sessions()
                .record_session_remote_unavailable(SESSION, reason)
                .await
                .expect("reason");
        }
        app.services.set_git_client(Arc::new(remote_read_times(1)));
        app.services.set_review_request_client(Arc::new(forge()));

        // Act
        app.services.check_node_publishing(SESSION);
        app.services.wait_for_cleanup_tasks(None).await;

        // Assert
        assert_eq!(
            app.services.node_publish_statuses.found(SESSION),
            Some(SessionNodePublishStatus::Session(
                NodePublishStatus::Problem(ag_session::NodePublishProblem::RemoteNotRecorded)
            )),
            "{case}"
        );
        assert_eq!(
            app.services
                .db()
                .sessions()
                .load_session_remote(SESSION)
                .await
                .expect("record read"),
            None,
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_pass_starts_a_run_only_for_a_graph_with_a_worktree_of_its_own() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    record_unsupported_remote(&app).await;
    app.services.set_git_client(Arc::new(remote_read_times(1)));
    app.services.set_review_request_client(Arc::new(forge()));
    let shared = ag_session::test_support::graph_node("survey", SESSION);
    let mut standalone = ag_session::test_support::graph_node("api", SESSION);
    standalone.env_id =
        EnvId::TaskWorktree(TaskWorktreeId::for_node(&SESSION.into(), "graph", "api"));
    let graph = |id: &str, nodes| ExecutionGraph {
        id: id.into(),
        nodes,
        revision: NonZeroU64::MIN,
        session_id: SESSION.into(),
    };

    // Act
    app.services
        .check_graph_node_publishing(&graph("shared", vec![shared.clone()]));
    app.services.wait_for_cleanup_tasks(None).await;
    let after_shared = app.services.node_publish_statuses.found(SESSION);
    app.services
        .check_graph_node_publishing(&graph("standalone", vec![shared, standalone]));
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(after_shared, None);
    assert!(app.services.node_publish_statuses.found(SESSION).is_some());
}

#[tokio::test]
async fn a_recorded_remote_is_read_without_asking_git_and_names_the_forge_repository() {
    // Arrange: a Git client with no expectation fails on any read.
    let db = session_database().await;
    db.sessions()
        .record_session_remote(SESSION, &stored(addresses(FORGE_URL)), Some(CONFIRMED_AT))
        .await
        .expect("record");

    // Act
    let remote = super::session_remote(&db, SESSION).await;
    let repo_url = super::session_repo_url(&db, SESSION).await;

    // Assert
    assert_eq!(remote.ok(), Some(addresses(FORGE_URL)));
    assert_eq!(
        repo_url.ok().as_deref(),
        Some("https://github.com/owner/repo")
    );
}

#[tokio::test]
async fn a_session_without_a_record_is_refused_with_its_reason_and_never_takes_one() {
    for (case, reason, expected) in [
        (
            "legacy",
            None,
            "Publishing is unavailable for this session: it started before Agentty recorded its \
             remote",
        ),
        (
            "failed at creation",
            Some("Agentty could not read `origin` when the session started: unreadable"),
            "Publishing is unavailable for this session: Agentty could not read `origin` when the \
             session started: unreadable",
        ),
    ] {
        // Arrange
        let db = session_database().await;
        if let Some(reason) = reason {
            db.sessions()
                .record_session_remote_unavailable(SESSION, reason)
                .await
                .expect("reason");
        }

        // Act
        let remote = super::session_remote(&db, SESSION).await;
        let repo_url = super::session_repo_url(&db, SESSION).await;

        // Assert
        for result in [remote.map(|_| ()), repo_url.map(|_| ())] {
            let message = result.expect_err(case).to_string();
            assert!(message.contains(expected), "{case}: {message}");
        }
        assert_eq!(
            db.sessions().load_session_remote(SESSION).await.ok(),
            Some(None),
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_session_without_a_record_can_still_be_given_one_by_a_later_confirmation() {
    // Arrange
    let db = session_database().await;
    db.sessions()
        .record_session_remote_unavailable(SESSION, "no remote")
        .await
        .expect("reason");
    let before = super::session_remote_record(&db, SESSION).await.ok();

    // Act
    db.sessions()
        .record_session_remote(SESSION, &stored(addresses(FORGE_URL)), Some(CONFIRMED_AT))
        .await
        .expect("record");
    let after = super::session_remote_record(&db, SESSION).await.ok();

    // Assert
    assert_eq!(
        before,
        Some(super::SessionRemoteRecord::Unavailable(
            "no remote".to_string()
        ))
    );
    assert_eq!(
        after,
        Some(super::SessionRemoteRecord::Recorded(addresses(FORGE_URL)))
    );
}

#[tokio::test]
async fn a_new_worktree_records_a_local_origin_and_says_why_it_recorded_nothing_otherwise() {
    for (case, found, expected, reason, notice) in [
        (
            "local path",
            Ok(Some(addresses("/srv/origin.git"))),
            Some(addresses("/srv/origin.git")),
            None,
            false,
        ),
        (
            "no origin",
            Ok(None),
            None,
            Some("the repository has no `origin` remote"),
            false,
        ),
        (
            "failed read",
            Err(ag_git::GitError::OutputParse("unreadable".to_string())),
            None,
            Some("Agentty could not read `origin` when the session started"),
            true,
        ),
        (
            "inside the project",
            Ok(Some(addresses("/tmp/project/.git/planted.git"))),
            None,
            Some("inside the project or Agentty's session folders"),
            true,
        ),
        (
            "among the worktrees",
            Ok(Some(addresses("/tmp/worktrees/other/planted.git"))),
            None,
            Some("inside the project or Agentty's session folders"),
            true,
        ),
        (
            "into the project through a parent",
            Ok(Some(addresses("/srv/../tmp/project/planted.git"))),
            None,
            Some("inside the project or Agentty's session folders"),
            true,
        ),
    ] {
        // Arrange
        let db = session_database().await;
        let mut git_client = ag_git::MockGitClient::new();
        let found = std::sync::Mutex::new(Some(found));
        git_client
            .expect_origin_addresses()
            .once()
            .returning(move |_| {
                let found = found
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
                    .expect("one read");

                Box::pin(async move { found })
            });

        // Act
        let result = super::record_session_remote(
            &db,
            &git_client,
            SESSION,
            (
                std::path::PathBuf::from("/tmp/project"),
                std::path::Path::new("/tmp/worktrees"),
            ),
        )
        .await;

        // Assert
        let shown = result.expect(case);
        let recorded = db
            .sessions()
            .load_session_remote(SESSION)
            .await
            .expect("record read");
        let stored_reason = db
            .sessions()
            .load_session_remote_unavailable(SESSION)
            .await
            .expect("reason read");
        assert_eq!(
            recorded.map(|remote| addresses(&remote.fetch_url)),
            expected,
            "{case}"
        );
        assert_eq!(
            stored_reason
                .as_deref()
                .map(|stored| reason.is_some_and(|reason| stored.contains(reason))),
            reason.map(|_| true),
            "{case}: {stored_reason:?}"
        );
        assert_eq!(shown.is_some(), notice, "{case}");
        if let Some(shown) = shown {
            assert!(
                shown.starts_with("Publishing is unavailable for this session: ")
                    && shown.contains(reason.unwrap_or_default()),
                "{case}: {shown}"
            );
        }
    }
}

#[tokio::test]
async fn a_session_that_holds_a_record_or_a_reason_is_not_recorded_again() {
    for (case, recorded) in [("remote", true), ("reason", false)] {
        // Arrange: a Git client with no expectation fails on any read.
        let db = session_database().await;
        if recorded {
            db.sessions()
                .record_session_remote(SESSION, &stored(addresses(FORGE_URL)), Some(CONFIRMED_AT))
                .await
                .expect("record");
        } else {
            db.sessions()
                .record_session_remote_unavailable(SESSION, "no remote")
                .await
                .expect("reason");
        }

        // Act
        let notice = super::record_session_remote(
            &db,
            &ag_git::MockGitClient::new(),
            SESSION,
            (
                std::path::PathBuf::from("/tmp/project"),
                std::path::Path::new("/tmp/worktrees"),
            ),
        )
        .await;

        // Assert
        assert_eq!(notice.expect(case), None, "{case}");
    }
}

#[tokio::test]
async fn a_fork_inherits_what_its_source_holds_and_never_reads_the_configuration() {
    for (case, source, expected) in [
        (
            "remote",
            Some(Ok(addresses(FORGE_URL))),
            super::SessionRemoteRecord::Recorded(addresses(FORGE_URL)),
        ),
        (
            "reason",
            Some(Err("no remote")),
            super::SessionRemoteRecord::Unavailable("no remote".to_string()),
        ),
        (
            "legacy",
            None,
            super::SessionRemoteRecord::Unavailable(
                "the session it was forked from started before Agentty recorded its remote"
                    .to_string(),
            ),
        ),
    ] {
        // Arrange
        let db = session_database().await;
        let fork = "fork-session";
        let project_id = db
            .projects()
            .upsert_project("/tmp/project", Some("main".to_string()))
            .await
            .expect("project");
        db.sessions()
            .insert_session(
                fork,
                ag_session::test_support::CODEX_MODEL_ID,
                "main",
                "Review",
                project_id,
            )
            .await
            .expect("fork");
        match source {
            Some(Ok(remote)) => {
                db.sessions()
                    .record_session_remote(SESSION, &stored(remote), Some(CONFIRMED_AT))
                    .await
                    .expect("record");
            }
            Some(Err(reason)) => {
                db.sessions()
                    .record_session_remote_unavailable(SESSION, reason)
                    .await
                    .expect("reason");
            }
            None => {}
        }

        // Act
        super::inherit_session_remote(&db, SESSION, fork)
            .await
            .expect(case);
        let notice = super::record_session_remote(
            &db,
            &ag_git::MockGitClient::new(),
            fork,
            (
                std::path::PathBuf::from("/tmp/project"),
                std::path::Path::new("/tmp/worktrees"),
            ),
        )
        .await;

        // Assert
        assert_eq!(notice.expect(case), None, "{case}");
        assert_eq!(
            super::session_remote_record(&db, fork).await.ok(),
            Some(expected),
            "{case}"
        );
    }
}

#[tokio::test]
async fn an_unconfirmed_record_is_never_pushed_to_or_fetched_from() {
    // Arrange
    let db = session_database().await;
    db.sessions()
        .record_session_remote(SESSION, &stored(addresses(FORGE_URL)), None)
        .await
        .expect("record");

    // Act
    let record = super::session_remote_record(&db, SESSION).await.ok();
    let remote = super::session_remote(&db, SESSION).await;
    let repo_url = super::session_repo_url(&db, SESSION).await;

    // Assert
    assert_eq!(
        record,
        Some(super::SessionRemoteRecord::Unconfirmed(addresses(
            FORGE_URL
        )))
    );
    for result in [remote.map(|_| ()), repo_url.map(|_| ())] {
        let message = result.expect_err("unconfirmed").to_string();
        assert!(
            message.contains("its remote is not confirmed yet; confirm the remote first"),
            "{message}"
        );
    }
}

#[tokio::test]
async fn a_new_worktree_is_confirmed_only_when_its_origin_is_the_projects_confirmed_remote() {
    for (case, confirmed, origin, expected) in [
        (
            "equal to the confirmed remote",
            Some(FORGE_URL),
            FORGE_URL,
            Some(CONFIRMED_AT),
        ),
        (
            "another address than the confirmed remote",
            Some(FORGE_URL),
            "https://example.com/planted.git",
            None,
        ),
        ("no confirmed remote yet", None, FORGE_URL, None),
    ] {
        // Arrange
        let db = session_database().await;
        if let Some(confirmed) = confirmed {
            confirm_project_remote(&db, addresses(confirmed)).await;
        }
        let mut git_client = ag_git::MockGitClient::new();
        let found = addresses(origin);
        git_client
            .expect_origin_addresses()
            .once()
            .returning(move |_| {
                let found = found.clone();

                Box::pin(async move { Ok(Some(found)) })
            });

        // Act
        let notice = super::record_session_remote(
            &db,
            &git_client,
            SESSION,
            (
                std::path::PathBuf::from("/tmp/project"),
                std::path::Path::new("/tmp/worktrees"),
            ),
        )
        .await;

        // Assert
        assert_eq!(notice.expect(case), None, "{case}");
        assert_eq!(
            db.sessions()
                .load_session_remote(SESSION)
                .await
                .expect("record read"),
            Some(stored(addresses(origin))),
            "{case}"
        );
        assert_eq!(
            db.sessions()
                .load_session_remote_confirmed_at(SESSION)
                .await
                .expect("confirmation read"),
            expected,
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_fork_keeps_whether_its_source_was_confirmed() {
    for (case, confirmed_at) in [("confirmed", Some(CONFIRMED_AT)), ("unconfirmed", None)] {
        // Arrange
        let db = session_database().await;
        let fork = "fork-session";
        let project_id = db
            .projects()
            .upsert_project("/tmp/project", Some("main".to_string()))
            .await
            .expect("project");
        db.sessions()
            .insert_session(
                fork,
                ag_session::test_support::CODEX_MODEL_ID,
                "main",
                "Review",
                project_id,
            )
            .await
            .expect("fork");
        db.sessions()
            .record_session_remote(SESSION, &stored(addresses(FORGE_URL)), confirmed_at)
            .await
            .expect("record");

        // Act
        super::inherit_session_remote(&db, SESSION, fork)
            .await
            .expect(case);

        // Assert
        assert_eq!(
            db.sessions()
                .load_session_remote_confirmed_at(fork)
                .await
                .expect("confirmation read"),
            confirmed_at,
            "{case}"
        );
    }
}

/// Makes `remote` the confirmed remote of the project of [`SESSION`], through
/// another session of the project, so [`SESSION`] keeps whatever it holds
/// until it is recorded.
async fn confirm_project_remote(
    db: &crate::infra::db::AppRepositories,
    remote: ag_git::RemoteAddresses,
) {
    let project_id = db
        .sessions()
        .load_session_project_id(SESSION)
        .await
        .expect("project read")
        .expect("project");
    db.sessions()
        .insert_session(
            "confirming-session",
            ag_session::test_support::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("session");
    db.sessions()
        .record_session_remote("confirming-session", &stored(remote.clone()), None)
        .await
        .expect("record");
    assert!(
        db.sessions()
            .confirm_project_remote("confirming-session", (&stored(remote), None), CONFIRMED_AT)
            .await
            .expect("confirm")
    );
}

/// When the user confirmed the remote the tests record.
const CONFIRMED_AT: i64 = 1_700_000_000;

/// An address on a forge Agentty publishes to.
const FORGE_URL: &str = "https://github.com/owner/repo.git";

/// `remote` as the store keeps it.
fn stored(remote: ag_git::RemoteAddresses) -> crate::infra::db::SessionRemote {
    crate::infra::db::SessionRemote {
        fetch_url: remote.fetch_url,
        push_urls: remote.push_urls,
    }
}

/// The addresses of an `origin` fetched and pushed at `url`.
fn addresses(url: &str) -> ag_git::RemoteAddresses {
    ag_git::RemoteAddresses {
        fetch_url: url.to_string(),
        push_urls: vec![url.to_string()],
    }
}

/// A store holding [`SESSION`] in the project at `/tmp/project`, with no
/// remote recorded.
async fn session_database() -> crate::infra::db::AppRepositories {
    let db = crate::infra::db::AppRepositories::in_memory()
        .await
        .expect("database");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("project");
    db.sessions()
        .insert_session(
            SESSION,
            ag_session::test_support::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("session");

    db
}

/// Records [`SESSION`] in `app`'s store with a remote on no forge Agentty
/// publishes to, as it was when the session started.
async fn record_unsupported_remote(app: &crate::app::App) {
    let db = app.services.db();
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("project");
    db.sessions()
        .insert_session(
            SESSION,
            ag_session::test_support::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("session");
    db.sessions()
        .record_session_remote(
            SESSION,
            &stored(addresses("https://git.example.com/owner/repo.git")),
            Some(CONFIRMED_AT),
        )
        .await
        .expect("remote");
}

/// Git whose `origin` is configured, its refusal read `times` times.
fn remote_read_times(times: usize) -> ag_git::MockGitClient {
    let mut git_client = ag_git::MockGitClient::new();
    git_client
        .expect_remote_refusal()
        .times(times)
        .returning(|_, _| Box::pin(async { Ok(None) }));

    git_client
}

/// A forge port that reads remotes as Agentty does.
fn forge() -> ag_forge::MockReviewRequestClient {
    let mut forge = ag_forge::MockReviewRequestClient::new();
    forge
        .expect_detect_remote()
        .returning(|repo_url| ag_forge::detect_remote(&repo_url));

    forge
}

#[tokio::test]
async fn a_session_without_a_project_starts_unconfirmed() {
    // Arrange
    let database = crate::infra::db::AppRepositories::in_memory()
        .await
        .expect("database");
    let remote = crate::infra::db::SessionRemote {
        fetch_url: "https://example.com/team/repo.git".to_string(),
        push_urls: vec!["https://example.com/team/repo.git".to_string()],
    };

    // Act
    let confirmed_at = super::project_confirmation_of(&database, "missing", &remote)
        .await
        .expect("read");

    // Assert
    assert_eq!(confirmed_at, None);
}
