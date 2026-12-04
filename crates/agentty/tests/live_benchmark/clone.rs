//! Preparation of the scratch clone a benchmark session works in.

use std::path::Path;
use std::process::Command;

use crate::answer::ANSWERS_PATH;

pub(crate) type DynError = Box<dyn std::error::Error + Send + Sync>;

/// Branch of the scratch clone that sessions start from.
pub(crate) const BASE_BRANCH: &str = "benchmark";
/// Repository paths the scratch clone leaves out of its files and its
/// history, because they hold what a case scores an answer against.
pub(crate) const HIDDEN_PATHS: [&str; 1] = [ANSWERS_PATH];
/// Remote-tracking ref of the scratch clone that this repository's checks
/// resolve their comparison base from.
pub(crate) const ORIGIN_MAIN_REF: &str = "refs/remotes/origin/main";

/// Identity of the scratch clone's commits.
const USER_NAME: &str = "Agentty Benchmark";
const USER_EMAIL: &str = "benchmark@agentty.invalid";

/// Clones `revision` of `source` into `project` as one parentless commit on
/// [`BASE_BRANCH`] without [`HIDDEN_PATHS`], the source's hooks, or its
/// local configuration.
///
/// The commit is written in a staging repository that is deleted afterwards,
/// and `project` fetches only that commit, so no object of a hidden file
/// reaches the clone: neither its checkout nor `git show`, `git log -p`, or
/// an unreachable object can return one.
///
/// [`ORIGIN_MAIN_REF`] names the same commit, because this repository's
/// checks compare a session's work with `origin/main`. The clone has no
/// `origin` remote, so a session can neither fetch from nor push to the
/// source checkout.
pub(crate) fn clone_repository(
    source: &Path,
    revision: &str,
    project: &Path,
) -> Result<(), DynError> {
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
    let mut remove = vec!["rm", "-r", "-q", "--cached", "--ignore-unmatch", "--"];
    remove.extend(HIDDEN_PATHS);
    git(staging.path(), &remove)?;
    let tree = git(staging.path(), &["write-tree"])?;
    let commit = git(
        staging.path(),
        &[
            "-c",
            &format!("user.name={USER_NAME}"),
            "-c",
            &format!("user.email={USER_EMAIL}"),
            "commit-tree",
            "-m",
            "Benchmark base",
            &tree,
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

    Ok(())
}

/// Runs `git` with `arguments` in `directory` and returns its trimmed
/// output.
pub(crate) fn git(directory: &Path, arguments: &[&str]) -> Result<String, DynError> {
    let output = Command::new("git")
        .args(arguments)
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
