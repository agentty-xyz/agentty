//! Reading a range of commits as the objects a push would send, verified
//! by the host itself: each object hashes to its ID, and the set read is
//! closed under its parents down to the base. What Git's caches and files
//! say about parents (a commit-graph, `shallow`, grafts, replacements) and
//! what it returns for an ID are trusted for nothing the host judges.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use sha1::{Digest, Sha1};
use sha2::Sha256;

use crate::GitError;
use crate::publish::check_object_id;
use crate::repo::{
    AsyncGitCommand, AsyncGitCommandRunner, ProcessAsyncGitCommandRunner,
    run_git_command_with_runner,
};

/// Commits a range may hold to be read; one with more is not published.
pub const MAX_RANGE_COMMITS: usize = 1_000;

/// Commits [`GitClient::commit_reaches`] reads at most between two
/// commits; farther apart, it does not answer.
///
/// [`GitClient::commit_reaches`]: crate::GitClient::commit_reaches
pub const MAX_REACH_COMMITS: usize = 10_000;

/// Bytes `cat-file --batch` writes around each object: its header line and
/// the line feed after it.
const BATCH_HEADER_BYTES: usize = 128;

/// Bytes a commit object may take to be read. The cleaners keep 4,000
/// characters, so a larger commit is never in its cleaned form; a signature
/// takes a few kilobytes.
pub const MAX_COMMIT_BYTES: usize = 64 * 1024;

/// The name and email Git records for who wrote or committed a commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitIdentity {
    /// The name, as Git writes it before the email.
    pub name: String,
    /// The email, as Git writes it between `<` and `>`.
    pub email: String,
}

/// One commit of a range, read and verified by the host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RangeCommit {
    /// Its object ID.
    pub id: String,
    /// Who wrote it, as its `author` header names them; `None` when that
    /// header names no `name <email>`.
    pub author: Option<CommitIdentity>,
    /// Who committed it, as its `committer` header names them; `None` when
    /// that header names no `name <email>`.
    pub committer: Option<CommitIdentity>,
    /// Its message.
    pub message: CommitMessage,
}

/// One commit's message as its object holds it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommitMessage {
    /// UTF-8 text without a NUL byte, in a commit whose headers are those
    /// Git writes for a commit, in Git's order, with no carriage return.
    Text(String),
    /// A commit a forge could show otherwise than it reads here: one with
    /// another header, such as an encoding, a header out of place, a
    /// carriage return or NUL byte among its headers, or a message holding
    /// a NUL byte or bytes that are not UTF-8.
    Opaque,
}

/// What a range of commits holds, read and verified by the host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommitRange {
    /// Every commit from the base to the head, oldest first.
    Commits(Vec<RangeCommit>),
    /// The range holds more than [`MAX_RANGE_COMMITS`] commits.
    TooManyCommits,
    /// A commit in it is larger than [`MAX_COMMIT_BYTES`].
    CommitTooLarge,
    /// A commit in it names a parent that is neither in the range nor the
    /// base, so the history reaches below the base another way.
    ReachesBelowBase,
}

/// Whether one commit reaches another through its parents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommitReach {
    /// It does.
    Reaches,
    /// It does not.
    DoesNotReach,
    /// More than [`MAX_REACH_COMMITS`] commits, or one larger than
    /// [`MAX_COMMIT_BYTES`], lie between them, so the host did not read.
    TooFar,
}

/// Reads the commits `head` reaches and `base` does not.
///
/// Git lists the range and answers sizes and objects; the host then hashes
/// every object and requires it to match its ID, reads each commit's
/// parents from those bytes, and requires every parent to be in the range
/// or the base, and the head to be in it. The reads use no commit-graph
/// file and fetch no missing object, which would run what the repository
/// configures.
///
/// # Errors
/// Returns an error for a commit that is no full object ID, when Git
/// cannot list or read the range, when it answers otherwise than one commit
/// object per commit, and for an object whose bytes do not hash to its ID.
pub(crate) async fn read_commit_range(
    repo_path: PathBuf,
    base: String,
    head: String,
) -> Result<CommitRange, GitError> {
    match read_objects(&repo_path, &base, &head, MAX_RANGE_COMMITS).await? {
        Objects::Read(objects) => Ok(judge_range(&objects, (&base, &head))),
        Objects::TooMany => Ok(CommitRange::TooManyCommits),
        Objects::TooLarge => Ok(CommitRange::CommitTooLarge),
    }
}

