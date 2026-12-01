//! Pushes of one exact commit under an explicit lease, and the reads that
//! decide them, for branches the host publishes for graph nodes.
//!
//! Every push names the value it expects the remote branch to hold, never a
//! bare `--force-with-lease`, whose expectation is the remote-tracking ref
//! that any background `git fetch` moves. A push sends only its one refspec:
//! it pushes no submodule and no tag, signs nothing, sends no push option the
//! user configured, and refuses a remote configured as a mirror, one with
//! several URLs, and one whose push URL differs from the fetch URL its reads
//! use. Its status reading and its object ID and name checks also serve the
//! session push in `sync`, which pushes the session's own remote as the user
//! configured it and refuses none of these.
//!
//! Verified with Git 2.54 against a local bare remote, and to verify against
//! a real forge before first use: that Git prints the porcelain summaries
//! `[up to date]` and `[rejected] (stale info)` untranslated under
//! `LC_ALL=C`, and that a forge's server-side checks leave the lease's
//! answer unchanged.

use std::path::PathBuf;

use crate::GitError;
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
    /// The remote cannot be pushed to safely, so nothing was sent.
    RemoteRefused(RemoteRefusal),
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
}

/// Environment under which Git prints untranslated status words and
/// fetches no object on demand.
fn untranslated() -> Vec<(String, String)> {
    let mut environment = history_environment();
    environment.push(("LC_ALL".to_string(), "C".to_string()));

    environment
}

/// Pushes `commit` to `refs/heads/<remote_branch>` on `remote` only while
/// that branch holds `expected`: absent when `expected` is `None`, the
/// named commit otherwise. The commit is pushed by its object ID, whatever
/// the worktree checks out.
///
/// # Errors
/// Returns an error for a commit or expectation that is no full, non-zero
/// object ID, a remote or branch name that could be read as an option or a
/// refspec, and a push that fails for any reason other than the lease.
pub(crate) async fn push_commit_with_lease(
    repo_path: PathBuf,
    remote: String,
    commit: String,
    remote_branch: String,
    expected: Option<String>,
) -> Result<CommitPushOutcome, GitError> {
    push_commit_with_lease_with_runner(
        repo_path,
        (remote, commit, remote_branch, expected),
        &ProcessAsyncGitCommandRunner,
    )
    .await
}

