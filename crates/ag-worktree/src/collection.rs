//! One collection: which worktrees go, which stay, and the report.

use std::iter;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::disk;
use crate::host::{Host, SystemHost};
use crate::pull_request::PullRequest;
use crate::running::Running;
use crate::worktree::Worktree;

/// Directory below the main checkout that holds the agents' worktrees.
const WORKTREES: &str = ".claude/worktrees";

/// Local branch that `origin/main` is fetched into. A worktree may hold it,
/// and the collector never deletes it.
const MAIN: &str = "main";

/// Prefixes of the branch of a research task, whose work is kept on the remote
/// branch of the same name once pushed. Branches made before the kind was
/// called research begin with `spike/`.
const RESEARCH: [&str; 2] = ["research/", "spike/"];

/// Directory of a worktree that holds its build output.
const TARGET: &str = "target";

/// Reflog actions that leave a commit of the branch's own.
const COMMITS: [&str; 4] = ["commit", "cherry-pick", "revert", "am"];

/// Reflog actions that leave a commit unless they end in a fast-forward.
const MERGES: [&str; 2] = ["merge", "pull"];

/// Reflog actions that move a reference without leaving work of its own.
const MOVES: [&str; 3] = ["reset:", "checkout:", "branch:"];

/// Levels of `target/` whose directories show a recent build.
const TARGET_DEPTH: usize = 3;

/// Kibibytes in a gibibyte.
const GIBIBYTE: u64 = 1024 * 1024;

/// Kibibytes in a mebibyte.
const MEBIBYTE: u64 = 1024;

/// What one collection covers and how far it goes.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Collection {
    /// Also removes the `target/` of each worktree that stays because of
    /// what it holds or because it has not been idle for `empty_idle`.
    pub build_output: bool,
    /// A directory of the repository whose worktrees are collected. The
    /// worktree that holds it is never collected.
    pub directory: PathBuf,
    /// Lists what a collection would do and changes nothing.
    pub dry_run: bool,
    /// How long nothing may have changed in a clean worktree without a
    /// commit of its own before it goes.
    pub empty_idle: Duration,
    /// How long nothing may have changed in a worktree before the collector
    /// touches it, unless its pull request merged.
    pub idle: Duration,
    /// Never asks GitHub, so a squash-merged worktree stays. For a
    /// repository whose work lands as commits on `main`.
    pub offline: bool,
    /// Ignored entries, besides `target`, that a worktree may go with
    /// because a build, a check, or the system restores them: each a name
    /// such as `node_modules`, or a path such as `docs/public`. It matches
    /// an ignored path that holds it as whole components. A worktree stays
    /// while it holds any other ignored file.
    pub restorable: Vec<String>,
}

impl Collection {
    /// Returns a collection from `directory` that removes landed worktrees
    /// idle for 60 minutes and worktrees without work idle for 24 hours,
    /// asks GitHub which pull requests merged, counts only `target` as
    /// restorable, and leaves the build output of the others.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            build_output: false,
            directory: directory.into(),
            dry_run: false,
            empty_idle: Duration::from_hours(24),
            idle: Duration::from_mins(60),
            offline: false,
            restorable: Vec::new(),
        }
    }
}

/// Collects the worktrees under `.claude/worktrees/` of the main checkout of
/// the repository `collection.directory` belongs to, and returns the report:
/// one line for each worktree and each other entry there, then the space
/// freed.
///
/// # Errors
/// Returns an error when `collection.directory` is in no repository, the
/// repository has no `origin/main`, or a process listing fails; nothing is
/// removed then. When a Git or build-output command fails at a worktree,
/// the collection stops there, and the error is the report up to it and a
/// last line that starts with `Stopped at`. A removal that Git refuses and a
/// size that cannot be read are reported, not errors, as is a `gh` that does
/// not answer.
pub fn collect(collection: &Collection) -> Result<String, String> {
    collect_with(collection, &SystemHost)
}

