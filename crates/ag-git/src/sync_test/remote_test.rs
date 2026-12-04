//! Remote sync unit tests for branch lookups, fetch, pull-rebase, push, and
//! ahead/behind tracking.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use mockall::Sequence;
use mockall::predicate::function;
use tempfile::tempdir;

use super::support::{
    async_git_output, git_command_output, git_command_stdout, run_git_command, setup_test_git_repo,
};
use crate::error::GitError;
use crate::hook_support::HostHooks;
use crate::rebase::GIT_INDEX_LOCK_RETRY_ATTEMPTS;
use crate::repo::{
    AsyncGitCommand, AsyncGitCommandOutput, MockAsyncGitCommandRunner, ProcessAsyncGitCommandRunner,
};
use crate::sync::{
    BranchTrackingStatus, PullRebaseResult, SingleCommitMessageStrategy, TrackingRef,
    advertised_commit, branch_tracking_statuses, commit_all_preserving_single_commit,
    current_branch_name, current_branch_remote_name, current_upstream_reference, fetch_remote,
    fetch_remote_branch_commits, fetch_tracking_branch, get_ref_ahead_behind,
    parse_ahead_behind_counts, parse_branch_tracking_statuses, parse_current_branch_remote_output,
    primary_upstream_reference, pull_rebase, push_current_branch, rebase_onto_with_runner,
    remote_branch_exists,
};

#[test]
fn advertised_commits_require_exact_refs_and_full_object_ids() {
    // Arrange
    for (output, accepted) in [
        (format!("{}\trefs/heads/release\n", "a".repeat(40)), true),
        (format!("{}\trefs/heads/release\n", "b".repeat(64)), true),
        (
            format!("{}\trefs/heads/release-other\n", "a".repeat(40)),
            false,
        ),
        (format!("{}\trefs/heads/release\n", "g".repeat(40)), false),
        ("abc123\trefs/heads/release\n".into(), false),
        ("malformed output".into(), false),
        (String::new(), false),
    ] {
        // Act
        let result = advertised_commit(&output, "refs/heads/release");

        // Assert
        assert_eq!(result.is_some(), accepted, "{output}");
    }
}

#[tokio::test]
async fn remote_branch_commits_fetch_advertised_hashes_and_report_failures() {
    // Arrange: `review-remote` advertises `release` and `review`; an
    // `http://` address is one the host does not speak.
    let temp_dir = tempdir().expect("failed to create temp dir");
    let remote_dir = tempdir().expect("failed to create remote temp dir");
    setup_test_git_repo(temp_dir.path());
    run_git_command(remote_dir.path(), &["init", "--bare"]);
    let remote_path = remote_dir.path().to_string_lossy().to_string();
    run_git_command(
        temp_dir.path(),
        &["remote", "add", "review-remote", &remote_path],
    );
    run_git_command(temp_dir.path(), &["push", "review-remote", "main:release"]);
    fs::write(temp_dir.path().join("review.txt"), "review").expect("write");
    run_git_command(temp_dir.path(), &["add", "review.txt"]);
    run_git_command(temp_dir.path(), &["commit", "-m", "Review"]);
    run_git_command(temp_dir.path(), &["push", "review-remote", "HEAD:review"]);
    let base = git_command_stdout(remote_dir.path(), &["rev-parse", "release"]);
    let source = git_command_stdout(remote_dir.path(), &["rev-parse", "review"]);
    let git_dir = fs::canonicalize(temp_dir.path().join(".git")).expect("Git directory");
    let fetch = |url: &str, base: &str, source: &str| {
        fetch_remote_branch_commits(
            git_dir.clone(),
            url.to_string(),
            (base.to_string(), source.to_string()),
        )
    };

    // Act
    let fetched = fetch(&remote_path, "release", "review").await;
    let no_base = fetch(&remote_path, "missing", "review").await;
    let no_source = fetch(&remote_path, "release", "missing").await;
    let unsafe_address = fetch("http://user:secret@example.com/r.git", "release", "review").await;

    // Assert
    assert_eq!(fetched.expect("fetched commits"), (base, source));
    let error = |result: Result<(String, String), crate::error::GitError>| {
        result.expect_err("refused").to_string()
    };
    assert!(error(no_base).contains("does not advertise review target branch `missing`"));
    assert!(error(no_source).contains("does not advertise published branch `missing`"));
    let unsafe_address = error(unsafe_address);
    assert!(unsafe_address.contains("not one Agentty reaches"));
    assert!(!unsafe_address.contains("secret"));
    assert!(!temp_dir.path().join(".git/FETCH_HEAD").exists());
}

#[tokio::test]
async fn current_branch_name_returns_error_for_detached_head() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    run_git_command(temp_dir.path(), &["checkout", "--detach"]);
    let command_runner = ProcessAsyncGitCommandRunner;

    // Act
    let result = current_branch_name(temp_dir.path(), &command_runner).await;

    // Assert
    let error = result.expect_err("detached HEAD should fail");
    assert!(error.to_string().contains("detached HEAD"));
}

#[tokio::test]
async fn current_branch_name_ignores_a_tag_that_shares_the_branch_name() {
    // Arrange: an abbreviated name reads `heads/main` while a tag `main`
    // exists, and a branch name keeps its slashes.
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    run_git_command(temp_dir.path(), &["tag", "main"]);
    let command_runner = ProcessAsyncGitCommandRunner;

    // Act
    let tagged = current_branch_name(temp_dir.path(), &command_runner).await;
    run_git_command(temp_dir.path(), &["checkout", "-b", "feature/work"]);
    run_git_command(temp_dir.path(), &["tag", "feature/work"]);
    let nested = current_branch_name(temp_dir.path(), &command_runner).await;

    // Assert
    assert_eq!(tagged.expect("branch name"), "main");
    assert_eq!(nested.expect("branch name"), "feature/work");
}