/// See [`push_commit_with_lease`].
pub(crate) async fn push_commit_with_lease_with_runner(
    repo_path: PathBuf,
    (remote, commit, remote_branch, expected): (String, String, String, Option<String>),
    command_runner: &dyn AsyncGitCommandRunner,
) -> Result<CommitPushOutcome, GitError> {
    check_name("remote", &remote)?;
    check_name("remote branch", &remote_branch)?;
    check_object_id(&commit)?;
    if let Some(expected) = &expected {
        check_object_id(expected)?;
    }
    if let Some(refusal) = remote_refusal_with_runner(&repo_path, &remote, command_runner).await? {
        return Ok(CommitPushOutcome::RemoteRefused(refusal));
    }
    let destination = format!("refs/heads/{remote_branch}");
    let arguments = vec![
        "-c".to_string(),
        "core.commitGraph=false".to_string(),
        "-c".to_string(),
        "push.pushOption=".to_string(),
        "push".to_string(),
        "--porcelain".to_string(),
        "--no-recurse-submodules".to_string(),
        "--no-follow-tags".to_string(),
        "--no-signed".to_string(),
        format!(
            "--force-with-lease={destination}:{}",
            expected.unwrap_or_default()
        ),
        remote,
        format!("{commit}:{destination}"),
    ];
    let output = command_runner
        .run(AsyncGitCommand::new(repo_path, arguments).with_environment(untranslated()))
        .await?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    match push_status(&stdout, &destination) {
        Some(('=', "[up to date]")) => Ok(CommitPushOutcome::AlreadyThere),
        Some((' ' | '+' | '*', _)) if output.success() => Ok(CommitPushOutcome::Pushed),
        Some(('!', "[rejected] (stale info)")) => Ok(CommitPushOutcome::LeaseRefused),
        Some(('!', summary)) if summary.starts_with("[remote rejected]") => {
            Ok(CommitPushOutcome::Rejected {
                remote_lines: remote_lines(&String::from_utf8_lossy(&output.stderr)),
            })
        }
        _ => Err(GitError::CommandFailed {
            command: "git push --porcelain".to_string(),
            stderr: format!(
                "Git push of a commit failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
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

    Ok(None)
}

/// Returns the commit `refs/heads/<remote_branch>` holds on `remote`, as the
/// remote answers now, or `None` when the branch does not exist there.
///
/// # Errors
/// Returns an error for a remote or branch name that could be read as an
/// option, a remote that [`remote_refusal`] refuses, a failed
/// `git ls-remote`, and an answer that names no full object ID.
pub(crate) async fn remote_branch_head(
    repo_path: PathBuf,
    remote: String,
    remote_branch: String,
) -> Result<Option<String>, GitError> {
    remote_branch_head_with_runner(
        repo_path,
        remote,
        remote_branch,
        &ProcessAsyncGitCommandRunner,
    )
    .await
}

/// See [`remote_branch_head`].
pub(crate) async fn remote_branch_head_with_runner(
    repo_path: PathBuf,
    remote: String,
    remote_branch: String,
    command_runner: &dyn AsyncGitCommandRunner,
) -> Result<Option<String>, GitError> {
    check_name("remote", &remote)?;
    check_name("remote branch", &remote_branch)?;
    if remote_refusal_with_runner(&repo_path, &remote, command_runner)
        .await?
        .is_some()
    {
        return Err(GitError::OutputParse(
            "The remote is not one Agentty reads a pushed branch from".to_string(),
        ));
    }
    let destination = format!("refs/heads/{remote_branch}");
    let stdout = run_git_command_with_runner(
        AsyncGitCommand::new(
            repo_path,
            vec![
                "ls-remote".to_string(),
                "--heads".to_string(),
                remote,
                destination.clone(),
            ],
        ),
        "Git ls-remote failed",
        command_runner,
    )
    .await?;
    let head = stdout.lines().find_map(|line| {
        line.split_once('\t')
            .filter(|(_, reference)| *reference == destination)
            .map(|(commit, _)| commit.to_string())
    });
    if let Some(head) = &head {
        check_object_id(head)?;
    }

    Ok(head)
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
/// content a push of commits does not upload, by the attributes `commit`
/// itself holds, whatever is checked out.
///
/// # Errors
/// Returns an error for a commit that is no full object ID and when Git
/// cannot list the commit's files or their attributes.
pub(crate) async fn tracks_lfs_files(repo_path: PathBuf, commit: String) -> Result<bool, GitError> {
    check_object_id(&commit)?;
    let run = |arguments: Vec<String>, stdin: Option<Vec<u8>>| {
        let command = AsyncGitCommand::new(repo_path.clone(), arguments)
            .with_environment(history_environment());
        ProcessAsyncGitCommandRunner.run(match stdin {
            Some(stdin) => command.with_stdin(stdin),
            None => command,
        })
    };
    let files = run(
        ["ls-tree", "-r", "-z", "--name-only", &commit]
            .map(String::from)
            .to_vec(),
        None,
    )
    .await?;
    let attributes = run(
        [
            "check-attr",
            "-z",
            "--stdin",
            &format!("--source={commit}"),
            "filter",
        ]
        .map(String::from)
        .to_vec(),
        Some(files.stdout.clone()),
    )
    .await?;
    if !files.success() || !attributes.success() {
        return Err(GitError::CommandFailed {
            command: "git check-attr".to_string(),
            stderr: format!(
                "Git could not read the attributes of a commit: {}",
                String::from_utf8_lossy(&attributes.stderr).trim()
            ),
        });
    }

    // Records of path, attribute, and value, each ended by a NUL byte.
    Ok(attributes
        .stdout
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
