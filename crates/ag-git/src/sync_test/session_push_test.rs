//! Real Git against a local bare remote: a session's push names what it
//! expects the remote branch to hold, so a commit someone else pushed is
//! never overwritten, not even after a background fetch.

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::{TempDir, tempdir};

use crate::error::GitError;
use crate::repo::ProcessAsyncGitCommandRunner;
use crate::sync::{
    BranchPushOutcome, SessionBranchPush, SessionPushExpectation, once_held, push_session_branch,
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

    /// The session checkout's common Git directory, as the host records it.
    fn git_dir(&self) -> PathBuf {
        std::fs::canonicalize(self.local.join(".git")).expect("Git directory")
    }

    async fn try_push(
        &self,
        expectation: SessionPushExpectation,
    ) -> Result<SessionBranchPush, GitError> {
        push_session_branch(
            self.local.clone(),
            self.git_dir(),
            BRANCH.to_string(),
            expectation,
        )
        .await
    }

    async fn push(&self, expectation: SessionPushExpectation) -> SessionBranchPush {
        self.try_push(expectation).await.expect("push runs")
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
async fn a_remote_pushing_elsewhere_replaces_only_what_the_branch_once_held() {
    // Arrange: the session rebased its earlier push, which the address the
    // push goes to holds.
    let (remote, fork) = pushing_to_a_fork();
    let amended = remote.amend();

    // Act
    let pushed_now = remote.push(SessionPushExpectation::Unknown).await;

    // Assert
    assert_eq!(pushed_now, pushed(true, &amended));
    assert_eq!(
        output(&fork, &["rev-parse", &format!("refs/heads/{BRANCH}")]),
        amended
    );
}

#[tokio::test]
async fn a_push_the_remote_declines_is_an_error_naming_the_address() {
    // Arrange: the remote's `pre-receive` hook declines every update.
    let remote = Remote::new();
    remote.commit("ours");
    write_hook(
        &remote.directory.path().join("origin.git/hooks/pre-receive"),
        "#!/bin/sh\necho declined >&2\nexit 1\n",
    );

    // Act
    let pushed = remote.try_push(SessionPushExpectation::Absent).await;

    // Assert
    let error = pushed.expect_err("declined").to_string();
    assert!(error.contains("Git push failed at"), "{error}");
    assert!(error.contains("origin.git"), "{error}");
    assert_eq!(remote.remote_head(), "");
}

#[tokio::test]
async fn a_head_git_cannot_name_stops_before_any_push() {
    // Arrange: a session checkout on a branch with no commit yet.
    let remote = Remote::new();
    git(&remote.local, &["switch", "-q", "--orphan", "empty"]);

    // Act
    let pushed = remote.try_push(SessionPushExpectation::Absent).await;

    // Assert
    assert!(pushed.is_err(), "{pushed:?}");
    assert_eq!(remote.remote_head(), "");
}

#[tokio::test]
async fn a_checkout_on_no_branch_shows_no_reflog_and_its_push_is_refused() {
    // Arrange: `HEAD` names no branch, so no reflog says what it held.
    let remote = Remote::new();
    let ours = remote.commit("ours");
    git(&remote.local, &["checkout", "-q", "--detach", &ours]);

    // Act
    let held = once_held(&remote.local, &ours, &ProcessAsyncGitCommandRunner).await;
    let pushed = remote.try_push(SessionPushExpectation::Unknown).await;

    // Assert
    assert!(!held.expect("read"));
    assert!(pushed.is_err(), "{pushed:?}");
    assert_eq!(remote.remote_head(), "");
}

#[tokio::test]
async fn a_push_goes_to_every_push_address_in_turn() {
    // Arrange: `origin` pushes to itself and to a second bare remote.
    let remote = Remote::new();
    let second = second_push_address(&remote);
    let ours = remote.commit("ours");

    // Act
    let pushed = remote.push(SessionPushExpectation::Absent).await;

    // Assert
    assert_eq!(pushed, pushed_as(true, &ours));
    assert_eq!(remote.remote_head(), ours);
    assert_eq!(
        output(&second, &["rev-parse", &format!("refs/heads/{BRANCH}")]),
        ours
    );
}

#[tokio::test]
async fn a_push_stops_at_the_address_that_fails_and_names_those_that_took_it() {
    // Arrange: the second push address declines every update.
    let remote = Remote::new();
    let second = second_push_address(&remote);
    write_hook(
        &second.join("hooks/pre-receive"),
        "#!/bin/sh\necho declined >&2\nexit 1\n",
    );
    let ours = remote.commit("ours");

    // Act
    let pushed = remote.try_push(SessionPushExpectation::Absent).await;

    // Assert
    let error = pushed.expect_err("declined").to_string();
    assert!(
        error.contains("Git push failed at") && error.contains("second.git"),
        "{error}"
    );
    assert!(
        error.contains("after") && error.contains("origin.git"),
        "{error}"
    );
    assert_eq!(remote.remote_head(), ours, "the first address took it");
    assert_eq!(
        output(&second, &["for-each-ref", &format!("refs/heads/{BRANCH}")]),
        ""
    );
}

#[tokio::test]
async fn a_push_address_the_host_does_not_speak_sends_nothing_anywhere() {
    // Arrange: `origin` pushes to itself and to an `http://` address.
    let remote = Remote::new();
    let origin = output(&remote.local, &["remote", "get-url", "origin"]);
    git(
        &remote.local,
        &["remote", "set-url", "--add", "--push", "origin", &origin],
    );
    git(
        &remote.local,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            "http://user:secret@example.com/repo.git",
        ],
    );
    remote.commit("ours");

    // Act
    let pushed = remote.try_push(SessionPushExpectation::Absent).await;

    // Assert
    let error = pushed.expect_err("refused").to_string();
    assert!(error.contains("not an HTTPS or SSH address"), "{error}");
    assert!(!error.contains("secret"), "{error}");
    assert_eq!(remote.remote_head(), "", "nothing was sent");
}

#[tokio::test]
async fn a_push_leaves_the_same_tracking_as_a_push_that_sets_the_upstream() {
    // Arrange: a second session checkout pushed by Git itself.
    let remote = Remote::new();
    remote.commit("ours");
    let by_git = Remote::new();
    by_git.commit("ours");
    git(
        &by_git.local,
        &[
            "push",
            "-q",
            "--set-upstream",
            "origin",
            &format!("HEAD:refs/heads/{BRANCH}"),
        ],
    );

    // Act
    remote.push(SessionPushExpectation::Absent).await;

    // Assert
    let tracking = |remote: &Remote| {
        (
            output(&remote.local, &["config", "branch.main.remote"]),
            output(&remote.local, &["config", "branch.main.merge"]),
            output(&remote.local, &["rev-parse", "--abbrev-ref", "@{u}"]),
            output(&remote.local, &["status", "-sb"]),
        )
    };
    assert_eq!(tracking(&remote), tracking(&by_git));
}

#[cfg(unix)]
#[tokio::test]
async fn a_repository_ssh_command_runs_nothing() {
    // Arrange: the repository names an SSH command that leaves a mark, and
    // `origin` is an SSH address where nothing answers.
    let remote = Remote::new();
    let mark = remote.directory.path().join("ssh-ran");
    git(
        &remote.local,
        &[
            "config",
            "core.sshCommand",
            &format!("touch {}; false", mark.display()),
        ],
    );
    git(
        &remote.local,
        &[
            "remote",
            "set-url",
            "origin",
            "ssh://git@127.0.0.1:9/repo.git",
        ],
    );
    remote.commit("ours");

    // Act
    let pushed = remote.try_push(SessionPushExpectation::Absent).await;

    // Assert
    assert!(pushed.is_err(), "{pushed:?}");
    assert!(!mark.exists());
}

#[tokio::test]
async fn a_session_folder_leading_to_another_repository_is_not_pushed() {
    // Arrange: the recorded common directory is another repository's.
    let remote = Remote::new();
    let other = Remote::new();
    remote.commit("ours");

    // Act
    let pushed = push_session_branch(
        remote.local.clone(),
        other.git_dir(),
        BRANCH.to_string(),
        SessionPushExpectation::Absent,
    )
    .await;

    // Assert
    assert!(
        matches!(pushed, Err(GitError::OutputParse(_))),
        "{pushed:?}"
    );
    assert_eq!(remote.remote_head(), "");
}

#[tokio::test]
async fn an_expected_commit_or_branch_name_git_could_misread_is_refused() {
    // Arrange: nothing may run.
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
        let pushed = push_session_branch(
            PathBuf::from("repo"),
            PathBuf::from("repo/.git"),
            branch.to_string(),
            expectation,
        )
        .await;

        // Assert
        assert!(matches!(pushed, Err(GitError::OutputParse(_))), "{branch}");
    }
}