#[tokio::test]
async fn current_branch_name_refuses_a_head_that_is_not_a_local_branch() {
    // Arrange
    let mut command_runner = MockAsyncGitCommandRunner::new();
    command_runner
        .expect_run()
        .times(1)
        .returning(|_| Box::pin(async { Ok(async_git_output(0, "refs/tags/main\n", Vec::new())) }));

    // Act
    let result = current_branch_name(Path::new("test-repo"), &command_runner).await;

    // Assert
    assert!(matches!(
        result,
        Err(GitError::OutputParse(message))
            if message == "Failed to resolve current branch name: HEAD is not a local branch"
    ));
}

#[tokio::test]
async fn current_branch_remote_name_returns_none_when_remote_is_not_configured() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    let command_runner = ProcessAsyncGitCommandRunner;

    // Act
    let remote_name = current_branch_remote_name(temp_dir.path(), &command_runner)
        .await
        .expect("missing branch remote should not be a command failure");

    // Assert
    assert_eq!(remote_name, None);
}

#[tokio::test]
async fn current_branch_remote_name_returns_configured_non_origin_remote() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    run_git_command(
        temp_dir.path(),
        &["config", "branch.main.remote", "review-remote"],
    );
    let command_runner = ProcessAsyncGitCommandRunner;

    // Act
    let remote_name = current_branch_remote_name(temp_dir.path(), &command_runner)
        .await
        .expect("configured branch remote should resolve");

    // Assert
    assert_eq!(remote_name, Some("review-remote".to_string()));
}

#[test]
fn parse_current_branch_remote_output_preserves_fatal_config_error() {
    // Arrange
    let output = AsyncGitCommandOutput {
        exit_code: Some(128),
        stderr: b"fatal: bad config line".to_vec(),
        stdout: Vec::new(),
    };

    // Act
    let error = parse_current_branch_remote_output(&output, "branch.main.remote")
        .expect_err("malformed config should remain an error");

    // Assert
    assert!(matches!(
        error,
        GitError::CommandFailed { command, stderr }
            if command == "git config --get branch.main.remote"
                && stderr.contains("Failed to resolve current branch remote")
    ));
}

#[test]
fn parse_current_branch_remote_output_rejects_empty_remote_name() {
    // Arrange
    let output = async_git_output(0, " \n", Vec::new());

    // Act
    let error = parse_current_branch_remote_output(&output, "branch.main.remote")
        .expect_err("empty remote name should be rejected");

    // Assert
    assert!(matches!(
        error,
        GitError::OutputParse(message)
            if message == "Failed to resolve current branch remote `branch.main.remote`: empty \
                           output"
    ));
}

#[tokio::test]
async fn branch_name_lookups_reject_empty_git_output() {
    // Arrange
    let mut command_runner = MockAsyncGitCommandRunner::new();
    command_runner
        .expect_run()
        .times(2)
        .returning(|_| Box::pin(async { Ok(async_git_output(0, " \n\n", Vec::new())) }));

    // Act
    let upstream_reference =
        primary_upstream_reference(Path::new("test-repo"), &command_runner).await;
    let branch_name = current_branch_name(Path::new("test-repo"), &command_runner).await;

    // Assert
    assert!(matches!(
        upstream_reference,
        Err(GitError::OutputParse(message))
            if message == "Failed to resolve upstream branch: empty output"
    ));
    assert!(matches!(
        branch_name,
        Err(GitError::OutputParse(message))
            if message == "Failed to resolve current branch name: empty output"
    ));
}

#[tokio::test]
async fn primary_upstream_reference_uses_first_non_empty_line() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let remote_dir = tempdir().expect("failed to create remote temp dir");
    setup_test_git_repo(temp_dir.path());
    run_git_command(remote_dir.path(), &["init", "--bare"]);
    let remote_path = remote_dir.path().to_string_lossy().to_string();
    run_git_command(temp_dir.path(), &["remote", "add", "origin", &remote_path]);
    run_git_command(temp_dir.path(), &["push", "-u", "origin", "main"]);
    run_git_command(
        temp_dir.path(),
        &[
            "config",
            "--replace-all",
            "branch.main.merge",
            "refs/heads/main",
        ],
    );
    run_git_command(
        temp_dir.path(),
        &["config", "--add", "branch.main.merge", "refs/heads/feature"],
    );
    let command_runner = ProcessAsyncGitCommandRunner;

    // Act
    let upstream_reference = primary_upstream_reference(temp_dir.path(), &command_runner)
        .await
        .expect("failed to resolve upstream");

    // Assert
    assert_eq!(upstream_reference, "origin/main");
}

#[tokio::test]
async fn pull_rebase_retries_index_lock_through_async_runner() {
    // Arrange
    let repo_path = PathBuf::from("test-repo");
    let mut command_runner = MockAsyncGitCommandRunner::new();
    let mut sequence = Sequence::new();
    for output in [
        async_git_output(
            128,
            Vec::new(),
            "fatal: Unable to create '.git/index.lock': File exists.",
        ),
        async_git_output(0, Vec::new(), Vec::new()),
    ] {
        command_runner
            .expect_run()
            .with(function(|command: &AsyncGitCommand| {
                command.arguments == ["rebase", "abc123"]
                    && command.environment
                        == [
                            ("GIT_EDITOR".to_string(), ":".to_string()),
                            ("GIT_SEQUENCE_EDITOR".to_string(), ":".to_string()),
                        ]
            }))
            .times(1)
            .in_sequence(&mut sequence)
            .return_once(move |_| Box::pin(async move { Ok(output) }));
    }

    // Act
    let result = rebase_onto_with_runner(
        repo_path,
        "abc123".to_string(),
        &command_runner,
        Duration::ZERO,
    )
    .await;

    // Assert
    assert!(matches!(result, Ok(PullRebaseResult::Completed)));
}

