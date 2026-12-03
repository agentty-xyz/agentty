//! The publishing run of a session: one at a time, once more when asked
//! meanwhile, and started after a pass only for graphs with worktrees of
//! their own.

use std::num::NonZeroU64;
use std::sync::{Arc, PoisonError};

use ag_session::{EnvId, ExecutionGraph, NodePublishWait, TaskWorktreeId};

use super::{NodePublishStatus, NodePublishStatuses, RunEnd, SessionNodePublishStatus};
use crate::test_support::new_test_app;

const SESSION: &str = "a1b2c3d4-session";

impl NodePublishStatuses {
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

#[tokio::test]
async fn requests_during_a_run_make_exactly_one_more_run() {
    // Arrange: each run reads the remote's address once.
    let (mut app, _directory) = new_test_app().await;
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
async fn a_pass_starts_a_run_only_for_a_graph_with_a_worktree_of_its_own() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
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
async fn a_session_without_a_record_records_its_origin_at_first_use_and_keeps_it() {
    // Arrange: Git is read once; the second use finds the record.
    let db = session_database().await;
    let mut git_client = ag_git::MockGitClient::new();
    git_client
        .expect_origin_addresses()
        .once()
        .withf(|path| path == std::path::Path::new("/tmp/project"))
        .returning(|_| Box::pin(async { Ok(Some(addresses(FORGE_URL))) }));

    // Act
    let first = super::session_remote(&db, &git_client, SESSION).await;
    let second = super::session_remote(&db, &git_client, SESSION).await;

    // Assert
    assert_eq!(first.ok(), Some(addresses(FORGE_URL)));
    assert_eq!(second.ok(), Some(addresses(FORGE_URL)));
}

#[tokio::test]
async fn a_session_without_a_record_refuses_this_machine_a_missing_origin_or_a_failed_read() {
    for (case, found) in [
        ("local path", Ok(Some(addresses("/srv/origin.git")))),
        (
            "loopback host",
            Ok(Some(addresses("ssh://git@localhost/r.git"))),
        ),
        ("no origin", Ok(None)),
        (
            "failed read",
            Err(ag_git::GitError::OutputParse("unreadable".to_string())),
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
        let result = super::session_remote(&db, &git_client, SESSION).await;

        // Assert
        assert!(result.is_err(), "{case}");
        assert_eq!(
            db.sessions().load_session_remote(SESSION).await.ok(),
            Some(None),
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_new_worktree_records_a_local_origin_and_skips_a_missing_unreadable_or_agent_writable_one()
 {
    for (case, found, expected) in [
        (
            "local path",
            Ok(Some(addresses("/srv/origin.git"))),
            Some(addresses("/srv/origin.git")),
        ),
        ("no origin", Ok(None), None),
        (
            "failed read",
            Err(ag_git::GitError::OutputParse("unreadable".to_string())),
            None,
        ),
        (
            "inside the project",
            Ok(Some(addresses("/tmp/project/.git/planted.git"))),
            None,
        ),
        (
            "among the worktrees",
            Ok(Some(addresses("/tmp/worktrees/other/planted.git"))),
            None,
        ),
        (
            "into the project through a parent",
            Ok(Some(addresses("/srv/../tmp/project/planted.git"))),
            None,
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
        assert!(result.is_ok(), "{case}");
        let recorded = db
            .sessions()
            .load_session_remote(SESSION)
            .await
            .expect("record read");
        assert_eq!(
            recorded.map(|remote| addresses(&remote.fetch_url)),
            expected,
            "{case}"
        );
    }
}

/// An address on a forge Agentty publishes to.
const FORGE_URL: &str = "https://github.com/owner/repo.git";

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

/// Git whose `origin` is on no forge Agentty publishes to, its refusal
/// read `times` times.
fn remote_read_times(times: usize) -> ag_git::MockGitClient {
    let mut git_client = ag_git::MockGitClient::new();
    git_client
        .expect_remote_refusal()
        .times(times)
        .returning(|_, _| Box::pin(async { Ok(None) }));
    git_client.expect_origin_addresses().returning(|_| {
        Box::pin(async {
            let url = "https://git.example.com/owner/repo.git".to_string();

            Ok(Some(ag_git::RemoteAddresses {
                fetch_url: url.clone(),
                push_urls: vec![url],
            }))
        })
    });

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
