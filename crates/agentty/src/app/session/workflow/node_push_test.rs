//! Pushing node worktrees to a bare `origin` on disk with real Git, one
//! scenario per test: what a run pushes and records, where it resumes, how
//! a lease protects someone else's commit, what holds a push back, and that
//! the worktree's gate stays held through the push.

use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ag_git::{GitClient, GitError, RealGitClient};
use ag_session::{
    EnvId, GraphNodeStatus, NodePublishProblem, NodePublishWait, NodePullRequestState,
    NodePushOutcome, TaskWorktreeId,
};
use ag_store::{NodePublishIntent, NodePullRequestFound};
use tracing::field::{Field, Visit};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::{Context, SubscriberExt};

use super::super::node_publish::tests::{
    MOVE_RECORDS, REPOSITORY, commit, committed_worktree, find, graph_of, move_tables, publishing,
    ready_at, record_remote_at, standalone, use_graph, waits,
};
use super::super::task_worktree::tests::{Fixture, SESSION, git_in, worktree};
use super::push_outcome;
use crate::app::node_pull_request::{NodePublishStatus, SessionNodePublishStatus};

/// What a remote's `pre-receive` hook says when it declines a push.
const DECLINED: &str = "GH013 push declined";

/// An address carrying a user name and token, where nothing listens.
const TOKEN_URL: &str = "https://agent-user:SECRET-TOKEN@127.0.0.1:9/owner/repo.git";

/// Git that reads a credential it cannot get.
const NO_USERNAME: &str =
    "fatal: could not read Username for 'https://github.com': terminal prompts disabled";

/// The Git methods a push reaches over the network or reads for it.
const OFFLINE: [&str; 5] = [
    "tracks_lfs_files",
    "fetch_branch_tip",
    "commit_reaches",
    "remote_branch_head",
    "push_commit_with_lease",
];

#[tokio::test]
async fn a_run_pushes_the_head_and_records_it_pushed() {
    // Arrange
    let (fixture, api) = one_worktree().await;
    let head = head_of(&fixture, &api);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(record(&fixture, &api).await, opened(1, &head));
    assert_eq!(remote_head(&fixture, &api), Some(head));
}

#[tokio::test]
async fn a_record_on_the_head_is_ready_without_reaching_the_remote() {
    // Arrange
    let (mut fixture, api) = one_worktree().await;
    api_status(&fixture).await;
    fixture
        .services
        .set_git_client(Arc::new(offline_git(real_git_except(&OFFLINE))));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, ready_at(&fixture, &api).await);
}

#[tokio::test]
async fn a_stored_intent_whose_push_never_left_is_pushed() {
    // Arrange: a run stopped after storing its intent, before its push.
    let (fixture, api) = one_worktree().await;
    let head = head_of(&fixture, &api);
    begin(&fixture, &intent(&api, &head, 1), None).await;

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(record(&fixture, &api).await, opened(1, &head));
    assert_eq!(remote_head(&fixture, &api), Some(head));
}

#[tokio::test]
async fn a_push_that_landed_unrecorded_is_recorded_without_pushing_again() {
    // Arrange: a run stopped after its push, before recording it.
    let (mut fixture, api) = one_worktree().await;
    let head = head_of(&fixture, &api);
    begin(&fixture, &intent(&api, &head, 1), None).await;
    fixture.git(&[
        "push",
        "--quiet",
        "origin",
        &format!("{head}:refs/heads/{}", api.branch()),
    ]);
    let mut git = real_git_except(&["push_commit_with_lease"]);
    git.expect_push_commit_with_lease().never();
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(record(&fixture, &api).await, opened(1, &head));
}

#[tokio::test]
async fn a_landed_push_is_recorded_before_a_newer_head_goes_out_in_the_same_run() {
    // Arrange: a run stopped after its push, and the node then went on.
    let (fixture, api) = one_worktree().await;
    let landed = head_of(&fixture, &api);
    begin(&fixture, &intent(&api, &landed, 1), None).await;
    fixture.git(&[
        "push",
        "--quiet",
        "origin",
        &format!("{landed}:refs/heads/{}", api.branch()),
    ]);
    commit(&fixture, &api, "Extend the api");
    let head = head_of(&fixture, &api);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_ne!(landed, head);
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(record(&fixture, &api).await, opened(1, &head));
    assert_eq!(remote_head(&fixture, &api), Some(head));
}

#[tokio::test]
async fn an_intent_amended_away_before_its_push_is_replaced_by_the_head() {
    // Arrange: a run stored its intent; the node amended it before a push.
    let (fixture, api) = one_worktree().await;
    let intended = head_of(&fixture, &api);
    begin(&fixture, &intent(&api, &intended, 1), None).await;
    amend(&fixture, &api);
    let head = head_of(&fixture, &api);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_ne!(intended, head);
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(record(&fixture, &api).await, opened(1, &head));
    assert_eq!(remote_head(&fixture, &api), Some(head));
}