/// Whether `head` reaches `base` through its parents, read from objects the
/// host hashed itself, so no commit-graph, `shallow` file, graft,
/// replacement, or swapped object can make Git's answer differ from what
/// the commits record.
///
/// # Errors
/// Returns an error for a commit that is no full object ID, when Git
/// cannot list or read the commits, and for an object whose bytes do not
/// hash to its ID.
pub(crate) async fn commit_reaches(
    repo_path: PathBuf,
    base: String,
    head: String,
) -> Result<CommitReach, GitError> {
    if base == head {
        check_object_id(&base)?;

        return Ok(CommitReach::Reaches);
    }
    let objects = match read_objects(&repo_path, &base, &head, MAX_REACH_COMMITS).await? {
        Objects::Read(objects) => objects,
        Objects::TooMany | Objects::TooLarge => return Ok(CommitReach::TooFar),
    };
    let parents = objects
        .iter()
        .map(|(commit, object)| (commit.as_str(), commit_parents(object).collect::<Vec<_>>()))
        .collect::<std::collections::HashMap<_, _>>();
    let mut seen = HashSet::new();
    let mut walk = vec![head.as_str()];
    while let Some(commit) = walk.pop() {
        if commit == base {
            return Ok(CommitReach::Reaches);
        }
        if seen.insert(commit) {
            walk.extend(parents.get(commit).into_iter().flatten().copied());
        }
    }

    Ok(CommitReach::DoesNotReach)
}

/// What a bounded read of the commits `head` reaches and `base` does not
/// found.
pub(crate) enum Objects {
    /// Each commit's ID with its object, oldest first (parents before
    /// children), every object hashed to its ID.
    Read(Vec<(String, Vec<u8>)>),
    /// More commits than the bound.
    TooMany,
    /// A commit larger than [`MAX_COMMIT_BYTES`].
    TooLarge,
}

