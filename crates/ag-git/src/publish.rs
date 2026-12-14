//! Pushes of one exact commit under an explicit lease, and the reads that
//! decide them, for branches the host publishes for graph nodes.
//!
//! Every push names the value it expects the remote branch to hold, never a
//! bare `--force-with-lease`, whose expectation is the remote-tracking ref
//! that any background `git fetch` moves. A push sends only its one refspec:
//! it pushes no submodule and no tag, signs nothing, and sends no push
//! option. The push and the remote reads reach one address the caller
//! passes, through a [`NetworkRepository`] that ignores the repository's
//! configuration; [`remote_refusal`] tells beforehand whether the remote
//! the repository configures is one to read that address from. Its status
//! reading and its object ID and name checks also serve the session push in
//! `sync`, which pushes the session's own remote as the user configured it
//! and refuses none of these.
//!
//! Verified with Git 2.54 against a local bare remote and, on 2026-12-03,
//! against GitHub: under `LC_ALL=C` Git prints `To <url>`, one porcelain line
//! for the destination, and `Done`. The line holds a flag,
//! `<commit>:refs/heads/<branch>`, and a summary, with a tab between them:
//! - `!` and `[rejected] (stale info)`, with exit 1 and `error: failed to push
//!   some refs to '<url>'` on standard error, for a branch that is not where
//!   the lease expected it, also when the lease expects no branch and one
//!   exists;
//! - `=` and `[up to date]`, with exit 0, for a branch that already holds the
//!   commit, whatever the lease expected;
//! - a space and `<old>..<new>`, or `*` and `[new branch]`, for a push the
//!   lease allows; one that creates a branch on GitHub also prints `remote:`
//!   lines that offer a pull request.
//!
//! GitHub's own checks changed neither `[rejected] (stale info)` nor `[up to
//! date]`. GitLab 19.7.0-pre answered with both and the same exit statuses on
//! 2026-12-04; a push that creates a branch there prints `remote: To create a
//! merge request for <branch>, visit:` and a link.

use std::path::PathBuf;

use crate::GitError;
use crate::network::{
    NETWORK_REMOTE, NetworkRepository, repository_common_dir, write_host_repository,
};
use crate::repo::{
    AsyncGitCommand, AsyncGitCommandRunner, ProcessAsyncGitCommandRunner,
    run_git_command_with_runner, run_history_git_command,
};

/// What a push of one exact commit under an explicit lease did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommitPushOutcome {
    /// The remote branch now holds the commit.
    Pushed,
    /// The remote branch held the commit when Git compared it, so nothing
    /// was sent. Git decides this before it checks the lease, so it proves
    /// only that the branch holds the commit, not that it held the expected
    /// value.
    AlreadyThere,
    /// The remote branch did not hold the expected value, so nothing
    /// changed: it exists where none was expected, it is missing where one
    /// was, or someone else moved it.
    LeaseRefused,
    /// The remote refused the update, for a reason of its own such as a
    /// hook or a protection rule, so the branch did not change.
    Rejected {
        /// What the remote said, from its `remote:` lines, without control
        /// characters and at most [`REMOTE_LINES_MAX_CHARS`] characters.
        remote_lines: String,
    },
}

/// Characters of a remote's own answer a rejected push keeps.
pub const REMOTE_LINES_MAX_CHARS: usize = 400;

/// The `remote:` lines of a push's error output, joined, without control
/// characters, and cut to [`REMOTE_LINES_MAX_CHARS`] characters.
fn remote_lines(stderr: &str) -> String {
    stderr
        .lines()
        .filter_map(|line| line.strip_prefix("remote:"))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|character| !character.is_control())
        .take(REMOTE_LINES_MAX_CHARS)
        .collect()
}

/// Why a remote is not one the host pushes to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteRefusal {
    /// No `remote.<name>.url` is configured, so Git would read the name as a
    /// local path.
    NotConfigured,
    /// Pushes go to another URL than the one reads come from, through
    /// `pushurl` or `pushInsteadOf`, so a read could not check a push.
    PushUrlDiffers,
    /// The remote has several fetch or push URLs, and a push would go to
    /// each of them.
    SeveralUrls,
    /// The remote is configured as a mirror, so a push would send every ref.
    Mirror,
    /// The remote names a remote helper through `remote.<name>.vcs`, a
    /// program Git would hand the push to.
    RemoteHelper,
    /// The remote's address is neither HTTPS, SSH, nor a local path, such
    /// as `http://`, `git://`, or a `<transport>::` address naming a program
    /// to run, which the host never speaks.
    UnsafeAddress,
}