#[tokio::test]
async fn pull_rebase_preserves_non_conflict_command_failure() {
    // Arrange
    let repo_path = PathBuf::from("test-repo");
    let mut command_runner = MockAsyncGitCommandRunner::new();
    command_runner
        .expect_run()
        .with(function(|command: &AsyncGitCommand| {
            command.arguments == ["rebase", "abc123"]
        }))
        .times(1)
        .return_once(|_| {
            Box::pin(async { Ok(async_git_output(128, Vec::new(), "fatal: invalid upstream")) })
        });

    // Act
    let error = rebase_onto_with_runner(
        repo_path,
        "abc123".to_string(),
        &command_runner,
        Duration::ZERO,
    )
    .await
    .expect_err("non-conflict rebase failure should remain an error");

    // Assert
    assert!(matches!(
        error,
        GitError::CommandFailed { command, stderr }
            if command == "git rebase" && stderr == "fatal: invalid upstream"
    ));
}

#[tokio::test]
async fn pull_rebase_returns_last_index_lock_failure_after_retry_exhaustion() {
    // Arrange
    let repo_path = PathBuf::from("test-repo");
    let mut command_runner = MockAsyncGitCommandRunner::new();
    command_runner
        .expect_run()
        .with(function(|command: &AsyncGitCommand| {
            command.arguments == ["rebase", "abc123"]
        }))
        .times(GIT_INDEX_LOCK_RETRY_ATTEMPTS)
        .returning(|_| {
            Box::pin(async {
                Ok(async_git_output(
                    128,
                    Vec::new(),
                    "fatal: Unable to create '.git/index.lock': File exists.",
                ))
            })
        });

    // Act
    let error = rebase_onto_with_runner(
        repo_path,
        "abc123".to_string(),
        &command_runner,
        Duration::ZERO,
    )
    .await
    .expect_err("exhausted index-lock retries should return the last failure");

    // Assert
    assert!(matches!(
        error,
        GitError::CommandFailed { command, stderr }
            if command == "git rebase" && stderr.contains("index.lock")
    ));
}

#[tokio::test]
async fn remote_branch_lookup_checks_isolated_local_remote() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let remote_dir = tempdir().expect("failed to create remote temp dir");
    setup_test_git_repo(temp_dir.path());
    run_git_command(remote_dir.path(), &["init", "--bare"]);
    let remote_path = remote_dir.path().to_string_lossy().to_string();
    run_git_command(temp_dir.path(), &["remote", "add", "origin", &remote_path]);
    run_git_command(temp_dir.path(), &["push", "-u", "origin", "main"]);

    // Act
    let git_dir = fs::canonicalize(temp_dir.path().join(".git")).expect("Git directory");
    let exists = remote_branch_exists(git_dir.clone(), remote_path.clone(), "main".to_string())
        .await
        .expect("local remote branch lookup should succeed");
    let relative =
        remote_branch_exists(git_dir, "origin.git".to_string(), "main".to_string()).await;

    // Assert
    assert!(exists);
    assert!(matches!(relative, Err(GitError::OutputParse(_))));
}

#[tokio::test]
async fn a_push_with_no_address_sends_nothing() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());

    // Act
    let result = push_current_branch(temp_dir.path().to_path_buf(), Vec::new()).await;

    // Assert
    assert!(
        result
            .expect_err("refused")
            .to_string()
            .contains("no push address")
    );
}

#[test]
fn parse_branch_tracking_statuses_reads_repo_wide_branch_snapshot() {
    // Arrange
    let output = [
        "main\taaa1\torigin/main\tbehind 2",
        "wt/1234abcd\tbbb2\torigin/wt/1234abcd\tahead 3, behind 1",
        "feature/local\tccc3\t\t",
        "feature/gone\tddd4\torigin/feature/gone\tgone",
        "feature/marker\teee5\torigin/feature/marker\tahead 4, unknown 7",
    ]
    .join("\n");

    // Act
    let branch_tracking_statuses = parse_branch_tracking_statuses(&output);

    // Assert
    let branch_status = |commit_hash: &str, upstream_status| BranchTrackingStatus {
        commit_hash: commit_hash.to_string(),
        upstream_status,
    };
    assert_eq!(
        branch_tracking_statuses.get("main"),
        Some(&branch_status("aaa1", Some((0, 2))))
    );
    assert_eq!(
        branch_tracking_statuses.get("wt/1234abcd"),
        Some(&branch_status("bbb2", Some((3, 1))))
    );
    assert_eq!(
        branch_tracking_statuses.get("feature/local"),
        Some(&branch_status("ccc3", None))
    );
    assert_eq!(
        branch_tracking_statuses.get("feature/gone"),
        Some(&branch_status("ddd4", None))
    );
    assert_eq!(
        branch_tracking_statuses.get("feature/marker"),
        Some(&branch_status("eee5", Some((4, 0))))
    );
}

#[test]
fn parse_ahead_behind_counts_requires_both_counts() {
    // Arrange
    let complete_output = "3\t1\n";
    let incomplete_output = "3\n";

    // Act
    let counts = parse_ahead_behind_counts(complete_output);
    let incomplete = parse_ahead_behind_counts(incomplete_output);

    // Assert
    assert_eq!(counts.expect("complete output should parse"), (3, 1));
    assert!(matches!(
        incomplete,
        Err(GitError::OutputParse(message))
            if message == "Unexpected output format from git rev-list"
    ));
}

