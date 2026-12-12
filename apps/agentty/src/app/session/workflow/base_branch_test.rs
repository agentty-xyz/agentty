//! Base branch snapshot tests covering capture, moved and deleted bases, the
//! moved-base notice, the sessions the check covers, and the fork point
//! Harness diffs compare against.

use std::path::Path;

use ag_contracts::{AgentError, BaseCommit, TurnResult};
use ag_git::{GitError, MockGitClient};
use ag_protocol::AgentResponse;
use ag_session::test_support as model_fixture;

use super::{BaseBranchScope, BaseBranchSnapshot};
use crate::domain::agent::AgentKind;
use crate::infra::db::AppRepositories;

#[tokio::test]
async fn harness_turns_that_move_or_delete_the_base_fail_before_publishing() {
    // Arrange
    let db = session_database("origin/main").await;
    // Capture, unchanged, moved, then deleted; a failed turn reads nothing.
    let git_client = base_git(
        "origin/main",
        &[Some("base-1"), Some("base-1"), Some("moved"), None],
    );
    let scope = scope(&db, &git_client, "worker");

    // Act
    let snapshot = BaseBranchSnapshot::capture(&scope, AgentKind::Harness)
        .await
        .expect("capture")
        .expect("base branch snapshot");
    let unchanged = BaseBranchSnapshot::verify(Some(&snapshot), &scope, Ok(completed_turn())).await;
    let moved = BaseBranchSnapshot::verify(Some(&snapshot), &scope, Ok(completed_turn())).await;
    let failed = BaseBranchSnapshot::verify(
        Some(&snapshot),
        &scope,
        Err::<TurnResult, _>(AgentError::Backend("provider".to_string())),
    )
    .await;
    let deleted = BaseBranchSnapshot::verify(Some(&snapshot), &scope, Ok(completed_turn())).await;
    let without_snapshot = BaseBranchSnapshot::verify(None, &scope, Ok(completed_turn())).await;

    // Assert
    assert!(unchanged.is_ok());
    let moved = moved.expect_err("a moved base fails the turn").to_string();
    assert!(moved.contains("base branch `origin/main` moved"), "{moved}");
    assert!(moved.contains("restore it to `base-1`"), "{moved}");
    assert!(matches!(failed, Err(AgentError::Backend(message)) if message == "provider"));
    assert!(deleted.is_err());
    assert!(without_snapshot.is_ok());
}

#[tokio::test]
async fn moved_bases_are_reported_with_how_to_restore_them() {
    // Arrange
    let db = session_database("origin/main").await;
    // Capture, unchanged, then moved; no snapshot reads nothing.
    let git_client = base_git(
        "origin/main",
        &[Some("base-1"), Some("base-1"), Some("moved")],
    );
    let scope = scope(&db, &git_client, "worker");
    let snapshot = BaseBranchSnapshot::capture(&scope, AgentKind::Harness)
        .await
        .expect("capture")
        .expect("base branch snapshot");

    // Act
    let unchanged = BaseBranchSnapshot::moved(Some(&snapshot), &scope).await;
    let moved = BaseBranchSnapshot::moved(Some(&snapshot), &scope).await;
    let without_snapshot = BaseBranchSnapshot::moved(None, &scope).await;
    let notice = snapshot.moved_notice();

    // Assert
    assert_eq!(unchanged, None);
    assert_eq!(moved, Some(&snapshot));
    assert_eq!(without_snapshot, None);
    assert!(
        notice.contains("[Commit Warning] The base branch `origin/main` moved"),
        "{notice}"
    );
    assert!(
        notice.contains("git branch --force origin/main base-1"),
        "{notice}"
    );
}

#[tokio::test]
async fn harness_turns_refuse_to_run_on_a_base_that_does_not_resolve() {
    // Arrange
    let db = session_database("main").await;
    let git_client = base_git("main", &[None]);
    let scope = scope(&db, &git_client, "worker");

    // Act
    let result = BaseBranchSnapshot::capture(&scope, AgentKind::Harness).await;

    // Assert
    let error = result.expect_err("an unresolvable base fails").to_string();
    assert!(
        error.contains("base branch `main` does not resolve"),
        "{error}"
    );
}