#[tokio::test]
async fn an_amended_head_replaces_the_branch_under_the_lease_of_the_last_push() {
    // Arrange
    let (fixture, api) = one_worktree().await;
    api_status(&fixture).await;
    amend(&fixture, &api);
    let amended = head_of(&fixture, &api);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(record(&fixture, &api).await, opened(1, &amended));
    assert_eq!(remote_head(&fixture, &api), Some(amended));
}

#[tokio::test]
async fn a_next_generation_pushes_under_the_lease_the_closed_one_left() {
    // Arrange: generation 1's pull request was closed; the node went on.
    let (fixture, api) = one_worktree().await;
    api_status(&fixture).await;
    open_first_generation(&fixture, &api).await;
    finish_first_generation(&fixture, &api).await;
    commit(&fixture, &api, "Go on with the api");
    let next = head_of(&fixture, &api);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(record(&fixture, &api).await, opened(2, &next));
    assert_eq!(remote_head(&fixture, &api), Some(next));
}

#[tokio::test]
async fn a_next_generation_takes_over_the_push_its_predecessor_left_unrecorded() {
    // Arrange: generation 1 was open at its first push; a new intent of it
    // was pushed and not recorded before its pull request closed; the node
    // went on.
    let (fixture, api) = one_worktree().await;
    let first = head_of(&fixture, &api);
    api_status(&fixture).await;
    open_first_generation(&fixture, &api).await;
    commit(&fixture, &api, "Extend the api");
    let unrecorded = head_of(&fixture, &api);
    begin(&fixture, &intent(&api, &unrecorded, 1), Some(first)).await;
    fixture.git(&[
        "push",
        "--quiet",
        "origin",
        &format!("{unrecorded}:refs/heads/{}", api.branch()),
    ]);
    finish_first_generation(&fixture, &api).await;
    commit(&fixture, &api, "Go on with the api");
    let next = head_of(&fixture, &api);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(record(&fixture, &api).await, opened(2, &next));
    assert_eq!(remote_head(&fixture, &api), Some(next));
}

#[tokio::test]
async fn a_lease_refused_again_after_its_one_retry_is_someone_elses_branch() {
    // Arrange: the remote refuses the lease twice, then would take it.
    let (mut fixture, _api) = one_worktree().await;
    let pushes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&pushes);
    let mut git = real_git_except(&["push_commit_with_lease"]);
    git.expect_push_commit_with_lease()
        .returning(move |_, _, _, _, _| {
            let outcome = if counted.fetch_add(1, Ordering::SeqCst) < 2 {
                ag_git::CommitPushOutcome::LeaseRefused
            } else {
                ag_git::CommitPushOutcome::Pushed
            };

            Box::pin(async move { Ok(outcome) })
        });
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::ForeignRemoteBranch));
    assert_eq!(pushes.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_first_push_meeting_a_branch_someone_made_leaves_it_alone() {
    // Arrange
    let (fixture, api) = one_worktree().await;
    let foreign = push_foreign_branch(&fixture, &api);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::ForeignRemoteBranch));
    assert_eq!(remote_head(&fixture, &api), Some(foreign));
    assert_eq!(
        stored_problem(&fixture, &api).await,
        Some(NodePublishProblem::ForeignRemoteBranch.wording("origin"))
    );
}

#[tokio::test]
async fn a_user_commit_on_top_of_the_host_push_stays_on_the_remote() {
    // Arrange: someone added a commit on top of the host's push; the node
    // amended its own.
    let (fixture, api) = one_worktree().await;
    let first = head_of(&fixture, &api);
    api_status(&fixture).await;
    let user = fixture.git(&[
        "commit-tree",
        &format!("{first}^{{tree}}"),
        "-p",
        &first,
        "-m",
        "User work",
    ]);
    fixture.git(&[
        "push",
        "--quiet",
        "origin",
        &format!("{user}:refs/heads/{}", api.branch()),
    ]);
    amend(&fixture, &api);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::ForeignRemoteBranch));
    assert_eq!(remote_head(&fixture, &api), Some(user));
}

#[tokio::test]
async fn a_branch_held_by_someone_else_is_not_pushed_again_at_the_same_head() {
    // Arrange
    let (mut fixture, api) = one_worktree().await;
    push_foreign_branch(&fixture, &api);
    api_status(&fixture).await;
    fixture
        .services
        .set_git_client(Arc::new(offline_git(real_git_except(&OFFLINE))));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::ForeignRemoteBranch));
}

