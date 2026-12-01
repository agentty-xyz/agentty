//! Real Git against a local bare remote: a push of one exact commit holds
//! its lease when the branch exists, moved, or was fetched in the
//! background, and the reads that decide a push answer from the remote.

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::{TempDir, tempdir};

use super::{
    CommitPushOutcome, REMOTE_LINES_MAX_CHARS, RemoteRefusal, is_ancestor, is_shallow_repository,
    parse_shallow_answer, push_commit_with_lease, push_commit_with_lease_with_runner,
    remote_branch_head, remote_lines, remote_refusal, tracks_lfs_files,
};
use crate::repo::{AsyncGitCommand, AsyncGitCommandOutput, MockAsyncGitCommandRunner};
use crate::{GitClient, GitError, RealGitClient};

/// Branch the tests publish.
const BRANCH: &str = "wt/0123abcd-4567ef01";

/// A repository with a commit on `main`, a bare `origin` holding `main`,
/// and a second clone, `other`, that pushes as someone else would.
struct Remote {
    local: PathBuf,
    other: PathBuf,
    _directory: TempDir,
}

impl Remote {
    fn new() -> Self {
        let directory = tempdir().expect("directory");
        let origin = directory.path().join("origin.git");
        let local = directory.path().join("local");
        let other = directory.path().join("other");
        std::fs::create_dir_all(&local).expect("local");
        git(directory.path(), &["init", "-q", "--bare", "origin.git"]);
        git(&local, &["init", "-q", "-b", "main"]);
        configure(&local);
        commit(&local, "base");
        git(&local, &["remote", "add", "origin", path(&origin)]);
        git(&local, &["push", "-q", "origin", "main"]);
        git(directory.path(), &["clone", "-q", path(&origin), "other"]);
        configure(&other);

        Self {
            local,
            other,
            _directory: directory,
        }
    }

    /// Commits in the local repository and returns the commit.
    fn commit(&self, message: &str) -> String {
        commit(&self.local, message)
    }

    /// Pushes a commit of `other` onto the published branch, as someone
    /// else would, and returns it.
    fn push_from_other(&self) -> String {
        git(&self.other, &["fetch", "-q", "origin"]);
        git(
            &self.other,
            &["switch", "-q", "-C", "theirs", &format!("origin/{BRANCH}")],
        );
        let theirs = commit(&self.other, "theirs");
        git(
            &self.other,
            &["push", "-q", "origin", &format!("HEAD:{BRANCH}")],
        );

        theirs
    }

    /// What the bare remote's branch holds.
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

