//! Real Git against a local bare remote: a push of one exact commit holds
//! its lease when the branch exists, moved, or was fetched in the
//! background, and the reads that decide a push answer from the remote.

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::{TempDir, tempdir};

use super::{
    CommitPushOutcome, REMOTE_LINES_MAX_CHARS, RemoteRefusal, is_ancestor, is_shallow_repository,
    parse_shallow_answer, push_answer, push_commit_with_lease, remote_branch_head, remote_lines,
    remote_refusal, remote_refusal_with_runner, tracks_lfs_files,
    tracks_lfs_files_with_environment,
};
use crate::{GitClient, GitError, RealGitClient};

/// Branch the tests publish.
const BRANCH: &str = "wt/0123abcd-4567ef01";

/// A repository with a commit on `main`, a bare `origin` holding `main`,
/// and a second clone, `other`, that pushes as someone else would.
struct Remote {
    local: PathBuf,
    /// The bare remote's address, as pushes name it.
    origin: String,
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
            origin: path(&origin).to_string(),
            other,
            _directory: directory,
        }
    }

    /// The local repository's common Git directory, as the host records it.
    fn git_dir(&self) -> PathBuf {
        std::fs::canonicalize(self.local.join(".git")).expect("Git directory")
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
            self.git_dir(),
            self.origin.clone(),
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
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("XDG_CONFIG_HOME", "/dev/null")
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
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("XDG_CONFIG_HOME", "/dev/null")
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
        let url = if remote_name == "origin" {
            remote.origin.clone()
        } else {
            remote_name.to_string()
        };

        // Act
        let pushed = push_commit_with_lease(
            remote.git_dir(),
            url,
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
    let before = remote_branch_head(remote.git_dir(), remote.origin.clone(), BRANCH.to_string())
        .await
        .expect("absent");
    remote.push(&ours, None).await.expect("first push");
    let theirs = remote.push_from_other();

    // Act: no fetch ran since someone else pushed.
    let after = RealGitClient
        .remote_branch_head(remote.git_dir(), remote.origin.clone(), BRANCH.to_string())
        .await
        .expect("present");
    let refused = remote_branch_head(remote.git_dir(), "-u".to_string(), BRANCH.to_string()).await;
    let nowhere = remote
        .other
        .join("nowhere.git")
        .to_string_lossy()
        .into_owned();
    let unreachable = remote_branch_head(remote.git_dir(), nowhere, BRANCH.to_string()).await;

    // Assert
    assert_eq!(before, None);
    assert_eq!(after, Some(theirs));
    assert!(matches!(refused, Err(GitError::OutputParse(_))));
    assert!(
        matches!(unreachable, Err(GitError::CommandFailed { .. })),
        "an address that names no repository fails"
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
            remote.git_dir(),
            remote.origin.clone(),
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
    let elsewhere = tempdir().expect("elsewhere");
    let origin_url = output(&remote.local, &["remote", "get-url", "origin"]);
    git(&remote.local, &["remote", "add", "fork", &origin_url]);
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
    git(&remote.local, &["remote", "add", "mirror", &origin_url]);
    git(&remote.local, &["config", "remote.mirror.mirror", "true"]);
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
    let refusal = |name: &str| remote_refusal(remote.local.clone(), name.to_string());

    // Act
    let refusals = [
        refusal("nowhere").await.expect("read"),
        refusal("fork").await.expect("read"),
        refusal("mirror").await.expect("read"),
        refusal("several").await.expect("read"),
        refusal("several-push").await.expect("read"),
    ];
    let usable = RealGitClient
        .remote_refusal(remote.local.clone(), "origin".to_string())
        .await;
    let refused_name = refusal("-x").await;

    // Assert
    assert_eq!(
        refusals,
        [
            Some(RemoteRefusal::NotConfigured),
            Some(RemoteRefusal::PushUrlDiffers),
            Some(RemoteRefusal::Mirror),
            Some(RemoteRefusal::SeveralUrls),
            Some(RemoteRefusal::SeveralUrls),
        ]
    );
    assert_eq!(usable.expect("read"), None);
    assert!(matches!(refused_name, Err(GitError::OutputParse(_))));
}

#[tokio::test]
async fn only_an_https_ssh_or_local_address_is_one_the_host_speaks() {
    // Arrange
    let remote = Remote::new();
    let cases = [
        ("https://github.com/owner/repo.git", None),
        ("ssh://git@github.com/owner/repo.git", None),
        ("git@github.com:owner/repo.git", None),
        ("../origin.git", None),
        (
            "http://github.com/owner/repo.git",
            Some(RemoteRefusal::UnsafeAddress),
        ),
        (
            "git://github.com/owner/repo.git",
            Some(RemoteRefusal::UnsafeAddress),
        ),
        ("file:///srv/repo.git", Some(RemoteRefusal::UnsafeAddress)),
        ("ext::sh -c true", Some(RemoteRefusal::UnsafeAddress)),
    ];

    for (url, expected) in cases {
        git(&remote.local, &["remote", "set-url", "origin", url]);

        // Act
        let refusal = remote_refusal(remote.local.clone(), "origin".to_string()).await;

        // Assert
        assert_eq!(refusal.expect("read"), expected, "{url}");
    }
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
    let before =
        remote_branch_head(remote.git_dir(), remote.origin.clone(), BRANCH.to_string()).await;
    remote.push(&ours, None).await.expect("first push");

    // Act
    let after =
        remote_branch_head(remote.git_dir(), remote.origin.clone(), BRANCH.to_string()).await;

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

#[test]
fn only_the_exact_status_of_the_destination_is_an_outcome() {
    // Arrange: another ref's status, a new branch that Git still reports
    // failing, a local refusal that mentions the lease, and silence.
    let destination = format!("refs/heads/{BRANCH}");
    let cases: [(bool, String); 5] = [
        (
            true,
            "To origin\n*\tabc:refs/heads/other\t[new branch]\nDone\n".to_string(),
        ),
        (
            false,
            format!("To origin\n*\tabc:{destination}\t[new branch]\nDone\n"),
        ),
        (
            false,
            format!("!\tabc:{destination}\t[rejected] (stale info from hook)\n"),
        ),
        (
            false,
            format!("!\tabc:{destination}\t[rejected] (missing necessary objects)\n"),
        ),
        (true, String::new()),
    ];

    for (success, stdout) in cases {
        // Act
        let pushed = push_answer(&stdout, "rejected", success, &destination);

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

    // Assert: the push reaches its address without the configured helper.
    assert_eq!(refusal.expect("read"), Some(RemoteRefusal::RemoteHelper));
    assert_eq!(pushed.expect("pushed"), CommitPushOutcome::Pushed);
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

/// Writes each `(path, content)` in the local repository, creating its
/// folders, and commits them all.
fn commit_files(remote: &Remote, files: &[(&str, &str)]) -> String {
    for (file, content) in files {
        let file = remote.local.join(file);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("folder");
        std::fs::write(file, content).expect("file");
    }
    git(&remote.local, &["add", "."]);

    remote.commit("Add files")
}

#[tokio::test]
async fn lfs_is_judged_on_the_commit_asked_whatever_is_checked_out() {
    // Arrange: a commit storing a file through LFS, with the checkout back
    // on the commit before it.
    let remote = Remote::new();
    let before = output(&remote.local, &["rev-parse", "HEAD"]);
    let with_lfs = commit_files(
        &remote,
        &[
            (".gitattributes", "*.bin filter=lfs -text\n"),
            ("model.bin", "weights\n"),
        ],
    );
    git(&remote.local, &["checkout", "-q", "--detach", &before]);

    // Act
    let asked = tracks_lfs_files(remote.local.clone(), with_lfs).await;
    let before = tracks_lfs_files(remote.local.clone(), before).await;
    let missing = tracks_lfs_files(remote.local.clone(), "1".repeat(40)).await;

    // Assert
    assert!(matches!(asked, Ok(true)));
    assert!(matches!(before, Ok(false)));
    assert!(matches!(missing, Err(GitError::CommandFailed { .. })));
}

#[tokio::test]
async fn a_commit_whose_attributes_name_no_lfs_filter_tracks_no_lfs_files() {
    // Arrange
    let remote = Remote::new();
    let commit = commit_files(
        &remote,
        &[
            (".gitattributes", "*.bin -text\n*.txt filter=other\n"),
            ("model.bin", "weights\n"),
            ("notes.txt", "notes\n"),
        ],
    );

    // Act
    let tracks = tracks_lfs_files(remote.local.clone(), commit).await;

    // Assert
    assert!(matches!(tracks, Ok(false)));
}

#[tokio::test]
async fn a_nested_gitattributes_file_counts_only_for_its_own_folder() {
    // Arrange: only `assets` stores `.bin` files through LFS.
    let remote = Remote::new();
    let outside = commit_files(
        &remote,
        &[
            ("assets/.gitattributes", "*.bin filter=lfs -text\n"),
            ("model.bin", "weights\n"),
        ],
    );
    let inside = commit_files(&remote, &[("assets/deep/model.bin", "weights\n")]);

    // Act
    let outside = tracks_lfs_files(remote.local.clone(), outside).await;
    let inside = tracks_lfs_files(remote.local.clone(), inside).await;

    // Assert
    assert!(matches!(outside, Ok(false)));
    assert!(matches!(inside, Ok(true)));
}

#[tokio::test]
async fn attributes_the_repository_configures_outside_the_commit_take_no_part() {
    // Arrange: the repository's own `info/attributes` unsets the filter the
    // commit sets, and its configuration names an attributes file setting
    // the filter on files the commit leaves alone.
    let remote = Remote::new();
    let with_lfs = commit_files(
        &remote,
        &[
            (".gitattributes", "*.bin filter=lfs -text\n"),
            ("model.bin", "weights\n"),
        ],
    );
    commit_files(&remote, &[("notes.txt", "notes\n")]);
    git(&remote.local, &["rm", "-q", ".gitattributes", "model.bin"]);
    let without_lfs = remote.commit("Remove the model");
    let git_dir = remote.git_dir();
    std::fs::create_dir_all(git_dir.join("info")).expect("info");
    std::fs::write(git_dir.join("info/attributes"), "* !filter\n").expect("info attributes");
    let configured = git_dir.join("configured-attributes");
    std::fs::write(&configured, "*.txt filter=lfs\n").expect("configured attributes");
    git(
        &remote.local,
        &["config", "core.attributesFile", path(&configured)],
    );

    // Act
    let with_lfs = tracks_lfs_files(remote.local.clone(), with_lfs).await;
    let without_lfs = tracks_lfs_files(remote.local.clone(), without_lfs).await;

    // Assert
    assert!(matches!(with_lfs, Ok(true)));
    assert!(matches!(without_lfs, Ok(false)));
}

#[tokio::test]
async fn the_hosts_global_attributes_take_no_part() {
    // Arrange: a commit with no attributes, while the host's default global
    // attributes file and the one its global configuration names both set
    // the LFS filter on its files.
    let remote = Remote::new();
    let commit = commit_files(&remote, &[("notes.txt", "notes\n")]);
    let home = tempdir().expect("home");
    std::fs::create_dir_all(home.path().join("git")).expect("git folder");
    std::fs::write(home.path().join("git/attributes"), "*.txt filter=lfs\n").expect("attributes");
    let configured = home.path().join("configured-attributes");
    std::fs::write(&configured, "*.txt filter=lfs\n").expect("configured attributes");
    let global = home.path().join("gitconfig");
    std::fs::write(
        &global,
        format!("[core]\n\tattributesFile = {}\n", path(&configured)),
    )
    .expect("global configuration");
    let default_file = [
        ("HOME", path(home.path())),
        ("XDG_CONFIG_HOME", path(home.path())),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ];
    let configured_file = [
        ("HOME", path(home.path())),
        ("XDG_CONFIG_HOME", "/dev/null"),
        ("GIT_CONFIG_GLOBAL", path(&global)),
    ];
    let owned = |environment: [(&str, &str); 3]| {
        environment
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .to_vec()
    };

    // Act
    let by_default = tracks_lfs_files_with_environment(
        remote.local.clone(),
        commit.clone(),
        owned(default_file),
    )
    .await;
    let by_configuration =
        tracks_lfs_files_with_environment(remote.local.clone(), commit, owned(configured_file))
            .await;

    // Assert
    assert!(matches!(by_default, Ok(false)));
    assert!(matches!(by_configuration, Ok(false)));
}

#[tokio::test]
async fn lfs_is_judged_from_a_linked_worktree_with_the_repository_objects() {
    // Arrange: the commit is made in a linked worktree.
    let remote = Remote::new();
    let worktree = remote.local.with_file_name("linked");
    git(
        &remote.local,
        &["worktree", "add", "-q", "-b", "linked", path(&worktree)],
    );
    std::fs::write(worktree.join(".gitattributes"), "*.bin filter=lfs\n").expect("attributes");
    std::fs::write(worktree.join("model.bin"), "weights\n").expect("model");
    git(&worktree, &["add", "."]);
    let commit = commit(&worktree, "Add a model");

    // Act
    let tracks = tracks_lfs_files(worktree, commit).await;

    // Assert
    assert!(matches!(tracks, Ok(true)));
}

/// A runner whose every command succeeds with `stdout` and counts the
/// commands it was given in `calls`.
fn answering(
    stdout: &'static str,
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> crate::repo::MockAsyncGitCommandRunner {
    let mut runner = crate::repo::MockAsyncGitCommandRunner::new();
    runner.expect_run().returning(move |_| {
        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        Box::pin(async move {
            Ok(crate::repo::AsyncGitCommandOutput {
                exit_code: Some(0),
                stderr: Vec::new(),
                stdout: stdout.as_bytes().to_vec(),
            })
        })
    });

    runner
}

#[tokio::test]
async fn a_remote_without_rewriting_is_checked_by_one_git_command() {
    // Arrange
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let runner = answering(
        "remote.origin.url\nssh://git@example.com/o/r.git\0",
        calls.clone(),
    );

    // Act
    let refusal = remote_refusal_with_runner(Path::new("repository"), "origin", &runner).await;

    // Assert
    assert_eq!(refusal.expect("read"), None);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_rewriting_entry_makes_git_name_the_fetch_and_the_push_address() {
    // Arrange: the listing holds an `insteadOf` entry, so the check asks Git
    // for the two addresses, which `git remote get-url` answers rewritten.
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = calls.clone();
    let mut runner = crate::repo::MockAsyncGitCommandRunner::new();
    runner.expect_run().returning(move |command| {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let stdout = if command
            .arguments
            .iter()
            .any(|argument| argument == "get-url")
        {
            "ssh://git@example.com/o/r.git\n"
        } else {
            "remote.origin.url\nex:o/r.git\0url.ssh://git@example.com/.insteadof\nex:\0"
        };

        Box::pin(async move {
            Ok(crate::repo::AsyncGitCommandOutput {
                exit_code: Some(0),
                stderr: Vec::new(),
                stdout: stdout.as_bytes().to_vec(),
            })
        })
    });

    // Act
    let refusal = remote_refusal_with_runner(Path::new("repository"), "origin", &runner).await;

    // Assert
    assert_eq!(refusal.expect("read"), None);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_configuration_change_between_two_checks_is_seen_by_the_second() {
    // Arrange
    let remote = Remote::new();
    let check = || remote_refusal(remote.local.clone(), "origin".to_string());
    let usable = check().await.expect("read");

    // Act: each change lands between two checks, with no wait between them.
    git(&remote.local, &["config", "remote.origin.vcs", "helper"]);
    let helper = check().await.expect("read");
    git(&remote.local, &["config", "--unset", "remote.origin.vcs"]);
    let removed = check().await.expect("read");
    git(&remote.local, &["config", "remote.origin.mirror", "yes"]);
    let mirror = check().await.expect("read");
    git(
        &remote.local,
        &["config", "--unset", "remote.origin.mirror"],
    );
    git(
        &remote.local,
        &[
            "config",
            "remote.origin.pushurl",
            "https://example.com/o/r.git",
        ],
    );
    let push_url = check().await.expect("read");

    // Assert
    assert_eq!(
        (usable, helper, removed, mirror, push_url),
        (
            None,
            Some(RemoteRefusal::RemoteHelper),
            None,
            Some(RemoteRefusal::Mirror),
            Some(RemoteRefusal::PushUrlDiffers)
        )
    );
}

#[tokio::test]
async fn an_address_rewritten_by_insteadof_is_the_one_checked() {
    // Arrange: `ex:o/r.git` is an SSH address by itself and `http` once
    // rewritten.
    let remote = Remote::new();
    git(
        &remote.local,
        &["remote", "set-url", "origin", "ex:o/r.git"],
    );
    let plain = remote_refusal(remote.local.clone(), "origin".to_string()).await;
    git(
        &remote.local,
        &["config", "url.http://example.com/.insteadOf", "ex:"],
    );

    // Act
    let rewritten = remote_refusal(remote.local.clone(), "origin".to_string()).await;
    git(
        &remote.local,
        &["config", "url.ssh://git@example.com/.pushInsteadOf", "ex:"],
    );
    let push_rewritten = remote_refusal(remote.local.clone(), "origin".to_string()).await;

    // Assert
    assert_eq!(plain.expect("read"), None);
    assert_eq!(rewritten.expect("read"), Some(RemoteRefusal::UnsafeAddress));
    assert_eq!(
        push_rewritten.expect("read"),
        Some(RemoteRefusal::PushUrlDiffers)
    );
}

#[tokio::test]
async fn an_empty_push_address_resets_the_list_as_git_reads_it() {
    // Arrange: an empty `pushurl` clears the ones before it, so the push goes
    // to the fetch address.
    let remote = Remote::new();
    git(
        &remote.local,
        &["config", "remote.origin.pushurl", "ssh://a/r.git"],
    );
    git(
        &remote.local,
        &["config", "--add", "remote.origin.pushurl", ""],
    );

    // Act
    let refusal = remote_refusal(remote.local.clone(), "origin".to_string()).await;

    // Assert
    assert_eq!(refusal.expect("read"), None);
}

#[tokio::test]
async fn an_address_holding_a_line_break_counts_as_several_addresses() {
    // Arrange: a quoted `\n` puts two addresses in one `url` value, which Git
    // names as two lines.
    let remote = Remote::new();
    git(
        &remote.local,
        &[
            "config",
            "remote.origin.url",
            "https://a/r.git\nssh://b/r.git",
        ],
    );

    // Act
    let refusal = remote_refusal(remote.local.clone(), "origin".to_string()).await;

    // Assert
    assert_eq!(refusal.expect("read"), Some(RemoteRefusal::SeveralUrls));
}

#[tokio::test]
async fn a_remote_named_with_regular_expression_characters_is_read_by_its_own_name() {
    // Arrange: `a.b+c` is also what `a.b+c` as a pattern would not match.
    let remote = Remote::new();
    git(&remote.local, &["remote", "add", "a.b+c", &remote.origin]);
    git(&remote.local, &["config", "remote.a.b+c.mirror", "true"]);
    git(&remote.local, &["remote", "add", "aab", &remote.origin]);

    // Act
    let named = remote_refusal(remote.local.clone(), "a.b+c".to_string()).await;
    let other = remote_refusal(remote.local.clone(), "aab".to_string()).await;

    // Assert
    assert_eq!(named.expect("read"), Some(RemoteRefusal::Mirror));
    assert_eq!(other.expect("read"), None);
}

#[tokio::test]
async fn a_configuration_git_cannot_read_is_an_error_not_a_missing_remote() {
    // Arrange: every command fails with status 128.
    let mut runner = crate::repo::MockAsyncGitCommandRunner::new();
    runner.expect_run().returning(|_| {
        Box::pin(async {
            Ok(crate::repo::AsyncGitCommandOutput {
                exit_code: Some(128),
                stderr: b"fatal: bad config line 1".to_vec(),
                stdout: Vec::new(),
            })
        })
    });

    // Act
    let refusal = remote_refusal_with_runner(Path::new("repository"), "origin", &runner).await;

    // Assert
    assert!(
        matches!(&refusal, Err(GitError::CommandFailed { stderr, .. }) if stderr.contains("bad config line")),
        "{refusal:?}"
    );
}