#[tokio::test]
async fn a_rejected_push_keeps_what_the_remote_said() {
    // Arrange
    let (fixture, api) = one_worktree().await;
    decline_pushes(&fixture);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::RemoteRejected));
    assert_eq!(
        stored_problem(&fixture, &api).await,
        Some(format!(
            "{}: {DECLINED}",
            NodePublishProblem::RemoteRejected.wording("origin")
        ))
    );
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_rejected_push_is_not_pushed_again_at_the_same_head() {
    // Arrange
    let (mut fixture, _api) = one_worktree().await;
    decline_pushes(&fixture);
    api_status(&fixture).await;
    fixture
        .services
        .set_git_client(Arc::new(offline_git(real_git_except(&OFFLINE))));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::RemoteRejected));
}

#[tokio::test]
async fn a_push_git_cannot_sign_in_for_asks_the_user_to_sign_in() {
    // Arrange
    let (mut fixture, _api) = one_worktree().await;
    let mut git = real_git_except(&["push_commit_with_lease"]);
    git.expect_push_commit_with_lease()
        .returning(|_, _, _, _, _| Box::pin(async { Err(push_error(NO_USERNAME)) }));
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::SignInNeeded));
}

#[tokio::test]
async fn a_base_read_git_cannot_sign_in_for_asks_the_user_to_sign_in() {
    // Arrange
    let (mut fixture, _api) = one_worktree().await;
    let mut git = real_git_except(&["fetch_branch_tip"]);
    git.expect_fetch_branch_tip()
        .returning(|_, _, _| Box::pin(async { Err(push_error(NO_USERNAME)) }));
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::SignInNeeded));
}

#[tokio::test]
async fn a_head_storing_a_file_through_lfs_is_not_pushed() {
    // Arrange
    let (fixture, api) = one_worktree().await;
    commit_lfs_file(&fixture, &api);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::UsesGitLfs));
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_base_branch_missing_on_the_remote_waits_for_it() {
    // Arrange
    let (fixture, api) = one_worktree().await;
    origin_git(&fixture, &["update-ref", "-d", "refs/heads/main"]);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::BaseBranchAbsent));
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_base_commit_the_remote_branch_lacks_is_not_pushed() {
    // Arrange: the worktree starts from a commit of `main` never pushed.
    let mut fixture = publishing(Some(true)).await;
    fixture.git(&["commit", "--quiet", "--allow-empty", "-m", "Not pushed"]);
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = committed_worktree(&fixture, "api", "main").await;

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::BaseCommitNotOnRemote));
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_base_branch_too_far_ahead_to_walk_waits() {
    // Arrange
    let (mut fixture, _api) = one_worktree().await;
    let mut git = real_git_except(&["commit_reaches"]);
    git.expect_commit_reaches()
        .returning(|_, _, _| Box::pin(async { Ok(ag_git::CommitReach::TooFar) }));
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::BaseTooFar));
}

#[tokio::test]
async fn an_unreadable_remote_is_a_read_problem() {
    // Arrange
    let (fixture, _api) = one_worktree().await;
    std::fs::remove_dir_all(origin_path(&fixture)).expect("origin gone");

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::RemoteReadFailed));
}

#[tokio::test]
async fn a_base_fetch_that_fails_is_a_read_problem() {
    // Arrange
    let (mut fixture, _api) = one_worktree().await;
    let mut git = real_git_except(&["fetch_branch_tip"]);
    git.expect_fetch_branch_tip()
        .returning(|_, _, _| Box::pin(async { Err(GitError::OutputParse("cut".into())) }));
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::RemoteReadFailed));
}

#[tokio::test]
async fn a_failed_read_of_the_node_branch_is_stored_as_a_problem() {
    // Arrange
    let (mut fixture, api) = one_worktree().await;
    let mut git = real_git_except(&["remote_branch_head"]);
    git.expect_remote_branch_head()
        .returning(|_, _, _| Box::pin(async { Err(GitError::OutputParse("cut".into())) }));
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::RemoteReadFailed));
    assert_eq!(
        stored_problem(&fixture, &api).await,
        Some(NodePublishProblem::RemoteReadFailed.wording("origin"))
    );
}

#[tokio::test]
async fn the_push_runs_no_hook_the_repository_configures() {
    // Arrange: a `pre-push` hook in the default directory and in a
    // configured one, each leaving a mark.
    let (fixture, api) = one_worktree().await;
    let mark = fixture.base.with_file_name("hook-ran");
    let hooks = fixture.base.with_file_name("hooks");
    let script = format!("#!/bin/sh\ntouch '{}'\n", mark.display());
    write_hook(&hooks.join("pre-push"), &script);
    write_hook(&fixture.repository.join(".git/hooks/pre-push"), &script);
    fixture.git(&["config", "core.hooksPath", hooks.to_str().expect("UTF-8")]);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert!(!mark.exists());
    assert_eq!(remote_head(&fixture, &api), Some(head_of(&fixture, &api)));
}