#[tokio::test]
async fn pull_rebase_returns_conflict_detail_for_conflicting_remote_change() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let remote_dir = tempdir().expect("failed to create remote temp dir");
    let contributor_dir = tempdir().expect("failed to create contributor temp dir");
    let contributor_clone_path = contributor_dir.path().join("clone");
    setup_test_git_repo(temp_dir.path());
    run_git_command(remote_dir.path(), &["init", "--bare"]);
    let remote_path = remote_dir.path().to_string_lossy().to_string();
    let contributor_clone_path_text = contributor_clone_path.to_string_lossy().to_string();
    run_git_command(temp_dir.path(), &["remote", "add", "origin", &remote_path]);
    run_git_command(temp_dir.path(), &["push", "-u", "origin", "main"]);
    fs::write(temp_dir.path().join("README.md"), "local change\n")
        .expect("failed to write local change");
    run_git_command(temp_dir.path(), &["add", "README.md"]);
    run_git_command(temp_dir.path(), &["commit", "-m", "Local change"]);
    run_git_command(
        contributor_dir.path(),
        &["clone", &remote_path, &contributor_clone_path_text],
    );
    run_git_command(
        &contributor_clone_path,
        &["config", "user.name", "Contributor User"],
    );
    run_git_command(
        &contributor_clone_path,
        &["config", "user.email", "contributor@example.com"],
    );
    run_git_command(
        &contributor_clone_path,
        &["checkout", "-B", "main", "origin/main"],
    );
    fs::write(contributor_clone_path.join("README.md"), "remote change\n")
        .expect("failed to write remote change");
    run_git_command(&contributor_clone_path, &["add", "README.md"]);
    run_git_command(&contributor_clone_path, &["commit", "-m", "Remote change"]);
    run_git_command(&contributor_clone_path, &["push", "origin", "main"]);

    // Act
    let result = pull_rebase(temp_dir.path().to_path_buf(), remote_path).await;

    // Assert
    assert!(matches!(
        result,
        Ok(PullRebaseResult::Conflict { ref detail })
            if {
                let normalized_detail = detail.to_ascii_lowercase();

                (normalized_detail.contains("conflict")
                    || normalized_detail.contains("could not apply"))
                    && !detail.is_empty()
            }
    ));
}

#[tokio::test]
async fn push_current_branch_returns_rejected_error_for_non_fast_forward_push() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let remote_dir = tempdir().expect("failed to create remote temp dir");
    let contributor_dir = tempdir().expect("failed to create contributor temp dir");
    let contributor_clone_path = contributor_dir.path().join("clone");
    setup_test_git_repo(temp_dir.path());
    run_git_command(remote_dir.path(), &["init", "--bare"]);
    let remote_path = remote_dir.path().to_string_lossy().to_string();
    let contributor_clone_path_text = contributor_clone_path.to_string_lossy().to_string();
    run_git_command(temp_dir.path(), &["remote", "add", "origin", &remote_path]);
    run_git_command(temp_dir.path(), &["push", "-u", "origin", "main"]);
    run_git_command(
        contributor_dir.path(),
        &["clone", &remote_path, &contributor_clone_path_text],
    );
    run_git_command(
        &contributor_clone_path,
        &["config", "user.name", "Contributor User"],
    );
    run_git_command(
        &contributor_clone_path,
        &["config", "user.email", "contributor@example.com"],
    );
    run_git_command(
        &contributor_clone_path,
        &["checkout", "-B", "main", "origin/main"],
    );
    fs::write(contributor_clone_path.join("remote.txt"), "remote change")
        .expect("failed to write remote file");
    run_git_command(&contributor_clone_path, &["add", "remote.txt"]);
    run_git_command(&contributor_clone_path, &["commit", "-m", "Remote change"]);
    run_git_command(&contributor_clone_path, &["push", "origin", "main"]);
    fs::write(temp_dir.path().join("local.txt"), "local change")
        .expect("failed to write local file");
    run_git_command(temp_dir.path(), &["add", "local.txt"]);
    run_git_command(temp_dir.path(), &["commit", "-m", "Local change"]);

    // Act
    let result = push_current_branch(temp_dir.path().to_path_buf(), vec![remote_path]).await;

    // Assert
    let error = result
        .expect_err("non-fast-forward push should fail")
        .to_string();
    assert!(error.contains("git push"));
    assert!(
        error.contains("stale info") || error.contains("rejected") || error.contains("fetch first")
    );
}

#[tokio::test]
async fn push_current_branch_never_forces_rewritten_history() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let remote_dir = tempdir().expect("failed to create remote temp dir");
    setup_test_git_repo(temp_dir.path());
    run_git_command(remote_dir.path(), &["init", "--bare"]);
    let remote_path = remote_dir.path().to_string_lossy().to_string();
    run_git_command(temp_dir.path(), &["remote", "add", "origin", &remote_path]);
    run_git_command(temp_dir.path(), &["push", "-u", "origin", "main"]);
    fs::write(
        temp_dir.path().join("README.md"),
        "first published version\n",
    )
    .expect("failed to write first version");
    run_git_command(temp_dir.path(), &["add", "README.md"]);
    run_git_command(temp_dir.path(), &["commit", "-m", "Publish branch change"]);
    push_current_branch(temp_dir.path().to_path_buf(), vec![remote_path.clone()])
        .await
        .expect("initial push should succeed");
    fs::write(
        temp_dir.path().join("README.md"),
        "rewritten published version\n",
    )
    .expect("failed to rewrite published version");
    run_git_command(temp_dir.path(), &["add", "README.md"]);
    run_git_command(
        temp_dir.path(),
        &["commit", "--amend", "-m", "Rewrite published branch change"],
    );

    let published = git_command_stdout(remote_dir.path(), &["rev-parse", "refs/heads/main"]);

    // Act
    let result = push_current_branch(temp_dir.path().to_path_buf(), vec![remote_path]).await;
    let remote_head = git_command_stdout(remote_dir.path(), &["rev-parse", "refs/heads/main"]);

    // Assert
    assert!(result.is_err(), "a rewritten branch is not forced");
    assert_eq!(remote_head, published, "the remote keeps what it held");
}

