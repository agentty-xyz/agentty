//! Fixtures of the collector's tests: a temporary repository with real Git,
//! and a machine whose processes, sizes, clock, and pid a test dictates.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use tempfile::{TempDir, tempdir};

use crate::collection::Collection;
use crate::host::{Host, SystemHost};

/// Pid of the collecting process on a [`Machine`].
pub(crate) const COLLECTOR: u32 = 300;

/// Pid of the collector's parent on a [`Machine`], the harness.
pub(crate) const HARNESS: u32 = 200;

/// Pid of a running process that is no ancestor of the collector.
pub(crate) const STRANGER: u32 = 400;

/// Pid no process on a [`Machine`] has.
pub(crate) const EXITED: u32 = 999;

/// A machine that runs real programs, but for the commands a test scripts,
/// and that records every command.
pub(crate) struct Machine {
    /// How far the clock runs ahead of the real one.
    ahead: Duration,
    recorded: RefCell<Vec<String>>,
    /// Answers by command prefix; the latest script for a prefix wins.
    scripted: Vec<(String, Result<String, String>)>,
}

impl Machine {
    /// Returns a machine whose clock runs `ahead`, with the collector, its
    /// harness, and one stranger running, none of them in a worktree, and a
    /// GitHub that knows no pull request.
    pub(crate) fn ahead(ahead: Duration) -> Self {
        Self {
            ahead,
            recorded: RefCell::new(Vec::new()),
            scripted: Vec::new(),
        }
        .script("gh ", Ok("[]".to_owned()))
        .script("lsof ", Ok("p1\nfcwd\nn/\n".to_owned()))
        .script("ps ", Ok(processes("")))
    }

    /// Returns a machine two hours ahead: every worktree made by now has
    /// passed the idle window and none the window of a worktree without
    /// work.
    pub(crate) fn idle() -> Self {
        Self::ahead(Duration::from_hours(2))
    }

    /// Answers every command that starts with `prefix` with `answer`.
    pub(crate) fn script(mut self, prefix: &str, answer: Result<String, String>) -> Self {
        self.scripted.insert(0, (prefix.to_owned(), answer));

        self
    }

    /// Answers `du` for `path` with `kibibytes`.
    pub(crate) fn sized(self, path: &Path, kibibytes: u64) -> Self {
        self.script(
            &format!("du -sk {}", path.display()),
            Ok(format!("{kibibytes}\t{}\n", path.display())),
        )
    }

    /// Returns the commands run so far, each as one line.
    pub(crate) fn recorded(&self) -> Vec<String> {
        self.recorded.borrow().clone()
    }

    /// Returns whether a recorded command forces a removal or prunes.
    pub(crate) fn forced(&self) -> bool {
        self.recorded
            .borrow()
            .iter()
            .any(|command| command.contains("--force") || command.contains("prune"))
    }

    /// Returns whether a recorded command starts with `prefix`.
    pub(crate) fn ran(&self, prefix: &str) -> bool {
        self.recorded
            .borrow()
            .iter()
            .any(|command| command.starts_with(prefix))
    }
}

impl Host for Machine {
    fn output(
        &self,
        program: &str,
        arguments: &[&str],
        directory: &Path,
    ) -> Result<String, String> {
        let command = format!("{program} {}", arguments.join(" "));
        self.recorded.borrow_mut().push(command.clone());
        let scripted = self
            .scripted
            .iter()
            .find(|(prefix, _)| command.starts_with(prefix));

        match scripted {
            Some((_, answer)) => answer.clone(),
            None => SystemHost.output(program, arguments, directory),
        }
    }

    fn now(&self) -> SystemTime {
        SystemTime::now() + self.ahead
    }

    fn pid(&self) -> u32 {
        COLLECTOR
    }
}

/// Returns a `ps` listing of the collector, its harness, and a stranger,
/// followed by `more` lines.
pub(crate) fn processes(more: &str) -> String {
    format!(
        "    1     0 /sbin/launchd\n  {HARNESS}     1 harness\n  {COLLECTOR}   {HARNESS} \
         collector\n  {STRANGER}     1 stranger\n{more}"
    )
}

/// A main checkout with an `origin` that has landed `main`.
pub(crate) struct Repo {
    /// Path of the main checkout.
    pub(crate) main: PathBuf,
    _directory: TempDir,
}