/// Collects as [`collect`] does, on the machine `host` stands for.
///
/// # Errors
/// Returns the errors of [`collect`].
pub fn collect_with(collection: &Collection, host: &dyn Host) -> Result<String, String> {
    let collector = Collector::read(collection, host)?;
    let mut report = Vec::new();
    let mut freed = 0;
    for worktree in &collector.candidates {
        match collector.collect(worktree, &mut report) {
            Ok(kibibytes) => freed += kibibytes,
            Err(error) => {
                report.push(format!("Stopped at {}: {error}", worktree.path.display()));

                return Err(report.join("\n"));
            }
        }
    }
    for stray in &collector.strays {
        report.push(format!(
            "Not a worktree, left in place: {} ({}).",
            stray.display(),
            size(collector.kibibytes(stray))
        ));
    }
    if report.is_empty() {
        return Ok(format!("No worktree under {WORKTREES}/ to collect."));
    }
    let verb = if collection.dry_run {
        "Would free"
    } else {
        "Freed"
    };
    report.push(format!("{verb} {}.", size(Some(freed))));

    Ok(report.join("\n"))
}

/// The repository and what runs on the machine, read once for a collection.
struct Collector<'collection> {
    /// Worktrees directly under `.claude/worktrees/`, but for the current
    /// one.
    candidates: Vec<Worktree>,
    collection: &'collection Collection,
    host: &'collection dyn Host,
    /// Path of the main checkout.
    main: PathBuf,
    running: Running,
    /// Entries of `.claude/worktrees/` that are no worktree.
    strays: Vec<PathBuf>,
}

impl<'collection> Collector<'collection> {
    /// Reads the worktrees and, when there is one to collect, the running
    /// processes.
    fn read(
        collection: &'collection Collection,
        host: &'collection dyn Host,
    ) -> Result<Self, String> {
        let directory = collection.directory.as_path();
        let current = host.output("git", &["rev-parse", "--show-toplevel"], directory)?;
        let current = Path::new(current.trim());
        host.output(
            "git",
            &["rev-parse", "--verify", "--quiet", "origin/main"],
            directory,
        )
        .map_err(|_| "origin/main does not exist; fetch it first.".to_owned())?;
        let listing = host.output("git", &["worktree", "list", "--porcelain"], directory)?;
        let worktrees = Worktree::parse(&listing);
        let main = worktrees
            .first()
            .ok_or_else(|| "git lists no worktree.".to_owned())?
            .path
            .clone();
        let root = main.join(WORKTREES);
        let strays = disk::entries(&root)
            .into_iter()
            .filter(|entry| worktrees.iter().all(|worktree| worktree.path != *entry))
            .collect();
        let candidates: Vec<Worktree> = worktrees
            .into_iter()
            .skip(1)
            .filter(|worktree| worktree.path.parent() == Some(root.as_path()))
            .filter(|worktree| worktree.path != current)
            .collect();
        let running = if candidates.is_empty() {
            Running::default()
        } else {
            Running::read(host, &main)?
        };

        Ok(Self {
            candidates,
            collection,
            host,
            main,
            running,
            strays,
        })
    }

    /// Collects one worktree, adds what it did to `report`, and returns the
    /// kibibytes freed, or that would be.
    fn collect(&self, worktree: &Worktree, report: &mut Vec<String>) -> Result<u64, String> {
        let path = worktree.path.as_path();
        if let Some(lock) = self.holding_lock(worktree) {
            report.push(kept(path, &lock));

            return Ok(0);
        }
        if !disk::is_directory(path) {
            return self.drop_record(worktree, report);
        }
        if self.running.uses(path) {
            report.push(kept(path, "a running process uses it"));

            return Ok(0);
        }
        let Some(unchanged) = self.unchanged(path) else {
            report.push(kept(path, "Git does not read it as a worktree"));

            return Ok(0);
        };
        let pull_request = self.pull_request(worktree)?;
        if pull_request != PullRequest::Merged && unchanged < self.collection.idle {
            let minutes = self.collection.idle.as_secs() / 60;
            report.push(kept(
                path,
                &format!("it changed within the last {minutes} minutes"),
            ));

            return Ok(0);
        }
        let Some(reason) = self.unlanded(worktree, unchanged, pull_request)? else {
            return self.remove_worktree(worktree, report);
        };
        report.push(kept(path, &reason));

        self.build_output(path, report)
    }

    /// Returns the lock that keeps the worktree whole: one that names no
    /// process, or a running one other than this process and its ancestors.
    fn holding_lock(&self, worktree: &Worktree) -> Option<String> {
        let reason = worktree.lock.as_ref()?;
        let held = worktree
            .locking_pid()
            .is_none_or(|pid| self.running.runs_apart_from(pid, self.host.pid()));

        held.then(|| {
            if reason.is_empty() {
                "it is locked".to_owned()
            } else {
                format!("it is locked: {reason}")
            }
        })
    }

