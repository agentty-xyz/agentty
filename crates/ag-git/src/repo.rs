//! Repository-level git command execution and metadata lookups, such as the
//! remote URL, main repository root, and main checkout working tree.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime};

use ag_telemetry::{Context, Outcome, Span, TraceContextExt};
use tokio::io::AsyncWriteExt;
use tokio::process::Command as AsyncCommand;
use tokio::task::{JoinError, spawn_blocking};
use tokio::time;

use super::error::GitError;
use super::host_config::{self, ListingKey};

/// Maximum time one local asynchronous git subprocess may run.
const GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum time one remote-transfer git subprocess may run.
///
/// Pushes, fetches, pulls, and remote lookups depend on network speed,
/// transfer size, credential helpers, and remote hooks, so they need a wider
/// bound than local commands.
const NETWORK_GIT_COMMAND_TIMEOUT: Duration = Duration::from_mins(5);

/// Git subcommands that talk to a remote, or that can walk a large build
/// directory, such as `clean`, and use [`NETWORK_GIT_COMMAND_TIMEOUT`].
const NETWORK_GIT_SUBCOMMANDS: [&str; 5] = ["clean", "fetch", "ls-remote", "pull", "push"];

/// Known git subcommands exported verbatim as `git.subcommand` on
/// `git.command` spans. Any other subcommand, such as an alias, is exported
/// as `other`, keeping the attribute bounded.
const TRACED_GIT_SUBCOMMANDS: [&str; 56] = [
    "add",
    "am",
    "apply",
    "branch",
    "cat-file",
    "check-ignore",
    "checkout",
    "cherry",
    "cherry-pick",
    "clean",
    "clone",
    "commit",
    "commit-tree",
    "config",
    "describe",
    "diff",
    "diff-index",
    "diff-tree",
    "fetch",
    "for-each-ref",
    "gc",
    "grep",
    "hash-object",
    "hook",
    "init",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "merge",
    "merge-base",
    "merge-tree",
    "mv",
    "pull",
    "push",
    "read-tree",
    "rebase",
    "remote",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "show",
    "show-ref",
    "stash",
    "status",
    "switch",
    "symbolic-ref",
    "tag",
    "update-index",
    "update-ref",
    "version",
    "worktree",
    "write-tree",
];

/// One asynchronous git invocation with owned process inputs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct AsyncGitCommand {
    /// Git arguments excluding the executable name.
    pub(super) arguments: Vec<String>,
    /// Environment overrides applied after noninteractive defaults.
    pub(super) environment: Vec<(String, String)>,
    /// Repository or worktree used as the process working directory.
    pub(super) repo_path: PathBuf,
    /// Bytes written to the process's standard input, which is empty
    /// without them.
    pub(super) stdin: Option<Vec<u8>>,
    /// Bytes of standard output the host reads at most; past them the
    /// process is stopped and the command fails.
    pub(super) max_stdout: Option<usize>,
}

impl AsyncGitCommand {
    /// Builds one git command without environment overrides.
    pub(super) fn new(repo_path: PathBuf, arguments: Vec<String>) -> Self {
        Self {
            arguments,
            environment: Vec::new(),
            repo_path,
            stdin: None,
            max_stdout: None,
        }
    }

    /// Stops the process and fails the command past `max_stdout` bytes of
    /// standard output.
    pub(super) fn with_max_stdout(mut self, max_stdout: usize) -> Self {
        self.max_stdout = Some(max_stdout);

        self
    }

    /// Writes `stdin` to the process's standard input.
    pub(super) fn with_stdin(mut self, stdin: Vec<u8>) -> Self {
        self.stdin = Some(stdin);

        self
    }

    /// Applies environment overrides to this command.
    pub(super) fn with_environment(mut self, environment: Vec<(String, String)>) -> Self {
        self.environment = environment;

        self
    }

    /// Returns the runtime bound for this command: remote-transfer
    /// subcommands get [`NETWORK_GIT_COMMAND_TIMEOUT`], and every other
    /// command gets [`GIT_COMMAND_TIMEOUT`].
    fn timeout(&self) -> Duration {
        let is_network_command = self
            .subcommand()
            .is_some_and(|subcommand| NETWORK_GIT_SUBCOMMANDS.contains(&subcommand));

        if is_network_command {
            NETWORK_GIT_COMMAND_TIMEOUT
        } else {
            GIT_COMMAND_TIMEOUT
        }
    }

    /// Returns the git subcommand. See [`git_subcommand`].
    fn subcommand(&self) -> Option<&str> {
        git_subcommand(self.arguments.iter().map(String::as_str))
    }
}

/// Returns the git subcommand, skipping leading `-c <name>=<value>`
/// configuration overrides and other global options.
fn git_subcommand<'argument>(
    arguments: impl IntoIterator<Item = &'argument str>,
) -> Option<&'argument str> {
    let arguments = arguments.into_iter().collect::<Vec<_>>();

    git_subcommand_index(&arguments).map(|index| arguments[index])
}

/// Returns the position of the git subcommand in `arguments`; see
/// [`git_subcommand`].
fn git_subcommand_index(arguments: &[&str]) -> Option<usize> {
    let mut index = 0;
    while let Some(argument) = arguments.get(index) {
        if matches!(
            *argument,
            "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace"
        ) {
            index += 2;

            continue;
        }

        if !argument.starts_with('-') {
            return Some(index);
        }

        index += 1;
    }

    None
}

/// Captured output from one asynchronous git subprocess.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct AsyncGitCommandOutput {
    /// Process exit code, or `None` when terminated by a signal.
    pub(super) exit_code: Option<i32>,
    /// Captured standard error bytes.
    pub(super) stderr: Vec<u8>,
    /// Captured standard output bytes.
    pub(super) stdout: Vec<u8>,
}

impl AsyncGitCommandOutput {
    /// Returns whether the process exited successfully.
    pub(super) fn success(&self) -> bool {
        self.exit_code == Some(0)
    }
}

