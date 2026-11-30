//! Real Git against a local bare remote: a session's push names what it
//! expects the remote branch to hold, so a commit someone else pushed is
//! never overwritten, not even after a background fetch.

use std::path::{Path, PathBuf};
use std::process::Command;

use mockall::predicate::function;
use tempfile::{TempDir, tempdir};

use super::support::async_git_output;
use crate::error::GitError;
use crate::repo::{AsyncGitCommand, MockAsyncGitCommandRunner};
use crate::sync::{
    BranchPushOutcome, SessionBranchPush, SessionPushExpectation, push_session_branch,
    push_session_branch_with_runner,
};

/// Branch the session publishes.
const BRANCH: &str = "wt/session1";

/// A session checkout on `main` with a bare `origin` holding `main`, and a
/// second clone, `other`, that pushes as someone else would.
struct Remote {
    local: PathBuf,
    other: PathBuf,
    directory: TempDir,
}

impl Remote {
    fn new() -> Self {
        Self::with_reflogs(true)
    }

    /// A remote whose session checkout keeps a branch reflog, or never
    /// writes one when `reflogs` is false.
    fn with_reflogs(reflogs: bool) -> Self {
        let directory = tempdir().expect("directory");
        let origin = directory.path().join("origin.git");
        let local = directory.path().join("local");
        let other = directory.path().join("other");
        std::fs::create_dir_all(&local).expect("local");
        git(directory.path(), &["init", "-q", "--bare", "origin.git"]);
        git(&local, &["init", "-q", "-b", "main"]);
        if !reflogs {
            git(&local, &["config", "core.logAllRefUpdates", "false"]);
        }
        configure(&local);
        commit(&local, "base");
        git(&local, &["remote", "add", "origin", path(&origin)]);
        git(&local, &["push", "-q", "origin", "main"]);
        git(directory.path(), &["clone", "-q", path(&origin), "other"]);
        configure(&other);

        Self {
            local,
            other,
            directory,
        }
    }

    fn commit(&self, message: &str) -> String {
        commit(&self.local, message)
    }

    /// Amends the session's last commit, as a continued turn does.
    fn amend(&self) -> String {
        git(
            &self.local,
            &["commit", "-q", "--amend", "--allow-empty", "-m", "amended"],
        );

        output(&self.local, &["rev-parse", "HEAD"])
    }

    /// Pushes a commit of `other` onto the session's branch, or creates it
    /// from `main` when the session never pushed it, and returns it.
    fn push_from_other(&self) -> String {
        git(&self.other, &["fetch", "-q", "origin"]);
        let start = if output(&self.other, &["ls-remote", "origin", BRANCH]).is_empty() {
            "origin/main".to_string()
        } else {
            format!("origin/{BRANCH}")
        };
        git(&self.other, &["switch", "-q", "-C", "theirs", &start]);
        let theirs = commit(&self.other, "theirs");
        git(
            &self.other,
            &["push", "-q", "origin", &format!("HEAD:refs/heads/{BRANCH}")],
        );

        theirs
    }

    fn remote_head(&self) -> String {
        output(
            &self.local,
            &["ls-remote", "origin", &format!("refs/heads/{BRANCH}")],
        )
        .split('\t')
        .next()
        .unwrap_or_default()
        .to_string()
    }

    async fn push(&self, expectation: SessionPushExpectation) -> SessionBranchPush {
        push_session_branch(self.local.clone(), BRANCH.to_string(), expectation)
            .await
            .expect("push runs")
    }
}

/// What a successful push that `updated` the branch to `commit` reports.
fn pushed(updated: bool, commit: &str) -> SessionBranchPush {
    SessionBranchPush::Pushed {
        outcome: BranchPushOutcome {
            updated,
            upstream_reference: format!("origin/{BRANCH}"),
        },
        commit: commit.to_string(),
    }
}

fn path(path: &Path) -> &str {
    path.to_str().expect("UTF-8 path")
}

fn configure(repo: &Path) {
    git(repo, &["config", "user.name", "Test"]);
    git(repo, &["config", "user.email", "test@example.com"]);
}