    /// Drops the record of a worktree whose directory is gone. Its branch
    /// stays: nothing here says its commits landed.
    fn drop_record(&self, worktree: &Worktree, report: &mut Vec<String>) -> Result<u64, String> {
        let path = worktree.path.as_path();
        if self.collection.dry_run {
            report.push(format!(
                "Would drop the record of {}: its directory is gone.",
                path.display()
            ));
        } else if let Some(refusal) = self.remove(worktree)? {
            report.push(kept(path, refusal));
        } else {
            report.push(format!(
                "Dropped the record of {}: its directory is gone.",
                path.display()
            ));
        }

        Ok(0)
    }

    /// Returns how long nothing changed in the worktree at `path`: its
    /// `HEAD`, index, and `HEAD` log in Git's directory for it, and the
    /// upper directories of its `target/`. Returns `None` when Git does not
    /// answer for `path` as a worktree of its own.
    fn unchanged(&self, path: &Path) -> Option<Duration> {
        let answer = self
            .git(
                path,
                &["rev-parse", "--show-toplevel", "--absolute-git-dir"],
            )
            .ok()?;
        let mut lines = answer.lines();
        if lines.next().map(Path::new) != Some(path) {
            return None;
        }
        let git_directory = Path::new(lines.next()?);
        let files = ["HEAD", "index", "logs/HEAD"].map(|file| git_directory.join(file));
        let newest = disk::newest_change(&files, &path.join(TARGET), TARGET_DEPTH)?;

        Some(self.host.now().duration_since(newest).unwrap_or_default())
    }

    /// Asks GitHub about the pull requests of the worktree's branch, unless
    /// the collection is offline, or the worktree is detached or holds an
    /// uncommitted or untracked file.
    fn pull_request(&self, worktree: &Worktree) -> Result<PullRequest, String> {
        let path = worktree.path.as_path();
        let Some(branch) = worktree
            .branch
            .as_ref()
            .filter(|_| !self.collection.offline)
        else {
            return Ok(PullRequest::Unasked);
        };
        let status = self.git(path, &["--no-optional-locks", "status", "--porcelain"])?;
        if !status.is_empty() {
            return Ok(PullRequest::Unasked);
        }
        let head = self.git(path, &["rev-parse", "HEAD"])?;

        Ok(PullRequest::ask(self.host, path, branch, head.trim()))
    }

    /// Returns why the worktree stays, or `None` when it goes: it is clean,
    /// it holds no ignored file but restorable ones, and either its `HEAD` is
    /// on the remote branch of its `research/` branch and so are the changes of
    /// its last work and of every commit it moved away from, or its pull
    /// request merged from its `HEAD` and its `HEAD` holds the changes of its
    /// last work and of every commit it moved away from, or every commit of
    /// it, the change of its last work, and the changes of every commit it
    /// moved away from are on `origin/main` and its branch holds a commit of
    /// its own or nothing in it changed for `empty_idle`.
    fn unlanded(
        &self,
        worktree: &Worktree,
        unchanged: Duration,
        pull_request: PullRequest,
    ) -> Result<Option<String>, String> {
        let path = worktree.path.as_path();
        let status = self.git(
            path,
            &["--no-optional-locks", "status", "--porcelain", "--ignored"],
        )?;
        let (ignored, changed): (Vec<&str>, Vec<&str>) =
            status.lines().partition(|line| line.starts_with("!! "));
        if !changed.is_empty() {
            return Ok(Some("it has uncommitted changes".to_owned()));
        }
        let pushed = self.pushed_research(worktree)?;
        let unmerged = pull_request.unmerged().filter(|_| pushed.is_none());
        if let Some(reason) = unmerged {
            let ahead = self.git(
                path,
                &["rev-list", "--count", "HEAD", "--not", "origin/main"],
            )?;
            if ahead.trim() != "0" {
                return Ok(Some(reason.to_owned()));
            }
        }
        let files: Vec<&str> = ignored
            .iter()
            .map(|line| &line[3..])
            .filter(|ignored| !is_restorable(ignored, &self.collection.restorable))
            .collect();
        if !files.is_empty() {
            return Ok(Some(format!(
                "it holds ignored files that are not build output: {}",
                files.join(", ")
            )));
        }
        let (upstream, landed_in) = match (&pushed, unmerged) {
            (Some(remote), _) => (remote.as_str(), "on its remote branch"),
            (None, Some(_)) => ("origin/main", "on origin/main"),
            (None, None) => ("HEAD", "in its merged pull request"),
        };
        let reference = worktree.branch.as_ref().map_or_else(
            || "HEAD".to_owned(),
            |branch| format!("refs/heads/{branch}"),
        );
        let reflog = self.git(path, &["reflog", "show", "--format=%H %gs", &reference])?;
        let entries: Vec<(&str, &str)> = reflog
            .lines()
            .filter_map(|line| line.split_once(' '))
            .collect();
        if let Some((work, _)) = entries.iter().find(|(_, subject)| !is_move(subject))
            && !self.holds(path, upstream, work)?
        {
            return Ok(Some(format!("its last work is not {landed_in}")));
        }
        for left in entries
            .windows(2)
            .filter(|pair| is_move(pair[0].1))
            .map(|pair| pair[1].0)
        {
            if !self.holds(path, upstream, left)? {
                return Ok(Some(format!(
                    "it moved away from work that is not {landed_in}"
                )));
            }
        }
        if unmerged.is_none() {
            return Ok(None);
        }
        let committed = entries.iter().any(|(_, subject)| is_commit(subject));
        let reason = match (&worktree.branch, committed) {
            (Some(_), true) => return Ok(None),
            (Some(_), false) => "its branch holds no commit yet",
            (None, false) => "its detached HEAD holds no commit yet",
            (None, true) => "its detached HEAD holds only landed commits",
        };

        Ok((unchanged < self.collection.empty_idle).then(|| reason.to_owned()))
    }