/// Lists the commits `head` reaches and `base` does not, at most
/// `max_commits` of them, asks their sizes, reads them, and requires each
/// to hash to its ID.
pub(crate) async fn read_objects(
    repo_path: &Path,
    base: &str,
    head: &str,
    max_commits: usize,
) -> Result<Objects, GitError> {
    check_object_id(base)?;
    check_object_id(head)?;
    let listed = run_git_command_with_runner(
        history_read(
            repo_path,
            &[
                "rev-list",
                "--reverse",
                "--topo-order",
                &format!("--max-count={}", max_commits + 1),
                &format!("{base}..{head}"),
                "--",
            ],
            None,
        ),
        "Git could not list the commits to publish",
        &ProcessAsyncGitCommandRunner,
    )
    .await?;
    let commits = listed.lines().collect::<Vec<_>>();
    if commits.len() > max_commits {
        return Ok(Objects::TooMany);
    }
    if commits.is_empty() {
        return Ok(Objects::Read(Vec::new()));
    }
    let mut requests = commits.join("\n");
    requests.push('\n');
    let sizes = ProcessAsyncGitCommandRunner
        .run(history_read(
            repo_path,
            &["cat-file", "--batch-check"],
            Some(requests.clone()),
        ))
        .await?;
    if parse_commit_sizes(&sizes.stdout, &commits)?
        .iter()
        .any(|size| *size > MAX_COMMIT_BYTES)
    {
        return Ok(Objects::TooLarge);
    }
    // An object can change between the two commands, so the answer is held
    // to the bound for every commit, and each object to its own below.
    let batch_bound = commits
        .len()
        .saturating_mul(MAX_COMMIT_BYTES + BATCH_HEADER_BYTES);
    let batch = ProcessAsyncGitCommandRunner
        .run(
            history_read(repo_path, &["cat-file", "--batch"], Some(requests))
                .with_max_stdout(batch_bound),
        )
        .await?;

    // A failed read cannot answer with every commit, which the parse needs.
    let objects = parse_commit_batch(&batch.stdout, &commits)?;
    commits
        .iter()
        .zip(objects)
        .map(|(commit, object)| {
            if commit_object_id(object, commit.len()) == *commit {
                Ok(((*commit).to_string(), object.to_vec()))
            } else {
                Err(GitError::OutputParse(format!(
                    "The object Git read for commit {commit} does not hash to its ID"
                )))
            }
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Objects::Read)
}

/// A Git command that reads history without a commit-graph file, given
/// `stdin` when there is one. Like every host Git command, it fetches no
/// missing object.
fn history_read(repo_path: &Path, arguments: &[&str], stdin: Option<String>) -> AsyncGitCommand {
    let mut command_arguments = vec!["-c".to_string(), "core.commitGraph=false".to_string()];
    command_arguments.extend(arguments.iter().map(ToString::to_string));
    let command = AsyncGitCommand::new(repo_path.to_path_buf(), command_arguments);

    match stdin {
        Some(stdin) => command.with_stdin(stdin.into_bytes()),
        None => command,
    }
}

/// The error for an answer that is not one commit object per commit.
fn unexpected() -> GitError {
    GitError::OutputParse("Git did not answer with each commit".to_string())
}

/// Reads `git cat-file --batch-check` output for `commits`: one
/// `<id> commit <size>` line each, in order, and nothing after them.
fn parse_commit_sizes(batch: &[u8], commits: &[&str]) -> Result<Vec<usize>, GitError> {
    let text = std::str::from_utf8(batch).map_err(|_| unexpected())?;
    let lines = text.lines().collect::<Vec<_>>();
    if lines.len() != commits.len() {
        return Err(unexpected());
    }

    lines
        .iter()
        .zip(commits)
        .map(|(line, commit)| object_size(line, commit))
        .collect()
}

/// Reads the size from a batch header line about `commit`.
fn object_size(line: &str, commit: &str) -> Result<usize, GitError> {
    match line.split(' ').collect::<Vec<_>>()[..] {
        [object, "commit", size] if object == commit => size.parse().map_err(|_| unexpected()),
        _ => Err(unexpected()),
    }
}

/// Reads `git cat-file --batch` output for `commits`: one header line, the
/// object, and a line feed for each, in order, and nothing after them.
fn parse_commit_batch<'batch>(
    batch: &'batch [u8],
    commits: &[&str],
) -> Result<Vec<&'batch [u8]>, GitError> {
    let mut rest = batch;
    let mut objects = Vec::with_capacity(commits.len());
    for commit in commits {
        let header_end = rest
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or_else(unexpected)?;
        let header = std::str::from_utf8(&rest[..header_end]).map_err(|_| unexpected())?;
        let size = object_size(header, commit)?;
        if size > MAX_COMMIT_BYTES {
            return Err(unexpected());
        }
        let object_end = header_end
            .checked_add(1)
            .and_then(|start| start.checked_add(size))
            .ok_or_else(unexpected)?;
        if rest.get(object_end) != Some(&b'\n') {
            return Err(unexpected());
        }
        objects.push(&rest[header_end + 1..object_end]);
        rest = &rest[object_end + 1..];
    }
    if !rest.is_empty() {
        return Err(unexpected());
    }

    Ok(objects)
}

/// Judges `objects`, each a commit's ID with its hashed object: every
/// parent must be another of them or `base`, and `head` must be among them.
fn judge_range(objects: &[(String, Vec<u8>)], (base, head): (&str, &str)) -> CommitRange {
    let listed = objects
        .iter()
        .map(|(commit, _)| commit.as_str())
        .collect::<HashSet<_>>();
    if !objects.is_empty() && !listed.contains(head) {
        return CommitRange::ReachesBelowBase;
    }
    let mut commits = Vec::with_capacity(objects.len());
    for (id, object) in objects {
        if commit_parents(object).any(|parent| parent != base && !listed.contains(parent)) {
            return CommitRange::ReachesBelowBase;
        }
        let (headers, message) = split_commit(object);
        commits.push(RangeCommit {
            id: id.clone(),
            author: header_identity(headers, b"author "),
            committer: header_identity(headers, b"committer "),
            message: commit_message(headers, message),
        });
    }

    CommitRange::Commits(commits)
}

/// The identity the first header of `headers` starting with `prefix`
/// names, from `name <email> time zone`: the name before the last `<`,
/// without the space Git writes after it, and the email up to the `>`
/// after that.
fn header_identity(headers: &[u8], prefix: &[u8]) -> Option<CommitIdentity> {
    let value = headers
        .split(|byte| *byte == b'\n')
        .find_map(|line| line.strip_prefix(prefix))?;
    let value = std::str::from_utf8(value).ok()?;
    let (name, rest) = value.rsplit_once('<')?;
    let (email, _) = rest.split_once('>')?;

    Some(CommitIdentity {
        name: name.strip_suffix(' ').unwrap_or(name).to_string(),
        email: email.to_string(),
    })
}