    async fn push(
        &self,
        commit: &str,
        expected: Option<&str>,
    ) -> Result<CommitPushOutcome, GitError> {
        push_commit_with_lease(
            self.local.clone(),
            "origin".to_string(),
            commit.to_string(),
            BRANCH.to_string(),
            expected.map(str::to_string),
        )
        .await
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
async fn a_first_push_creates_the_branch_and_a_second_of_the_same_commit_changes_nothing() {
    // Arrange
    let remote = Remote::new();
    let ours = remote.commit("ours");

    // Act
    let first = remote.push(&ours, None).await.expect("first push");
    let again = remote.push(&ours, Some(&ours)).await.expect("same push");

    // Assert
    assert_eq!(first, CommitPushOutcome::Pushed);
    assert_eq!(again, CommitPushOutcome::AlreadyThere);
    assert_eq!(remote.remote_head(), ours);
}

#[tokio::test]
async fn a_first_push_is_refused_when_the_branch_already_exists_remotely() {
    // Arrange: someone else created the branch first.
    let remote = Remote::new();
    let ours = remote.commit("ours");
    git(
        &remote.other,
        &[
            "push",
            "-q",
            "origin",
            &format!("origin/main:refs/heads/{BRANCH}"),
        ],
    );
    let theirs = remote.remote_head();

    // Act
    let outcome = remote.push(&ours, None).await.expect("push runs");

    // Assert
    assert_eq!(outcome, CommitPushOutcome::LeaseRefused);
    assert_eq!(remote.remote_head(), theirs, "their branch stays");
}

#[tokio::test]
async fn a_later_push_replaces_the_commit_it_pushed_even_when_not_a_fast_forward() {
    // Arrange: the node's one commit is amended, so the new one is no
    // descendant of the pushed one.
    let remote = Remote::new();
    let first = remote.commit("ours");
    remote.push(&first, None).await.expect("first push");
    git(
        &remote.local,
        &["commit", "-q", "--amend", "--allow-empty", "-m", "amended"],
    );
    let amended = output(&remote.local, &["rev-parse", "HEAD"]);

    // Act
    let outcome = remote
        .push(&amended, Some(&first))
        .await
        .expect("push runs");

    // Assert
    assert_eq!(outcome, CommitPushOutcome::Pushed);
    assert_eq!(remote.remote_head(), amended);
}

#[tokio::test]
async fn a_push_is_refused_when_someone_else_moved_the_branch() {
    // Arrange
    let remote = Remote::new();
    let first = remote.commit("ours");
    remote.push(&first, None).await.expect("first push");
    let theirs = remote.push_from_other();
    let ours = remote.commit("ours again");

    // Act
    let outcome = remote.push(&ours, Some(&first)).await.expect("push runs");

    // Assert
    assert_eq!(outcome, CommitPushOutcome::LeaseRefused);
    assert_eq!(remote.remote_head(), theirs, "their commit stays");
}

#[tokio::test]
async fn a_background_fetch_does_not_weaken_the_lease() {
    // Arrange: after someone else pushed, a fetch moves the local
    // remote-tracking ref to their commit, which a bare lease would compare.
    let remote = Remote::new();
    let first = remote.commit("ours");
    remote.push(&first, None).await.expect("first push");
    let theirs = remote.push_from_other();
    git(&remote.local, &["fetch", "-q", "origin"]);
    let tracking = output(&remote.local, &["rev-parse", &format!("origin/{BRANCH}")]);
    let ours = remote.commit("ours again");

    // Act
    let outcome = remote.push(&ours, Some(&first)).await.expect("push runs");

    // Assert
    assert_eq!(tracking, theirs, "the fetch moved the tracking ref");
    assert_eq!(outcome, CommitPushOutcome::LeaseRefused);
    assert_eq!(remote.remote_head(), theirs, "their commit stays");
}

#[tokio::test]
async fn a_push_expecting_a_branch_that_was_deleted_is_refused() {
    // Arrange
    let remote = Remote::new();
    let first = remote.commit("ours");
    remote.push(&first, None).await.expect("first push");
    git(
        &remote.other,
        &["push", "-q", "origin", &format!(":{BRANCH}")],
    );

    // Act
    let outcome = remote.push(&first, Some(&first)).await.expect("push runs");

    // Assert
    assert_eq!(outcome, CommitPushOutcome::LeaseRefused);
    assert_eq!(remote.remote_head(), "", "nothing recreated it");
}

#[tokio::test]
async fn pushes_refuse_names_and_commits_git_could_misread() {
    // Arrange
    let remote = Remote::new();
    let ours = remote.commit("ours");
    let cases = [
        ("origin", ours.clone(), "-delete", None),
        ("origin", ours.clone(), "a:b", None),
        ("origin", ours.clone(), "a..b", None),
        ("origin", ours.clone(), "a b", None),
        ("origin", ours.clone(), "", None),
        ("--mirror", ours.clone(), BRANCH, None),
        ("origin", "HEAD".to_string(), BRANCH, None),
        ("origin", ours[..12].to_string(), BRANCH, None),
        ("origin", ours.to_uppercase(), BRANCH, None),
        ("origin", ours.clone(), BRANCH, Some("main".to_string())),
    ];

    for (remote_name, commit, branch, expected) in cases {
        // Act
        let pushed = push_commit_with_lease(
            remote.local.clone(),
            remote_name.to_string(),
            commit.clone(),
            branch.to_string(),
            expected.clone(),
        )
        .await;

        // Assert
        assert!(
            matches!(pushed, Err(GitError::OutputParse(_))),
            "{remote_name} {commit} {branch} {expected:?}"
        );
    }
    assert_eq!(remote.remote_head(), "");
}

#[tokio::test]
async fn the_remote_branch_head_is_read_from_the_remote_itself() {
    // Arrange
    let remote = Remote::new();
    let ours = remote.commit("ours");
    let before = remote_branch_head(
        remote.local.clone(),
        "origin".to_string(),
        BRANCH.to_string(),
    )
    .await
    .expect("absent");
    remote.push(&ours, None).await.expect("first push");
    let theirs = remote.push_from_other();

    // Act: no fetch ran since someone else pushed.
    let after = RealGitClient
        .remote_branch_head(
            remote.local.clone(),
            "origin".to_string(),
            BRANCH.to_string(),
        )
        .await
        .expect("present");
    let refused =
        remote_branch_head(remote.local.clone(), "-u".to_string(), BRANCH.to_string()).await;
    let unreachable = remote_branch_head(
        remote.local.clone(),
        "nowhere".to_string(),
        BRANCH.to_string(),
    )
    .await;

    // Assert
    assert_eq!(before, None);
    assert_eq!(after, Some(theirs));
    assert!(matches!(refused, Err(GitError::OutputParse(_))));
    assert!(
        matches!(unreachable, Err(GitError::OutputParse(_))),
        "an unconfigured remote is refused before Git reads it as a path"
    );
}

#[tokio::test]
async fn ancestry_is_decided_by_git_and_unknown_commits_are_errors() {
    // Arrange
    let remote = Remote::new();
    let base = output(&remote.local, &["rev-parse", "HEAD"]);
    let ours = remote.commit("ours");
    let client = RealGitClient;

    // Act
    let base_first = client
        .is_ancestor(remote.local.clone(), base.clone(), ours.clone())
        .await;
    let ours_first = is_ancestor(remote.local.clone(), ours.clone(), base.clone()).await;
    let same = is_ancestor(remote.local.clone(), ours.clone(), ours.clone()).await;
    let unknown = is_ancestor(remote.local.clone(), "1".repeat(40), ours.clone()).await;
    let not_an_id = is_ancestor(remote.local.clone(), "main".to_string(), ours).await;
    let pushed = client
        .push_commit_with_lease(
            remote.local.clone(),
            "origin".to_string(),
            base,
            BRANCH.to_string(),
            None,
        )
        .await;

    // Assert
    assert!(base_first.expect("decided"));
    assert!(!ours_first.expect("decided"));
    assert!(same.expect("decided"));
    assert!(matches!(unknown, Err(GitError::CommandFailed { .. })));
    assert!(matches!(not_an_id, Err(GitError::OutputParse(_))));
    assert_eq!(pushed.expect("pushed"), CommitPushOutcome::Pushed);
}

#[tokio::test]
async fn an_all_zero_commit_or_expectation_never_reaches_an_existing_branch() {
    // Arrange: Git reads a zero object ID as deleting the destination.
    let remote = Remote::new();
    let ours = remote.commit("ours");
    remote.push(&ours, None).await.expect("first push");
    let zeros = ["0".repeat(40), "0".repeat(64)];

    for zero in &zeros {
        // Act
        let as_commit = remote.push(zero, Some(&ours)).await;
        let as_expected = remote.push(&ours, Some(zero)).await;

        // Assert
        assert!(matches!(as_commit, Err(GitError::OutputParse(_))));
        assert!(matches!(as_expected, Err(GitError::OutputParse(_))));
        assert_eq!(remote.remote_head(), ours, "the branch is still there");
    }
}

#[tokio::test]
async fn a_first_push_of_a_commit_the_branch_already_holds_reports_it_there() {
    // Arrange: Git answers "up to date" before it checks the lease, so an
    // absent expectation on a branch holding the commit is not refused.
    let remote = Remote::new();
    let ours = remote.commit("ours");
    remote.push(&ours, None).await.expect("first push");

    // Act
    let outcome = remote.push(&ours, None).await.expect("push runs");

    // Assert
    assert_eq!(outcome, CommitPushOutcome::AlreadyThere);
    assert_eq!(remote.remote_head(), ours);
}

#[tokio::test]
async fn a_push_sends_no_tag_option_or_signature_the_user_configured() {
    // Arrange: tags would follow, push options and signing would be refused
    // by the local remote, so the push fails if any of them is sent.
    let remote = Remote::new();
    let ours = remote.commit("ours");
    git(&remote.local, &["tag", "-a", "-m", "release", "v1", &ours]);
    git(&remote.local, &["config", "push.followTags", "true"]);
    git(&remote.local, &["config", "push.pushOption", "ci.skip"]);
    git(&remote.local, &["config", "push.gpgSign", "true"]);

    // Act
    let outcome = remote.push(&ours, None).await;
    let tags = output(&remote.local, &["ls-remote", "--tags", "origin"]);

    // Assert
    assert_eq!(outcome.expect("push runs"), CommitPushOutcome::Pushed);
    assert_eq!(tags, "", "no tag followed the branch");
}

#[tokio::test]
async fn a_remote_that_is_unconfigured_a_mirror_or_pushes_elsewhere_is_refused() {
    // Arrange
    let remote = Remote::new();
    let ours = remote.commit("ours");
    let elsewhere = tempdir().expect("elsewhere");
    git(elsewhere.path(), &["init", "-q", "--bare"]);
    git(
        &remote.local,
        &[
            "remote",
            "add",
            "fork",
            &output(&remote.local, &["remote", "get-url", "origin"]),
        ],
    );
    git(
        &remote.local,
        &[
            "remote",
            "set-url",
            "--push",
            "fork",
            path(elsewhere.path()),
        ],
    );
    git(
        &remote.local,
        &[
            "remote",
            "add",
            "mirror",
            &output(&remote.local, &["remote", "get-url", "origin"]),
        ],
    );
    git(&remote.local, &["config", "remote.mirror.mirror", "true"]);
    let origin_url = output(&remote.local, &["remote", "get-url", "origin"]);
    for (name, push) in [("several", false), ("several-push", true)] {
        git(&remote.local, &["remote", "add", name, &origin_url]);
        let mut add = vec!["remote", "set-url", "--add"];
        if push {
            git(
                &remote.local,
                &["remote", "set-url", "--push", name, &origin_url],
            );
            add.push("--push");
        }
        add.extend([name, path(elsewhere.path())]);
        git(&remote.local, &add);
    }
    let push_to = |name: &str| {
        push_commit_with_lease(
            remote.local.clone(),
            name.to_string(),
            ours.clone(),
            BRANCH.to_string(),
            None,
        )
    };

    // Act
    let unconfigured = push_to("../origin.git").await;
    let nowhere = push_to("nowhere").await;
    let fork = push_to("fork").await;
    let mirror = push_to("mirror").await;
    let several = [push_to("several").await, push_to("several-push").await];
    let usable = RealGitClient
        .remote_refusal(remote.local.clone(), "origin".to_string())
        .await;
    let refused_name = remote_refusal(remote.local.clone(), "-x".to_string()).await;
    let head =
        remote_branch_head(remote.local.clone(), "fork".to_string(), BRANCH.to_string()).await;

    // Assert
    assert!(matches!(unconfigured, Err(GitError::OutputParse(_))));
    assert_eq!(
        nowhere.expect("refused"),
        CommitPushOutcome::RemoteRefused(RemoteRefusal::NotConfigured)
    );
    assert_eq!(
        fork.expect("refused"),
        CommitPushOutcome::RemoteRefused(RemoteRefusal::PushUrlDiffers)
    );
    assert_eq!(
        mirror.expect("refused"),
        CommitPushOutcome::RemoteRefused(RemoteRefusal::Mirror)
    );
    assert_eq!(
        several.map(|outcome| outcome.expect("refused")),
        [
            CommitPushOutcome::RemoteRefused(RemoteRefusal::SeveralUrls),
            CommitPushOutcome::RemoteRefused(RemoteRefusal::SeveralUrls)
        ]
    );
    assert_eq!(usable.expect("read"), None);
    assert!(matches!(refused_name, Err(GitError::OutputParse(_))));
    assert!(matches!(head, Err(GitError::OutputParse(_))));
    assert_eq!(remote.remote_head(), "", "nothing was pushed");
    assert_eq!(
        output(elsewhere.path(), &["for-each-ref"]),
        "",
        "nothing reached the push URL"
    );
}

#[tokio::test]
async fn the_remote_head_matches_the_branch_exactly_not_a_branch_ending_like_it() {
    // Arrange: `ls-remote` also lists refs whose name ends with the pattern.
    let remote = Remote::new();
    let ours = remote.commit("ours");
    let decoy = remote.commit("decoy");
    git(
        &remote.local,
        &[
            "push",
            "-q",
            "origin",
            &format!("{decoy}:refs/heads/x/refs/heads/{BRANCH}"),
        ],
    );
    let before = remote_branch_head(
        remote.local.clone(),
        "origin".to_string(),
        BRANCH.to_string(),
    )
    .await;
    remote.push(&ours, None).await.expect("first push");

    // Act
    let after = remote_branch_head(
        remote.local.clone(),
        "origin".to_string(),
        BRANCH.to_string(),
    )
    .await;

    // Assert
    assert_eq!(before.expect("read"), None);
    assert_eq!(after.expect("read"), Some(ours));
}

#[tokio::test]
async fn a_commit_the_remote_cannot_receive_is_rejected_and_changes_nothing() {
    // Arrange: the commit does not exist in the repository, so the remote
    // misses its objects.
    let remote = Remote::new();
    let missing = "1".repeat(40);

    // Act
    let pushed = remote.push(&missing, None).await;

    // Assert
    assert!(
        matches!(pushed, Ok(CommitPushOutcome::Rejected { .. })),
        "{pushed:?}"
    );
    assert_eq!(remote.remote_head(), "");
}

/// A runner that answers the remote checks for a usable `origin` and
/// answers the push with `exit_code` and `stdout`.
fn runner(exit_code: i32, stdout: String) -> MockAsyncGitCommandRunner {
    let mut command_runner = MockAsyncGitCommandRunner::new();
    command_runner
        .expect_run()
        .returning(move |command: AsyncGitCommand| {
            let subcommand = command
                .arguments
                .iter()
                .find(|argument| !argument.starts_with('-') && !argument.contains('='))
                .cloned()
                .unwrap_or_default();
            let mirror = command.arguments.iter().any(|argument| {
                argument.strip_suffix(".mirror").is_some()
                    || argument.strip_suffix(".vcs").is_some()
            });
            let output = match subcommand.as_str() {
                "config" if mirror => (1, String::new()),
                "config" | "remote" => (0, "/remote.git\n".to_string()),
                _ => (exit_code, stdout.clone()),
            };
            Box::pin(async move {
                Ok(AsyncGitCommandOutput {
                    exit_code: Some(output.0),
                    stderr: b"rejected".to_vec(),
                    stdout: output.1.into_bytes(),
                })
            })
        });

    command_runner
}

#[tokio::test]
async fn only_the_exact_status_of_the_destination_is_an_outcome() {
    // Arrange: another ref's status, a new branch that Git still reports
    // failing, a local refusal that mentions the lease, and silence.
    let destination = format!("refs/heads/{BRANCH}");
    let cases: [(i32, String); 5] = [
        (
            0,
            "To origin\n*\tabc:refs/heads/other\t[new branch]\nDone\n".to_string(),
        ),
        (
            1,
            format!("To origin\n*\tabc:{destination}\t[new branch]\nDone\n"),
        ),
        (
            1,
            format!("!\tabc:{destination}\t[rejected] (stale info from hook)\n"),
        ),
        (
            1,
            format!("!\tabc:{destination}\t[rejected] (missing necessary objects)\n"),
        ),
        (0, String::new()),
    ];

    for (exit_code, stdout) in cases {
        let command_runner = runner(exit_code, stdout.clone());

        // Act
        let pushed = push_commit_with_lease_with_runner(
            PathBuf::from("repo"),
            (
                "origin".to_string(),
                "a".repeat(40),
                BRANCH.to_string(),
                None,
            ),
            &command_runner,
        )
        .await;

        // Assert
        assert!(
            matches!(pushed, Err(GitError::CommandFailed { .. })),
            "{stdout}"
        );
    }
}

#[tokio::test]
async fn a_repository_is_shallow_once_it_names_a_shallow_commit() {
    // Arrange
    let remote = Remote::new();
    let head = output(&remote.local, &["rev-parse", "HEAD"]);
    let whole = is_shallow_repository(remote.local.clone()).await;
    std::fs::write(remote.local.join(".git/shallow"), format!("{head}\n")).expect("shallow");

    // Act
    let shallow = is_shallow_repository(remote.local.clone()).await;

    // Assert
    assert!(matches!(whole, Ok(false)));
    assert!(matches!(shallow, Ok(true)));
}

#[test]
fn only_true_or_false_answers_whether_a_repository_is_shallow() {
    // Arrange
    let answers = ["true\n", "false\n", "maybe\n"];

    // Act
    let parsed = answers.map(parse_shallow_answer);

    // Assert
    assert!(matches!(parsed[0], Ok(true)));
    assert!(matches!(parsed[1], Ok(false)));
    assert!(
        matches!(&parsed[2], Err(GitError::OutputParse(message)) if message.contains("`maybe`"))
    );
}

#[tokio::test]
async fn a_remote_that_names_a_remote_helper_is_refused() {
    // Arrange
    let remote = Remote::new();
    let ours = remote.commit("ours");
    git(&remote.local, &["config", "remote.origin.vcs", "helper"]);

    // Act
    let refusal = remote_refusal(remote.local.clone(), "origin".to_string()).await;
    let pushed = remote.push(&ours, None).await;

    // Assert
    assert_eq!(refusal.expect("read"), Some(RemoteRefusal::RemoteHelper));
    assert_eq!(
        pushed.expect("refused"),
        CommitPushOutcome::RemoteRefused(RemoteRefusal::RemoteHelper)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_push_the_remote_rejects_keeps_what_the_remote_said() {
    // Arrange: the remote's pre-receive hook declines every update.
    let remote = Remote::new();
    let ours = remote.commit("ours");
    let origin = PathBuf::from(output(&remote.local, &["remote", "get-url", "origin"]));
    let hook = origin.join("hooks/pre-receive");
    std::fs::write(
        &hook,
        "#!/bin/sh\necho 'GH013: push declined by a rule' >&2\nexit 1\n",
    )
    .expect("hook");
    git(&remote.local, &["update-index", "--refresh"]);
    let status = Command::new("chmod")
        .args(["+x", path(&hook)])
        .status()
        .expect("chmod");
    assert!(status.success());

    // Act
    let pushed = remote.push(&ours, None).await;

    // Assert
    assert_eq!(
        pushed.expect("rejected"),
        CommitPushOutcome::Rejected {
            remote_lines: "GH013: push declined by a rule".to_string()
        }
    );
    assert_eq!(remote.remote_head(), "");
}

#[test]
fn a_remote_s_answer_keeps_only_its_own_lines_without_control_characters() {
    // Arrange
    let stderr = format!(
        "To origin\nremote: Rule \u{1b}[31mviolated\u{1b}[0m\nremote:   \nremote: {}\nerror: \
         failed",
        "x".repeat(REMOTE_LINES_MAX_CHARS)
    );

    // Act
    let lines = remote_lines(&stderr);

    // Assert
    assert!(lines.starts_with("Rule [31mviolated[0m x"));
    assert_eq!(lines.chars().count(), REMOTE_LINES_MAX_CHARS);
}

#[tokio::test]
async fn lfs_is_judged_on_the_commit_asked_whatever_is_checked_out() {
    // Arrange: a commit storing a file through LFS, with the checkout back
    // on the commit before it.
    let remote = Remote::new();
    let before = output(&remote.local, &["rev-parse", "HEAD"]);
    std::fs::write(
        remote.local.join(".gitattributes"),
        "*.bin filter=lfs -text\n",
    )
    .expect("attributes");
    std::fs::write(remote.local.join("model.bin"), "weights\n").expect("model");
    git(&remote.local, &["add", "."]);
    let with_lfs = remote.commit("Add a model");
    git(&remote.local, &["checkout", "-q", "--detach", &before]);

    // Act
    let asked = tracks_lfs_files(remote.local.clone(), with_lfs).await;
    let before = tracks_lfs_files(remote.local.clone(), before).await;
    let missing = tracks_lfs_files(remote.local.clone(), "1".repeat(40)).await;

    // Assert
    assert!(matches!(asked, Ok(true)));
    assert!(matches!(before, Ok(false)));
    assert!(missing.is_err());
}