#[tokio::test]
async fn a_push_that_times_out_is_a_failed_push() {
    // Arrange
    let (mut fixture, _api) = one_worktree().await;
    let mut git = real_git_except(&["push_commit_with_lease"]);
    git.expect_push_commit_with_lease()
        .returning(|_, _, _, _, _| Box::pin(async { Err(timed_out_push()) }));
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::PushFailed));
}

#[tokio::test]
async fn a_push_that_times_out_after_landing_is_recorded() {
    // Arrange
    let (mut fixture, api) = one_worktree().await;
    let head = head_of(&fixture, &api);
    let mut git = real_git_except(&["push_commit_with_lease"]);
    git.expect_push_commit_with_lease()
        .returning(|folder, remote, commit, branch, expected| {
            Box::pin(async move {
                RealGitClient
                    .push_commit_with_lease(folder, remote, commit, branch, expected)
                    .await
                    .expect("pushed");

                Err(timed_out_push())
            })
        });
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(record(&fixture, &api).await, opened(1, &head));
}

#[tokio::test]
async fn the_gate_stays_held_for_reading_while_the_push_runs() {
    // Arrange: the push tries to take the worktree's gate for writing.
    let (mut fixture, api) = one_worktree().await;
    let gate = fixture
        .services
        .graph_resources
        .environment(&EnvId::TaskWorktree(api.clone()));
    let taken = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&taken);
    let mut git = real_git_except(&["push_commit_with_lease"]);
    git.expect_push_commit_with_lease().returning(
        move |folder, remote, commit, branch, expected| {
            *seen.lock().expect("seen") = Some(gate.clone().try_write_owned().is_ok());

            RealGitClient.push_commit_with_lease(folder, remote, commit, branch, expected)
        },
    );
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(*taken.lock().expect("taken"), Some(false));
}

#[tokio::test]
async fn a_folder_whose_origin_was_repointed_pushes_nothing() {
    // Arrange: the node folder's `origin` names a repository the user did
    // not allow, while the session's recorded address is unchanged.
    let (mut fixture, api) = one_worktree().await;
    fixture.services.set_git_client(Arc::new(folder_origin_at(
        "https://github.com/other/repo.git",
    )));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::NotConsented));
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_folder_whose_origin_names_the_allowed_repository_otherwise_pushes_nothing() {
    // Arrange: the node folder's `origin` names the allowed repository, but
    // at an address other than the one the host recorded.
    let (mut fixture, api) = one_worktree().await;
    fixture
        .services
        .set_git_client(Arc::new(folder_origin_at(&format!("{REPOSITORY}.git"))));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::NotConsented));
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_record_the_store_does_not_take_is_lost_to_another_step() {
    // Arrange
    let (fixture, _api) = one_worktree().await;
    sqlx::query(
        "CREATE TRIGGER ignore_records BEFORE INSERT ON node_pull_request BEGIN SELECT \
         RAISE(IGNORE); END",
    )
    .execute(&fixture.pool)
    .await
    .expect("trigger");

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::LostStoreRace));
}

#[tokio::test]
async fn a_problem_the_store_fails_to_keep_is_a_failed_read() {
    // Arrange: a pushed record, then a head storing a file through LFS.
    let (fixture, api) = one_worktree().await;
    api_status(&fixture).await;
    commit_lfs_file(&fixture, &api);
    sqlx::query(
        "CREATE TRIGGER fail_problems BEFORE UPDATE OF problem ON node_pull_request WHEN \
         NEW.problem IS NOT NULL BEGIN SELECT RAISE(ABORT, 'no problems'); END",
    )
    .execute(&fixture.pool)
    .await
    .expect("trigger");

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::ReadFailed));
}

#[tokio::test]
async fn records_that_cannot_be_read_are_a_failed_read() {
    // Arrange
    let (fixture, _api) = one_worktree().await;
    move_tables(&fixture, &[MOVE_RECORDS]).await;

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::ReadFailed));
}

#[tokio::test]
async fn a_worktree_that_names_no_branch_to_target_is_a_failed_read() {
    // Arrange
    let (fixture, _api) = one_worktree().await;
    sqlx::query("UPDATE task_worktree SET base_ref = NULL")
        .execute(&fixture.pool)
        .await
        .expect("no base ref");

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::ReadFailed));
}

#[tokio::test]
async fn a_failed_read_of_what_the_head_stores_is_a_failed_read() {
    // Arrange
    let (mut fixture, api) = one_worktree().await;
    let mut git = real_git_except(&["tracks_lfs_files"]);
    git.expect_tracks_lfs_files()
        .returning(|_, _| Box::pin(async { Err(GitError::OutputParse("cut".into())) }));
    fixture.services.set_git_client(Arc::new(git));

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::ReadFailed));
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_finished_generation_keeps_no_problem_of_the_next() {
    // Arrange: generation 1 closed; the node then stored a file through LFS.
    let (fixture, api) = one_worktree().await;
    api_status(&fixture).await;
    open_first_generation(&fixture, &api).await;
    finish_first_generation(&fixture, &api).await;
    commit_lfs_file(&fixture, &api);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::UsesGitLfs));
    assert_eq!(stored_problem(&fixture, &api).await, None);
}