/// Mockable boundary for cancellable asynchronous git subprocesses.
#[cfg_attr(test, mockall::automock)]
pub(super) trait AsyncGitCommandRunner: Send + Sync {
    /// Runs one owned git command and captures its output.
    fn run(
        &self,
        command: AsyncGitCommand,
    ) -> Pin<Box<dyn Future<Output = Result<AsyncGitCommandOutput, GitError>> + Send>>;
}

/// Production asynchronous git runner backed by `tokio::process`.
pub(super) struct ProcessAsyncGitCommandRunner;

impl AsyncGitCommandRunner for ProcessAsyncGitCommandRunner {
    fn run(
        &self,
        command: AsyncGitCommand,
    ) -> Pin<Box<dyn Future<Output = Result<AsyncGitCommandOutput, GitError>> + Send>> {
        Box::pin(async move {
            let timeout = command.timeout();

            run_git_command_with_timeout(command, timeout).await
        })
    }
}

/// Returns the origin repository URL normalized to HTTPS form when possible.
///
/// # Arguments
/// * `repo_path` - Path to a git repository or worktree
///
/// # Returns
/// Ok(url) on success, Err([`GitError`]) on failure.
///
/// # Errors
/// Returns an error if the remote URL cannot be read via `git remote get-url`.
pub(crate) async fn repo_url(repo_path: PathBuf) -> Result<String, GitError> {
    let remote = run_git_command(
        repo_path,
        vec![
            "remote".to_string(),
            "get-url".to_string(),
            "origin".to_string(),
        ],
        "Git remote get-url failed".to_string(),
    )
    .await?;

    Ok(normalize_repo_url(remote.trim()))
}

/// Returns the address of `remote` as Git reaches it from `repo_path`,
/// after its address rewriting, unchanged otherwise.
///
/// # Errors
/// Returns an error for a name Git could read as an option and when the
/// remote has no address.
pub(crate) async fn remote_url(repo_path: PathBuf, remote: String) -> Result<String, GitError> {
    crate::publish::check_name("remote", &remote)?;
    let url = run_git_command(
        repo_path,
        vec!["remote".to_string(), "get-url".to_string(), remote],
        "Git remote get-url failed".to_string(),
    )
    .await?;

    Ok(url.trim().to_string())
}

/// Resolves the main repository root for a repository or linked worktree.
///
/// Uses `git rev-parse --git-dir --git-common-dir`, normalizes both paths to
/// absolute form, detects whether `repo_path` is a linked worktree (`git-dir`
/// differs from `git-common-dir`), and then returns the shared repository
/// root.
///
/// # Arguments
/// * `repo_path` - Path to a git repository or worktree
///
/// # Returns
/// Ok(path) containing the main repository root, Err([`GitError`]) on failure.
///
/// # Errors
/// Returns an error if git metadata cannot be queried from `repo_path`.
pub(crate) async fn main_repo_root(repo_path: PathBuf) -> Result<PathBuf, GitError> {
    match resolve_shared_repo(&repo_path).await? {
        SharedRepo::Working(path) | SharedRepo::Bare(path) => Ok(path),
    }
}

/// Resolves the main working checkout for a repository or linked worktree.
///
/// Returns `Some(path)` with the main working checkout root for non-bare shared
/// repositories, and `None` when the shared repository is bare because a bare
/// repository has no main working checkout.
///
/// # Arguments
/// * `repo_path` - Path to a git repository or worktree
///
/// # Returns
/// Ok(Some(path)) with the main working checkout, Ok(None) when the shared
/// repository is bare, Err([`GitError`]) on failure.
///
/// # Errors
/// Returns an error if git metadata cannot be queried from `repo_path`.
pub(crate) async fn main_checkout_working_tree(
    repo_path: PathBuf,
) -> Result<Option<PathBuf>, GitError> {
    spawn_blocking_in_context(move || main_checkout_working_tree_sync(&repo_path)).await?
}

/// Resolves the main working checkout for `repo_path` in synchronous code.
///
/// Returns `Some(path)` for non-bare shared repositories and `None` for bare
/// shared repositories, which have no main working checkout.
pub(super) fn main_checkout_working_tree_sync(
    repo_path: &Path,
) -> Result<Option<PathBuf>, GitError> {
    match resolve_shared_repo_sync(repo_path)? {
        SharedRepo::Working(path) => Ok(Some(path)),
        SharedRepo::Bare(_) => Ok(None),
    }
}

/// Classifies the shared repository backing a worktree.
pub(super) enum SharedRepo {
    /// Non-bare shared repository. The path is the main working checkout root.
    Working(PathBuf),
    /// Bare shared repository. The path is the bare common git directory, which
    /// has no main working checkout but is a valid administrative working
    /// directory for `git worktree` and branch commands.
    Bare(PathBuf),
}

/// Resolves the shared repository backing `repo_path`.
///
/// Reads the git and common git directories, detects whether the shared
/// repository is bare by running `git rev-parse --is-bare-repository` inside
/// the common git directory, and returns [`SharedRepo::Bare`] with the bare
/// common git directory when bare. Otherwise returns [`SharedRepo::Working`]
/// with the main working checkout root, matching the async administrative-root
/// resolution for non-bare layouts.
///
/// # Errors
/// Returns an error if git metadata cannot be queried from `repo_path`.
pub(super) fn resolve_shared_repo_sync(repo_path: &Path) -> Result<SharedRepo, GitError> {
    let (git_dir, git_common_dir) = git_directory_paths(repo_path)?;

    // Probe the common git directory directly by running git there, so the
    // shared repository's bareness is detected even from a linked worktree
    // (where `--is-bare-repository` reports the worktree, not the shared repo).
    // Passing the directory through `current_dir` keeps non-UTF-8 paths intact,
    // unlike converting it to a `--git-dir` string argument.
    let is_bare = run_git_command_sync(
        &git_common_dir,
        &["rev-parse", "--is-bare-repository"],
        "Git rev-parse --is-bare-repository failed",
    )?;
    if is_bare.trim() == "true" {
        return Ok(SharedRepo::Bare(git_common_dir));
    }

    if git_dir == git_common_dir {
        return Ok(SharedRepo::Working(repo_root_from_git_dir(
            repo_path, &git_dir,
        )?));
    }

    Ok(SharedRepo::Working(repo_root_from_git_dir(
        repo_path,
        &git_common_dir,
    )?))
}