fn commit(repo: &Path, message: &str) -> String {
    git(repo, &["commit", "-q", "--allow-empty", "-m", message]);

    output(repo, &["rev-parse", "HEAD"])
}

fn git(repo: &Path, arguments: &[&str]) {
    let status = Command::new("git")
        .args(arguments)
        .current_dir(repo)
        .output()
        .expect("git runs");
    assert!(
        status.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&status.stderr)
    );
}

fn output(repo: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(repo)
        .output()
        .expect("git runs");

    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[tokio::test]
async fn a_commit_someone_else_pushed_survives_a_background_fetch() {
    // Arrange: the session published, someone else pushed onto its branch,
    // and a fetch moved the local tracking ref to their commit.
    let remote = Remote::new();
    let first = remote.commit("ours");
    remote.push(SessionPushExpectation::Absent).await;
    let theirs = remote.push_from_other();
    git(&remote.local, &["fetch", "-q", "origin"]);
    let tracking = output(&remote.local, &["rev-parse", &format!("origin/{BRANCH}")]);
    remote.amend();

    // Act
    let outcome = remote.push(SessionPushExpectation::Commit(first)).await;

    // Assert
    assert_eq!(tracking, theirs, "a bare lease would have compared this");
    assert_eq!(
        outcome,
        SessionBranchPush::Moved {
            remote_head: Some(theirs.clone())
        }
    );
    assert_eq!(remote.remote_head(), theirs, "their commit stays");
}

#[tokio::test]
async fn the_session_replaces_its_own_last_push_after_amending() {
    // Arrange
    let remote = Remote::new();
    let first = remote.commit("ours");
    remote.push(SessionPushExpectation::Absent).await;
    let amended = remote.amend();

    // Act
    let after_amend = remote.push(SessionPushExpectation::Commit(first)).await;

    // Assert
    assert_eq!(after_amend, pushed(true, &amended));
    assert_eq!(remote.remote_head(), amended);
}

#[tokio::test]
async fn the_session_replaces_its_own_last_push_after_rebasing() {
    // Arrange: `main` moved and the session rebased onto it.
    let remote = Remote::new();
    let first = remote.commit("ours");
    remote.push(SessionPushExpectation::Absent).await;
    git(&remote.other, &["fetch", "-q", "origin"]);
    git(
        &remote.other,
        &["switch", "-q", "-C", "main", "origin/main"],
    );
    commit(&remote.other, "main moved");
    git(&remote.other, &["push", "-q", "origin", "main"]);
    git(&remote.local, &["fetch", "-q", "origin"]);
    git(&remote.local, &["rebase", "-q", "origin/main"]);
    let rebased = output(&remote.local, &["rev-parse", "HEAD"]);

    // Act
    let after_rebase = remote.push(SessionPushExpectation::Commit(first)).await;

    // Assert
    assert_eq!(after_rebase, pushed(true, &rebased));
    assert_eq!(remote.remote_head(), rebased);
}

#[tokio::test]
async fn a_first_push_onto_an_existing_branch_is_refused() {
    // Arrange: someone else created the branch first.
    let remote = Remote::new();
    remote.commit("ours");
    let theirs = remote.push_from_other();

    // Act
    let outcome = remote.push(SessionPushExpectation::Absent).await;

    // Assert
    assert_eq!(
        outcome,
        SessionBranchPush::Moved {
            remote_head: Some(theirs.clone())
        }
    );
    assert_eq!(remote.remote_head(), theirs);
}

/// A session that pushed `ours` before it kept records, then committed on
/// top of it; returns the remote and the new commit.
fn extended_after_an_unrecorded_push() -> (Remote, String) {
    let remote = Remote::new();
    remote.commit("ours");
    git(
        &remote.local,
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{BRANCH}")],
    );
    let ahead = remote.commit("ours again");

    (remote, ahead)
}

#[tokio::test]
async fn a_session_without_a_record_fast_forwards_its_branch() {
    // Arrange
    let (remote, ahead) = extended_after_an_unrecorded_push();

    // Act
    let fast_forward = remote.push(SessionPushExpectation::Unknown).await;

    // Assert
    assert_eq!(fast_forward, pushed(true, &ahead));
    assert_eq!(remote.remote_head(), ahead);
}

#[tokio::test]
async fn a_session_without_a_record_reports_a_branch_already_holding_its_head() {
    // Arrange
    let (remote, ahead) = extended_after_an_unrecorded_push();
    git(
        &remote.local,
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{BRANCH}")],
    );

    // Act
    let already_there = remote.push(SessionPushExpectation::Unknown).await;

    // Assert
    assert_eq!(already_there, pushed(false, &ahead));
}

#[tokio::test]
async fn a_session_without_a_record_leaves_someone_elses_commit_in_place() {
    // Arrange: someone else extended the branch, and the session amended.
    let (remote, _) = extended_after_an_unrecorded_push();
    let theirs = remote.push_from_other();
    remote.amend();

    // Act
    let diverged = remote.push(SessionPushExpectation::Unknown).await;

    // Assert
    assert_eq!(
        diverged,
        SessionBranchPush::Diverged {
            remote_head: Some(theirs.clone())
        }
    );
    assert_eq!(remote.remote_head(), theirs, "their commit stays");
}

#[tokio::test]
async fn a_session_without_a_record_creates_an_absent_branch() {
    // Arrange
    let remote = Remote::new();
    let ours = remote.commit("ours");

    // Act
    let outcome = remote.push(SessionPushExpectation::Unknown).await;

    // Assert
    assert_eq!(outcome, pushed(true, &ours));
    assert_eq!(remote.remote_head(), ours);
    assert_eq!(
        output(&remote.local, &["rev-parse", "--abbrev-ref", "@{u}"]),
        format!("origin/{BRANCH}"),
        "the push sets the upstream"
    );
}

#[tokio::test]
async fn a_branch_deleted_since_the_last_push_is_reported_missing() {
    // Arrange
    let remote = Remote::new();
    let first = remote.commit("ours");
    remote.push(SessionPushExpectation::Absent).await;
    git(
        &remote.other,
        &["push", "-q", "origin", &format!(":{BRANCH}")],
    );

    // Act
    let outcome = remote.push(SessionPushExpectation::Commit(first)).await;

    // Assert
    assert_eq!(outcome, SessionBranchPush::Moved { remote_head: None });
    assert_eq!(remote.remote_head(), "", "nothing recreated it");
}

#[tokio::test]
async fn a_push_that_fails_otherwise_is_an_error_naming_git_push() {
    // Arrange: a remote that rejects the update for another reason.
    let outputs = [
        (
            1,
            "!\tHEAD:refs/heads/wt/session1\t[remote rejected] (hook declined)\n",
        ),
        (
            1,
            "!\tHEAD:refs/heads/wt/session1\t[rejected] (non-fast-forward)\n",
        ),
        (0, "unexpected output"),
    ];

    for (exit_code, stdout) in outputs {
        let mut runner = MockAsyncGitCommandRunner::new();
        let answers = [
            ("rev-parse", async_git_output(0, "main\n", "")),
            ("config", async_git_output(1, "", "")),
            (
                "rev-parse",
                async_git_output(0, format!("{}\n", "a".repeat(40)), ""),
            ),
            ("push", async_git_output(exit_code, stdout, "rejected")),
        ];
        let mut sequence = mockall::Sequence::new();
        for (command, answer) in answers {
            runner
                .expect_run()
                .with(function(move |run: &AsyncGitCommand| {
                    run.arguments.first().is_some_and(|first| first == command)
                }))
                .once()
                .in_sequence(&mut sequence)
                .return_once(move |_| Box::pin(async move { Ok(answer) }));
        }

        // Act: with an expectation, a non-fast-forward is no lease refusal.
        let pushed = push_session_branch_with_runner(
            PathBuf::from("repo"),
            BRANCH.to_string(),
            SessionPushExpectation::Commit("b".repeat(40)),
            &runner,
        )
        .await;

        // Assert
        assert!(
            matches!(&pushed, Err(GitError::CommandFailed { stderr, .. }) if stderr.contains("Git push failed")),
            "{stdout}: {pushed:?}"
        );
    }
}

#[tokio::test]
async fn a_head_git_cannot_name_stops_before_any_push() {
    // Arrange: `rev-parse` names no commit.
    let mut runner = MockAsyncGitCommandRunner::new();
    let answers = [
        ("rev-parse", async_git_output(0, "main\n", "")),
        ("config", async_git_output(1, "", "")),
        ("rev-parse", async_git_output(0, "\n", "")),
    ];
    let mut sequence = mockall::Sequence::new();
    for (command, answer) in answers {
        runner
            .expect_run()
            .with(function(move |run: &AsyncGitCommand| {
                run.arguments.first().is_some_and(|first| first == command)
            }))
            .once()
            .in_sequence(&mut sequence)
            .return_once(move |_| Box::pin(async move { Ok(answer) }));
    }

    // Act
    let pushed = push_session_branch_with_runner(
        PathBuf::from("repo"),
        BRANCH.to_string(),
        SessionPushExpectation::Absent,
        &runner,
    )
    .await;

    // Assert
    assert!(
        matches!(pushed, Err(GitError::OutputParse(_))),
        "{pushed:?}"
    );
}

/// A session that pushed its branch before it kept records, then rebased
/// it, with `forget` applied to its checkout; returns the remote and the
/// rebased commit.
fn rebased_after_an_unrecorded_push(forget: impl FnOnce(&Remote)) -> (Remote, String) {
    let remote = Remote::new();
    remote.commit("ours");
    git(
        &remote.local,
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{BRANCH}")],
    );
    let rebased = remote.amend();
    forget(&remote);

    (remote, rebased)
}

#[tokio::test]
async fn a_remote_head_the_local_branch_once_had_is_replaced_under_a_lease() {
    // Arrange
    let (remote, rebased) = rebased_after_an_unrecorded_push(|_| {});

    // Act
    let pushed_now = remote.push(SessionPushExpectation::Unknown).await;

    // Assert
    assert_eq!(pushed_now, pushed(true, &rebased));
    assert_eq!(remote.remote_head(), rebased);
}

#[tokio::test]
async fn an_expired_reflog_proves_nothing_and_nothing_is_replaced() {
    // Arrange
    let (remote, _) = rebased_after_an_unrecorded_push(|remote| {
        git(
            &remote.local,
            &["reflog", "expire", "--expire=now", "--all"],
        );
    });
    let before = remote.remote_head();

    // Act
    let pushed_now = remote.push(SessionPushExpectation::Unknown).await;

    // Assert
    assert_eq!(
        pushed_now,
        SessionBranchPush::Diverged {
            remote_head: Some(before.clone())
        }
    );
    assert_eq!(remote.remote_head(), before);
}

#[tokio::test]
async fn a_missing_reflog_proves_nothing_and_nothing_is_replaced() {
    // Arrange
    let remote = Remote::with_reflogs(false);
    remote.commit("ours");
    git(
        &remote.local,
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{BRANCH}")],
    );
    remote.amend();
    let before = remote.remote_head();

    // Act
    let pushed_now = remote.push(SessionPushExpectation::Unknown).await;

    // Assert
    assert_eq!(
        pushed_now,
        SessionBranchPush::Diverged {
            remote_head: Some(before.clone())
        }
    );
    assert_eq!(remote.remote_head(), before);
}

#[tokio::test]
async fn a_checkout_on_no_branch_has_no_reflog_and_pushes_without_force() {
    // Arrange: the remote branch exists and `HEAD` names no branch.
    let remote_head = "c".repeat(40);
    let listed = format!("{remote_head}\trefs/heads/{BRANCH}\n");
    let mut runner = MockAsyncGitCommandRunner::new();
    let answers = [
        ("rev-parse", async_git_output(0, "main\n", "")),
        ("config", async_git_output(1, "", "")),
        (
            "rev-parse",
            async_git_output(0, format!("{}\n", "a".repeat(40)), ""),
        ),
        (
            "remote",
            async_git_output(0, "https://example.com/r.git\n", ""),
        ),
        (
            "remote",
            async_git_output(0, "https://example.com/r.git\n", ""),
        ),
        ("ls-remote", async_git_output(0, listed.clone(), "")),
        ("symbolic-ref", async_git_output(1, "", "")),
        (
            "push",
            async_git_output(
                1,
                format!("!\tHEAD:refs/heads/{BRANCH}\t[rejected] (non-fast-forward)\n"),
                "",
            ),
        ),
        (
            "remote",
            async_git_output(0, "https://example.com/r.git\n", ""),
        ),
        (
            "remote",
            async_git_output(0, "https://example.com/r.git\n", ""),
        ),
        ("ls-remote", async_git_output(0, listed, "")),
    ];
    let mut sequence = mockall::Sequence::new();
    for (command, answer) in answers {
        runner
            .expect_run()
            .with(function(move |run: &AsyncGitCommand| {
                run.arguments.first().is_some_and(|first| first == command)
                    && !run
                        .arguments
                        .iter()
                        .any(|argument| argument.starts_with("--force-with-lease"))
            }))
            .once()
            .in_sequence(&mut sequence)
            .return_once(move |_| Box::pin(async move { Ok(answer) }));
    }

    // Act
    let pushed = push_session_branch_with_runner(
        PathBuf::from("repo"),
        BRANCH.to_string(),
        SessionPushExpectation::Unknown,
        &runner,
    )
    .await;

    // Assert
    assert_eq!(
        pushed.expect("push runs"),
        SessionBranchPush::Diverged {
            remote_head: Some(remote_head)
        }
    );
}

/// A remote whose `origin` fetches from one repository and pushes to a
/// fork, where the session pushed `ours` before it kept records; returns the
/// remote and the fork.
fn pushing_to_a_fork() -> (Remote, PathBuf) {
    let remote = Remote::new();
    let fork = remote.directory.path().join("fork.git");
    git(
        remote.directory.path(),
        &["init", "-q", "--bare", "fork.git"],
    );
    git(
        &remote.local,
        &["remote", "set-url", "--push", "origin", path(&fork)],
    );
    remote.commit("ours");
    git(
        &remote.local,
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{BRANCH}")],
    );

    (remote, fork)
}

#[tokio::test]
async fn a_remote_pushing_elsewhere_is_fast_forwarded_without_a_record() {
    // Arrange
    let (remote, fork) = pushing_to_a_fork();
    let ahead = remote.commit("ours again");

    // Act
    let pushed_now = remote.push(SessionPushExpectation::Unknown).await;

    // Assert
    assert_eq!(pushed_now, pushed(true, &ahead));
    assert_eq!(
        output(&fork, &["rev-parse", &format!("refs/heads/{BRANCH}")]),
        ahead
    );
}

#[tokio::test]
async fn a_remote_pushing_elsewhere_is_never_replaced_without_a_record() {
    // Arrange: the session rebased its earlier push.
    let (remote, fork) = pushing_to_a_fork();
    let before = output(&fork, &["rev-parse", &format!("refs/heads/{BRANCH}")]);
    remote.amend();

    // Act
    let pushed_now = remote.push(SessionPushExpectation::Unknown).await;

    // Assert
    assert_eq!(
        pushed_now,
        SessionBranchPush::Diverged { remote_head: None }
    );
    assert_eq!(
        output(&fork, &["rev-parse", &format!("refs/heads/{BRANCH}")]),
        before
    );
}

/// A runner answering, in order, each Git subcommand with its output; every
/// other argument is free.
fn sequenced_runner(
    answers: Vec<(&'static str, crate::repo::AsyncGitCommandOutput)>,
) -> MockAsyncGitCommandRunner {
    let mut runner = MockAsyncGitCommandRunner::new();
    let mut sequence = mockall::Sequence::new();
    for (command, answer) in answers {
        runner
            .expect_run()
            .with(function(move |run: &AsyncGitCommand| {
                run.arguments.first().is_some_and(|first| first == command)
                    && !run
                        .arguments
                        .iter()
                        .any(|argument| argument.starts_with("--force-with-lease"))
            }))
            .once()
            .in_sequence(&mut sequence)
            .return_once(move |_| Box::pin(async move { Ok(answer) }));
    }

    runner
}

/// The commands before a session push reads its remote: the branch's remote
/// and `HEAD`.
fn before_the_read() -> Vec<(&'static str, crate::repo::AsyncGitCommandOutput)> {
    vec![
        ("rev-parse", async_git_output(0, "main\n", "")),
        ("config", async_git_output(1, "", "")),
        (
            "rev-parse",
            async_git_output(0, format!("{}\n", "a".repeat(40)), ""),
        ),
    ]
}

#[tokio::test]
async fn a_push_to_several_urls_is_done_only_when_every_url_took_it() {
    // Arrange: one push URL holds the commit, the other refuses it.
    let url = "https://example.com/a.git\n";
    let urls = "https://example.com/a.git\nhttps://example.com/b.git\n";
    let statuses = format!(
        "=\tHEAD:refs/heads/{BRANCH}\t[up to date]\n!\tHEAD:refs/heads/{BRANCH}\t[rejected] \
         (non-fast-forward)\n"
    );
    let mut answers = before_the_read();
    answers.extend([
        ("remote", async_git_output(0, url, "")),
        ("remote", async_git_output(0, urls, "")),
        ("push", async_git_output(1, statuses, "")),
        ("remote", async_git_output(0, url, "")),
        ("remote", async_git_output(0, urls, "")),
    ]);
    let runner = sequenced_runner(answers);

    // Act
    let pushed = push_session_branch_with_runner(
        PathBuf::from("repo"),
        BRANCH.to_string(),
        SessionPushExpectation::Unknown,
        &runner,
    )
    .await;

    // Assert
    assert_eq!(
        pushed.expect("push runs"),
        SessionBranchPush::Diverged { remote_head: None }
    );
}

#[tokio::test]
async fn a_failed_read_of_the_remote_names_the_remote_and_no_url() {
    // Arrange: naming the URLs times out, and fails.
    let answers = [
        Err(GitError::CommandTimedOut {
            command: "git remote get-url --all -- origin".to_string(),
            timeout: std::time::Duration::from_secs(30),
        }),
        Ok(async_git_output(2, "", "error: No such remote")),
    ];

    for answer in answers {
        let mut runner = sequenced_runner(before_the_read());
        runner
            .expect_run()
            .with(function(|run: &AsyncGitCommand| {
                run.arguments.first().is_some_and(|first| first == "remote")
            }))
            .once()
            .return_once(move |_| Box::pin(async move { answer }));

        // Act
        let pushed = push_session_branch_with_runner(
            PathBuf::from("repo"),
            BRANCH.to_string(),
            SessionPushExpectation::Unknown,
            &runner,
        )
        .await;

        // Assert
        let error = pushed.expect_err("read fails").to_string();
        assert!(error.contains("remote `origin`"), "{error}");
        assert!(!error.contains("://"), "{error}");
    }
}

#[tokio::test]
async fn an_expected_commit_or_branch_name_git_could_misread_is_refused() {
    // Arrange: nothing may run.
    let runner = MockAsyncGitCommandRunner::new();
    let cases = [
        (
            BRANCH,
            SessionPushExpectation::Commit("abc1234".to_string()),
        ),
        ("-delete", SessionPushExpectation::Absent),
        ("a..b", SessionPushExpectation::Unknown),
    ];

    for (branch, expectation) in cases {
        // Act
        let pushed = push_session_branch_with_runner(
            PathBuf::from("repo"),
            branch.to_string(),
            expectation,
            &runner,
        )
        .await;

        // Assert
        assert!(matches!(pushed, Err(GitError::OutputParse(_))), "{branch}");
    }
}