#[tokio::test]
async fn current_upstream_reference_returns_origin_main() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let remote_dir = tempdir().expect("failed to create remote temp dir");
    setup_test_git_repo(temp_dir.path());
    run_git_command(remote_dir.path(), &["init", "--bare"]);
    let remote_path = remote_dir.path().to_string_lossy().to_string();
    run_git_command(temp_dir.path(), &["remote", "add", "origin", &remote_path]);
    run_git_command(temp_dir.path(), &["push", "-u", "origin", "main"]);

    // Act
    let upstream_reference = current_upstream_reference(temp_dir.path().to_path_buf())
        .await
        .expect("failed to resolve upstream reference");

    // Assert
    assert_eq!(upstream_reference, "origin/main");
}

#[tokio::test]
async fn get_ref_ahead_behind_returns_counts_between_two_local_branches() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    run_git_command(temp_dir.path(), &["checkout", "-b", "wt/1234abcd"]);
    fs::write(temp_dir.path().join("session.txt"), "session change\n")
        .expect("failed to write session file");
    run_git_command(temp_dir.path(), &["add", "session.txt"]);
    run_git_command(temp_dir.path(), &["commit", "-m", "Session change"]);
    run_git_command(temp_dir.path(), &["checkout", "main"]);
    fs::write(temp_dir.path().join("main.txt"), "main change\n")
        .expect("failed to write main file");
    run_git_command(temp_dir.path(), &["add", "main.txt"]);
    run_git_command(temp_dir.path(), &["commit", "-m", "Main change"]);

    // Act
    let status = get_ref_ahead_behind(
        temp_dir.path().to_path_buf(),
        "wt/1234abcd".to_string(),
        "main".to_string(),
    )
    .await
    .expect("failed to compare branch refs");

    // Assert
    assert_eq!(status, (1, 1));
}

#[tokio::test]
async fn branch_tracking_statuses_returns_repo_wide_branch_counts() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let remote_dir = tempdir().expect("failed to create remote temp dir");
    let contributor_dir = tempdir().expect("failed to create contributor temp dir");
    let contributor_clone_path = contributor_dir.path().join("clone");
    setup_test_git_repo(temp_dir.path());
    run_git_command(remote_dir.path(), &["init", "--bare"]);
    let remote_path = remote_dir.path().to_string_lossy().to_string();
    let contributor_clone_path_text = contributor_clone_path.to_string_lossy().to_string();
    run_git_command(temp_dir.path(), &["remote", "add", "origin", &remote_path]);
    run_git_command(temp_dir.path(), &["push", "-u", "origin", "main"]);
    run_git_command(
        contributor_dir.path(),
        &["clone", &remote_path, &contributor_clone_path_text],
    );
    run_git_command(
        &contributor_clone_path,
        &["config", "user.name", "Contributor User"],
    );
    run_git_command(
        &contributor_clone_path,
        &["config", "user.email", "contributor@example.com"],
    );
    run_git_command(
        &contributor_clone_path,
        &["checkout", "-B", "main", "origin/main"],
    );
    fs::write(contributor_clone_path.join("remote.txt"), "remote change")
        .expect("failed to write remote file");
    run_git_command(&contributor_clone_path, &["add", "remote.txt"]);
    run_git_command(&contributor_clone_path, &["commit", "-m", "Remote change"]);
    run_git_command(&contributor_clone_path, &["push", "origin", "main"]);
    run_git_command(temp_dir.path(), &["checkout", "-b", "wt/1234abcd"]);
    fs::write(temp_dir.path().join("session.txt"), "session change\n")
        .expect("failed to write session file");
    run_git_command(temp_dir.path(), &["add", "session.txt"]);
    run_git_command(temp_dir.path(), &["commit", "-m", "Session change"]);
    run_git_command(temp_dir.path(), &["push", "-u", "origin", "wt/1234abcd"]);
    fs::write(
        temp_dir.path().join("session.txt"),
        "session change\nmore local\n",
    )
    .expect("failed to extend session file");
    run_git_command(temp_dir.path(), &["add", "session.txt"]);
    run_git_command(temp_dir.path(), &["commit", "-m", "More session work"]);
    run_git_command(temp_dir.path(), &["fetch"]);

    // Act
    let branch_tracking_statuses = branch_tracking_statuses(temp_dir.path().to_path_buf())
        .await
        .expect("failed to read branch tracking statuses");

    // Assert
    assert_eq!(
        branch_tracking_statuses.get("main"),
        Some(&BranchTrackingStatus {
            commit_hash: git_command_stdout(temp_dir.path(), &["rev-parse", "main"]),
            upstream_status: Some((0, 1)),
        })
    );
    assert_eq!(
        branch_tracking_statuses.get("wt/1234abcd"),
        Some(&BranchTrackingStatus {
            commit_hash: git_command_stdout(temp_dir.path(), &["rev-parse", "wt/1234abcd"]),
            upstream_status: Some((1, 0)),
        })
    );
}

