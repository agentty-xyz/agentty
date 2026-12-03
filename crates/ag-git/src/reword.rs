//! Rewording the messages of a branch's own commits: each commit above a
//! base is rebuilt from the object the host hashed itself, with its tree,
//! author, and committer kept and only its parent and message changed, and
//! the branch moves to the rebuilt head in one compare-and-set, so a crash
//! or a concurrent writer leaves either the old head or the new one and
//! never a mixture.
//!
//! Nothing here touches the index or the files of a worktree that has the
//! branch checked out: every rebuilt commit has the tree of the one it
//! replaces, so the checkout stays clean. The old commits stay in the
//! repository, unreachable, until Git collects them.

use std::path::{Path, PathBuf};

use crate::history::{Objects, commit_parents, headers_as_git_writes, read_objects, split_commit};
use crate::publish::check_object_id;
use crate::repo::{
    AsyncGitCommand, AsyncGitCommandRunner, ProcessAsyncGitCommandRunner,
    run_git_command_with_runner,
};
use crate::{GitError, MAX_RANGE_COMMITS};

/// What rewording the commits of a branch did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RewordOutcome {
    /// The branch holds `head` now: the rebuilt head, or the old one when
    /// no message differed.
    Reworded {
        /// The commit the branch holds now.
        head: String,
    },
    /// The branch no longer held the head the host read, so nothing
    /// changed.
    HeadMoved,
    /// The range is not a plain chain of single-parent commits written as
    /// Git writes them, or holds more commits, or larger ones, than the host
    /// reads, so nothing changed.
    Refused,
}

/// Rewords the commits from `base` to `head`, which `branch_ref` names, so
/// that the commit at each position of the chain, oldest first, has
/// `messages` at the same position, and moves the branch to the new head
/// only while it still holds `head`.
///
/// The commits are those [`crate::GitClient::read_commit_range`] lists, in
/// its order, each message in full as that read gives it. A commit whose
/// parent and message stay the same is kept as it is; one above a change is
/// rebuilt on its new parent. A signature does not survive a change of
/// message or parent, so a rebuilt commit is unsigned.
///
/// # Errors
/// Returns an error for a commit that is no full object ID, a branch that is
/// not under `refs/heads/`, a message list that does not have one message
/// per commit or holds a NUL byte, an object that does not hash to its ID,
/// a rebuilt head whose tree differs from the old head's, and a Git command
/// that fails otherwise than by the branch having moved.
pub(crate) async fn reword_commits(
    repo_path: PathBuf,
    branch_ref: String,
    base: String,
    head: String,
    messages: Vec<String>,
) -> Result<RewordOutcome, GitError> {
    reword_commits_with(
        &ProcessAsyncGitCommandRunner,
        &repo_path,
        &branch_ref,
        (&base, &head),
        &messages,
    )
    .await
}

/// See [`reword_commits`]; the commands that write run through `runner`.
async fn reword_commits_with(
    runner: &dyn AsyncGitCommandRunner,
    repo_path: &Path,
    branch_ref: &str,
    (base, head): (&str, &str),
    messages: &[String],
) -> Result<RewordOutcome, GitError> {
    check_object_id(base)?;
    check_object_id(head)?;
    check_branch_ref(branch_ref)?;
    if messages.iter().any(|message| message.contains('\0')) {
        return Err(GitError::OutputParse(
            "A commit message holds a NUL byte".to_string(),
        ));
    }
    let objects = match read_objects(repo_path, base, head, MAX_RANGE_COMMITS).await? {
        Objects::Read(objects) => objects,
        Objects::TooMany | Objects::TooLarge => return Ok(RewordOutcome::Refused),
    };
    if objects.len() != messages.len() {
        return Err(GitError::OutputParse(
            "Rewording needs one message for each commit of the range".to_string(),
        ));
    }
    // The commit below the current one as it was read, and as it is now.
    let mut old_below = base.to_string();
    let mut new_below = base.to_string();
    for ((commit, object), message) in objects.iter().zip(messages) {
        let (headers, old_message) = split_commit(object);
        let mut parents = commit_parents(object);
        let is_chain_link = headers_as_git_writes(headers)
            && parents.next() == Some(old_below.as_str())
            && parents.next().is_none();
        if !is_chain_link {
            return Ok(RewordOutcome::Refused);
        }
        let rebuilt = if new_below == old_below && old_message == message.as_bytes() {
            commit.clone()
        } else {
            write_commit(
                runner,
                repo_path,
                &rebuilt_commit(headers, &new_below, message),
            )
            .await?
        };
        old_below.clone_from(commit);
        new_below = rebuilt;
    }
    // The range read from `base` ends at `head` only when `head` is above
    // `base`; a head the base already holds has nothing to reword.
    if old_below != head {
        return Ok(RewordOutcome::Refused);
    }
    if new_below == head {
        return Ok(RewordOutcome::Reworded {
            head: head.to_string(),
        });
    }
    if !same_tree(runner, repo_path, &new_below, head).await? {
        return Err(GitError::OutputParse(
            "A reworded head does not hold the tree of the head it replaces".to_string(),
        ));
    }

    move_branch(runner, repo_path, branch_ref, (&new_below, head)).await
}

