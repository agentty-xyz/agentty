//! Preparation of the scratch clone a benchmark session works in.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use crate::answer::{self, ANSWERS_PATH, Answer};

pub(crate) type DynError = Box<dyn std::error::Error + Send + Sync>;

/// Branch of the scratch clone that sessions start from.
pub(crate) const BASE_BRANCH: &str = "benchmark";
/// Repository paths the scratch clone leaves out of its files and its
/// history, because they hold what a case scores an answer against.
pub(crate) const HIDDEN_PATHS: [&str; 1] = [ANSWERS_PATH];
/// Remote-tracking ref of the scratch clone that this repository's checks
/// resolve their comparison base from.
pub(crate) const ORIGIN_MAIN_REF: &str = "refs/remotes/origin/main";
/// Variable that lets the benchmark clone a revision from before the
/// expected answers moved into [`HIDDEN_PATHS`].
pub(crate) const UNPROTECTED_REVISION_VARIABLE: &str = "AGENTTY_BENCHMARK_UNPROTECTED_REVISION";

/// Author email of the scratch clone's commit, which tells a scratch clone
/// from any other checkout.
pub(crate) const USER_EMAIL: &str = "benchmark@agentty.invalid";

/// Author name of the scratch clone's commit.
const USER_NAME: &str = "Agentty Benchmark";
/// Variables of a surrounding Git command, such as a hook, that would point
/// `git` at another repository than its working directory.
const REPOSITORY_VARIABLES: [&str; 4] = [
    "GIT_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_WORK_TREE",
];

/// A prepared scratch clone.
pub(crate) struct ScratchClone {
    /// Expected answers of the cloned revision by case name, or this
    /// checkout's when the revision is not protected.
    pub(crate) answers: BTreeMap<String, Answer>,
    /// Whether the cloned revision keeps its expected answers in
    /// [`HIDDEN_PATHS`], so the clone holds none of them.
    pub(crate) protected: bool,
    /// The clone's one commit, which differs from the source revision and
    /// is the same for every clone of that revision.
    pub(crate) revision: String,
}

/// Clones `revision` of `source` into `project` as one parentless commit on
/// [`BASE_BRANCH`] without [`HIDDEN_PATHS`], the source's hooks, or its
/// local configuration.
///
/// The commit is written in a staging repository that is deleted afterwards,
/// and `project` fetches only that commit, so no object of a hidden file
/// reaches the clone: neither its checkout nor `git show`, `git log -p`, or
/// an unreachable object can return one. The commit takes its dates from
/// the source revision and a fixed identity, so one revision always gives
/// the same commit.
///
/// A revision without the hidden paths predates them and spells its answers
/// out in files the clone keeps, so it fails unless `allow_unprotected`.
///
/// [`ORIGIN_MAIN_REF`] names the same commit, because this repository's
/// checks compare a session's work with `origin/main`. The clone has no
/// `origin` remote, so a session can neither fetch from nor push to the
/// source checkout.
pub(crate) fn clone_repository(
    source: &Path,
    revision: &str,
    project: &Path,
    allow_unprotected: bool,
) -> Result<ScratchClone, DynError> {
    let staging = tempfile::Builder::new()
        .prefix("agentty-benchmark-staging-")
        .tempdir()?;
    let source_url = format!("file://{}", source.display());
    for arguments in [
        &["init", "-q"][..],
        &["fetch", "-q", "--depth", "1", &source_url, revision],
        &["read-tree", "FETCH_HEAD"],
    ] {
        git(staging.path(), arguments)?;
    }
    let protected = HIDDEN_PATHS.iter().all(|path| {
        git(
            staging.path(),
            &["cat-file", "-e", &format!("FETCH_HEAD:{path}")],
        )
        .is_ok()
    });
    if !protected && !allow_unprotected {
        return Err(format!(
            "revision {revision} predates the hidden expected answers, so its clone would spell \
             them out to the session; set {UNPROTECTED_REVISION_VARIABLE}=1 to run it anyway"
        )
        .into());
    }
    let answers = if protected {
        answer::parse(&git(
            staging.path(),
            &["show", &format!("FETCH_HEAD:{ANSWERS_PATH}")],
        )?)?
    } else {
        answer::load()?.unwrap_or_default()
    };
    let mut remove = vec!["rm", "-r", "-q", "--cached", "--ignore-unmatch", "--"];
    remove.extend(HIDDEN_PATHS);
    git(staging.path(), &remove)?;
    let tree = git(staging.path(), &["write-tree"])?;
    let date = git(
        staging.path(),
        &["show", "-s", "--format=%cI", "FETCH_HEAD"],
    )?;
    let commit = git_in_environment(
        staging.path(),
        &[
            "-c",
            "i18n.commitEncoding=UTF-8",
            "commit-tree",
            "-m",
            "Benchmark base",
            &tree,
        ],
        &[
            ("GIT_AUTHOR_DATE", &date),
            ("GIT_AUTHOR_EMAIL", USER_EMAIL),
            ("GIT_AUTHOR_NAME", USER_NAME),
            ("GIT_COMMITTER_DATE", &date),
            ("GIT_COMMITTER_EMAIL", USER_EMAIL),
            ("GIT_COMMITTER_NAME", USER_NAME),
        ],
    )?;
    git(
        staging.path(),
        &["update-ref", &format!("refs/heads/{BASE_BRANCH}"), &commit],
    )?;

    std::fs::create_dir_all(project)?;
    let staging_url = format!("file://{}", staging.path().canonicalize()?.display());
    for arguments in [
        &["init", "-q", "-b", BASE_BRANCH][..],
        &["fetch", "-q", &staging_url, BASE_BRANCH],
        &["reset", "-q", "--hard", "FETCH_HEAD"],
        &["update-ref", ORIGIN_MAIN_REF, "HEAD"],
        &["config", "user.name", USER_NAME],
        &["config", "user.email", USER_EMAIL],
    ] {
        git(project, arguments)?;
    }

    Ok(ScratchClone {
        answers,
        protected,
        revision: commit,
    })
}

/// Runs `git` with `arguments` in `directory` and returns its trimmed
/// output.
pub(crate) fn git(directory: &Path, arguments: &[&str]) -> Result<String, DynError> {
    git_in_environment(directory, arguments, &[])
}

/// Runs `git` with `arguments` and the variables `environment` in
/// `directory`, whatever repository a surrounding Git command selected, and
/// returns its trimmed output.
pub(crate) fn git_in_environment(
    directory: &Path,
    arguments: &[&str],
    environment: &[(&str, &str)],
) -> Result<String, DynError> {
    let mut command = Command::new("git");
    for variable in REPOSITORY_VARIABLES {
        command.env_remove(variable);
    }
    let output = command
        .args(arguments)
        .envs(environment.iter().copied())
        .current_dir(directory)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