#[tokio::test]
async fn a_worktree_whose_address_is_rewritten_elsewhere_is_not_pushed() {
    // Arrange: only the worktree's configuration rewrites `origin`, for
    // reads and pushes alike.
    let (fixture, api) = one_worktree().await;
    let folder = fixture.folder(&api);
    let origin = origin_path(&fixture);
    let elsewhere = origin.with_file_name("elsewhere.git");
    git_in(&folder, &["config", "extensions.worktreeConfig", "true"]);
    git_in(
        &folder,
        &[
            "config",
            "--worktree",
            &format!("url.{}.insteadOf", elsewhere.display()),
            origin.to_str().expect("UTF-8"),
        ],
    );

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::NotConsented));
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_head_naming_an_object_of_another_repository_is_not_pushed() {
    // Arrange: the repository reads objects of a scratch repository, and
    // the head's tree names a blob only that repository holds.
    let (fixture, api) = one_worktree().await;
    let borrowed = fixture.base.with_file_name("borrowed.git");
    git_in(
        fixture.base.parent().expect("fixture directory"),
        &["init", "-q", "--bare", borrowed.to_str().expect("UTF-8")],
    );
    let blob = blob_in(&borrowed, "only elsewhere\n");
    std::fs::write(
        fixture.repository.join(".git/objects/info/alternates"),
        format!("{}\n", borrowed.join("objects").display()),
    )
    .expect("alternates");
    let folder = fixture.folder(&api);
    git_in(
        &folder,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},borrowed.txt"),
        ],
    );
    commit(&fixture, &api, "Name a borrowed file");
    git_in(&folder, &["checkout", "--", "borrowed.txt"]);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::ObjectAlternates));
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_repository_fetching_objects_from_elsewhere_is_not_pushed() {
    // Arrange
    let (fixture, api) = one_worktree().await;
    std::fs::write(
        fixture.repository.join(".git/objects/info/http-alternates"),
        "https://example.com/objects\n",
    )
    .expect("http alternates");

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::HttpObjectAlternates));
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_worktree_of_another_repository_than_the_recorded_one_is_not_pushed() {
    // Arrange: the session's record names another repository than the one
    // its worktree reads.
    let (fixture, api) = one_worktree().await;
    sqlx::query("UPDATE session SET repository_common_dir = '/elsewhere/.git'")
        .execute(&fixture.pool)
        .await
        .expect("recorded elsewhere");

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(
        found,
        waits(NodePublishWait::OtherRepository {
            found: common_dir_of(&fixture).display().to_string(),
            expected: "/elsewhere/.git".into(),
        })
    );
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn an_older_session_records_its_repository_from_its_project_the_first_time() {
    // Arrange: the session's node worktree was made before the host
    // recorded the repository.
    let (fixture, api) = one_worktree().await;
    sqlx::query("UPDATE session SET repository_common_dir = NULL")
        .execute(&fixture.pool)
        .await
        .expect("not recorded");

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, ready_at(&fixture, &api).await);
    assert_eq!(
        fixture
            .services
            .db()
            .sessions()
            .load_session_repository_common_dir(SESSION)
            .await
            .expect("read"),
        Some(common_dir_of(&fixture).display().to_string())
    );
}

#[tokio::test]
async fn an_older_session_without_a_project_is_a_failed_read() {
    // Arrange
    let (fixture, api) = one_worktree().await;
    sqlx::query("UPDATE session SET repository_common_dir = NULL, project_id = NULL")
        .execute(&fixture.pool)
        .await
        .expect("no project");

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::ReadFailed));
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_repository_whose_objects_are_a_link_is_not_pushed() {
    // Arrange: the repository's `objects` is a link to a scratch directory
    // holding them.
    let (fixture, api) = one_worktree().await;
    let objects = fixture.repository.join(".git/objects");
    let moved = fixture.base.with_file_name("moved-objects");
    std::fs::rename(&objects, &moved).expect("moved");
    std::os::unix::fs::symlink(&moved, &objects).expect("linked");

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, waits(NodePublishWait::LinkedObjects));
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_remote_at_an_address_the_host_does_not_speak_is_a_problem() {
    // Arrange
    let (fixture, api) = one_worktree().await;
    fixture.git(&[
        "remote",
        "set-url",
        "origin",
        "http://github.com/owner/repo.git",
    ]);

    // Act
    let found = api_status(&fixture).await;

    // Assert
    assert_eq!(found, problem_of(NodePublishProblem::UnsafeAddress));
    assert_eq!(remote_head(&fixture, &api), None);
}