    /// Returns the remote-tracking branch that holds the whole `HEAD` of a
    /// worktree on a `research/` branch, such as `origin/research/cache`, or
    /// `None` when the worktree is on another branch or detached, the research
    /// task was never pushed, or its `HEAD` is ahead of the pushed branch. A
    /// pushed research task's work is kept on the remote.
    fn pushed_research(&self, worktree: &Worktree) -> Result<Option<String>, String> {
        let Some(branch) = worktree
            .branch
            .as_ref()
            .filter(|branch| RESEARCH.iter().any(|prefix| branch.starts_with(prefix)))
        else {
            return Ok(None);
        };
        let path = worktree.path.as_path();
        let remote = format!("origin/{branch}");
        let known = self.git(
            path,
            &[
                "for-each-ref",
                "--format=%(refname)",
                &format!("refs/remotes/{remote}"),
            ],
        )?;
        if known.trim() != format!("refs/remotes/{remote}") {
            return Ok(None);
        }
        let ahead = self.git(
            path,
            &[
                "rev-list",
                "--count",
                "HEAD",
                "--not",
                &format!("refs/remotes/{remote}"),
            ],
        )?;

        Ok((ahead.trim() == "0").then_some(remote))
    }

    /// Returns whether `upstream` holds the changes of every commit of
    /// `commit` that it does not hold already, as `git cherry` finds them.
    fn holds(&self, path: &Path, upstream: &str, commit: &str) -> Result<bool, String> {
        let cherry = self.git(path, &["cherry", upstream, commit])?;

        Ok(!cherry.lines().any(|line| line.starts_with('+')))
    }

    /// Removes the worktree and its branch, but for `main`, which stays.
    fn remove_worktree(
        &self,
        worktree: &Worktree,
        report: &mut Vec<String>,
    ) -> Result<u64, String> {
        let path = worktree.path.as_path();
        let held = self.kibibytes(path);
        let freed = held.unwrap_or_default();
        let branch = worktree.branch.as_ref().filter(|branch| *branch != MAIN);
        let with_branch = branch.map_or_default(|branch| format!(" and branch {branch}"));
        if self.collection.dry_run {
            report.push(format!(
                "Would remove worktree {}{with_branch}: {}.",
                path.display(),
                size(held)
            ));

            return Ok(freed);
        }
        if let Some(refusal) = self.remove(worktree)? {
            report.push(kept(path, refusal));

            return Ok(0);
        }
        if let Some(branch) = branch
            && let Err(error) = self.git(&self.main, &["branch", "-D", branch])
        {
            report.push(format!(
                "Removed worktree {}: {}.",
                path.display(),
                size(held)
            ));

            return Err(error);
        }
        report.push(format!(
            "Removed worktree {}{with_branch}: {}.",
            path.display(),
            size(held)
        ));

        Ok(freed)
    }