/// Pushes `commit` to `refs/heads/<remote_branch>` at `url` only while
/// that branch holds `expected`: absent when `expected` is `None`, the
/// named commit otherwise. The commit is pushed by its object ID from the
/// objects of the common Git directory `common_dir`, as the host recorded
/// it, through a [`NetworkRepository`], so nothing the repository
/// configures takes part.
///
/// # Errors
/// Returns an error for a commit or expectation that is no full, non-zero
/// object ID, a branch name that could be read as an option or a refspec,
/// an address [`NetworkRepository::open`] refuses, and a push that fails for
/// any reason other than the lease or the remote's rejection.
pub(crate) async fn push_commit_with_lease(
    common_dir: PathBuf,
    url: String,
    commit: String,
    remote_branch: String,
    expected: Option<String>,
) -> Result<CommitPushOutcome, GitError> {
    check_name("remote branch", &remote_branch)?;
    check_object_id(&commit)?;
    if let Some(expected) = &expected {
        check_object_id(expected)?;
    }
    let network = NetworkRepository::open(common_dir, &url).await?;
    let destination = format!("refs/heads/{remote_branch}");
    let lease = format!(
        "--force-with-lease={destination}:{}",
        expected.unwrap_or_default()
    );
    let refspec = format!("{commit}:{destination}");
    let output = ProcessAsyncGitCommandRunner
        .run(network.command(&[
            "-c",
            "push.pushOption=",
            "push",
            "--porcelain",
            "--no-recurse-submodules",
            "--no-follow-tags",
            "--no-signed",
            &lease,
            "--",
            NETWORK_REMOTE,
            &refspec,
        ]))
        .await?;

    push_answer(
        &String::from_utf8_lossy(&output.stdout),
        &network.redact(&String::from_utf8_lossy(&output.stderr)),
        output.success(),
        &destination,
    )
}

/// What a push of one commit to `destination` did, from Git's porcelain
/// `stdout`, its `stderr` with the address's secrets removed, and whether
/// it exited successfully. Only the exact status of the destination is an
/// outcome; anything else is an error.
///
/// # Errors
/// Returns an error for any status but those of an outcome.
pub(crate) fn push_answer(
    stdout: &str,
    stderr: &str,
    success: bool,
    destination: &str,
) -> Result<CommitPushOutcome, GitError> {
    match push_status(stdout, destination) {
        Some(('=', "[up to date]")) => Ok(CommitPushOutcome::AlreadyThere),
        Some((' ' | '+' | '*', _)) if success => Ok(CommitPushOutcome::Pushed),
        Some(('!', "[rejected] (stale info)")) => Ok(CommitPushOutcome::LeaseRefused),
        Some(('!', summary)) if summary.starts_with("[remote rejected]") => {
            Ok(CommitPushOutcome::Rejected {
                remote_lines: remote_lines(stderr),
            })
        }
        _ => Err(GitError::CommandFailed {
            command: "git push --porcelain".to_string(),
            stderr: format!("Git push of a commit failed: {}", stderr.trim()),
        }),
    }
}

/// The porcelain flag and summary Git printed for `destination`.
pub(crate) fn push_status<'output>(
    output: &'output str,
    destination: &str,
) -> Option<(char, &'output str)> {
    output.lines().find_map(|line| {
        let mut fields = line.split('\t');
        let flag = fields.next()?.chars().next()?;
        let refs = fields.next()?;
        let summary = fields.next().unwrap_or_default();

        refs.split_once(':')
            .filter(|(_, target)| *target == destination)
            .map(|_| (flag, summary))
    })
}

/// Returns why `remote` of the repository at `repo_path` is not one the
/// host pushes to, or `None` when it is: a configured remote, not a mirror,
/// with one fetch URL and one push URL, the same.
///
/// # Errors
/// Returns an error for a name Git could read as an option and when Git
/// cannot read the remote's configuration.
pub(crate) async fn remote_refusal(
    repo_path: PathBuf,
    remote: String,
) -> Result<Option<RemoteRefusal>, GitError> {
    check_name("remote", &remote)?;

    remote_refusal_with_runner(&repo_path, &remote, &ProcessAsyncGitCommandRunner).await
}