#[tokio::test]
async fn a_token_in_the_remote_address_reaches_no_problem_or_log_line() {
    // Arrange: `origin` carries credentials where nothing listens, as the
    // host recorded it; a stored intent makes the run keep its problem.
    let (mut fixture, api) = one_worktree().await;
    fixture.git(&["remote", "set-url", "origin", TOKEN_URL]);
    record_remote_at(&fixture, TOKEN_URL).await;
    let mut forge = ag_forge::MockReviewRequestClient::new();
    forge
        .expect_detect_remote()
        .returning(|_| ag_forge::detect_remote(&format!("{REPOSITORY}.git")));
    fixture.services.set_review_request_client(Arc::new(forge));
    let head = head_of(&fixture, &api);
    begin(&fixture, &intent(&api, &head, 1), None).await;
    let logged = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::Registry::default().with(LogCapture(Arc::clone(&logged)));

    // Act
    let found = api_status(&fixture).with_subscriber(subscriber).await;

    // Assert
    let logged = logged.lock().expect("logged").join("\n");
    let stored = stored_problem(&fixture, &api).await.unwrap_or_default();
    assert_eq!(found, problem_of(NodePublishProblem::RemoteReadFailed));
    assert!(logged.contains("127.0.0.1"), "{logged}");
    for secret in ["SECRET-TOKEN", "agent-user"] {
        assert!(!logged.contains(secret), "{logged}");
        assert!(!stored.contains(secret), "{stored}");
    }
}

#[test]
fn each_push_answer_maps_to_its_outcome_and_a_rejection_keeps_its_lines() {
    // Arrange
    let cases = [
        (
            Ok(ag_git::CommitPushOutcome::Pushed),
            (NodePushOutcome::Pushed, None),
        ),
        (
            Ok(ag_git::CommitPushOutcome::AlreadyThere),
            (NodePushOutcome::AlreadyThere, None),
        ),
        (
            Ok(ag_git::CommitPushOutcome::LeaseRefused),
            (NodePushOutcome::LeaseRefused, None),
        ),
        (
            Ok(ag_git::CommitPushOutcome::Rejected {
                remote_lines: DECLINED.into(),
            }),
            (NodePushOutcome::Rejected, Some(DECLINED.to_string())),
        ),
        (
            Err(timed_out_push()),
            (
                NodePushOutcome::Failed {
                    needs_sign_in: false,
                },
                None,
            ),
        ),
        (
            Err(push_error(NO_USERNAME)),
            (
                NodePushOutcome::Failed {
                    needs_sign_in: true,
                },
                None,
            ),
        ),
    ];

    for (pushed, expected) in cases {
        // Act
        let outcome = push_outcome(pushed);

        // Assert
        assert_eq!(outcome, expected);
    }
}

/// Keeps every field of every event logged, as text.
#[derive(Clone)]
pub(crate) struct LogCapture(pub(crate) Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for LogCapture {
    fn on_event(&self, event: &tracing::Event<'_>, _context: Context<'_, S>) {
        event.record(&mut self.clone());
    }
}

impl Visit for LogCapture {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0
            .lock()
            .expect("logged")
            .push(format!("{}={value:?}", field.name()));
    }
}

/// A publishing fixture with one settled node `api` on `main` holding one
/// commit.
async fn one_worktree() -> (Fixture, TaskWorktreeId) {
    let mut fixture = publishing(Some(true)).await;
    use_graph(
        &mut fixture,
        &graph_of(vec![standalone("api", &[])]),
        GraphNodeStatus::Succeeded,
    );
    let api = committed_worktree(&fixture, "api", "main").await;

    (fixture, api)
}

/// What a first run finds for `api`, or for the whole session when it held
/// every worktree back.
async fn api_status(fixture: &Fixture) -> NodePublishStatus {
    match find(fixture).await {
        SessionNodePublishStatus::Worktrees(mut statuses) => {
            statuses.remove(&worktree("api")).expect("a status of api")
        }
        SessionNodePublishStatus::Session(status) => status,
    }
}

fn problem_of(problem: NodePublishProblem) -> NodePublishStatus {
    NodePublishStatus::Problem(problem)
}

fn head_of(fixture: &Fixture, id: &TaskWorktreeId) -> String {
    git_in(&fixture.folder(id), &["rev-parse", "HEAD"])
}

/// Amends the head of the worktree `id` with a new message.
fn amend(fixture: &Fixture, id: &TaskWorktreeId) {
    git_in(
        &fixture.folder(id),
        &[
            "commit",
            "--quiet",
            "--amend",
            "--allow-empty",
            "-m",
            "Add the api again",
        ],
    );
}

/// Writes a blob holding `content` into the bare repository at `bare`
/// and returns its ID.
fn blob_in(bare: &std::path::Path, content: &str) -> String {
    let file = bare.join("blob-content");
    std::fs::write(&file, content).expect("content");

    git_in(bare, &["hash-object", "-w", file.to_str().expect("UTF-8")])
}

