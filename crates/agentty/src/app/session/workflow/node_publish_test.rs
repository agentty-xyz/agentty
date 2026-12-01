//! Checking whether a session's node worktrees may be published, against
//! real throwaway Git repositories: what each stage reads, where it stops,
//! and that a failed read is a wait that says so.

use std::sync::Arc;

use ag_session::{NodePublishProblem, NodePublishWait, SessionNodePublish};

use super::super::task_worktree::tests::{Fixture, SESSION};
use crate::app::SessionManager;
use crate::app::node_pull_request::{NodePublishStatus, SessionNodePublishStatus};

/// The repository the user allowed publishing to.
pub(in crate::app::session::workflow) const REPOSITORY: &str = "https://github.com/owner/repo";

/// Moves the publishing decisions aside, so reading one fails.
pub(in crate::app::session::workflow) const MOVE_DECISIONS: &str =
    "ALTER TABLE session_node_publish RENAME TO decisions_moved";

/// Moves the task worktree records aside, so listing them fails.
pub(in crate::app::session::workflow) const MOVE_WORKTREES: &str =
    "ALTER TABLE task_worktree RENAME TO worktrees_moved";

#[tokio::test]
async fn a_remote_agentty_cannot_publish_to_is_read_and_nothing_else_is() {
    for repo_url in [
        "https://git.example.com/owner/repo.git",
        "https://gitlab.com/owner/repo.git",
    ] {
        // Arrange: no store table the run could read is left.
        let mut fixture = publishing(None).await;
        fixture
            .services
            .set_git_client(Arc::new(remote_at(repo_url, None)));
        move_tables(&fixture, &[MOVE_DECISIONS, MOVE_WORKTREES]).await;

        // Act
        let found = find(&fixture).await;

        // Assert
        assert_eq!(
            found,
            held(waits(NodePublishWait::ForgeNotSupported)),
            "{repo_url}"
        );
    }
}

#[tokio::test]
async fn without_a_decision_the_remote_and_the_decision_are_all_that_is_read() {
    // Arrange: the decision is the only store table left.
    let mut fixture = publishing(None).await;
    fixture
        .services
        .set_git_client(Arc::new(remote_at(&format!("{REPOSITORY}.git"), None)));
    move_tables(&fixture, &[MOVE_WORKTREES]).await;

    // Act
    let found = find(&fixture).await;

    // Assert
    assert_eq!(found, held(waits(NodePublishWait::AwaitingConsent)));
}

#[tokio::test]
async fn a_declined_decision_a_repointed_remote_or_an_allowed_one_is_found() {
    // Arrange
    let mut declined = publishing(Some(false)).await;
    declined
        .services
        .set_git_client(Arc::new(remote_at(&format!("{REPOSITORY}.git"), None)));
    let mut repointed = publishing(Some(true)).await;
    repointed.services.set_git_client(Arc::new(remote_at(
        "https://github.com/other/repo.git",
        None,
    )));
    let allowed = publishing(Some(true)).await;

    // Act
    let found = [
        find(&declined).await,
        find(&repointed).await,
        find(&allowed).await,
    ];

    // Assert
    assert_eq!(
        found,
        [
            held(waits(NodePublishWait::Declined)),
            held(waits(NodePublishWait::NotConsented)),
            SessionNodePublishStatus::default(),
        ]
    );
}

#[tokio::test]
async fn a_remote_git_refuses_to_push_to_is_the_problem_before_any_decision_is_read() {
    let cases = [
        (
            ag_git::RemoteRefusal::NotConfigured,
            NodePublishProblem::RemoteNotConfigured,
        ),
        (
            ag_git::RemoteRefusal::PushUrlDiffers,
            NodePublishProblem::PushUrlDiffers,
        ),
        (
            ag_git::RemoteRefusal::SeveralUrls,
            NodePublishProblem::SeveralUrls,
        ),
        (ag_git::RemoteRefusal::Mirror, NodePublishProblem::Mirror),
    ];
    for (refusal, problem) in cases {
        // Arrange: no decision could be read.
        let mut fixture = publishing(None).await;
        let mut git_client = ag_git::MockGitClient::new();
        git_client
            .expect_repo_url()
            .returning(|_| Box::pin(async { Ok(format!("{REPOSITORY}.git")) }));
        git_client
            .expect_remote_refusal()
            .returning(move |_, _| Box::pin(async move { Ok(Some(refusal)) }));
        fixture.services.set_git_client(Arc::new(git_client));
        move_tables(&fixture, &[MOVE_DECISIONS]).await;

        // Act
        let found = find(&fixture).await;

        // Assert
        assert_eq!(
            found,
            held(NodePublishStatus::Problem(problem)),
            "{refusal:?}"
        );
    }
}