/// The parents a raw commit names in its headers.
pub(crate) fn commit_parents(object: &[u8]) -> impl Iterator<Item = &str> {
    split_commit(object)
        .0
        .split(|byte| *byte == b'\n')
        .filter_map(|line| line.strip_prefix(b"parent "))
        .map(|parent| std::str::from_utf8(parent).unwrap_or_default())
}

/// The ID of a commit object holding `object`, in the hash its
/// repository's IDs of `id_length` hexadecimal digits name.
fn commit_object_id(object: &[u8], id_length: usize) -> String {
    let header = format!("commit {}\0", object.len());
    let digest = if id_length == 64 {
        let mut hasher = Sha256::new();
        hasher.update(header.as_bytes());
        hasher.update(object);
        hasher.finalize().to_vec()
    } else {
        let mut hasher = Sha1::new();
        hasher.update(header.as_bytes());
        hasher.update(object);
        hasher.finalize().to_vec()
    };

    hex(&digest)
}

/// Writes `bytes` as lowercase hexadecimal digits, as Git writes IDs.
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";

    bytes
        .iter()
        .flat_map(|byte| {
            [
                DIGITS[usize::from(byte >> 4)],
                DIGITS[usize::from(byte & 0x0f)],
            ]
        })
        .map(char::from)
        .collect()
}

/// Splits a raw commit at its first empty line into headers and message.
pub(crate) fn split_commit(object: &[u8]) -> (&[u8], &[u8]) {
    object
        .windows(2)
        .position(|pair| pair == b"\n\n")
        .map_or((object, &[][..]), |end| {
            (&object[..end], &object[end + 2..])
        })
}

/// Judges a commit from its `headers` and `message`.
fn commit_message(headers: &[u8], message: &[u8]) -> CommitMessage {
    if !headers_as_git_writes(headers) || message.contains(&0) {
        return CommitMessage::Opaque;
    }

    std::str::from_utf8(message).map_or(CommitMessage::Opaque, |text| {
        CommitMessage::Text(text.to_string())
    })
}

/// Whether `headers` are those Git writes for a commit, in its order: one
/// `tree`, any `parent`s, one `author`, one `committer`, then at most one
/// signature whose lines go on with a leading space, and no carriage
/// return or NUL byte.
pub(crate) fn headers_as_git_writes(headers: &[u8]) -> bool {
    if headers.contains(&b'\r') || headers.contains(&0) {
        return false;
    }
    let mut lines = headers.split(|byte| *byte == b'\n').peekable();
    if !lines.next().is_some_and(|line| line.starts_with(b"tree ")) {
        return false;
    }
    while lines.next_if(|line| line.starts_with(b"parent ")).is_some() {}
    if !lines
        .next()
        .is_some_and(|line| line.starts_with(b"author "))
    {
        return false;
    }
    if !lines
        .next()
        .is_some_and(|line| line.starts_with(b"committer "))
    {
        return false;
    }
    if let Some(first) =
        lines.next_if(|line| line.starts_with(b"gpgsig ") || line.starts_with(b"gpgsig-sha256 "))
    {
        let mut block = vec![
            first
                .splitn(2, |byte| *byte == b' ')
                .nth(1)
                .unwrap_or_default(),
        ];
        while let Some(line) = lines.next_if(|line| line.starts_with(b" ")) {
            block.push(&line[1..]);
        }
        if !armored_signature(&block) {
            return false;
        }
    }

    lines.next().is_none()
}

/// Kinds of armored signature Git writes for a commit: `OpenPGP`, SSH, and
/// X.509.
const SIGNATURE_KINDS: [&[u8]; 3] = [b"PGP SIGNATURE", b"SSH SIGNATURE", b"SIGNED MESSAGE"];

/// Whether `block`, the lines of a signature header, is an armored
/// signature and nothing else: a `BEGIN` line of a known kind, lines of
/// base64 only, and the matching `END` line.
fn armored_signature(block: &[&[u8]]) -> bool {
    let [first, body @ .., last] = block else {
        return false;
    };
    let armor =
        |edge: &[u8], kind: &[u8]| [b"-----".as_slice(), edge, b" ", kind, b"-----"].concat();
    SIGNATURE_KINDS.iter().any(|kind| {
        *first == armor(b"BEGIN", kind).as_slice() && *last == armor(b"END", kind).as_slice()
    }) && body.iter().all(|line| {
        line.iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
    })
}

#[cfg(test)]
#[path = "history_test.rs"]
mod tests;