/// Commits a file the worktree `id` stores through LFS.
///
/// The file holds an LFS pointer, which `git-lfs`'s clean filter passes
/// through unchanged, so the worktree reads as clean whether or not the
/// machine has `git-lfs` and its filter configured.
fn commit_lfs_file(fixture: &Fixture, id: &TaskWorktreeId) {
    let folder = fixture.folder(id);
    std::fs::write(
        folder.join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .expect("attributes");
    let pointer = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 8\n",
        "4".repeat(64)
    );
    std::fs::write(folder.join("model.bin"), pointer).expect("model");
    git_in(&folder, &["add", "."]);
    commit(fixture, id, "Add a model");
}

/// The fixture repository's common Git directory, as the host records it.
fn common_dir_of(fixture: &Fixture) -> std::path::PathBuf {
    std::fs::canonicalize(fixture.repository.join(".git")).expect("Git directory")
}

fn origin_path(fixture: &Fixture) -> std::path::PathBuf {
    fixture.base.with_file_name("origin.git")
}

/// Runs `git` in the fixture's bare `origin`.
fn origin_git(fixture: &Fixture, args: &[&str]) -> String {
    git_in(&origin_path(fixture), args)
}

/// Pushes a commit of someone else's to the node's branch on `origin`.
fn push_foreign_branch(fixture: &Fixture, id: &TaskWorktreeId) -> String {
    fixture.git(&[
        "commit",
        "--quiet",
        "--allow-empty",
        "-m",
        "Someone else's work",
    ]);
    let foreign = fixture.git(&["rev-parse", "HEAD"]);
    fixture.git(&[
        "push",
        "--quiet",
        "origin",
        &format!("{foreign}:refs/heads/{}", id.branch()),
    ]);

    foreign
}

/// Has `origin` decline every push with [`DECLINED`].
fn decline_pushes(fixture: &Fixture) {
    write_hook(
        &origin_path(fixture).join("hooks/pre-receive"),
        &format!("#!/bin/sh\necho '{DECLINED}' >&2\nexit 1\n"),
    );
}

/// Writes an executable hook `script` at `path`.
fn write_hook(path: &std::path::Path, script: &str) {
    std::fs::create_dir_all(path.parent().expect("hook directory")).expect("hook directory");
    std::fs::write(path, script).expect("hook");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("executable");
}

/// The commit the node's branch holds on `origin`, if it is there.
fn remote_head(fixture: &Fixture, id: &TaskWorktreeId) -> Option<String> {
    let reference = format!("refs/heads/{}", id.branch());
    let listed = origin_git(
        fixture,
        &["for-each-ref", "--format=%(objectname)", &reference],
    );

    (!listed.is_empty()).then_some(listed)
}

/// A record of `generation` that pushed its intent `head` and opened its
/// draft.
fn opened(
    generation: u32,
    head: &str,
) -> (u32, NodePullRequestState, Option<String>, Option<String>) {
    (
        generation,
        NodePullRequestState::Open,
        Some(head.to_string()),
        Some(head.to_string()),
    )
}

/// The latest record's generation, state, intent, and pushed commit.
async fn record(
    fixture: &Fixture,
    id: &TaskWorktreeId,
) -> (u32, NodePullRequestState, Option<String>, Option<String>) {
    let record = latest(fixture, id).await;

    (
        record.generation,
        record.state,
        record.intended_commit,
        record.pushed_commit,
    )
}

/// The problem stored on generation 1 when it is finished, else on the
/// latest record.
async fn stored_problem(fixture: &Fixture, id: &TaskWorktreeId) -> Option<String> {
    let first = fixture
        .services
        .db()
        .node_pull_requests()
        .load_node_pull_request_generation(id, 1)
        .await
        .expect("record read")
        .expect("record");
    if first.state.is_final() {
        return first.problem;
    }

    latest(fixture, id).await.problem
}

async fn latest(fixture: &Fixture, id: &TaskWorktreeId) -> ag_session::NodePullRequest {
    fixture
        .services
        .db()
        .node_pull_requests()
        .load_node_pull_request(id)
        .await
        .expect("record read")
        .expect("record")
}

/// Stores `intent`, replacing `previous_intent` when there is one.
async fn begin(fixture: &Fixture, intent: &NodePublishIntent, previous_intent: Option<String>) {
    fixture
        .services
        .db()
        .node_pull_requests()
        .begin_node_publish(intent, previous_intent)
        .await
        .expect("intent");
}

/// Records generation 1 of `id` open, as a forge lookup would.
async fn open_first_generation(fixture: &Fixture, id: &TaskWorktreeId) {
    let found = NodePullRequestFound {
        display_id: "#7".into(),
        forge_kind: ag_session::ForgeKind::GitHub,
        web_url: format!("{REPOSITORY}/pull/7"),
        title: "Add the api".into(),
        is_draft: true,
    };
    fixture
        .services
        .db()
        .node_pull_requests()
        .record_node_pull_request_found(id, 1, &found, NodePullRequestState::Open)
        .await
        .expect("open");
}

