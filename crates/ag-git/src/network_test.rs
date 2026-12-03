//! Network commands against bare remotes on disk with real Git: the
//! repository's own configuration takes no part, only HTTPS, SSH, and local
//! paths are spoken, and no user name or token an address carries reaches
//! an error.

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::{TempDir, tempdir};

use super::{NetworkRepository, secrets, write_repository};
use crate::{CommitPushOutcome, GitClient, GitError, ObjectStoreRefusal, RealGitClient};

/// Branch the tests push.
const BRANCH: &str = "wt/0123abcd-4567ef01";

/// A repository with a commit, a bare `origin`, and a bare `elsewhere` that
/// nothing may reach.
struct Repositories {
    elsewhere: PathBuf,
    local: PathBuf,
    origin: PathBuf,
    directory: TempDir,
}

impl Repositories {
    fn new(object_format: &str) -> Self {
        let directory = tempdir().expect("directory");
        let local = directory.path().join("local");
        let origin = directory.path().join("origin.git");
        let elsewhere = directory.path().join("elsewhere.git");
        let format = format!("--object-format={object_format}");
        for bare in [&origin, &elsewhere] {
            git(
                directory.path(),
                &["init", "-q", "--bare", &format, path(bare)],
            );
        }
        git(
            directory.path(),
            &["init", "-q", "-b", "main", &format, "local"],
        );
        git(&local, &["config", "user.name", "Test"]);
        git(&local, &["config", "user.email", "test@example.com"]);
        git(&local, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git(&local, &["push", "-q", path(&origin), "main"]);

        Self {
            elsewhere,
            local,
            origin,
            directory,
        }
    }

    fn head(&self) -> String {
        output(&self.local, &["rev-parse", "HEAD"])
    }

    /// The repository's common Git directory, as the host records it.
    fn git_dir(&self) -> PathBuf {
        std::fs::canonicalize(self.local.join(".git")).expect("Git directory")
    }

    fn origin(&self) -> String {
        path(&self.origin).to_string()
    }

    /// A file a program the repository configures would create.
    fn mark(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    /// Configures `key` in the local repository as a shell program that
    /// creates the mark `name`.
    fn configure_program(&self, key: &str, name: &str) {
        let program = format!("!touch '{}'; false", path(&self.mark(name)));
        git(&self.local, &["config", key, &program]);
    }
}

fn path(path: &Path) -> &str {
    path.to_str().expect("UTF-8 path")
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
async fn the_repository_s_configuration_takes_no_part_in_a_push() {
    // Arrange: the repository rewrites the address to `elsewhere`, names
    // the host's remote there with its own receiving program, and sets a
    // credential helper and an `askPass` program.
    let repositories = Repositories::new("sha1");
    let origin = repositories.origin();
    let elsewhere = path(&repositories.elsewhere).to_string();
    let local = &repositories.local;
    git(
        local,
        &["config", &format!("url.{elsewhere}.insteadOf"), &origin],
    );
    git(
        local,
        &["config", &format!("url.{elsewhere}.pushInsteadOf"), &origin],
    );
    git(local, &["config", "remote.agentty.url", &elsewhere]);
    repositories.configure_program("remote.agentty.receivepack", "receive");
    repositories.configure_program("credential.helper", "credential");
    git(
        local,
        &["config", "core.askPass", path(&repositories.mark("ask"))],
    );
    let head = repositories.head();

    // Act
    let pushed = RealGitClient
        .push_commit_with_lease(
            repositories.git_dir(),
            origin.clone(),
            head.clone(),
            BRANCH.into(),
            None,
        )
        .await;
    let read = RealGitClient
        .remote_branch_head(repositories.git_dir(), origin, BRANCH.into())
        .await;

    // Assert
    assert_eq!(pushed.expect("pushed"), CommitPushOutcome::Pushed);
    assert_eq!(read.expect("read"), Some(head));
    assert_eq!(output(&repositories.elsewhere, &["for-each-ref"]), "");
    for mark in ["receive", "credential", "ask"] {
        assert!(!repositories.mark(mark).exists(), "{mark}");
    }
}

#[tokio::test]
async fn a_fetch_reads_the_tip_into_the_repository_and_runs_nothing_it_configures() {
    // Arrange: `origin` holds a commit the repository lacks; the repository
    // has a command listing alternate refs and a bundle address.
    let repositories = Repositories::new("sha1");
    let clone = repositories.directory.path().join("clone");
    git(
        repositories.directory.path(),
        &["clone", "-q", &repositories.origin(), path(&clone)],
    );
    git(
        &clone,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "theirs",
        ],
    );
    git(&clone, &["push", "-q", "origin", &format!("HEAD:{BRANCH}")]);
    let theirs = output(&clone, &["rev-parse", "HEAD"]);
    repositories.configure_program("core.alternateRefsCommand", "alternate-refs");
    git(
        &repositories.local,
        &["config", "fetch.bundleURI", "file:///nowhere/bundle"],
    );

    // Act
    let tip = RealGitClient
        .fetch_branch_tip(repositories.git_dir(), repositories.origin(), BRANCH.into())
        .await;
    let absent = RealGitClient
        .fetch_branch_tip(
            repositories.git_dir(),
            repositories.origin(),
            "absent".into(),
        )
        .await;

    // Assert
    assert_eq!(tip.expect("fetched"), Some(theirs.clone()));
    assert_eq!(absent.expect("read"), None);
    assert_eq!(
        output(&repositories.local, &["cat-file", "-t", &theirs]),
        "commit"
    );
    assert_eq!(
        output(
            &repositories.local,
            &["for-each-ref", "--format=%(refname)"]
        ),
        "refs/heads/main"
    );
    assert!(!repositories.local.join(".git/FETCH_HEAD").exists());
    assert!(!repositories.mark("alternate-refs").exists());
}

#[tokio::test]
async fn a_tracking_branch_fetch_records_the_tip_the_remote_holds() {
    // Arrange
    let repositories = Repositories::new("sha1");
    let head = repositories.head();

    // Act
    let tip = RealGitClient
        .fetch_tracking_branch(
            repositories.local.clone(),
            repositories.git_dir(),
            repositories.origin(),
            "main".into(),
        )
        .await;
    let absent = RealGitClient
        .fetch_tracking_branch(
            repositories.local.clone(),
            repositories.git_dir(),
            repositories.origin(),
            "absent".into(),
        )
        .await;

    // Assert
    assert_eq!(tip.expect("fetched"), Some(head.clone()));
    assert_eq!(absent.expect("read"), None);
    assert_eq!(
        output(
            &repositories.local,
            &[
                "rev-parse",
                &format!("refs/remotes/{}/main", crate::SESSION_REMOTE)
            ]
        ),
        head
    );
}

#[tokio::test]
async fn a_fetch_of_a_tip_the_remote_cannot_send_fails() {
    // Arrange: the remote advertises a branch whose commit it lacks.
    let repositories = Repositories::new("sha1");
    std::fs::create_dir_all(repositories.origin.join("refs/heads/wt")).expect("refs");
    std::fs::write(
        repositories.origin.join(format!("refs/heads/{BRANCH}")),
        format!("{}\n", "1".repeat(40)),
    )
    .expect("ref");

    // Act
    let fetched = RealGitClient
        .fetch_branch_tip(repositories.git_dir(), repositories.origin(), BRANCH.into())
        .await;

    // Assert
    assert!(
        matches!(fetched, Err(GitError::CommandFailed { .. })),
        "{fetched:?}"
    );
}

#[tokio::test]
async fn an_address_naming_a_program_runs_nothing() {
    // Arrange: the repository allows the `ext` transport.
    let repositories = Repositories::new("sha1");
    git(
        &repositories.local,
        &["config", "protocol.ext.allow", "always"],
    );
    let mark = repositories.mark("ext");
    let url = format!("ext::sh -c touch% {}", path(&mark));

    // Act
    let read = RealGitClient
        .remote_branch_head(repositories.git_dir(), url, BRANCH.into())
        .await;

    // Assert: refused before Git runs.
    assert!(matches!(read, Err(GitError::OutputParse(_))));
    assert!(!mark.exists());
}

#[tokio::test]
async fn no_user_name_or_token_in_the_address_reaches_an_error() {
    // Arrange: an HTTPS address carrying credentials, where nothing listens.
    let repositories = Repositories::new("sha1");
    let url = "https://agent-user:SECRET-TOKEN@127.0.0.1:9/owner/repo.git".to_string();
    let head = repositories.head();

    // Act
    let errors = [
        RealGitClient
            .remote_branch_head(repositories.git_dir(), url.clone(), BRANCH.into())
            .await
            .map(|_| ()),
        RealGitClient
            .fetch_branch_tip(repositories.git_dir(), url.clone(), BRANCH.into())
            .await
            .map(|_| ()),
        RealGitClient
            .push_commit_with_lease(repositories.git_dir(), url, head, BRANCH.into(), None)
            .await
            .map(|_| ()),
    ];

    // Assert
    for error in errors {
        let error = error.expect_err("nothing listens");
        let message = format!("{error:?} {error}");
        assert!(message.contains("127.0.0.1"), "{message}");
        assert!(!message.contains("SECRET-TOKEN"), "{message}");
        assert!(!message.contains("agent-user"), "{message}");
    }
}

#[tokio::test]
async fn a_sha256_repository_pushes_to_a_sha256_remote() {
    // Arrange
    let repositories = Repositories::new("sha256");
    let head = repositories.head();

    // Act
    let pushed = RealGitClient
        .push_commit_with_lease(
            repositories.git_dir(),
            repositories.origin(),
            head,
            BRANCH.into(),
            None,
        )
        .await;

    // Assert
    assert_eq!(pushed.expect("pushed"), CommitPushOutcome::Pushed);
}

#[tokio::test]
async fn an_address_git_could_misread_or_a_folder_without_a_repository_is_refused() {
    // Arrange
    let repositories = Repositories::new("sha1");
    let outside = tempdir().expect("outside");
    let origin = repositories.origin();
    let cases = [
        (repositories.git_dir(), String::new()),
        (repositories.git_dir(), "--upload-pack=touch".to_string()),
        (repositories.git_dir(), format!("{origin}\nsecond")),
        (outside.path().to_path_buf(), origin.clone()),
        (repositories.local.join(".git/../.git"), origin),
    ];

    for (common_dir, url) in cases {
        // Act
        let opened = NetworkRepository::open(common_dir, &url).await;

        // Assert
        assert!(opened.is_err(), "{url:?}");
    }
}

#[test]
fn an_unknown_object_format_is_refused() {
    // Arrange
    let directory = tempdir().expect("directory");

    // Act
    let written = write_repository(directory.path(), "https://example.com/r.git", "md5");

    // Assert
    assert!(matches!(written, Err(GitError::OutputParse(_))));
}

#[test]
fn only_what_a_non_ssh_address_carries_before_its_host_is_secret() {
    // Arrange
    let cases: [(&str, &[&str]); 10] = [
        (
            "https://user:token@github.com/o/r.git",
            &["user:token", "token"],
        ),
        ("https://token@github.com/o/r.git", &["token"]),
        (
            "http://user:token@example.com/r.git",
            &["user:token", "token"],
        ),
        ("https://user:@github.com/o/r.git", &["user:"]),
        ("https://@github.com/o/r.git", &[]),
        ("https://github.com/o/r.git", &[]),
        ("https://github.com/o/a@b.git", &[]),
        ("ftp://user:pw@example.com/r.git", &["user:pw", "pw"]),
        ("ssh://git@github.com/o/r.git", &[]),
        ("git@github.com:o/r.git", &[]),
    ];

    for (url, expected) in cases {
        // Act
        let found = secrets(url);

        // Assert
        assert_eq!(found, expected, "{url}");
    }
}

#[tokio::test]
async fn a_repository_reading_objects_elsewhere_is_reported_and_never_reached_from() {
    // Arrange
    let plain = Repositories::new("sha1");
    let borrowing = Repositories::new("sha1");
    let fetching = Repositories::new("sha1");
    let info = |repositories: &Repositories| repositories.local.join(".git/objects/info");
    std::fs::write(
        info(&borrowing).join("alternates"),
        format!("{}\n", path(&borrowing.elsewhere.join("objects"))),
    )
    .expect("alternates");
    std::fs::write(
        info(&fetching).join("http-alternates"),
        "https://example.com/objects\n",
    )
    .expect("http alternates");

    // Act
    let mut found = Vec::new();
    for repositories in [&plain, &borrowing, &fetching] {
        found.push(
            RealGitClient
                .object_store_refusal(repositories.local.clone(), repositories.git_dir())
                .await
                .expect("read"),
        );
    }
    let pushed = RealGitClient
        .push_commit_with_lease(
            borrowing.git_dir(),
            borrowing.origin(),
            borrowing.head(),
            BRANCH.into(),
            None,
        )
        .await;
    let outside = tempdir().expect("outside");
    let unreadable = RealGitClient
        .object_store_refusal(outside.path().to_path_buf(), plain.git_dir())
        .await;

    // Assert
    assert_eq!(
        found,
        [
            None,
            Some(ObjectStoreRefusal::Alternates),
            Some(ObjectStoreRefusal::HttpAlternates)
        ]
    );
    assert!(
        matches!(pushed, Err(GitError::OutputParse(_))),
        "{pushed:?}"
    );
    assert_eq!(
        output(&borrowing.origin, &["for-each-ref", "refs/heads/wt"]),
        ""
    );
    assert!(unreadable.is_err());
}

#[tokio::test]
async fn a_network_command_names_no_alternate_object_directory() {
    // Arrange
    let repositories = Repositories::new("sha1");

    // Act
    let network = NetworkRepository::open(repositories.git_dir(), &repositories.origin())
        .await
        .expect("opened");
    let command = network.command(&["ls-remote"]);

    // Assert
    assert!(command.environment.contains(&(
        "GIT_ALTERNATE_OBJECT_DIRECTORIES".to_string(),
        String::new()
    )));
}

#[cfg(unix)]
#[tokio::test]
async fn linked_objects_or_another_common_directory_are_refused() {
    // Arrange: `objects` of one repository and `objects/info` of another
    // are links into a scratch repository; a third is checked against a
    // common directory the host did not record for it.
    let linked = Repositories::new("sha1");
    let linked_info = Repositories::new("sha1");
    let other = Repositories::new("sha1");
    let move_to_link = |from: PathBuf, to: PathBuf| {
        std::fs::rename(&from, &to).expect("moved");
        std::os::unix::fs::symlink(&to, &from).expect("linked");
    };
    move_to_link(
        linked.git_dir().join("objects"),
        linked.directory.path().join("moved-objects"),
    );
    move_to_link(
        linked_info.git_dir().join("objects/info"),
        linked_info.directory.path().join("moved-info"),
    );

    // Act
    let refusals = [
        RealGitClient
            .object_store_refusal(linked.local.clone(), linked.git_dir())
            .await,
        RealGitClient
            .object_store_refusal(linked_info.local.clone(), linked_info.git_dir())
            .await,
        RealGitClient
            .object_store_refusal(other.local.clone(), linked.git_dir())
            .await,
    ];
    let pushed = RealGitClient
        .push_commit_with_lease(
            linked.git_dir(),
            linked.origin(),
            linked.head(),
            BRANCH.into(),
            None,
        )
        .await;
    let recorded = RealGitClient
        .repository_common_dir(other.local.join("."))
        .await;

    // Assert
    assert_eq!(
        refusals.map(|refusal| refusal.expect("read")),
        [
            Some(ObjectStoreRefusal::LinkedObjects),
            Some(ObjectStoreRefusal::LinkedObjectsInfo),
            Some(ObjectStoreRefusal::OtherRepository {
                found: other.git_dir()
            }),
        ]
    );
    assert!(
        matches!(pushed, Err(GitError::OutputParse(_))),
        "{pushed:?}"
    );
    assert_eq!(recorded.expect("recorded"), other.git_dir());
}

/// How many objects the repository at `repo` holds, loose and packed.
fn object_count(repo: &Path) -> u64 {
    output(repo, &["count-objects", "-v"])
        .lines()
        .filter_map(|line| line.split_once(": "))
        .filter(|(key, _)| matches!(*key, "count" | "in-pack"))
        .map(|(_, value)| value.parse::<u64>().expect("number"))
        .sum()
}

#[tokio::test]
async fn a_fetch_negotiates_with_the_repository_s_branches_and_receives_only_what_is_new() {
    // Arrange: `origin` holds a long history the repository already has as
    // a remote-tracking branch, and then one commit more.
    let repositories = Repositories::new("sha1");
    let history = (0..60)
        .map(|index| {
            let message = format!("commit {index}");
            let parent = if index == 0 {
                "from refs/heads/main^0\n"
            } else {
                ""
            };

            format!(
                "commit refs/heads/main\ncommitter T <t@example.com> {index} +0000\ndata \
                 {}\n{message}\n{parent}M 100644 inline file{index}.txt\ndata 2\nx\n\n",
                message.len()
            )
        })
        .collect::<Vec<_>>()
        .concat();
    let mut importer = Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(&repositories.origin)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("fast-import runs");
    std::io::Write::write_all(
        &mut importer.stdin.take().expect("stdin"),
        history.as_bytes(),
    )
    .expect("history written");
    assert!(importer.wait().expect("fast-import ends").success());
    git(
        &repositories.local,
        &[
            "fetch",
            "-q",
            &repositories.origin(),
            "main:refs/remotes/origin/main",
        ],
    );
    let clone = repositories.directory.path().join("clone");
    git(
        repositories.directory.path(),
        &["clone", "-q", &repositories.origin(), path(&clone)],
    );
    git(
        &clone,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "theirs",
        ],
    );
    git(&clone, &["push", "-q", "origin", &format!("HEAD:{BRANCH}")]);
    let theirs = output(&clone, &["rev-parse", "HEAD"]);
    let before = object_count(&repositories.local);

    // Act
    let tip = RealGitClient
        .fetch_branch_tip(repositories.git_dir(), repositories.origin(), BRANCH.into())
        .await;

    // Assert
    assert_eq!(tip.expect("fetched"), Some(theirs));
    let received = object_count(&repositories.local) - before;
    assert!(received <= 5, "received {received} objects");
}

#[test]
fn a_message_shows_no_control_character_and_is_cut() {
    // Arrange
    let long = "x".repeat(1000);

    // Act
    let shown = super::printable("a\u{1b}[31mb\nc\td");
    let cut = super::printable(&long);

    // Assert
    assert_eq!(shown, "a[31mb cd");
    assert_eq!(cut.chars().count(), crate::REMOTE_LINES_MAX_CHARS);
}