    /// Releases the worktree's lock and removes it, without forcing. When
    /// Git refuses, restores the lock and returns the reason the worktree
    /// stays.
    fn remove(&self, worktree: &Worktree) -> Result<Option<&'static str>, String> {
        let path = worktree.path.to_string_lossy();
        if worktree.lock.is_some() {
            self.git(&self.main, &["worktree", "unlock", &path])?;
        }
        if self.git(&self.main, &["worktree", "remove", &path]).is_ok() {
            return Ok(None);
        }
        if let Some(reason) = &worktree.lock {
            self.git(&self.main, &["worktree", "lock", "--reason", reason, &path])
                .map_err(|error| format!("its lock {reason:?} is released: {error}"))?;
        }

        Ok(Some("Git refused to remove it"))
    }

    /// Reports the size of the `target/` of a worktree that stays, and
    /// removes it when the collection covers build output. A `target/` that
    /// Git does not ignore as a whole is no build output and stays.
    fn build_output(&self, path: &Path, report: &mut Vec<String>) -> Result<u64, String> {
        let target = path.join(TARGET);
        if !disk::is_directory(&target) {
            return Ok(0);
        }
        let status = self.git(
            path,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain",
                "--ignored",
                "--",
                TARGET,
            ],
        )?;
        if status.trim_end() != format!("!! {TARGET}/") {
            report.push(format!(
                "Its {} is not build output: Git does not ignore all of it.",
                target.display()
            ));

            return Ok(0);
        }
        let held = self.kibibytes(&target);
        if !self.collection.build_output {
            report.push(format!(
                "Its build output {}: {}.",
                target.display(),
                size(held)
            ));

            return Ok(0);
        }
        let verb = if self.collection.dry_run {
            "Would remove"
        } else {
            self.host
                .output("rm", &["-rf", &target.to_string_lossy()], &self.main)?;

            "Removed"
        };
        report.push(format!(
            "{verb} the build output {}: {}.",
            target.display(),
            size(held)
        ));

        Ok(held.unwrap_or_default())
    }

    /// Returns the disk usage of `path` in kibibytes, or `None` when `du`
    /// fails or prints no size.
    fn kibibytes(&self, path: &Path) -> Option<u64> {
        let usage = self
            .host
            .output("du", &["-sk", &path.to_string_lossy()], &self.main)
            .ok()?;

        usage.split_whitespace().next()?.parse().ok()
    }

    /// Runs Git in `directory` and returns its output.
    fn git(&self, directory: &Path, arguments: &[&str]) -> Result<String, String> {
        self.host.output("git", arguments, directory)
    }
}

/// Returns the report line of a worktree that stays.
fn kept(path: &Path, reason: &str) -> String {
    format!("Kept {}: {reason}.", path.display())
}

/// Returns whether the ignored `path` of a status listing holds `target` or
/// one of `names` as whole components.
fn is_restorable(path: &str, names: &[String]) -> bool {
    let path = format!("/{}/", path.trim_matches('/'));

    iter::once(TARGET)
        .chain(names.iter().map(String::as_str))
        .any(|name| path.contains(&format!("/{}/", name.trim_matches('/'))))
}

/// Returns whether the reflog entry with `subject` only moved the reference
/// to a commit that holds no work of the worktree: a `reset`, a `checkout`, or
/// a branch created or reset by `git branch` or `git checkout -B`.
fn is_move(subject: &str) -> bool {
    MOVES.iter().any(|action| subject.starts_with(action))
}

/// Returns whether a reflog entry with `subject` left a commit of the
/// branch's own: creating the branch, a fast-forward, a reset, and a rebase
/// leave none.
fn is_commit(subject: &str) -> bool {
    let action = subject.split([':', ' ']).next().unwrap_or_default();

    COMMITS.contains(&action) || (MERGES.contains(&action) && !subject.ends_with("Fast-forward"))
}

/// Formats `kibibytes` as gibibytes or mebibytes with one decimal, and a
/// size that could not be read as `size unknown`.
fn size(kibibytes: Option<u64>) -> String {
    let Some(kibibytes) = kibibytes else {
        return "size unknown".to_owned();
    };
    let (unit, name) = if kibibytes >= GIBIBYTE {
        (GIBIBYTE, "GiB")
    } else {
        (MEBIBYTE, "MiB")
    };
    let tenths = kibibytes * 10 / unit;

    format!("{}.{} {name}", tenths / 10, tenths % 10)
}

#[cfg(test)]
#[path = "collection_test.rs"]
mod tests;