#[tokio::test]
async fn base_branch_snapshots_cover_only_harness_sessions_with_a_base() {
    // Arrange
    let db = session_database("main").await;
    let git_client = base_git("main", &[]);

    // Act
    let other_agent =
        BaseBranchSnapshot::capture(&scope(&db, &git_client, "worker"), AgentKind::Codex).await;
    let without_session =
        BaseBranchSnapshot::capture(&scope(&db, &git_client, "missing"), AgentKind::Harness).await;

    // Assert
    assert_eq!(other_agent.expect("other agents pass"), None);
    assert_eq!(without_session.expect("no recorded base"), None);
}

#[tokio::test]
async fn harness_turns_compare_against_where_the_session_forked_from_its_base() {
    // Arrange
    let db = session_database("main").await;
    let mut git_client = MockGitClient::new();
    git_client
        .expect_merge_base()
        .withf(|folder, first, second| {
            folder == Path::new("/project/worktree") && first == "HEAD" && second == "main"
        })
        .times(2)
        .returning(|_, _, _| Box::pin(async { Ok("fork-point".to_string()) }));
    let unrelated = unrelated_git();

    // Act
    let harness = scope(&db, &git_client, "worker")
        .fork_point(AgentKind::Harness)
        .await;
    let other_agent = scope(&db, &git_client, "worker")
        .fork_point(AgentKind::Codex)
        .await;
    let without_session = scope(&db, &git_client, "missing")
        .fork_point(AgentKind::Harness)
        .await;
    let without_history = scope(&db, &unrelated, "worker")
        .fork_point(AgentKind::Harness)
        .await;
    let repeated = scope(&db, &git_client, "worker")
        .fork_point(AgentKind::Harness)
        .await;

    // Assert
    assert_eq!(harness, Some(BaseCommit::new("fork-point")));
    assert_eq!(other_agent, None);
    assert_eq!(without_session, None);
    assert_eq!(without_history, None);
    assert_eq!(repeated, harness);
}

/// Returns a Git client whose session branch shares no history with its
/// base.
fn unrelated_git() -> MockGitClient {
    let mut git_client = MockGitClient::new();
    git_client
        .expect_merge_base()
        .times(1)
        .returning(|_, _, _| {
            Box::pin(async { Err(GitError::OutputParse("no merge base".into())) })
        });

    git_client
}

/// Returns a database with session `worker` recorded on `base_branch`.
async fn session_database(base_branch: &str) -> AppRepositories {
    let db = AppRepositories::in_memory().await.expect("db should open");
    let project_id = db
        .projects()
        .upsert_project("/project", None)
        .await
        .expect("project");
    db.sessions()
        .insert_session(
            "worker",
            model_fixture::CODEX_MODEL_ID,
            base_branch,
            "InProgress",
            project_id,
        )
        .await
        .expect("session");

    db
}

/// Returns a Git client whose `reference` resolves to `commits` in order,
/// with `None` for a reference that does not resolve.
fn base_git(reference: &'static str, commits: &'static [Option<&'static str>]) -> MockGitClient {
    let mut git_client = MockGitClient::new();
    let mut remaining = commits.iter();
    git_client
        .expect_ref_hash()
        .withf(move |_, resolved| resolved == reference)
        .times(commits.len())
        .returning(move |_, _| {
            let commit = remaining.next().copied().flatten();
            Box::pin(async move {
                commit
                    .map(str::to_string)
                    .ok_or_else(|| GitError::OutputParse("unknown revision".into()))
            })
        });

    git_client
}

/// Returns the scope of `session_id` in a fixed repository folder.
fn scope<'a>(
    db: &'a AppRepositories,
    git_client: &'a MockGitClient,
    session_id: &'a str,
) -> BaseBranchScope<'a> {
    BaseBranchScope {
        db,
        folder: Path::new("/project/worktree"),
        git_client,
        session_id,
    }
}

/// Returns a successful turn result.
fn completed_turn() -> TurnResult {
    TurnResult {
        assistant_message: AgentResponse::plain("done"),
        context_reset: false,
        harness_report: None,
        provider_conversation_id: None,
        usage: ag_contracts::TurnUsage::default(),
    }
}