/// Resolves the git directory path for a repository root or worktree root.
pub(super) fn resolve_git_dir(repo_dir: &Path) -> Option<PathBuf> {
    let dot_git = repo_dir.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }

    if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        let git_dir_line = content.lines().find(|line| line.starts_with("gitdir:"))?;
        let git_dir_path = git_dir_line.trim_start_matches("gitdir:").trim();
        let git_dir = PathBuf::from(git_dir_path);

        if git_dir.is_absolute() {
            return Some(git_dir);
        }

        return Some(repo_dir.join(git_dir));
    }

    None
}

/// Runs a cancellable git command and returns stdout text.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
/// * `args` - Git command arguments
/// * `error_context` - Prefix used for command failure messages
///
/// # Returns
/// The command stdout on success.
///
/// # Errors
/// Returns [`GitError::CommandTimedOut`] if the command exceeds its runtime
/// bound, or [`GitError::CommandFailed`] if spawning fails or the command
/// exits with a non-zero status.
pub(super) async fn run_git_command(
    repo_path: PathBuf,
    args: Vec<String>,
    error_context: String,
) -> Result<String, GitError> {
    let command_runner = ProcessAsyncGitCommandRunner;

    run_git_command_with_runner(
        AsyncGitCommand::new(repo_path, args),
        &error_context,
        &command_runner,
    )
    .await
}

/// Runs a git command in `repo_path` as [`run_git_command`] does, reading
/// history without a commit-graph file.
///
/// # Errors
/// Returns what [`run_git_command`] returns.
pub(super) async fn run_history_git_command(
    repo_path: PathBuf,
    args: Vec<String>,
    error_context: String,
) -> Result<String, GitError> {
    let mut arguments = vec!["-c".to_string(), "core.commitGraph=false".to_string()];
    arguments.extend(args);

    run_git_command_with_runner(
        AsyncGitCommand::new(repo_path, arguments),
        &error_context,
        &ProcessAsyncGitCommandRunner,
    )
    .await
}

