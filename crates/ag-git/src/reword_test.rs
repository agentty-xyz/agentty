//! Rewording a branch's commits against real throwaway repositories: what is
//! kept (trees, authors, dates, the checkout), what moves, and what is
//! refused, with the writes that follow the read run through a runner that
//! can tamper with them.

use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};

use tempfile::{TempDir, tempdir};

use super::{RewordOutcome, check_branch_ref, reword_commits, reword_commits_with};
use crate::repo::{
    AsyncGitCommand, AsyncGitCommandOutput, AsyncGitCommandRunner, ProcessAsyncGitCommandRunner,
};
use crate::{GitError, MAX_COMMIT_BYTES, MAX_RANGE_COMMITS};

const BRANCH: &str = "refs/heads/node";

/// A repository with a base commit on `main` and the branch `node` checked
/// out above it.
struct Repository {
    base: String,
    path: PathBuf,
    _directory: TempDir,
}

impl Repository {
    fn new() -> Self {
        let directory = tempdir().expect("directory");
        let path = directory.path().join("repository");
        std::fs::create_dir_all(&path).expect("repository");
        git(&path, &["init", "-q", "-b", "main"]);
        git(&path, &["config", "user.name", "Test"]);
        git(&path, &["config", "user.email", "test@example.com"]);
        git(&path, &["config", "commit.gpgsign", "false"]);
        let mut repository = Self {
            base: String::new(),
            path,
            _directory: directory,
        };
        repository.base = repository.commit("base.txt", "Base\n");
        git(&repository.path, &["checkout", "-q", "-b", "node"]);

        repository
    }

    /// Commits a file named `name` with `message` as an author and a
    /// committer of their own, on their own dates, and returns the commit.
    fn commit(&self, name: &str, message: &str) -> String {
        std::fs::write(self.path.join(name), name).expect("file");
        git(&self.path, &["add", name]);
        let output = Command::new("git")
            .args(["commit", "-q", "-m", message])
            .env("GIT_AUTHOR_NAME", format!("Author of {name}"))
            .env("GIT_AUTHOR_EMAIL", format!("{name}@author.example"))
            .env("GIT_AUTHOR_DATE", "1700000000 +0200")
            .env("GIT_COMMITTER_NAME", "Committer")
            .env("GIT_COMMITTER_EMAIL", "committer@example.com")
            .env("GIT_COMMITTER_DATE", "1700000100 -0500")
            .current_dir(&self.path)
            .output()
            .expect("git runs");
        assert!(output.status.success(), "{output:?}");

        self.head()
    }

    fn head(&self) -> String {
        out(&self.path, &["rev-parse", "HEAD"])
    }

    /// Writes a raw commit above `parents` with the tree of `HEAD`, `extra`
    /// headers after its committer, and `message`, and returns it.
    fn raw(&self, parents: &[&str], extra: &str, message: &[u8]) -> String {
        let tree = out(&self.path, &["rev-parse", "HEAD^{tree}"]);
        let parents = parents.iter().fold(String::new(), |mut lines, parent| {
            lines.push_str("parent ");
            lines.push_str(parent);
            lines.push('\n');
            lines
        });
        let mut object = format!(
            "tree {tree}\n{parents}author A <a@example.com> 1 +0000\ncommitter A <a@example.com> \
             1 +0000\n{extra}\n"
        )
        .into_bytes();
        object.extend_from_slice(message);

        self.write_commit(&object)
    }