/// Refuses a branch that is not a plain name under `refs/heads/`, which
/// Git could read as an option or a revision.
fn check_branch_ref(branch_ref: &str) -> Result<(), GitError> {
    let is_branch = branch_ref.strip_prefix("refs/heads/").is_some_and(|name| {
        !name.is_empty()
            && !name.starts_with('-')
            && !name.contains("..")
            && !name.chars().any(char::is_whitespace)
    });
    if is_branch {
        return Ok(());
    }

    Err(GitError::OutputParse(
        "The branch to reword is not a name under `refs/heads/`".to_string(),
    ))
}

/// The bytes of a commit with `headers`, the headers of a commit of one
/// parent that Git wrote, above `parent` with `message`: its tree, author,
/// and committer lines are copied as they are, and a signature is dropped.
fn rebuilt_commit(headers: &[u8], parent: &str, message: &str) -> Vec<u8> {
    let mut lines = Vec::new();
    for line in headers.split(|byte| *byte == b'\n') {
        if line.starts_with(b"gpgsig") {
            break;
        }
        if line.starts_with(b"parent ") {
            continue;
        }
        lines.push(line.to_vec());
        if line.starts_with(b"tree ") {
            lines.push(format!("parent {parent}").into_bytes());
        }
    }
    let mut rebuilt = lines.join(&b'\n');
    rebuilt.extend_from_slice(b"\n\n");
    rebuilt.extend_from_slice(message.as_bytes());

    rebuilt
}

/// Writes `object` as a commit of the repository and returns its ID. Git
/// checks that the object is a well-formed commit.
async fn write_commit(
    runner: &dyn AsyncGitCommandRunner,
    repo_path: &Path,
    object: &[u8],
) -> Result<String, GitError> {
    let command = AsyncGitCommand::new(
        repo_path.to_path_buf(),
        ["hash-object", "-t", "commit", "-w", "--stdin"]
            .map(String::from)
            .to_vec(),
    )
    .with_stdin(object.to_vec());
    let written =
        run_git_command_with_runner(command, "Git could not write a reworded commit", runner)
            .await?;

    Ok(written.trim().to_string())
}

/// Whether the commits `first` and `second` hold the same tree.
async fn same_tree(
    runner: &dyn AsyncGitCommandRunner,
    repo_path: &Path,
    first: &str,
    second: &str,
) -> Result<bool, GitError> {
    let tree = |commit: &str| {
        run_git_command_with_runner(
            AsyncGitCommand::new(
                repo_path.to_path_buf(),
                ["rev-parse", "--verify", &format!("{commit}^{{tree}}")]
                    .map(String::from)
                    .to_vec(),
            ),
            "Git could not read the tree of a commit",
            runner,
        )
    };

    Ok(tree(first).await? == tree(second).await?)
}

/// Moves `branch_ref` from `old_head` to `new_head`, only while it holds
/// `old_head`.
async fn move_branch(
    runner: &dyn AsyncGitCommandRunner,
    repo_path: &Path,
    branch_ref: &str,
    (new_head, old_head): (&str, &str),
) -> Result<RewordOutcome, GitError> {
    let moved = run_git_command_with_runner(
        AsyncGitCommand::new(
            repo_path.to_path_buf(),
            [
                "update-ref",
                "-m",
                "Reword the commits of a node",
                branch_ref,
                new_head,
                old_head,
            ]
            .map(String::from)
            .to_vec(),
        ),
        "Git could not move the reworded branch",
        runner,
    )
    .await;
    let Err(error) = moved else {
        return Ok(RewordOutcome::Reworded {
            head: new_head.to_string(),
        });
    };
    // Only a branch that no longer holds the old head, or is gone, lost the
    // race; anything else is Git failing.
    let held = runner
        .run(AsyncGitCommand::new(
            repo_path.to_path_buf(),
            ["rev-parse", "--verify", "--quiet", branch_ref]
                .map(String::from)
                .to_vec(),
        ))
        .await?;
    if String::from_utf8_lossy(&held.stdout).trim() == old_head {
        return Err(error);
    }

    Ok(RewordOutcome::HeadMoved)
}

#[cfg(test)]
#[path = "reword_test.rs"]
mod tests;
