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
    BranchTrackingStatus, PullRebaseResult, SingleCommitMessageStrategy, advertised_commit,
    branch_tracking_statuses, commit_all_preserving_single_commit, current_branch_name,
    current_branch_remote_name, current_upstream_reference, fetch_remote_branch_commits,
    get_ref_ahead_behind, parse_ahead_behind_counts, parse_branch_tracking_statuses,
    parse_current_branch_remote_output, primary_upstream_reference, pull_rebase,
    pull_rebase_with_runner, push_current_branch, remote_branch_exists,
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
    command_runner
        .expect_run()
        .with(function(|command: &AsyncGitCommand| {
            command.arguments == ["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]
        }))
        .times(1)
        .in_sequence(&mut sequence)
        .return_once(|_| Box::pin(async { Ok(async_git_output(0, "origin/main\n", Vec::new())) }));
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
                command.arguments == ["pull", "--rebase", "origin", "main"]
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
    let result = pull_rebase_with_runner(repo_path, &command_runner, Duration::ZERO).await;

    // Assert
    assert!(matches!(result, Ok(PullRebaseResult::Completed)));
}

#[tokio::test]
async fn pull_rebase_preserves_non_conflict_command_failure() {
    // Arrange
    let repo_path = PathBuf::from("test-repo");
    let mut command_runner = MockAsyncGitCommandRunner::new();
    let mut sequence = Sequence::new();
    command_runner
        .expect_run()
        .with(function(|command: &AsyncGitCommand| {
            command.arguments == ["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]
        }))
        .times(1)
        .in_sequence(&mut sequence)
        .return_once(|_| Box::pin(async { Ok(async_git_output(0, "origin/main\n", Vec::new())) }));
    command_runner
        .expect_run()
        .with(function(|command: &AsyncGitCommand| {
            command.arguments == ["pull", "--rebase", "origin", "main"]
        }))
        .times(1)
        .in_sequence(&mut sequence)
        .return_once(|_| {
            Box::pin(async { Ok(async_git_output(128, Vec::new(), "fatal: transport failed")) })
        });

    // Act
    let error = pull_rebase_with_runner(repo_path, &command_runner, Duration::ZERO)
        .await
        .expect_err("non-conflict pull failure should remain an error");

    // Assert
    assert!(matches!(
        error,
        GitError::CommandFailed { command, stderr }
            if command == "git pull --rebase" && stderr == "fatal: transport failed"
    ));
}

#[tokio::test]
async fn pull_rebase_rejects_local_upstream_without_configured_remote() {
    // Arrange
    let repo_path = PathBuf::from("test-repo");
    let mut command_runner = MockAsyncGitCommandRunner::new();
    let mut sequence = Sequence::new();
    let expectations = [
        (
            vec!["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
            async_git_output(0, "main\n", Vec::new()),
        ),
        (
            vec!["rev-parse", "--abbrev-ref", "HEAD"],
            async_git_output(0, "main\n", Vec::new()),
        ),
        (
            vec!["config", "--get", "branch.main.remote"],
            async_git_output(1, Vec::new(), Vec::new()),
        ),
    ];
    for (arguments, output) in expectations {
        let arguments = arguments
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        command_runner
            .expect_run()
            .with(function(move |command: &AsyncGitCommand| {
                command.arguments == arguments
            }))
            .times(1)
            .in_sequence(&mut sequence)
            .return_once(move |_| Box::pin(async move { Ok(output) }));
    }

    // Act
    let error = pull_rebase_with_runner(repo_path, &command_runner, Duration::ZERO)
        .await
        .expect_err("local upstream without a remote should fail");

    // Assert
    assert!(matches!(
        error,
        GitError::OutputParse(message)
            if message == "Failed to resolve current branch remote: not configured"
    ));
}

#[tokio::test]
async fn pull_rebase_returns_last_index_lock_failure_after_retry_exhaustion() {
    // Arrange
    let repo_path = PathBuf::from("test-repo");
    let mut command_runner = MockAsyncGitCommandRunner::new();
    let mut sequence = Sequence::new();
    command_runner
        .expect_run()
        .with(function(|command: &AsyncGitCommand| {
            command.arguments == ["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]
        }))
        .times(1)
        .in_sequence(&mut sequence)
        .return_once(|_| Box::pin(async { Ok(async_git_output(0, "origin/main\n", Vec::new())) }));
    command_runner
        .expect_run()
        .with(function(|command: &AsyncGitCommand| {
            command.arguments == ["pull", "--rebase", "origin", "main"]
        }))
        .times(GIT_INDEX_LOCK_RETRY_ATTEMPTS)
        .in_sequence(&mut sequence)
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
    let error = pull_rebase_with_runner(repo_path, &command_runner, Duration::ZERO)
        .await
        .expect_err("exhausted index-lock retries should return the last failure");

    // Assert
    assert!(matches!(
        error,
        GitError::CommandFailed { command, stderr }
            if command == "git pull --rebase" && stderr.contains("index.lock")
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
async fn push_without_upstream_reuses_configured_remote() {
    // Arrange: the branch names its remote, but no upstream branch.
    let temp_dir = tempdir().expect("failed to create temp dir");
    let remote_dir = tempdir().expect("failed to create remote temp dir");
    setup_test_git_repo(temp_dir.path());
    run_git_command(remote_dir.path(), &["init", "--bare"]);
    let remote_path = remote_dir.path().to_string_lossy().to_string();
    run_git_command(
        temp_dir.path(),
        &["remote", "add", "review-remote", &remote_path],
    );
    run_git_command(
        temp_dir.path(),
        &["config", "branch.main.remote", "review-remote"],
    );

    // Act
    let upstream_reference = push_current_branch(temp_dir.path().to_path_buf())
        .await
        .expect("configured remote push should succeed");

    // Assert
    assert_eq!(upstream_reference, "review-remote/main");
    assert_eq!(
        git_command_stdout(remote_dir.path(), &["rev-parse", "main"]),
        git_command_stdout(temp_dir.path(), &["rev-parse", "HEAD"])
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
    let result = pull_rebase(temp_dir.path().to_path_buf()).await;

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
    let result = push_current_branch(temp_dir.path().to_path_buf()).await;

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
    push_current_branch(temp_dir.path().to_path_buf())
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
    let result = push_current_branch(temp_dir.path().to_path_buf()).await;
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

#[tokio::test]
async fn a_push_goes_to_the_push_remote_then_the_push_default_then_the_upstream_remote() {
    // Arrange
    let (directory, local, _) = checkout_with_two_remotes();
    let head = git_command_stdout(&local, &["rev-parse", "HEAD"]);

    // Act: nothing configured, then a default, then the branch's own.
    let to_origin = push_current_branch(local.clone()).await;
    run_git_command(&local, &["config", "remote.pushDefault", "second"]);
    run_git_command(&local, &["config", "branch.main.remote", "origin"]);
    run_git_command(&local, &["branch", "-f", "other", "HEAD"]);
    run_git_command(&local, &["checkout", "-q", "other"]);
    let to_default = push_current_branch(local.clone()).await;
    run_git_command(&local, &["config", "branch.other.pushRemote", "origin"]);
    let to_push_remote = push_current_branch(local.clone()).await;

    // Assert
    assert_eq!(to_origin.expect("origin"), "origin/main");
    assert_eq!(remote_head(directory.path(), "origin", "main"), head);
    assert_eq!(to_default.expect("default"), "second/other");
    assert_eq!(remote_head(directory.path(), "second", "other"), head);
    assert_eq!(to_push_remote.expect("push remote"), "second/other");
    assert_eq!(remote_head(directory.path(), "origin", "other"), head);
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
    let result = push_current_branch(local).await;

    // Assert
    let error = result.expect_err("refused").to_string();
    assert!(error.contains("a branch of another name"), "{error}");
    assert_eq!(remote_head(directory.path(), "origin", "main"), main);
    assert_eq!(remote_head(directory.path(), "origin", "feature"), "");
}

#[tokio::test]
async fn a_remote_at_a_relative_path_is_reached_from_the_checkout_root() {
    // Arrange
    let directory = tempdir().expect("directory");
    let local = directory.path().join("local");
    fs::create_dir(&local).expect("local");
    setup_test_git_repo(&local);
    run_git_command(directory.path(), &["init", "-q", "--bare", "remote.git"]);
    run_git_command(&local, &["remote", "add", "origin", "../remote.git"]);

    // Act
    let upstream = push_current_branch(local.clone()).await;

    // Assert
    assert_eq!(upstream.expect("relative remote"), "origin/main");
    assert_eq!(
        remote_head(directory.path(), "remote", "main"),
        git_command_stdout(&local, &["rev-parse", "HEAD"])
    );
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
async fn a_push_to_a_fork_leaves_the_branch_tracking_its_own_upstream() {
    // Arrange: `feature` tracks `origin/main` and pushes to `second`.
    let (directory, local, _) = checkout_with_two_remotes();
    run_git_command(&local, &["push", "-q", "origin", "main"]);
    run_git_command(&local, &["checkout", "-q", "-b", "feature", "origin/main"]);
    run_git_command(&local, &["config", "branch.feature.pushRemote", "second"]);
    fs::write(local.join("feature.txt"), "feature\n").expect("file");
    run_git_command(&local, &["add", "feature.txt"]);
    run_git_command(&local, &["commit", "-q", "-m", "Feature"]);

    // Act
    let upstream = push_current_branch(local.clone()).await;

    // Assert
    assert_eq!(upstream.expect("fork push"), "origin/main");
    assert_eq!(
        remote_head(directory.path(), "second", "feature"),
        git_command_stdout(&local, &["rev-parse", "HEAD"])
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
    let address = format!(
        "{}\tx",
        directory.path().join("origin.git").to_string_lossy()
    );
    run_git_command(&local, &["config", "remote.origin.pushurl", &address]);

    // Act
    let result = push_current_branch(local).await;

    // Assert
    let error = result.expect_err("refused").to_string();
    assert!(error.contains("not an HTTPS or SSH address"), "{error}");
    assert_eq!(remote_head(directory.path(), "origin", "main"), "");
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