/// Records the open generation 1 of `id` closed.
async fn finish_first_generation(fixture: &Fixture, id: &TaskWorktreeId) {
    fixture
        .services
        .db()
        .node_pull_requests()
        .record_node_pull_request_finished(id, 1, NodePullRequestState::Closed)
        .await
        .expect("closed");
}

fn intent(id: &TaskWorktreeId, commit: &str, generation: u32) -> NodePublishIntent {
    NodePublishIntent {
        worktree: id.clone(),
        generation,
        graph_id: "graph".into(),
        node_id: "api".into(),
        remote_name: "origin".into(),
        head_branch: id.branch(),
        base_branch: "main".into(),
        base_worktree: None,
        intended_commit: commit.into(),
    }
}

fn timed_out_push() -> GitError {
    GitError::CommandTimedOut {
        command: "git push".into(),
        timeout: std::time::Duration::from_mins(5),
    }
}

/// A push or read that failed with `stderr`.
fn push_error(stderr: &str) -> GitError {
    GitError::CommandFailed {
        command: "git push --porcelain".into(),
        stderr: stderr.into(),
    }
}

/// `git` expecting none of the [`OFFLINE`] methods.
fn offline_git(mut git: ag_git::MockGitClient) -> ag_git::MockGitClient {
    git.expect_tracks_lfs_files().never();
    git.expect_fetch_branch_tip().never();
    git.expect_commit_reaches().never();
    git.expect_remote_branch_head().never();
    git.expect_push_commit_with_lease().never();

    git
}

/// Real Git that reaches no remote, whose node folders' `origin` reads
/// answer `url` while the session's recorded address stays as it was.
fn folder_origin_at(url: &str) -> ag_git::MockGitClient {
    let url = url.to_string();
    let mut instead = OFFLINE.to_vec();
    instead.push("remote_url");
    let mut git = offline_git(real_git_except(&instead));
    git.expect_remote_url().returning(move |_, _| {
        let url = url.clone();

        Box::pin(async move { Ok(url) })
    });

    git
}

/// Git that runs real Git for every read and push a run makes, except
/// those in `instead`, whose expectations the test sets.
fn real_git_except(instead: &[&str]) -> ag_git::MockGitClient {
    let mut git = ag_git::MockGitClient::new();
    let real = |name: &str| !instead.contains(&name);
    if real("repo_url") {
        git.expect_repo_url()
            .returning(|folder| RealGitClient.repo_url(folder));
    }
    git.expect_remote_refusal()
        .returning(|folder, remote| RealGitClient.remote_refusal(folder, remote));
    if real("remote_url") {
        git.expect_remote_url()
            .returning(|folder, remote| RealGitClient.remote_url(folder, remote));
    }
    git.expect_is_worktree_clean()
        .returning(|folder| RealGitClient.is_worktree_clean(folder));
    git.expect_head_hash()
        .returning(|folder| RealGitClient.head_hash(folder));
    git.expect_ref_hash()
        .returning(|folder, reference| RealGitClient.ref_hash(folder, reference));
    git.expect_is_shallow_repository()
        .returning(|folder| RealGitClient.is_shallow_repository(folder));
    git.expect_object_store_refusal()
        .returning(|folder, common_dir| RealGitClient.object_store_refusal(folder, common_dir));
    git.expect_repository_common_dir()
        .returning(|folder| RealGitClient.repository_common_dir(folder));
    git.expect_origin_addresses()
        .returning(|folder| RealGitClient.origin_addresses(folder));
    git.expect_read_commit_range()
        .returning(|folder, base, head| RealGitClient.read_commit_range(folder, base, head));
    git.expect_head_commit_message()
        .returning(|folder| RealGitClient.head_commit_message(folder));
    if real("commit_reaches") {
        git.expect_commit_reaches()
            .returning(|folder, base, head| RealGitClient.commit_reaches(folder, base, head));
    }
    if real("tracks_lfs_files") {
        git.expect_tracks_lfs_files()
            .returning(|folder, commit| RealGitClient.tracks_lfs_files(folder, commit));
    }
    if real("fetch_branch_tip") {
        git.expect_fetch_branch_tip()
            .returning(|folder, url, branch| RealGitClient.fetch_branch_tip(folder, url, branch));
    }
    if real("remote_branch_head") {
        git.expect_remote_branch_head()
            .returning(|folder, remote, branch| {
                RealGitClient.remote_branch_head(folder, remote, branch)
            });
    }
    if real("push_commit_with_lease") {
        git.expect_push_commit_with_lease().returning(
            |folder, remote, commit, branch, expected| {
                RealGitClient.push_commit_with_lease(folder, remote, commit, branch, expected)
            },
        );
    }

    git
}