/// See [`remote_refusal`].
async fn remote_refusal_with_runner(
    repo_path: &std::path::Path,
    remote: &str,
    command_runner: &dyn AsyncGitCommandRunner,
) -> Result<Option<RemoteRefusal>, GitError> {
    let read = |arguments: Vec<String>| {
        command_runner.run(AsyncGitCommand::new(repo_path.to_path_buf(), arguments))
    };
    let configured = read(vec![
        "config".to_string(),
        "--get".to_string(),
        format!("remote.{remote}.url"),
    ])
    .await?;
    if !configured.success() {
        return Ok(Some(RemoteRefusal::NotConfigured));
    }
    let mirror = read(vec![
        "config".to_string(),
        "--type=bool".to_string(),
        "--get".to_string(),
        format!("remote.{remote}.mirror"),
    ])
    .await?;
    if String::from_utf8_lossy(&mirror.stdout).trim() == "true" {
        return Ok(Some(RemoteRefusal::Mirror));
    }
    let helper = read(vec![
        "config".to_string(),
        "--get".to_string(),
        format!("remote.{remote}.vcs"),
    ])
    .await?;
    if helper.success() {
        return Ok(Some(RemoteRefusal::RemoteHelper));
    }
    let url = |push: bool| {
        let mut arguments = vec![
            "remote".to_string(),
            "get-url".to_string(),
            "--all".to_string(),
        ];
        if push {
            arguments.push("--push".to_string());
        }
        arguments.push(remote.to_string());

        run_git_command_with_runner(
            AsyncGitCommand::new(repo_path.to_path_buf(), arguments),
            "Git could not read the remote's URL",
            command_runner,
        )
    };
    let fetch_urls = url(false).await?;
    let push_urls = url(true).await?;
    if fetch_urls.trim().lines().count() != 1 || push_urls.trim().lines().count() != 1 {
        return Ok(Some(RemoteRefusal::SeveralUrls));
    }
    if fetch_urls.trim() != push_urls.trim() {
        return Ok(Some(RemoteRefusal::PushUrlDiffers));
    }
    if !is_spoken_address(fetch_urls.trim()) {
        return Ok(Some(RemoteRefusal::UnsafeAddress));
    }

    Ok(None)
}

/// Returns the commit `refs/heads/<remote_branch>` holds at `url`, as the
/// remote answers now through a [`NetworkRepository`], or `None` when the
/// branch does not exist there.
///
/// # Errors
/// Returns an error for a branch name that could be read as an option, an
/// address [`NetworkRepository::open`] refuses, a failed `git ls-remote`,
/// and an answer that names no full object ID.
pub(crate) async fn remote_branch_head(
    common_dir: PathBuf,
    url: String,
    remote_branch: String,
) -> Result<Option<String>, GitError> {
    check_name("remote branch", &remote_branch)?;
    let network = NetworkRepository::open(common_dir, &url).await?;

    advertised_head(&network, &remote_branch).await
}

/// Returns the commit `refs/heads/<remote_branch>` holds at `url`, fetched
/// by its ID into the repository's objects through a [`NetworkRepository`],
/// or `None` when the branch does not exist there. No ref and no
/// `FETCH_HEAD` is written in the repository.
///
/// # Errors
/// Returns what [`remote_branch_head`] returns, and an error when the
/// fetch fails.
pub(crate) async fn fetch_branch_tip(
    common_dir: PathBuf,
    url: String,
    remote_branch: String,
) -> Result<Option<String>, GitError> {
    check_name("remote branch", &remote_branch)?;
    let network = NetworkRepository::open(common_dir, &url).await?;
    let Some(tip) = advertised_head(&network, &remote_branch).await? else {
        return Ok(None);
    };
    let output = network.fetch(&[&tip]).await?;
    if !output.success {
        return Err(network_failure(
            "git fetch",
            &network,
            output.stderr.as_bytes(),
        ));
    }

    Ok(Some(tip))
}