#[tokio::test]
/// Verifies that amending a session commit whose staged result is identical
/// to the base branch (i.e., all changes were reverted) surfaces the
/// canonical "Nothing to commit" sentinel rather than triggering the assist
/// retry loop with the raw git "allow-empty" error.
async fn test_empty_amend_resets_session_commit_and_returns_no_changes() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    run_git_command(temp_dir.path(), &["checkout", "-b", "session-branch"]);
    fs::write(temp_dir.path().join("session.txt"), "session work\n")
        .expect("failed to write session file");
    run_git_command(temp_dir.path(), &["add", "session.txt"]);
    run_git_command(temp_dir.path(), &["commit", "-m", "Session commit"]);
    fs::remove_file(temp_dir.path().join("session.txt")).expect("failed to remove session file");

    // Act - the worktree is dirty (session.txt removed) but amending HEAD
    // would produce a tree identical to the base branch, making the amend
    // result an empty commit.
    let result = commit_all_preserving_single_commit(
        temp_dir.path().to_path_buf(),
        "main".to_string(),
        "Session commit".to_string(),
        SingleCommitMessageStrategy::Replace,
        HostHooks::shared(),
    )
    .await;

    // Assert
    let error = result.expect_err("amend-would-be-empty should fail");
    let commit_count = git_command_stdout(temp_dir.path(), &["rev-list", "--count", "HEAD"]);
    let head_message = git_command_stdout(temp_dir.path(), &["log", "-1", "--pretty=%B"]);
    let status = git_command_stdout(temp_dir.path(), &["status", "--porcelain"]);

    assert!(
        error.to_string().contains("Nothing to commit"),
        "expected 'Nothing to commit' sentinel but got: {error}"
    );
    assert_eq!(commit_count, "1");
    assert_eq!(head_message, "Initial commit");
    assert_eq!(status, "");
}

/// A checkout on `main` with a bare `origin` and a bare `second`, both
/// reached by absolute paths; returns the checkout, the remotes' parent
/// directory, and the checkout's common Git directory.
fn checkout_with_two_remotes() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let directory = tempdir().expect("directory");
    let local = directory.path().join("local");
    fs::create_dir(&local).expect("local");
    setup_test_git_repo(&local);
    for name in ["origin", "second"] {
        run_git_command(
            directory.path(),
            &["init", "-q", "--bare", &format!("{name}.git")],
        );
        let address = directory.path().join(format!("{name}.git"));
        run_git_command(&local, &["remote", "add", name, &address.to_string_lossy()]);
    }
    let git_dir = fs::canonicalize(local.join(".git")).expect("Git directory");

    (directory, local, git_dir)
}

/// What `branch` holds in the bare remote `name`, empty when it is absent.
fn remote_head(directory: &Path, name: &str, branch: &str) -> String {
    let output = git_command_output(
        &directory.join(format!("{name}.git")),
        &["rev-parse", "--verify", "--quiet", branch],
    );

    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// The absolute address of the bare remote `name` under `directory`.
fn address(directory: &Path, name: &str) -> String {
    directory
        .join(format!("{name}.git"))
        .to_string_lossy()
        .into_owned()
}

/// Commits `file` in a clone of the bare remote `name` and pushes it to its
/// `main`, returning the pushed commit.
fn commit_on_remote(directory: &Path, name: &str, file: &str) -> String {
    let clone = directory.join(format!("{name}-clone"));
    run_git_command(
        directory,
        &[
            "clone",
            "-q",
            "--branch",
            "main",
            &address(directory, name),
            &clone.to_string_lossy(),
        ],
    );
    run_git_command(&clone, &["config", "user.name", "Contributor"]);
    run_git_command(&clone, &["config", "user.email", "contributor@example.com"]);
    fs::write(clone.join(file), "remote\n").expect("remote file");
    run_git_command(&clone, &["add", file]);
    run_git_command(&clone, &["commit", "-q", "-m", "Remote change"]);
    run_git_command(&clone, &["push", "-q", "origin", "HEAD:main"]);

    git_command_stdout(&clone, &["rev-parse", "HEAD"])
}

#[tokio::test]
async fn a_push_goes_only_to_the_addresses_the_host_passes() {
    // Arrange: everything the configuration says points the push at
    // `second`.
    let (directory, local, _) = checkout_with_two_remotes();
    let head = git_command_stdout(&local, &["rev-parse", "HEAD"]);
    let second = address(directory.path(), "second");
    run_git_command(&local, &["config", "remote.origin.pushurl", &second]);
    run_git_command(&local, &["config", "remote.pushDefault", "second"]);
    run_git_command(&local, &["config", "branch.main.pushRemote", "second"]);

    // Act
    let upstream =
        push_current_branch(local.clone(), vec![address(directory.path(), "origin")]).await;

    // Assert
    assert_eq!(upstream.expect("push"), "origin/main");
    assert_eq!(remote_head(directory.path(), "origin", "main"), head);
    assert_eq!(remote_head(directory.path(), "second", "main"), "");
    assert_eq!(
        git_command_stdout(&local, &["rev-parse", "refs/remotes/origin/main"]),
        head
    );
}

#[tokio::test]
async fn a_branch_tracking_another_name_is_never_pushed_to_that_name() {
    // Arrange: `feature` was started from `origin/main`.
    let (directory, local, _) = checkout_with_two_remotes();
    run_git_command(&local, &["push", "-q", "origin", "main"]);
    run_git_command(&local, &["checkout", "-q", "-b", "feature", "origin/main"]);
    fs::write(local.join("feature.txt"), "feature\n").expect("file");
    run_git_command(&local, &["add", "feature.txt"]);
    run_git_command(&local, &["commit", "-q", "-m", "Feature"]);
    let main = remote_head(directory.path(), "origin", "main");

    // Act
    let result = push_current_branch(local, vec![address(directory.path(), "origin")]).await;

    // Assert
    let error = result.expect_err("refused").to_string();
    assert!(error.contains("a branch of another name"));
    assert_eq!(remote_head(directory.path(), "origin", "main"), main);
    assert_eq!(remote_head(directory.path(), "origin", "feature"), "");
}

#[tokio::test]
async fn a_relative_push_address_sends_nothing() {
    // Arrange
    let directory = tempdir().expect("directory");
    let local = directory.path().join("local");
    fs::create_dir(&local).expect("local");
    setup_test_git_repo(&local);
    run_git_command(directory.path(), &["init", "-q", "--bare", "remote.git"]);

    // Act
    let result = push_current_branch(local, vec!["../remote.git".to_string()]).await;

    // Assert
    assert!(
        result
            .expect_err("refused")
            .to_string()
            .contains("sent nothing")
    );
    assert_eq!(remote_head(directory.path(), "remote", "main"), "");
}

#[tokio::test]
async fn a_remote_branch_is_looked_up_where_the_remote_fetches_from() {
    // Arrange: `origin` fetches from a repository holding `main` and pushes
    // to a fork that does not.
    let (directory, local, git_dir) = checkout_with_two_remotes();
    run_git_command(&local, &["push", "-q", "origin", "main"]);
    let fork = directory.path().join("second.git");
    run_git_command(
        &local,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            &fork.to_string_lossy(),
        ],
    );

    // Act
    let recorded = crate::remote::origin_addresses(local)
        .await
        .expect("addresses")
        .expect("origin");
    let exists =
        remote_branch_exists(git_dir, recorded.fetch_url.clone(), "main".to_string()).await;

    // Assert
    assert!(exists.expect("lookup"));
    assert_eq!(
        recorded.push_urls,
        vec![fork.to_string_lossy().into_owned()]
    );
}