#[tokio::test]
async fn a_repository_without_origin_says_so() {
    // Arrange
    let fixture = publishing(Some(true)).await;
    fixture.git(&["remote", "remove", "origin"]);

    // Act
    let found = find(&fixture).await;

    // Assert
    assert_eq!(
        found,
        held(NodePublishStatus::Problem(
            NodePublishProblem::RemoteNotConfigured
        ))
    );
}

#[tokio::test]
async fn a_read_the_session_needs_that_fails_is_a_wait_that_says_so() {
    // Arrange: the refusal check, the address, and the decision each fail
    // once.
    let mut no_refusal_check = publishing(Some(true)).await;
    let mut git_client = ag_git::MockGitClient::new();
    git_client
        .expect_remote_refusal()
        .returning(|_, _| Box::pin(async { Err(git_error()) }));
    no_refusal_check
        .services
        .set_git_client(Arc::new(git_client));
    let mut no_address = publishing(Some(true)).await;
    let mut git_client = ag_git::MockGitClient::new();
    git_client
        .expect_remote_refusal()
        .returning(|_, _| Box::pin(async { Ok(None) }));
    git_client
        .expect_repo_url()
        .returning(|_| Box::pin(async { Err(git_error()) }));
    no_address.services.set_git_client(Arc::new(git_client));
    let no_decision = publishing(None).await;
    move_tables(&no_decision, &[MOVE_DECISIONS]).await;

    for (case, fixture) in [
        ("refusal", &no_refusal_check),
        ("address", &no_address),
        ("decision", &no_decision),
    ] {
        // Act
        let found = find(fixture).await;

        // Assert
        assert_eq!(found, held(waits(NodePublishWait::ReadFailed)), "{case}");
    }
}

/// A fixture whose `origin`, a bare repository holding `main`, reads as
/// on GitHub, and whose user allowed publishing or not, or did not decide.
pub(in crate::app::session::workflow) async fn publishing(is_enabled: Option<bool>) -> Fixture {
    let mut fixture = Fixture::new(None).await;
    let origin = fixture.base.with_file_name("origin.git");
    let origin = origin.to_str().expect("UTF-8 origin");
    fixture.git(&["clone", "--quiet", "--bare", ".", origin]);
    fixture.git(&["remote", "add", "origin", origin]);
    let mut forge = ag_forge::MockReviewRequestClient::new();
    // The bare `origin` on disk stands for the GitHub repository.
    forge.expect_detect_remote().returning(|repo_url| {
        let repo_url = if repo_url.starts_with("https://") {
            repo_url
        } else {
            format!("{REPOSITORY}.git")
        };

        ag_forge::detect_remote(&repo_url)
    });
    fixture.services.set_review_request_client(Arc::new(forge));
    if let Some(is_enabled) = is_enabled {
        fixture
            .services
            .db()
            .node_pull_requests()
            .record_session_node_publish(&SessionNodePublish {
                session_id: SESSION.into(),
                remote_name: "origin".into(),
                repository_url: REPOSITORY.into(),
                is_enabled,
                decided_at: 1,
            })
            .await
            .expect("decision");
    }

    fixture
}

/// Git whose `origin` is at `repo_url` and refused as `refusal`, each read
/// once, and nothing else unless a test adds it.
pub(in crate::app::session::workflow) fn remote_at(
    repo_url: &str,
    refusal: Option<ag_git::RemoteRefusal>,
) -> ag_git::MockGitClient {
    let repo_url = repo_url.to_string();
    let mut git_client = ag_git::MockGitClient::new();
    git_client
        .expect_remote_refusal()
        .times(1)
        .returning(move |_, _| Box::pin(async move { Ok(refusal) }));
    git_client.expect_repo_url().times(1).returning(move |_| {
        let repo_url = repo_url.clone();

        Box::pin(async move { Ok(repo_url) })
    });

    git_client
}

/// Runs each of the `moves`, which move a table aside.
pub(in crate::app::session::workflow) async fn move_tables(
    fixture: &Fixture,
    moves: &[&'static str],
) {
    for statement in moves {
        sqlx::query(*statement)
            .execute(&fixture.pool)
            .await
            .expect("table moved");
    }
}

/// Checks the fixture's session.
pub(in crate::app::session::workflow) async fn find(fixture: &Fixture) -> SessionNodePublishStatus {
    SessionManager::find_node_publish_status(&fixture.services, SESSION).await
}

/// Every worktree of the session held back by `status`.
fn held(status: NodePublishStatus) -> SessionNodePublishStatus {
    SessionNodePublishStatus::Session(status)
}

pub(in crate::app::session::workflow) fn waits(wait: NodePublishWait) -> NodePublishStatus {
    NodePublishStatus::Wait(wait)
}

pub(in crate::app::session::workflow) fn git_error() -> ag_git::GitError {
    ag_git::GitError::OutputParse("unreadable".into())
}