/// Adds a second bare remote as another address `origin` pushes to, after
/// its own, and returns it.
fn second_push_address(remote: &Remote) -> PathBuf {
    let second = remote.directory.path().join("second.git");
    git(
        remote.directory.path(),
        &["init", "-q", "--bare", "second.git"],
    );
    let origin = output(&remote.local, &["remote", "get-url", "origin"]);
    git(
        &remote.local,
        &["remote", "set-url", "--add", "--push", "origin", &origin],
    );
    git(
        &remote.local,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            path(&second),
        ],
    );

    second
}

/// What a successful push that `updated` the branch to `commit` reports.
fn pushed_as(updated: bool, commit: &str) -> SessionBranchPush {
    pushed(updated, commit)
}

/// Writes an executable hook `script` at `path`.
fn write_hook(path: &Path, script: &str) {
    std::fs::write(path, script).expect("hook");
    let status = Command::new("chmod")
        .args(["+x", path.to_str().expect("UTF-8")])
        .status()
        .expect("chmod");
    assert!(status.success());
}

#[tokio::test]
async fn a_push_with_no_record_to_several_addresses_never_forces() {
    // Arrange: `origin` pushes to itself and to a second bare remote.
    let remote = Remote::new();
    let second = second_push_address(&remote);
    let ours = remote.commit("ours");

    // Act
    let pushed = remote.push(SessionPushExpectation::Unknown).await;

    // Assert
    assert_eq!(pushed, pushed_as(true, &ours));
    assert_eq!(
        output(&second, &["rev-parse", &format!("refs/heads/{BRANCH}")]),
        ours
    );
}