impl Repo {
    pub(crate) fn new() -> Self {
        let directory = tempdir().expect("temporary directory");
        // Git reports real paths, and the system temporary directory is a link.
        let root = directory.path().canonicalize().expect("real path");
        let origin = root.join("origin.git");
        let main = root.join("main");
        fs::create_dir_all(&origin).expect("origin directory");
        fs::create_dir_all(&main).expect("main directory");
        git(&origin, &["init", "--bare", "--initial-branch", "main"]);
        git(&main, &["init", "--initial-branch", "main"]);
        git(&main, &["config", "user.name", "Test"]);
        git(&main, &["config", "user.email", "test@example.com"]);
        git(&main, &["config", "commit.gpgsign", "false"]);
        fs::write(
            main.join(".gitignore"),
            "target/\nnode_modules/\n.claude/worktrees/\n.env\n",
        )
        .expect("ignore file");
        git(&main, &["add", "."]);
        git(&main, &["commit", "--message", "Start"]);
        git(
            &main,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&main, &["push", "origin", "main"]);

        Self {
            main,
            _directory: directory,
        }
    }

    /// Returns a collection that starts in the main checkout.
    pub(crate) fn collection(&self) -> Collection {
        Collection::new(&self.main)
    }

    /// Adds a worktree `name` under `.claude/worktrees/` at `origin/main`.
    pub(crate) fn worktree(&self, name: &str) -> PathBuf {
        self.add(&self.main.join(".claude/worktrees").join(name), name)
    }

    /// Adds a worktree `name` beside the main checkout.
    pub(crate) fn outside(&self, name: &str) -> PathBuf {
        self.add(&self.main.parent().expect("parent").join(name), name)
    }

    /// Adds a worktree with a commit of its own that is on `origin/main`.
    pub(crate) fn landed(&self, name: &str) -> PathBuf {
        let path = self.worktree(name);
        commit(&path, name);
        git(&path, &["push", "origin", "HEAD:main"]);

        path
    }

    /// Adds a worktree `research-<slug>` on the branch `research/<slug>` at
    /// `origin/main`, with a commit of its own.
    pub(crate) fn research(&self, slug: &str) -> PathBuf {
        self.experiment("research", slug)
    }

    /// Adds a worktree `<prefix>-<slug>` on the branch `<prefix>/<slug>` at
    /// `origin/main`, with a commit of its own.
    pub(crate) fn experiment(&self, prefix: &str, slug: &str) -> PathBuf {
        let path = self
            .main
            .join(".claude/worktrees")
            .join(format!("{prefix}-{slug}"));
        git(
            &self.main,
            &[
                "worktree",
                "add",
                "--no-track",
                "-b",
                &format!("{prefix}/{slug}"),
                &path.to_string_lossy(),
                "origin/main",
            ],
        );
        commit(&path, slug);

        path
    }

    /// Locks the worktree at `path` with `reason`.
    pub(crate) fn lock(&self, path: &Path, reason: &str) {
        git(
            &self.main,
            &[
                "worktree",
                "lock",
                "--reason",
                reason,
                &path.to_string_lossy(),
            ],
        );
    }

    /// Returns the local branches, sorted.
    pub(crate) fn branches(&self) -> Vec<String> {
        git(&self.main, &["branch", "--format=%(refname:short)"])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Returns the porcelain worktree listing.
    pub(crate) fn listing(&self) -> String {
        git(&self.main, &["worktree", "list", "--porcelain"])
    }

    fn add(&self, path: &Path, name: &str) -> PathBuf {
        git(
            &self.main,
            &[
                "worktree",
                "add",
                "-b",
                name,
                &path.to_string_lossy(),
                "origin/main",
            ],
        );

        path.to_path_buf()
    }
}

/// Runs Git in `directory` and returns its output.
pub(crate) fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    String::from_utf8(output.stdout).expect("UTF-8 output")
}

/// Commits a new file `file` in the worktree at `path`.
pub(crate) fn commit(path: &Path, file: &str) {
    fs::write(path.join(file), file).expect("write file");
    git(path, &["add", "."]);
    git(path, &["commit", "--message", file]);
}

/// Writes about 100 KiB of build output into `path/target`.
pub(crate) fn build(path: &Path) {
    let target = path.join("target/debug");
    fs::create_dir_all(&target).expect("target");
    fs::write(target.join("artifact"), vec![7_u8; 100 * 1024]).expect("artifact");
}

/// Creates the directory `path` and sets its modification time to `time`.
pub(crate) fn directory_changed_at(path: &Path, time: SystemTime) {
    fs::create_dir_all(path).expect("directory");
    fs::File::open(path)
        .expect("open directory")
        .set_modified(time)
        .expect("modification time");
}