    /// Writes `object` as a commit with Git's checks off.
    fn write_commit(&self, object: &[u8]) -> String {
        let mut child = Command::new("git")
            .args([
                "hash-object",
                "-t",
                "commit",
                "-w",
                "--literally",
                "--stdin",
            ])
            .current_dir(&self.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("git runs");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(object)
            .expect("object written");
        let written = child.wait_with_output().expect("git ends");

        String::from_utf8_lossy(&written.stdout).trim().to_string()
    }

    /// Points the checked-out branch at `commit` without touching the files.
    fn point_branch_at(&self, commit: &str) {
        git(&self.path, &["update-ref", BRANCH, commit]);
    }

    async fn reword(&self, head: &str, messages: &[&str]) -> Result<RewordOutcome, GitError> {
        reword_commits(
            self.path.clone(),
            BRANCH.to_string(),
            self.base.clone(),
            head.to_string(),
            messages.iter().map(ToString::to_string).collect(),
        )
        .await
    }

    async fn reword_with(
        &self,
        runner: &dyn AsyncGitCommandRunner,
        head: &str,
        messages: &[&str],
    ) -> Result<RewordOutcome, GitError> {
        reword_commits_with(
            runner,
            &self.path,
            BRANCH,
            (&self.base, head),
            &messages.iter().map(ToString::to_string).collect::<Vec<_>>(),
        )
        .await
    }

    /// What `git log` shows of the branch from the base, oldest first:
    /// commit, tree, author, committer, and message.
    fn history(&self, head: &str) -> Vec<String> {
        out(
            &self.path,
            &[
                "log",
                "--reverse",
                "--format=%T|%an <%ae> %ad|%cn <%ce> %cd|%B",
                "--date=raw",
                &format!("{}..{head}", self.base),
            ],
        )
        .lines()
        .map(str::to_string)
        .collect()
    }
}

fn git(repo: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(repo)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn out(repo: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(repo)
        .output()
        .expect("git runs");

    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A runner that runs real Git except for a command `tamper` answers.
struct Tampered {
    tamper: fn(&AsyncGitCommand) -> Option<AsyncGitCommandOutput>,
}

impl AsyncGitCommandRunner for Tampered {
    fn run(
        &self,
        command: AsyncGitCommand,
    ) -> Pin<Box<dyn Future<Output = Result<AsyncGitCommandOutput, GitError>> + Send>> {
        match (self.tamper)(&command) {
            Some(output) => Box::pin(async move { Ok(output) }),
            None => ProcessAsyncGitCommandRunner.run(command),
        }
    }
}

fn answer(exit_code: i32, stdout: &str) -> AsyncGitCommandOutput {
    AsyncGitCommandOutput {
        exit_code: Some(exit_code),
        stderr: b"refused".to_vec(),
        stdout: stdout.as_bytes().to_vec(),
    }
}

/// The head a rewording moved the branch to, empty for any other outcome.
fn reworded_head(outcome: RewordOutcome) -> String {
    match outcome {
        RewordOutcome::Reworded { head } => head,
        RewordOutcome::HeadMoved | RewordOutcome::Refused => String::new(),
    }
}

/// Whether `command` reads the tree of a commit.
fn is_tree_read(command: &AsyncGitCommand) -> bool {
    is_command(command, "rev-parse")
        && command
            .arguments
            .iter()
            .any(|argument| argument.contains("^{tree}"))
}

fn is_command(command: &AsyncGitCommand, subcommand: &str) -> bool {
    command
        .arguments
        .iter()
        .any(|argument| argument == subcommand)
}

#[tokio::test]
async fn rewording_rebuilds_the_commits_from_the_first_change_up_and_keeps_all_else() {
    // Arrange: three commits of their own authors and dates; the second
    // message changes.
    let repository = Repository::new();
    let first = repository.commit("one.txt", "One @alice\n");
    repository.commit("two.txt", "Two\n");
    let head = repository.commit("three.txt", "Three\n");
    let before = repository.history(&head);

    // Act
    let outcome = repository
        .reword(&head, &["One @alice\n", "Two, reworded\n", "Three\n"])
        .await
        .expect("reworded");

    // Assert
    let reworded = reworded_head(outcome);
    assert_ne!(reworded, head);
    assert_eq!(out(&repository.path, &["rev-parse", BRANCH]), reworded);
    assert_eq!(repository.head(), reworded);
    let after = repository.history(&reworded);
    assert_eq!(after.len(), before.len());
    let strip = |lines: &[String]| {
        lines
            .iter()
            .map(|line| line.rsplit_once('|').map(|(kept, _)| kept.to_string()))
            .collect::<Vec<_>>()
    };
    assert_eq!(strip(&after), strip(&before));
    assert_eq!(
        out(
            &repository.path,
            &[
                "log",
                "--reverse",
                "--format=%s",
                &format!("{}..{reworded}", repository.base)
            ]
        ),
        "One @alice\nTwo, reworded\nThree"
    );
    assert_eq!(
        out(&repository.path, &["rev-parse", &format!("{reworded}~2")]),
        first
    );
    assert_eq!(
        out(&repository.path, &["status", "--porcelain"]),
        "",
        "the checkout stays clean"
    );
    assert_eq!(
        out(&repository.path, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "node"
    );
    assert_eq!(
        out(&repository.path, &["cat-file", "-t", &head]),
        "commit",
        "the old head stays in the repository"
    );
}

#[tokio::test]
async fn rewording_the_first_commit_rebuilds_the_whole_chain_on_the_base() {
    // Arrange
    let repository = Repository::new();
    repository.commit("one.txt", "One\n");
    let head = repository.commit("two.txt", "Two\n");

    // Act
    let outcome = repository
        .reword(&head, &["One, reworded\n", "Two\n"])
        .await
        .expect("reworded");

    // Assert
    let reworded = reworded_head(outcome);
    assert_eq!(
        out(&repository.path, &["rev-parse", &format!("{reworded}~2")]),
        repository.base
    );
    assert_eq!(
        out(
            &repository.path,
            &[
                "log",
                "--format=%s",
                &format!("{}..{reworded}", repository.base)
            ]
        ),
        "Two\nOne, reworded"
    );
}

#[tokio::test]
async fn rewording_what_is_already_worded_that_way_changes_nothing() {
    // Arrange
    let repository = Repository::new();
    repository.commit("one.txt", "One\n");
    let head = repository.commit("two.txt", "Two\n");
    let reflog = out(&repository.path, &["reflog", "show", BRANCH]);

    // Act
    let outcome = repository
        .reword(&head, &["One\n", "Two\n"])
        .await
        .expect("reworded");
    let empty = repository
        .reword(&repository.base, &[])
        .await
        .expect("reworded");

    // Assert
    assert_eq!(outcome, RewordOutcome::Reworded { head: head.clone() });
    assert_eq!(
        empty,
        RewordOutcome::Reworded {
            head: repository.base.clone()
        }
    );
    assert_eq!(out(&repository.path, &["rev-parse", BRANCH]), head);
    assert_eq!(out(&repository.path, &["reflog", "show", BRANCH]), reflog);
}

#[tokio::test]
async fn a_signed_commit_is_kept_below_a_change_and_unsigned_when_rebuilt() {
    // Arrange: a signed commit, then a signed one above it.
    let repository = Repository::new();
    let signature = "gpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n -----END PGP SIGNATURE-----\n";
    let signed = repository.raw(&[&repository.base], signature, b"Signed\n");
    let above = repository.raw(&[&signed], signature, b"Above\n");
    repository.point_branch_at(&above);

    // Act
    let kept = repository
        .reword(&above, &["Signed\n", "Above, reworded\n"])
        .await
        .expect("reworded");

    // Assert
    let head = reworded_head(kept);
    let parent = out(&repository.path, &["rev-parse", &format!("{head}~1")]);
    assert_eq!(parent, signed, "the signed commit below the change is kept");
    let raw = out(&repository.path, &["cat-file", "commit", &head]);
    assert!(!raw.contains("gpgsig"), "{raw}");
    assert!(raw.ends_with("Above, reworded"), "{raw}");
}

#[tokio::test]
async fn a_branch_that_moved_since_the_head_was_read_loses_and_stays_as_it_is() {
    // Arrange: a commit lands after the head was read.
    let repository = Repository::new();
    let read = repository.commit("one.txt", "One @alice\n");
    let landed = repository.commit("two.txt", "Landed\n");

    // Act
    let outcome = repository
        .reword(&read, &["One\n"])
        .await
        .expect("answered");

    // Assert
    assert_eq!(outcome, RewordOutcome::HeadMoved);
    assert_eq!(out(&repository.path, &["rev-parse", BRANCH]), landed);
    assert_eq!(out(&repository.path, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn a_branch_deleted_since_the_head_was_read_loses_too() {
    // Arrange
    let repository = Repository::new();
    let read = repository.commit("one.txt", "One @alice\n");
    git(&repository.path, &["checkout", "-q", "--detach"]);
    git(&repository.path, &["branch", "-q", "-D", "node"]);

    // Act
    let outcome = repository
        .reword(&read, &["One\n"])
        .await
        .expect("answered");

    // Assert
    assert_eq!(outcome, RewordOutcome::HeadMoved);
}

#[tokio::test]
async fn a_range_that_is_no_plain_chain_is_refused_and_nothing_changes() {
    // Arrange: a merge commit, a commit with an encoding header, a root
    // commit, and a commit that names another parent than the one below it.
    let repository = Repository::new();
    let one = repository.commit("one.txt", "One\n");
    let side = repository.raw(&[&repository.base], "", b"Side\n");
    let merge = repository.raw(&[&one, &side], "", b"Merge\n");
    let encoded = repository.raw(&[&one], "encoding ISO-8859-1\n", b"Encoded\n");
    let root = repository.raw(&[], "", b"Root\n");
    let above_root = repository.raw(&[&root], "", b"Above the root\n");
    let cases = [
        ("merge", merge.clone(), 3),
        ("encoding", encoded, 2),
        ("root", root, 1),
        ("unrelated parent", above_root, 2),
    ];
    repository.point_branch_at(&merge);

    for (case, head, commits) in cases {
        // Act
        let outcome = repository
            .reword_with(
                &ProcessAsyncGitCommandRunner,
                &head,
                &vec!["Changed\n"; commits],
            )
            .await;

        // Assert
        assert_eq!(
            outcome.as_ref().ok(),
            Some(&RewordOutcome::Refused),
            "{case}: {outcome:?}"
        );
        assert_eq!(
            out(&repository.path, &["rev-parse", BRANCH]),
            merge,
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_head_the_base_already_holds_is_refused_and_the_branch_stays() {
    // Arrange: the base is above the head, so the range between them is
    // empty and a rebuilt chain would end on the base.
    let repository = Repository::new();
    let one = repository.commit("one.txt", "One\n");
    let two = repository.commit("two.txt", "Two\n");

    // Act
    let outcome = reword_commits(
        repository.path.clone(),
        BRANCH.to_string(),
        two.clone(),
        one,
        Vec::new(),
    )
    .await;

    // Assert
    assert_eq!(outcome.ok(), Some(RewordOutcome::Refused));
    assert_eq!(out(&repository.path, &["rev-parse", BRANCH]), two);
}

#[tokio::test]
async fn a_range_longer_or_larger_than_the_host_reads_is_refused() {
    // Arrange: one commit past the bound, and one larger than the bound.
    let repository = Repository::new();
    let mut stream = String::new();
    for index in 0..=MAX_RANGE_COMMITS {
        let from = if index == 0 {
            format!("from {}\n", repository.base)
        } else {
            String::new()
        };
        stream.push_str("commit refs/heads/many\ncommitter A <a@example.com> 1 +0000\ndata 1\nx\n");
        stream.push_str(&from);
        stream.push('\n');
    }
    let mut import = Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(&repository.path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("git runs");
    import
        .stdin
        .take()
        .expect("stdin")
        .write_all(stream.as_bytes())
        .expect("stream written");
    assert!(import.wait().expect("import ends").success());
    let many = out(&repository.path, &["rev-parse", "many"]);
    let mut object = format!(
        "tree {}\nparent {}\nauthor A <a@example.com> 1 +0000\ncommitter A <a@example.com> 1 \
         +0000\n\n",
        out(&repository.path, &["rev-parse", "HEAD^{tree}"]),
        repository.base
    )
    .into_bytes();
    object.resize(MAX_COMMIT_BYTES + 1, b'x');
    let large = repository.write_commit(&object);

    for (case, head, commits) in [("many", many, MAX_RANGE_COMMITS + 1), ("large", large, 1)] {
        // Act
        let outcome = reword_commits(
            repository.path.clone(),
            BRANCH.to_string(),
            repository.base.clone(),
            head,
            vec!["Changed\n".to_string(); commits],
        )
        .await;

        // Assert
        assert_eq!(
            outcome.as_ref().ok(),
            Some(&RewordOutcome::Refused),
            "{case}: {outcome:?}"
        );
    }
}

#[tokio::test]
async fn arguments_git_could_misread_or_that_do_not_fit_the_range_are_errors() {
    // Arrange
    let repository = Repository::new();
    let head = repository.commit("one.txt", "One\n");
    let base = repository.base.clone();
    let run = |branch: &str, base: &str, head: &str, messages: Vec<String>| {
        reword_commits(
            repository.path.clone(),
            branch.to_string(),
            base.to_string(),
            head.to_string(),
            messages,
        )
    };

    // Act
    let results = [
        ("base", run(BRANCH, "main", &head, vec!["x\n".into()]).await),
        ("head", run(BRANCH, &base, "node", vec!["x\n".into()]).await),
        (
            "branch",
            run("node", &base, &head, vec!["x\n".into()]).await,
        ),
        (
            "dashed",
            run("refs/heads/-x", &base, &head, vec!["x\n".into()]).await,
        ),
        (
            "nul",
            run(BRANCH, &base, &head, vec!["x\0y\n".into()]).await,
        ),
        ("count", run(BRANCH, &base, &head, Vec::new()).await),
    ];

    // Assert
    for (case, result) in results {
        assert!(
            matches!(result, Err(GitError::OutputParse(_))),
            "{case}: {result:?}"
        );
    }
    assert_eq!(out(&repository.path, &["rev-parse", BRANCH]), head);
}

#[test]
fn only_a_plain_name_under_refs_heads_is_a_branch_to_reword() {
    // Arrange
    let names = [
        ("refs/heads/node", true),
        ("refs/heads/wt/ab12", true),
        ("refs/heads/", false),
        ("refs/heads/-x", false),
        ("refs/heads/a..b", false),
        ("refs/heads/a b", false),
        ("refs/tags/node", false),
        ("node", false),
    ];

    for (name, plain) in names {
        // Act
        let checked = check_branch_ref(name);

        // Assert
        assert_eq!(checked.is_ok(), plain, "{name}");
    }
}

#[tokio::test]
async fn a_rebuilt_head_with_another_tree_is_an_error_and_the_branch_stays() {
    // Arrange: the runner answers the tree of the rebuilt head wrongly.
    let repository = Repository::new();
    let head = repository.commit("one.txt", "One @alice\n");
    let runner = Tampered {
        tamper: |command| {
            is_tree_read(command).then(|| {
                let tree = command.arguments.last().cloned().unwrap_or_default();

                answer(0, &format!("{tree}\n"))
            })
        },
    };

    // Act
    let outcome = repository.reword_with(&runner, &head, &["One\n"]).await;

    // Assert
    assert!(
        matches!(&outcome, Err(GitError::OutputParse(message)) if message.contains("tree")),
        "{outcome:?}"
    );
    assert_eq!(out(&repository.path, &["rev-parse", BRANCH]), head);
}

#[tokio::test]
async fn a_failure_of_git_is_an_error_unless_the_branch_moved() {
    // Arrange: the runner fails writing a commit, reading a tree, and moving
    // the branch, which still holds the head.
    let repository = Repository::new();
    let head = repository.commit("one.txt", "One @alice\n");
    let failing = |subcommand: &'static str| Tampered {
        tamper: match subcommand {
            "hash-object" => |command| is_command(command, "hash-object").then(|| answer(1, "")),
            "rev-parse" => |command| is_tree_read(command).then(|| answer(1, "")),
            _ => |command| is_command(command, "update-ref").then(|| answer(1, "")),
        },
    };

    for subcommand in ["hash-object", "rev-parse", "update-ref"] {
        // Act
        let outcome = repository
            .reword_with(&failing(subcommand), &head, &["One\n"])
            .await;

        // Assert
        assert!(
            matches!(&outcome, Err(GitError::CommandFailed { .. })),
            "{subcommand}: {outcome:?}"
        );
        assert_eq!(
            out(&repository.path, &["rev-parse", BRANCH]),
            head,
            "{subcommand}"
        );
    }
}