#[tokio::test]
async fn a_push_of_a_branch_tracking_another_remote_leaves_its_upstream_alone() {
    // Arrange: `feature` tracks `main` on `second`.
    let (directory, local, _) = checkout_with_two_remotes();
    run_git_command(&local, &["push", "-q", "second", "main"]);
    run_git_command(&local, &["checkout", "-q", "-b", "feature", "second/main"]);
    fs::write(local.join("feature.txt"), "feature\n").expect("file");
    run_git_command(&local, &["add", "feature.txt"]);
    run_git_command(&local, &["commit", "-q", "-m", "Feature"]);

    // Act
    let upstream =
        push_current_branch(local.clone(), vec![address(directory.path(), "origin")]).await;

    // Assert
    assert_eq!(upstream.expect("push"), "origin/feature");
    assert_eq!(
        remote_head(directory.path(), "origin", "feature"),
        git_command_stdout(&local, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        git_command_stdout(&local, &["config", "branch.feature.remote"]),
        "second"
    );
    assert_eq!(
        git_command_stdout(&local, &["config", "branch.feature.merge"]),
        "refs/heads/main"
    );
}

#[tokio::test]
async fn a_push_address_with_a_control_character_sends_nothing() {
    // Arrange
    let (directory, local, _) = checkout_with_two_remotes();
    let address = format!("{}\tx", address(directory.path(), "origin"));

    // Act
    let result = push_current_branch(local, vec![address]).await;

    // Assert
    let error = result.expect_err("refused").to_string();
    assert!(error.contains("sent nothing"));
    assert_eq!(remote_head(directory.path(), "origin", "main"), "");
}

#[tokio::test]
async fn a_pull_rebases_onto_the_address_the_host_passes_whatever_the_configuration_names() {
    // Arrange: `origin` moved ahead; the configuration names `second`,
    // which holds a commit of its own.
    let (directory, local, _) = checkout_with_two_remotes();
    run_git_command(&local, &["push", "-q", "origin", "main"]);
    run_git_command(&local, &["push", "-q", "second", "main"]);
    run_git_command(
        &local,
        &["branch", "-q", "--set-upstream-to", "origin/main"],
    );
    let origin_tip = commit_on_remote(directory.path(), "origin", "origin.txt");
    let second_tip = commit_on_remote(directory.path(), "second", "second.txt");
    run_git_command(
        &local,
        &[
            "config",
            "remote.origin.url",
            &address(directory.path(), "second"),
        ],
    );

    // Act
    let result = pull_rebase(local.clone(), address(directory.path(), "origin")).await;

    // Assert
    assert!(matches!(result, Ok(PullRebaseResult::Completed)));
    assert_eq!(
        git_command_stdout(&local, &["rev-parse", "HEAD"]),
        origin_tip
    );
    assert_eq!(
        git_command_stdout(&local, &["rev-parse", "refs/remotes/origin/main"]),
        origin_tip
    );
    assert!(
        !git_command_output(
            &local,
            &["merge-base", "--is-ancestor", &second_tip, "HEAD"]
        )
        .status
        .success()
    );
}

#[tokio::test]
async fn a_pull_of_a_branch_the_remote_lacks_is_an_error() {
    // Arrange: `origin` holds no branch at all.
    let (directory, local, _) = checkout_with_two_remotes();

    // Act
    let result = pull_rebase(local, address(directory.path(), "origin")).await;

    // Assert
    assert!(
        result
            .expect_err("missing branch")
            .to_string()
            .contains("has no branch `main`")
    );
}

#[tokio::test]
async fn a_fetch_moves_only_the_tracking_branches_whose_tips_changed() {
    // Arrange: the configuration names `second`; `origin` gains a commit
    // on `main` and a new `topic` branch.
    let (directory, local, _) = checkout_with_two_remotes();
    let origin = address(directory.path(), "origin");
    run_git_command(&local, &["push", "-q", "origin", "main", "main:stale"]);
    run_git_command(
        &local,
        &[
            "config",
            "remote.origin.url",
            &address(directory.path(), "second"),
        ],
    );
    let held_stale = git_command_stdout(&local, &["rev-parse", "refs/remotes/origin/stale"]);
    let main_tip = commit_on_remote(directory.path(), "origin", "origin.txt");
    let clone = directory.path().join("origin-clone");
    run_git_command(&clone, &["push", "-q", "origin", "HEAD:refs/heads/topic"]);

    // Act
    let first = fetch_remote(local.clone(), origin.clone()).await;
    let second = fetch_remote(local.clone(), origin).await;

    // Assert
    assert!(first.is_ok() && second.is_ok());
    let tracking = |name: &str| {
        git_command_stdout(
            &local,
            &["rev-parse", &format!("refs/remotes/origin/{name}")],
        )
    };
    assert_eq!(tracking("main"), main_tip);
    assert_eq!(tracking("topic"), main_tip);
    assert_eq!(tracking("stale"), held_stale);
    assert!(
        git_command_output(&local, &["cat-file", "-e", &main_tip])
            .status
            .success()
    );
}

#[tokio::test]
async fn a_tracking_ref_a_fetch_cannot_move_leaves_the_others_moving() {
    // Arrange: `origin/topic` exists locally, so `origin/topic/next` cannot
    // be written; `origin` also advertises a branch named `HEAD`.
    let (directory, local, _) = checkout_with_two_remotes();
    run_git_command(&local, &["push", "-q", "origin", "main"]);
    run_git_command(&local, &["update-ref", "refs/remotes/origin/topic", "HEAD"]);
    run_git_command(
        &local,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    let main_tip = commit_on_remote(directory.path(), "origin", "origin.txt");
    let clone = directory.path().join("origin-clone");
    run_git_command(
        &clone,
        &["push", "-q", "origin", "HEAD:refs/heads/topic/next"],
    );
    run_git_command(
        &directory.path().join("origin.git"),
        &["update-ref", "refs/heads/HEAD", &main_tip],
    );

    // Act
    let result = fetch_remote(local.clone(), address(directory.path(), "origin")).await;

    // Assert
    assert!(
        result
            .expect_err("conflicting ref")
            .to_string()
            .contains("could not move the remote-tracking branch")
    );
    assert_eq!(
        git_command_stdout(&local, &["rev-parse", "refs/remotes/origin/main"]),
        main_tip
    );
    assert_eq!(
        git_command_stdout(&local, &["symbolic-ref", "refs/remotes/origin/HEAD"]),
        "refs/remotes/origin/main"
    );
}

#[tokio::test]
async fn a_fetch_that_cannot_reach_or_receive_is_an_error_naming_the_address() {
    // Arrange: `gone` holds no repository; `origin` advertises a branch
    // whose commit it does not have.
    let (directory, local, _) = checkout_with_two_remotes();
    let gone = address(directory.path(), "gone");
    let lacking = address(directory.path(), "origin");
    fs::write(
        directory.path().join("origin.git/refs/heads/main"),
        format!("{}\n", "1".repeat(40)),
    )
    .expect("ref");

    // Act
    let unreachable = fetch_remote(local.clone(), gone).await;
    let unreceivable = fetch_remote(local.clone(), lacking).await;
    let relative = fetch_remote(local, "origin.git".to_string()).await;

    // Assert
    let message = |result: Result<(), GitError>| result.expect_err("fails").to_string();
    assert!(message(unreachable).contains("Git could not reach"));
    assert!(message(unreceivable).contains("Git could not reach"));
    assert!(message(relative).contains("sent nothing"));
}

#[tokio::test]
async fn a_tracking_ref_a_fetch_cannot_move_is_an_error() {
    // Arrange: the fetched commit is not in the repository, so Git
    // refuses to point the ref at it.
    let (_directory, local, _) = checkout_with_two_remotes();
    run_git_command(&local, &["push", "-q", "origin", "main"]);
    let missing = "2".repeat(40);
    let tracking = TrackingRef {
        branch: "main".to_string(),
        held: Some(git_command_stdout(
            &local,
            &["rev-parse", "refs/remotes/origin/main"],
        )),
        remote: "origin".to_string(),
    };

    // Act
    let result = tracking.advance(&local, &missing).await;

    // Assert
    assert!(
        result
            .expect_err("refused")
            .to_string()
            .contains("could not move the remote-tracking branch")
    );
}

#[tokio::test]
async fn fetching_a_tracking_branch_moves_its_ref_to_the_remote_tip() {
    // Arrange
    let (directory, local, git_dir) = checkout_with_two_remotes();
    run_git_command(&local, &["push", "-q", "origin", "main"]);
    let tip = commit_on_remote(directory.path(), "origin", "origin.txt");
    let origin = address(directory.path(), "origin");

    // Act
    let fetched = fetch_tracking_branch(
        local.clone(),
        git_dir.clone(),
        origin.clone(),
        "main".to_string(),
    )
    .await;
    let missing = fetch_tracking_branch(local.clone(), git_dir, origin, "absent".to_string()).await;

    // Assert
    assert_eq!(fetched.expect("fetched"), Some(tip.clone()));
    assert_eq!(
        git_command_stdout(&local, &["rev-parse", "refs/remotes/origin/main"]),
        tip
    );
    assert_eq!(missing.expect("lookup"), None);
}

#[tokio::test]
async fn a_review_fetch_that_cannot_reach_or_receive_is_an_error_naming_the_address() {
    // Arrange: `gone` is a folder that holds no repository; `lacking`
    // advertises two branches whose commits it does not have.
    let (directory, _local, git_dir) = checkout_with_two_remotes();
    let gone = directory.path().join("gone.git");
    let lacking = directory.path().join("origin.git");
    for (branch, hash) in [("release", "1"), ("review", "2")] {
        fs::write(
            lacking.join(format!("refs/heads/{branch}")),
            format!("{}\n", hash.repeat(40)),
        )
        .expect("ref");
    }
    let fetch = |url: &Path| {
        fetch_remote_branch_commits(
            git_dir.clone(),
            url.to_string_lossy().into_owned(),
            ("release".to_string(), "review".to_string()),
        )
    };

    // Act
    let unreachable = fetch(&gone).await;
    let unreceivable = fetch(&lacking).await;

    // Assert
    let message =
        |result: Result<(String, String), GitError>| result.expect_err("fails").to_string();
    assert!(message(unreachable).contains("Git could not reach"));
    assert!(message(unreceivable).contains("Git could not reach"));
}