/// Runs one asynchronous git command through an injected runner.
pub(super) async fn run_git_command_with_runner(
    command: AsyncGitCommand,
    error_context: &str,
    command_runner: &dyn AsyncGitCommandRunner,
) -> Result<String, GitError> {
    let git_invocation = format_git_invocation_from_strings(&command.arguments);
    let output = command_runner.run(command).await?;
    if !output.success() {
        let detail = command_output_detail(&output.stdout, &output.stderr);

        return Err(GitError::CommandFailed {
            command: git_invocation,
            stderr: format!("{error_context}: {detail}"),
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Runs blocking git work on Tokio's blocking pool inside the caller's trace
/// context, so its `git.command` spans join the initiating trace.
///
/// # Errors
/// Returns the [`JoinError`] when the blocking task panics or is canceled.
pub(super) async fn spawn_blocking_in_context<Work, T>(work: Work) -> Result<T, JoinError>
where
    Work: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let context = Context::current();

    spawn_blocking(move || {
        let _context = context.attach();

        work()
    })
    .await
}

/// Content-free `git.command` span for one git subprocess.
///
/// Records only beneath an active trace, so untraced background polling
/// starts no traces. Arguments, paths, and output text are never exported.
struct GitCommandSpan(Option<Span>);

impl GitCommandSpan {
    /// Starts a span for one git invocation when the current context is
    /// traced, exporting only its allowlisted subcommand.
    fn start<'argument>(arguments: impl IntoIterator<Item = &'argument str>) -> Self {
        if !Context::current().has_active_span() {
            return Self(None);
        }

        let span = Span::child("git.command");
        let subcommand = git_subcommand(arguments)
            .and_then(|subcommand| {
                TRACED_GIT_SUBCOMMANDS
                    .into_iter()
                    .find(|known| *known == subcommand)
            })
            .unwrap_or("other");
        span.attribute("git.subcommand", subcommand);

        Self(Some(span))
    }

    /// Completes the span for a process that ran to exit. A nonzero exit
    /// still completes, because callers decide whether it is a failure.
    fn exited(self, exit_code: Option<i32>, output_bytes: usize) {
        let Some(span) = self.0 else {
            return;
        };

        if let Some(exit_code) = exit_code {
            span.attribute("process.exit.code", i64::from(exit_code));
        }
        span.attribute("agentty.timed_out", false);
        span.attribute(
            "agentty.output.bytes",
            i64::try_from(output_bytes).unwrap_or(i64::MAX),
        );
        span.finish(Outcome::Completed);
    }

    /// Fails the span when the process timed out or could not be spawned.
    fn failed(self, timed_out: bool) {
        let Some(span) = self.0 else {
            return;
        };

        span.attribute("agentty.timed_out", timed_out);
        span.fail(if timed_out { "timeout" } else { "spawn" });
    }
}

/// Reads `child`'s standard output and error to their ends and waits for
/// it; past `max_stdout` bytes of standard output it stops the child and
/// fails, so an answer larger than the host reads is never held.
async fn read_output(
    mut child: tokio::process::Child,
    max_stdout: Option<usize>,
) -> std::io::Result<Output> {
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    while stdout.is_some() || stderr.is_some() {
        tokio::select! {
            read = read_some(&mut stdout, &mut out) => read?,
            read = read_some(&mut stderr, &mut err) => read?,
        }
        if max_stdout.is_some_and(|max_stdout| out.len() > max_stdout) {
            child.start_kill()?;
            child.wait().await?;

            return Err(std::io::Error::other(
                "Git answered with more output than the host reads",
            ));
        }
    }

    Ok(Output {
        status: child.wait().await?,
        stdout: out,
        stderr: err,
    })
}

/// Reads what `pipe` has into `into`, closing it at its end; a closed pipe
/// never answers.
async fn read_some(
    pipe: &mut Option<impl tokio::io::AsyncRead + Unpin>,
    into: &mut Vec<u8>,
) -> std::io::Result<()> {
    let Some(open) = pipe else {
        return std::future::pending().await;
    };
    if tokio::io::AsyncReadExt::read_buf(open, into).await? == 0 {
        *pipe = None;
    }

    Ok(())
}

/// Runs a cancellable git subprocess with an explicit runtime bound.
async fn run_git_command_with_timeout(
    command: AsyncGitCommand,
    timeout: Duration,
) -> Result<AsyncGitCommandOutput, GitError> {
    let git_invocation = format_git_invocation_from_strings(&command.arguments);
    let span = GitCommandSpan::start(command.arguments.iter().map(String::as_str));
    let run = async move {
        let overrides = command
            .environment
            .iter()
            .map(|(key, value)| (OsString::from(key), OsString::from(value)))
            .collect::<Vec<_>>();
        let hook_event_keys = if disables_hooks(command.arguments.iter().map(String::as_str)) {
            configured_hook_event_keys_async(&command.repo_path, &overrides)
                .await
                .map_err(std::io::Error::other)?
        } else {
            Vec::new()
        };
        let mut process = AsyncCommand::new("git");
        process
            .args(pin_transport_programs(&command.arguments))
            .current_dir(&command.repo_path)
            .stdin(if command.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        apply_non_interactive_environment_async(&mut process, &command.arguments, &hook_event_keys);
        process.envs(overrides);
        let stdin = command.stdin;
        let max_stdout = command.max_stdout;
        let mut child = process.spawn()?;
        let input = child.stdin.take();
        // Written beside the read of the output, so neither pipe can fill
        // while the other waits.
        let write = async move {
            if let (Some(mut input), Some(stdin)) = (input, stdin) {
                // Git may stop reading early; its exit status says why.
                let _ = input.write_all(&stdin).await;
            }
        };
        let ((), output) = tokio::join!(write, read_output(child, max_stdout));

        output
    };

    let output = match time::timeout(timeout, run).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            span.failed(false);

            return Err(GitError::CommandFailed {
                command: git_invocation,
                stderr: error.to_string(),
            });
        }
        Err(_) => {
            span.failed(true);

            return Err(GitError::CommandTimedOut {
                command: git_invocation,
                timeout,
            });
        }
    };
    span.exited(
        output.status.code(),
        output.stdout.len().saturating_add(output.stderr.len()),
    );

    Ok(AsyncGitCommandOutput {
        exit_code: output.status.code(),
        stderr: output.stderr,
        stdout: output.stdout,
    })
}

/// Runs a git command in `repo_path` and returns stdout text.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
/// * `args` - Git command arguments
/// * `error_context` - Human-readable label prepended to the stderr detail on
///   failure (e.g. `"Failed to read squash merge diff"`)
///
/// # Returns
/// The command stdout on success.
///
/// # Errors
/// Returns [`GitError::CommandFailed`] with the concrete git invocation in
/// `command` and the `error_context` plus stderr/stdout detail in `stderr`.
pub(super) fn run_git_command_sync(
    repo_path: &Path,
    args: &[&str],
    error_context: &str,
) -> Result<String, GitError> {
    let output = run_git_command_output_sync(repo_path, args)?;
    if !output.status.success() {
        let detail = command_output_detail(&output.stdout, &output.stderr);
        let git_invocation = format_git_invocation(args);

        return Err(GitError::CommandFailed {
            command: git_invocation,
            stderr: format!("{error_context}: {detail}"),
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Environment under which Git prints untranslated text, for commands
/// that run no hooks or filters and whose output Agentty parses.
pub(super) const UNTRANSLATED: [(&str, &str); 1] = [("LC_ALL", "C")];

/// Formats the full git invocation string from command arguments.
fn format_git_invocation(args: &[&str]) -> String {
    if args.is_empty() {
        return "git".to_string();
    }

    format!("git {}", args.join(" "))
}

/// Formats a git invocation from owned command arguments.
pub(super) fn format_git_invocation_from_strings(args: &[String]) -> String {
    let argument_refs = args.iter().map(String::as_str).collect::<Vec<_>>();

    format_git_invocation(&argument_refs)
}

/// Runs a git command in `repo_path` and returns raw process output.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
/// * `args` - Git command arguments
///
/// # Returns
/// The process output, including status, stdout, and stderr.
///
/// # Errors
/// Returns [`GitError::CommandFailed`] if spawning the command fails.
pub(super) fn run_git_command_output_sync(
    repo_path: &Path,
    args: &[&str],
) -> Result<Output, GitError> {
    run_git_command_output_with_env_sync(repo_path, args, &[] as &[(&str, &str)])
}

/// Runs a git command in `repo_path` with environment overrides and returns
/// raw process output.
///
/// Applies non-interactive defaults (`GIT_TERMINAL_PROMPT=0`,
/// `GCM_INTERACTIVE=never`, and SSH batch mode) and closes stdin so
/// credential failures do not block waiting for terminal input.
/// Caller-provided `environment` pairs are then applied and can override
/// these defaults.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
/// * `args` - Git command arguments
/// * `environment` - Environment variables applied to the git process
///
/// # Returns
/// The process output, including status, stdout, and stderr.
///
/// # Errors
/// Returns [`GitError::CommandFailed`] if spawning the command fails.
pub(super) fn run_git_command_output_with_env_sync<Key, Value>(
    repo_path: &Path,
    args: &[&str],
    environment: &[(Key, Value)],
) -> Result<Output, GitError>
where
    Key: AsRef<std::ffi::OsStr>,
    Value: AsRef<std::ffi::OsStr>,
{
    let overrides = environment
        .iter()
        .map(|(key, value)| (key.as_ref().to_os_string(), value.as_ref().to_os_string()))
        .collect::<Vec<_>>();
    let hook_event_keys = if disables_hooks(args.iter().copied()) {
        configured_hook_event_keys_sync(repo_path, &overrides).map_err(|stderr| {
            GitError::CommandFailed {
                command: format_git_invocation(args),
                stderr,
            }
        })?
    } else {
        Vec::new()
    };
    let mut command = Command::new("git");
    command
        .args(pin_transport_programs(args))
        .current_dir(repo_path)
        .stdin(Stdio::null());
    apply_non_interactive_environment(&mut command, args, &hook_event_keys);
    command.envs(overrides);

    let span = GitCommandSpan::start(args.iter().copied());
    match command.output() {
        Ok(output) => {
            span.exited(
                output.status.code(),
                output.stdout.len().saturating_add(output.stderr.len()),
            );

            Ok(output)
        }
        Err(error) => {
            span.failed(false);

            Err(GitError::CommandFailed {
                command: format_git_invocation(args),
                stderr: error.to_string(),
            })
        }
    }
}

/// Graft file Git reads instead of `info/grafts`: a path below a file,
/// which can never exist, so Git reads no grafts and warns about none.
const NO_GRAFT_FILE: &str = "/dev/null/grafts";

/// Hooks directory host Git commands search instead of the configured one:
/// a file, below which no hook can exist, so Git runs none.
pub(super) const NO_HOOKS_DIRECTORY: &str = "/dev/null";

/// Git subcommands that never run a hook or another configured program, so
/// they read the configuration as it is, including the hooks directory
/// that the pre-commit readiness check resolves.
const CONFIGURATION_READERS: [&str; 2] = ["config", "rev-parse"];

/// Returns the `hook.<name>.event` keys of every hook defined in the
/// configuration Git reads in `repo_path` under `overrides`, reusing an
/// earlier listing while its files are unchanged; see [`host_config`].
///
/// # Errors
/// Returns the reason when Git cannot list its configuration, such as a
/// configuration file it cannot parse.
fn configured_hook_event_keys_sync(
    repo_path: &Path,
    overrides: &[(OsString, OsString)],
) -> Result<Vec<OsString>, String> {
    let key = ListingKey::new(repo_path, overrides.to_vec());
    if let Some(hook_event_keys) = host_config::LISTINGS.hook_event_keys(&key) {
        return Ok(hook_event_keys);
    }

    let started = SystemTime::now();
    let mut listings = vec![listing_stdout(list_configuration_sync(
        repo_path, overrides, None,
    ))?];
    let mut listed = BTreeSet::new();
    loop {
        let files = unread_files(&listings, &key, &listed)?;
        if files.is_empty() {
            break;
        }
        let round = listings.len();
        for file in files {
            if host_config::is_read(&listings[round..], &key, &file) {
                continue;
            }
            let unread = list_configuration_sync(repo_path, overrides, Some(&file));
            listings.extend(unread_listing(unread)?);
            listed.insert(file);
        }
    }

    Ok(host_config::LISTINGS.remember(key, started, &listings))
}

/// Lists the configuration Git reads in `repo_path`, or only `file` and
/// what it includes.
fn list_configuration_sync(
    repo_path: &Path,
    overrides: &[(OsString, OsString)],
    file: Option<&Path>,
) -> std::io::Result<Output> {
    let mut command = Command::new("git");
    command
        .args(host_config::LISTING_ARGUMENTS)
        .current_dir(repo_path)
        .stdin(Stdio::null());
    if let Some(file) = file {
        command.arg("--file").arg(file);
    }
    apply_non_interactive_environment(&mut command, &host_config::LISTING_ARGUMENTS, &[]);
    command
        .envs(overrides.iter().cloned())
        .env_remove(host_config::LISTING_ONLY_FILE);

    command.output()
}

/// Returns what [`configured_hook_event_keys_sync`] returns, listing the
/// configuration through cancellable processes.
///
/// # Errors
/// Returns the reason when Git cannot list its configuration.
async fn configured_hook_event_keys_async(
    repo_path: &Path,
    overrides: &[(OsString, OsString)],
) -> Result<Vec<OsString>, String> {
    let key = ListingKey::new(repo_path, overrides.to_vec());
    if let Some(hook_event_keys) = host_config::LISTINGS.hook_event_keys(&key) {
        return Ok(hook_event_keys);
    }

    let started = SystemTime::now();
    let mut listings = vec![listing_stdout(
        list_configuration_async(repo_path, overrides, None).await,
    )?];
    let mut listed = BTreeSet::new();
    loop {
        let files = unread_files(&listings, &key, &listed)?;
        if files.is_empty() {
            break;
        }
        let round = listings.len();
        for file in files {
            if host_config::is_read(&listings[round..], &key, &file) {
                continue;
            }
            let unread = list_configuration_async(repo_path, overrides, Some(&file)).await;
            listings.extend(unread_listing(unread)?);
            listed.insert(file);
        }
    }

    Ok(host_config::LISTINGS.remember(key, started, &listings))
}

/// Lists configuration as [`list_configuration_sync`] does, through a
/// process that stops when the command is dropped.
async fn list_configuration_async(
    repo_path: &Path,
    overrides: &[(OsString, OsString)],
    file: Option<&Path>,
) -> std::io::Result<Output> {
    let mut command = AsyncCommand::new("git");
    command
        .args(host_config::LISTING_ARGUMENTS)
        .current_dir(repo_path)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if let Some(file) = file {
        command.arg("--file").arg(file);
    }
    let listing_arguments = host_config::LISTING_ARGUMENTS.map(String::from);
    apply_non_interactive_environment_async(&mut command, &listing_arguments, &[]);
    command
        .envs(overrides.iter().cloned())
        .env_remove(host_config::LISTING_ONLY_FILE);

    command.output().await
}

/// Returns the standard output of the listing of every file Git reads.
///
/// # Errors
/// Returns why the listing failed: without it the host cannot tell which
/// hooks the command would run.
fn listing_stdout(output: std::io::Result<Output>) -> Result<Vec<u8>, String> {
    let output = output.map_err(|error| error.to_string())?;
    if !output.status.success() {
        let detail = command_output_detail(&output.stdout, &output.stderr);

        return Err(format!("Git could not list its configuration: {detail}"));
    }

    Ok(output.stdout)
}

/// Returns the files `listings` include that Git did not read and the host
/// has not `listed`, before any is read.
///
/// The host lists them in turn and skips one that a listing of an earlier
/// one read, so each file is read once.
///
/// # Errors
/// Returns an error when `listed` and the returned files would pass
/// [`host_config::MAX_UNREAD_INCLUDES`] files; a returned file that another
/// one includes counts as well, since it is not known until that one is
/// read.
fn unread_files(
    listings: &[Vec<u8>],
    key: &ListingKey,
    listed: &BTreeSet<PathBuf>,
) -> Result<BTreeSet<PathBuf>, String> {
    let files = host_config::unread_includes(listings, key, listed);
    if listed.len() + files.len() > host_config::MAX_UNREAD_INCLUDES {
        return Err(format!(
            "Git configuration includes more than {} files it does not read here; remove \
             conditional includes (`includeIf`) that never match so Agentty can check them for \
             hooks",
            host_config::MAX_UNREAD_INCLUDES
        ));
    }

    Ok(files)
}

/// Returns the standard output of the listing of a file Git did not read;
/// nothing when Git exits with an error, such as for a file it cannot parse,
/// from which a later Git process would run no hook either, since it would
/// stop on that file too.
///
/// # Errors
/// Returns an error when the listing did not run to an exit, so its file
/// stays unknown.
fn unread_listing(output: std::io::Result<Output>) -> Result<Option<Vec<u8>>, String> {
    let output = output.map_err(|error| error.to_string())?;
    match output.status.code() {
        Some(0) => Ok(Some(output.stdout)),
        Some(_) => Ok(None),
        None => Err("Git stopped while listing its configuration".to_string()),
    }
}

/// The variable through which a parent Git passes its `-c` options to its
/// children. Inherited from a hook or another Git, it could set again a hook
/// event the host clears, so every host command and listing drops it.
const INHERITED_COMMAND_LINE_CONFIGURATION: &str = "GIT_CONFIG_PARAMETERS";

/// Disables optional index writes and interactive prompts for Git subprocesses.
/// Required locks for staging, commits, and other mutations remain enabled.
/// See [`host_environment`] for the rest of the environment.
fn apply_non_interactive_environment(
    command: &mut Command,
    args: &[&str],
    hook_event_keys: &[OsString],
) {
    command
        .env_remove(INHERITED_COMMAND_LINE_CONFIGURATION)
        .envs(host_environment(
            disables_hooks(args.iter().copied()),
            hook_event_keys,
        ));
}

/// Disables optional index writes and interactive prompts for async Git
/// running `args`.
/// See [`host_environment`] for the rest of the environment.
fn apply_non_interactive_environment_async(
    command: &mut AsyncCommand,
    args: &[String],
    hook_event_keys: &[OsString],
) {
    command
        .env_remove(INHERITED_COMMAND_LINE_CONFIGURATION)
        .envs(host_environment(
            disables_hooks(args.iter().map(String::as_str)),
            hook_event_keys,
        ));
}

/// Returns the environment of every host Git command: no optional index
/// writes, no prompts, SSH in batch mode, the history the objects record
/// (see [`trusted_history_environment`]), no fetch of a missing object, and
/// the [`host_configuration`] that keeps Git from running other programs.
///
/// A missing object in a partial clone would make Git fetch it from the
/// promisor remote, running the transport programs the repository
/// configures, such as `remote.<name>.uploadpack`, where no command line
/// can name another.
fn host_environment(
    disable_hooks: bool,
    hook_event_keys: &[OsString],
) -> Vec<(OsString, OsString)> {
    let git_ssh_command = batch_mode_ssh_command(std::env::var("GIT_SSH_COMMAND").ok());
    let mut environment = [
        ("GIT_OPTIONAL_LOCKS", "0"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GCM_INTERACTIVE", "never"),
        ("GIT_NO_LAZY_FETCH", "1"),
    ]
    .into_iter()
    .chain(trusted_history_environment())
    .map(|(key, value)| (OsString::from(key), OsString::from(value)))
    .collect::<Vec<_>>();
    environment.push(("GIT_SSH_COMMAND".into(), git_ssh_command.into()));
    environment.extend(
        host_configuration(
            std::env::var("GIT_CONFIG_COUNT").ok(),
            disable_hooks,
            hook_event_keys,
        )
        .into_iter()
        .map(|(key, value)| (OsString::from(key), value)),
    );

    environment
}

/// Returns Git's environment configuration, appended after the
/// `configured_count` pairs the caller's environment already passes, that
/// keeps host Git from running programs a session can control: the
/// [`HOST_GIT_CONFIGURATION`], no `core.fsmonitor` daemon, and, when
/// `disable_hooks` is set, no hooks.
///
/// A session can write its worktree, so a hooks directory inside it, such
/// as one a hook manager configures there, or a hook manager reading its
/// configuration from the worktree, would run session-written commands with
/// the host's access. The commit hooks Agentty relies on run inside the
/// session's sandbox instead. Hooks come from two places: the hooks
/// directory, which `core.hooksPath` replaces, and, from Git 2.54, the
/// configuration of any scope, which `core.hooksPath` does not reach and no
/// single key switches off. The caller passes the `hook.<name>.event` key
/// of every hook that configuration defines, from [`host_config`], and each
/// gets an empty value, which clears the hook's events, so it runs on none.
///
/// The environment overrides every configuration file, including a user's
/// global `submodule.recurse=true`, and Git passes it on to the commands it
/// starts, such as the background maintenance after a fetch or a commit; an
/// explicit `git -c` still overrides it.
fn host_configuration(
    configured_count: Option<String>,
    disable_hooks: bool,
    hook_event_keys: &[OsString],
) -> Vec<(String, OsString)> {
    let first = configured_count
        .and_then(|count| count.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut entries = HOST_GIT_CONFIGURATION
        .iter()
        .map(|(key, value)| (OsString::from(key), OsString::from(value)))
        .collect::<Vec<_>>();
    entries.push(("core.fsmonitor".into(), "false".into()));
    if disable_hooks {
        entries.push(("core.hooksPath".into(), NO_HOOKS_DIRECTORY.into()));
        entries.extend(
            hook_event_keys
                .iter()
                .map(|key| (key.clone(), OsString::new())),
        );
    }
    let count = entries.len();
    let mut environment = entries
        .into_iter()
        .enumerate()
        .flat_map(|(offset, (key, value))| {
            let index = first.saturating_add(offset);

            [
                (format!("GIT_CONFIG_KEY_{index}"), key),
                (format!("GIT_CONFIG_VALUE_{index}"), value),
            ]
        })
        .collect::<Vec<_>>();
    environment.push((
        "GIT_CONFIG_COUNT".to_string(),
        first.saturating_add(count).to_string().into(),
    ));

    environment
}

/// Option each remote-transfer subcommand gets for the program it starts
/// for the remote side.
///
/// Over a local or `file://` remote Git starts that program on the host,
/// and the repository can name it in `remote.<name>.uploadpack` or
/// `remote.<name>.receivepack`. Git keeps the first of those values it
/// reads, the repository's, over a command-scope one, so only the command
/// line can name Git's own programs instead.
const TRANSPORT_PROGRAMS: [(&str, &str); 4] = [
    ("fetch", "--upload-pack=git-upload-pack"),
    ("ls-remote", "--upload-pack=git-upload-pack"),
    ("pull", "--upload-pack=git-upload-pack"),
    ("push", "--receive-pack=git-receive-pack"),
];

/// Returns `arguments` with the [`TRANSPORT_PROGRAMS`] option of their
/// subcommand right after it, or unchanged for other subcommands.
fn pin_transport_programs<Argument: AsRef<str>>(arguments: &[Argument]) -> Vec<String> {
    let arguments = arguments.iter().map(AsRef::as_ref).collect::<Vec<_>>();
    let mut pinned = arguments
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let program = git_subcommand_index(&arguments).and_then(|index| {
        TRANSPORT_PROGRAMS
            .iter()
            .find(|(subcommand, _)| *subcommand == arguments[index])
            .map(|(_, option)| (index, (*option).to_string()))
    });
    if let Some((index, option)) = program {
        pinned.insert(index + 1, option);
    }

    pinned
}

/// Returns whether host Git runs `arguments` without the configured hooks:
/// always, except for subcommands that never run one. Even a hook the
/// session cannot write, such as a `pre-push` hook in the shared Git
/// directory, runs in the worktree and commonly runs whatever the worktree
/// configures, so pushes run no hooks either.
fn disables_hooks<'argument>(arguments: impl IntoIterator<Item = &'argument str>) -> bool {
    !git_subcommand(arguments).is_some_and(|subcommand| CONFIGURATION_READERS.contains(&subcommand))
}

/// Configuration every host Git command runs with.
///
/// A session may have left a repository at a submodule path whose hooks and
/// configuration would otherwise run: commands such as checkout, reset,
/// fetch, and rebase never recurse into submodules, and commits, including
/// those a rebase makes, never print a status, which would run `git status`
/// inside them.
///
/// The automatic maintenance a fetch, commit, merge, or rebase starts never
/// prunes worktree records. `git worktree add` creates its record before it
/// locks it, and a prune in between deletes the record and fails the new
/// session's checkout; Git's default maintenance strategy prunes from Git
/// 2.54. Agentty prunes the records of the worktrees it removes itself.
///
/// The host's commits store their messages in UTF-8 with no `encoding`
/// header, which the check of a history before it is published refuses.
///
/// Logs show no signatures: checking one runs the signing program the
/// repository configures, and its output would mix into the messages the
/// host reads.
///
/// A fetch without a remote fetches only the default one: with `fetch.all`
/// Git fetches each remote through a Git process of its own, which gets
/// none of the [`TRANSPORT_PROGRAMS`] options.
const HOST_GIT_CONFIGURATION: [(&str, &str); 6] = [
    ("submodule.recurse", "false"),
    ("commit.status", "false"),
    ("maintenance.worktree-prune.auto", "0"),
    ("i18n.commitEncoding", "UTF-8"),
    ("log.showSignature", "false"),
    // A remote group (`git fetch <group>`) still fetches each remote through
    // a child Git without `--upload-pack`; Agentty fetches no group.
    ("fetch.all", "false"),
];

/// Makes Git read the history the objects record, ignoring `refs/replace`
/// and grafts, which an agent working in a session can write: otherwise a
/// replacement could hide content from Agentty's review diff while a push
/// still sends the real objects.
fn trusted_history_environment() -> [(&'static str, &'static str); 2] {
    [
        ("GIT_NO_REPLACE_OBJECTS", "1"),
        ("GIT_GRAFT_FILE", NO_GRAFT_FILE),
    ]
}

/// Appends SSH batch mode to the configured `GIT_SSH_COMMAND`, or uses plain
/// `ssh` in batch mode when none is configured.
fn batch_mode_ssh_command(configured_command: Option<String>) -> String {
    match configured_command {
        Some(configured_command) => format!("{configured_command} -o BatchMode=yes"),
        None => "ssh -o BatchMode=yes".to_string(),
    }
}

/// Extracts the best human-readable error detail from command output.
pub(super) fn command_output_detail(stdout: &[u8], stderr: &[u8]) -> String {
    let stderr_text = String::from_utf8_lossy(stderr).trim().to_string();
    if !stderr_text.is_empty() {
        return stderr_text;
    }

    let stdout_text = String::from_utf8_lossy(stdout).trim().to_string();
    if !stdout_text.is_empty() {
        return stdout_text;
    }

    "Unknown git error".to_string()
}

/// Resolves the shared repository through cancellable async git commands.
async fn resolve_shared_repo(repo_path: &Path) -> Result<SharedRepo, GitError> {
    let (git_dir, git_common_dir) = git_directory_paths_async(repo_path).await?;
    let is_bare = run_git_command(
        git_common_dir.clone(),
        vec!["rev-parse".to_string(), "--is-bare-repository".to_string()],
        "Git rev-parse --is-bare-repository failed".to_string(),
    )
    .await?;
    if is_bare.trim() == "true" {
        return Ok(SharedRepo::Bare(git_common_dir));
    }

    let shared_git_dir = if git_dir == git_common_dir {
        git_dir
    } else {
        git_common_dir
    };
    let repo_root = repo_root_from_git_dir_async(repo_path, &shared_git_dir).await?;

    Ok(SharedRepo::Working(repo_root))
}

/// Converts SSH-style GitHub remotes into HTTPS while preserving other URLs,
/// as [`repo_url`] answers.
#[must_use]
pub fn normalize_repo_url(remote: &str) -> String {
    let trimmed = remote.trim_end_matches(".git");
    if let Some(path) = trimmed.strip_prefix("git@github.com:") {
        return format!("https://github.com/{path}");
    }

    if let Some(path) = trimmed.strip_prefix("ssh://git@github.com/") {
        return format!("https://github.com/{path}");
    }

    trimmed.to_string()
}

/// Reads absolute git and common git directory paths for `repo_path`.
async fn git_directory_paths_async(repo_path: &Path) -> Result<(PathBuf, PathBuf), GitError> {
    let stdout = run_git_command(
        repo_path.to_path_buf(),
        vec![
            "rev-parse".to_string(),
            "--git-dir".to_string(),
            "--git-common-dir".to_string(),
        ],
        "Git rev-parse failed".to_string(),
    )
    .await?;

    parse_git_directory_paths(repo_path, &stdout)
}

/// Reads absolute git and common git directory paths synchronously.
fn git_directory_paths(repo_path: &Path) -> Result<(PathBuf, PathBuf), GitError> {
    let stdout = run_git_command_sync(
        repo_path,
        &["rev-parse", "--git-dir", "--git-common-dir"],
        "Git rev-parse failed",
    )?;

    parse_git_directory_paths(repo_path, &stdout)
}

/// Parses the two paths emitted by `git rev-parse`.
fn parse_git_directory_paths(
    repo_path: &Path,
    stdout: &str,
) -> Result<(PathBuf, PathBuf), GitError> {
    let mut lines = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let git_dir = lines
        .next()
        .ok_or_else(|| GitError::OutputParse("Git rev-parse output missing git-dir".to_string()))?;
    let git_common_dir = lines.next().ok_or_else(|| {
        GitError::OutputParse("Git rev-parse output missing git-common-dir".to_string())
    })?;

    Ok((
        normalize_git_dir_path(repo_path, git_dir),
        normalize_git_dir_path(repo_path, git_common_dir),
    ))
}

/// Converts a git directory path (typically `.git`) into repository root.
async fn repo_root_from_git_dir_async(
    repo_path: &Path,
    git_dir: &Path,
) -> Result<PathBuf, GitError> {
    if let Some(repo_root) = repo_root_from_dot_git_dir(git_dir) {
        return Ok(repo_root);
    }

    let root = run_git_command(
        repo_path.to_path_buf(),
        vec!["rev-parse".to_string(), "--show-toplevel".to_string()],
        "Git rev-parse --show-toplevel failed".to_string(),
    )
    .await?;

    parse_repo_root(&root)
}

/// Converts a git directory path into a repository root synchronously.
fn repo_root_from_git_dir(repo_path: &Path, git_dir: &Path) -> Result<PathBuf, GitError> {
    if let Some(repo_root) = repo_root_from_dot_git_dir(git_dir) {
        return Ok(repo_root);
    }

    let root = run_git_command_sync(
        repo_path,
        &["rev-parse", "--show-toplevel"],
        "Git rev-parse --show-toplevel failed",
    )?;

    parse_repo_root(&root)
}

/// Returns the parent of a conventional `.git` directory when applicable.
///
/// Returns `None` for any other directory name. A path ending in a `.git`
/// component always has a parent, so the conventional case cannot fail.
fn repo_root_from_dot_git_dir(git_dir: &Path) -> Option<PathBuf> {
    if git_dir.file_name() != Some(std::ffi::OsStr::new(".git")) {
        return None;
    }

    git_dir.parent().map(Path::to_path_buf)
}

/// Parses a non-empty `git rev-parse --show-toplevel` response.
fn parse_repo_root(root: &str) -> Result<PathBuf, GitError> {
    let root = root.trim().to_string();
    if root.is_empty() {
        return Err(GitError::OutputParse(
            "Git rev-parse --show-toplevel returned empty output".to_string(),
        ));
    }

    Ok(PathBuf::from(root))
}

/// Normalizes a git metadata path into absolute form for path comparisons.
fn normalize_git_dir_path(repo_path: &Path, git_path: &str) -> PathBuf {
    let git_path = PathBuf::from(git_path);
    let git_path = if git_path.is_absolute() {
        git_path
    } else {
        repo_path.join(git_path)
    };

    std::fs::canonicalize(&git_path).unwrap_or(git_path)
}

#[cfg(test)]
#[path = "repo_test.rs"]
mod tests;