/// What `network`'s remote advertises for `refs/heads/<remote_branch>`.
async fn advertised_head(
    network: &NetworkRepository,
    remote_branch: &str,
) -> Result<Option<String>, GitError> {
    let destination = format!("refs/heads/{remote_branch}");
    let output = ProcessAsyncGitCommandRunner
        .run(network.command(&["ls-remote", "--heads", "--", NETWORK_REMOTE, &destination]))
        .await?;
    if !output.success() {
        return Err(network_failure("git ls-remote", network, &output.stderr));
    }
    let head = String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| {
            line.split_once('\t')
                .filter(|(_, reference)| *reference == destination)
                .map(|(commit, _)| commit.to_string())
        });
    if let Some(head) = &head {
        check_object_id(head)?;
    }

    Ok(head)
}

/// The error of a network `command` that failed with `stderr`, without the
/// secrets `network`'s address carries.
fn network_failure(command: &str, network: &NetworkRepository, stderr: &[u8]) -> GitError {
    GitError::CommandFailed {
        command: command.to_string(),
        stderr: format!(
            "Git could not reach the remote: {}",
            crate::network::printable(&network.redact(String::from_utf8_lossy(stderr).trim()))
        ),
    }
}

/// Returns whether `ancestor` is `descendant` or one of its ancestors in the
/// local repository: a commit it does not have, such as a remote tip not
/// fetched yet, is an error.
///
/// # Errors
/// Returns an error for a commit that is no full object ID and when Git
/// cannot decide, such as for a commit the repository does not have.
pub(crate) async fn is_ancestor(
    repo_path: PathBuf,
    ancestor: String,
    descendant: String,
) -> Result<bool, GitError> {
    check_object_id(&ancestor)?;
    check_object_id(&descendant)?;
    let output = ProcessAsyncGitCommandRunner
        .run(
            AsyncGitCommand::new(
                repo_path,
                vec![
                    "-c".to_string(),
                    "core.commitGraph=false".to_string(),
                    "merge-base".to_string(),
                    "--is-ancestor".to_string(),
                    ancestor,
                    descendant,
                ],
            )
            .with_environment(history_environment()),
        )
        .await?;
    match output.exit_code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(GitError::CommandFailed {
            command: "git merge-base --is-ancestor".to_string(),
            stderr: format!(
                "Git could not compare the commits: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        }),
    }
}

/// Returns whether `commit` stores a file through the Git LFS filter, whose
/// content a push of commits does not upload, by the `.gitattributes` files
/// `commit` itself holds, whatever is checked out.
///
/// An agent can write the repository's `info/attributes` and its
/// configuration, either of which could hide the filter, so the commit is
/// read into a throwaway index of a host-owned bare repository that uses
/// the repository's objects. No attributes file outside the commit takes
/// part: not the repository's, not the global one, and not the system one.
/// Git before 2.40 has no `check-attr --source`, so the index stands in for
/// it.
///
/// # Errors
/// Returns an error for a commit that is no full object ID and when Git
/// cannot read the commit's files or their attributes.
pub(crate) async fn tracks_lfs_files(repo_path: PathBuf, commit: String) -> Result<bool, GitError> {
    tracks_lfs_files_with_environment(repo_path, commit, Vec::new()).await
}

/// [`tracks_lfs_files`] with `host_environment` added to every Git command,
/// as the host's own environment, such as its home folder, would be.
async fn tracks_lfs_files_with_environment(
    repo_path: PathBuf,
    commit: String,
    host_environment: Vec<(String, String)>,
) -> Result<bool, GitError> {
    check_object_id(&commit)?;
    let common_dir = repository_common_dir(repo_path).await?;
    let directory = tempfile::Builder::new()
        .prefix("agentty-attributes-")
        .tempdir()?;
    let no_attributes = directory.path().join("no-attributes");
    tokio::fs::write(&no_attributes, "").await?;
    let quoted = no_attributes
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    write_host_repository(
        directory.path(),
        &common_dir,
        &format!("[core]\n\tattributesFile = \"{quoted}\"\n"),
    )
    .await?;
    let path = |path: &std::path::Path| path.to_string_lossy().into_owned();
    let mut environment = host_environment;
    environment.extend([
        ("GIT_DIR".to_string(), path(directory.path())),
        (
            "GIT_INDEX_FILE".to_string(),
            path(&directory.path().join("index")),
        ),
        (
            "GIT_OBJECT_DIRECTORY".to_string(),
            path(&common_dir.join("objects")),
        ),
        (
            "GIT_ALTERNATE_OBJECT_DIRECTORIES".to_string(),
            String::new(),
        ),
        ("GIT_ATTR_NOSYSTEM".to_string(), "1".to_string()),
        ("GIT_NO_LAZY_FETCH".to_string(), "1".to_string()),
    ]);
    let run = |arguments: &[&str], stdin: Option<Vec<u8>>| {
        let command = AsyncGitCommand::new(
            directory.path().to_path_buf(),
            arguments
                .iter()
                .map(|argument| (*argument).to_string())
                .collect(),
        )
        .with_environment(environment.clone());
        let invocation = format!("git {}", arguments[0]);
        async move {
            let output = ProcessAsyncGitCommandRunner
                .run(match stdin {
                    Some(stdin) => command.with_stdin(stdin),
                    None => command,
                })
                .await?;
            if output.success() {
                return Ok(output.stdout);
            }

            Err(GitError::CommandFailed {
                command: invocation,
                stderr: format!(
                    "Git could not read the attributes of a commit: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            })
        }
    };
    run(&["read-tree", &commit], None).await?;
    let files = run(&["ls-files", "-z"], None).await?;
    let attributes = run(
        &["check-attr", "--cached", "-z", "--stdin", "filter"],
        Some(files),
    )
    .await?;

    // Records of path, attribute, and value, each ended by a NUL byte.
    Ok(attributes
        .split(|byte| *byte == 0)
        .skip(2)
        .step_by(3)
        .any(|value| value == b"lfs"))
}

/// Environment for host reads of history: no object fetched on demand,
/// which would run what the repository configures.
fn history_environment() -> Vec<(String, String)> {
    vec![("GIT_NO_LAZY_FETCH".to_string(), "1".to_string())]
}

/// Returns whether `repo_path` is shallow: commits its `shallow` file names
/// read as having no parents, so history read there can end early.
///
/// # Errors
/// Returns an error when Git cannot tell.
pub(crate) async fn is_shallow_repository(repo_path: PathBuf) -> Result<bool, GitError> {
    let answer = run_history_git_command(
        repo_path,
        vec![
            "rev-parse".to_string(),
            "--is-shallow-repository".to_string(),
        ],
        "Git could not tell whether the repository is shallow".to_string(),
    )
    .await?;

    parse_shallow_answer(&answer)
}

/// Reads Git's `true` or `false` answer to `--is-shallow-repository`.
fn parse_shallow_answer(answer: &str) -> Result<bool, GitError> {
    match answer.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(GitError::OutputParse(format!(
            "Git answered `{other}` to whether the repository is shallow"
        ))),
    }
}

/// Whether `url` is an address the host speaks: HTTPS, SSH, either as a
/// URL or in the `user@host:path` form, or a local path, which a remote
/// the user consented to on a forge never is.
pub(crate) fn is_spoken_address(url: &str) -> bool {
    match url.split_once("://") {
        Some((scheme, _)) => matches!(scheme, "https" | "ssh"),
        None => !url.contains("::") && !url.starts_with('-'),
    }
}

/// Refuses anything but a full object ID: 40 or 64 lowercase hex digits,
/// not all zero, which Git reads as deleting the destination.
pub(crate) fn check_object_id(object_id: &str) -> Result<(), GitError> {
    let is_object_id = matches!(object_id.len(), 40 | 64)
        && object_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && object_id.bytes().any(|byte| byte != b'0');
    if is_object_id {
        return Ok(());
    }

    Err(GitError::OutputParse(
        "A pushed or expected commit must be a full, non-zero object ID".to_string(),
    ))
}

/// Refuses a remote or branch name that Git could read as an option, a
/// refspec, or a revision range.
pub(crate) fn check_name(kind: &str, name: &str) -> Result<(), GitError> {
    let is_plain = !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("..")
        && !name
            .chars()
            .any(|character| character.is_whitespace() || ":^~?*[\\".contains(character));
    if is_plain {
        return Ok(());
    }

    Err(GitError::OutputParse(format!(
        "The {kind} name is not one Agentty pushes to"
    )))
}

#[cfg(test)]
#[path = "publish_test.rs"]
mod tests;
