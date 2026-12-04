//! Forge CLI command boundary used by review-request adapters.

use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::time::Duration;

use ag_telemetry::{Context, Outcome, Span, TraceContextExt};
use tempfile::{Builder, TempDir};
use tokio::process::Command;
use tokio::{task, time};

use super::{ForgeFuture, ForgeKind};

/// Maximum time one forge CLI command may run before it is canceled.
const FORGE_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// One forge CLI invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ForgeCommand {
    /// Argument vector passed to the executable.
    pub(crate) arguments: Vec<String>,
    /// Environment variables applied to the spawned process.
    pub(crate) environment: Vec<(String, String)>,
    /// Executable name passed to the OS process launcher.
    pub(crate) executable: &'static str,
}

impl ForgeCommand {
    /// Builds one forge CLI command with no extra environment.
    pub(crate) fn new(executable: &'static str, arguments: Vec<String>) -> Self {
        Self {
            arguments,
            environment: Vec::new(),
            executable,
        }
    }

    /// Adds one environment variable to the command.
    pub(crate) fn with_environment(mut self, key: &str, value: impl Into<String>) -> Self {
        self.environment.push((key.to_string(), value.into()));

        self
    }
}

/// Raw process output captured from one forge CLI invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ForgeCommandOutput {
    /// Process exit code, or `None` when the process terminated without one.
    pub(crate) exit_code: Option<i32>,
    /// Captured standard error text.
    pub(crate) stderr: String,
    /// Captured standard output text.
    pub(crate) stdout: String,
}

impl ForgeCommandOutput {
    /// Returns whether the command exited successfully.
    pub(crate) fn success(&self) -> bool {
        self.exit_code == Some(0)
    }
}

/// Spawn-time failures before a forge CLI command can complete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ForgeCommandError {
    /// The requested executable was not found on the local machine.
    ExecutableNotFound { executable: String },
    /// The process could not be started for another reason.
    SpawnFailed {
        /// Executable name that failed to spawn.
        executable: String,
        /// Human-readable spawn error detail.
        message: String,
    },
    /// The process exceeded the bounded forge-command runtime.
    TimedOut {
        /// Executable whose process exceeded the timeout.
        executable: String,
        /// Configured command timeout.
        timeout: Duration,
    },
}

impl ForgeCommandError {
    /// Returns the bounded `error.type` exported for this failure.
    fn error_type(&self) -> &'static str {
        match self {
            Self::ExecutableNotFound { .. } => "not_found",
            Self::SpawnFailed { .. } => "spawn",
            Self::TimedOut { .. } => "timeout",
        }
    }
}

/// Public review-request operation that issues forge CLI commands, carried
/// in the execution context so `forge.command` spans can name it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ForgeOperation(pub(crate) &'static str);

/// Content-free `forge.command` span for one forge CLI invocation.
///
/// Records only beneath an active trace, so untraced background polling
/// starts no traces. Arguments, paths, and output text are never exported.
pub(crate) struct ForgeCommandSpan(Option<Span>);

impl ForgeCommandSpan {
    /// Starts a span for one `forge_kind` command when the current context
    /// is traced.
    pub(crate) fn start(forge_kind: ForgeKind) -> Self {
        let context = Context::current();
        if !context.has_active_span() {
            return Self(None);
        }

        let span = Span::child("forge.command");
        span.attribute("agentty.forge.kind", forge_kind.as_str());
        if let Some(ForgeOperation(operation)) = context.get::<ForgeOperation>() {
            span.attribute("agentty.forge.operation", *operation);
        }

        Self(Some(span))
    }

    /// Ends the span from the runner result. A nonzero exit still
    /// completes, because adapters decide whether it is a failure.
    pub(crate) fn finish(self, result: &Result<ForgeCommandOutput, ForgeCommandError>) {
        let Some(span) = self.0 else {
            return;
        };

        match result {
            Ok(output) => {
                if let Some(exit_code) = output.exit_code {
                    span.attribute("process.exit.code", i64::from(exit_code));
                }
                span.attribute("agentty.timed_out", false);
                span.finish(Outcome::Completed);
            }
            Err(error) => {
                span.attribute(
                    "agentty.timed_out",
                    matches!(error, ForgeCommandError::TimedOut { .. }),
                );
                span.fail(error.error_type());
            }
        }
    }
}

/// Async command boundary used by forge adapters.
#[cfg_attr(test, mockall::automock)]
pub(crate) trait ForgeCommandRunner: Send + Sync {
    /// Runs one forge CLI command and returns the captured output.
    fn run(
        &self,
        command: ForgeCommand,
    ) -> ForgeFuture<Result<ForgeCommandOutput, ForgeCommandError>>;
}

/// Variables that point Git at a repository, a worktree, or an object store.
///
/// The process may have inherited them from a Git hook or a wrapper; a forge
/// CLI must start Git from the neutral directory alone, so each is dropped.
const GIT_LOCATION_VARIABLES: [&str; 14] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_GRAFT_FILE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_NAMESPACE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    "GIT_WORK_TREE",
];

/// Name, inside the neutral directory, of the repository `GIT_DIR` names
/// and that never exists: Git then finds no repository, and a `.git` an
/// agent plants in the directory before the command starts is not read.
const NO_REPOSITORY: &str = ".no-repository";

/// Separator of the paths in `GIT_CEILING_DIRECTORIES`: a path holding it
/// cannot name a ceiling.
const CEILING_SEPARATOR: char = ':';

/// Production [`ForgeCommandRunner`] backed by `tokio::process::Command`.
///
/// Every command runs in a fresh, empty directory the host owns, never in a
/// session worktree. The `gh` and `glab` programs start `git` for some
/// subcommands, and that `git` reads the repository around the working
/// directory: the configuration an agent can write there, such as
/// `core.sshCommand`, `credential.helper`, `url.<base>.insteadOf`,
/// `include.path`, and the hooks. Each command names its repository
/// explicitly instead, from the host's record of the remote. The user's own
/// forge authentication and global Git configuration stay in effect; only
/// the system-wide Git configuration is switched off, `GIT_DIR` names a
/// repository that does not exist, and Git cannot climb from the directory
/// into a repository the scratch location sits in. The
/// scratch location, the system temporary directory, is taken to be outside
/// the agents' sandboxes: an agent that could write it could swap the
/// directory for a link to its worktree before the command starts.
pub(crate) struct RealForgeCommandRunner;

impl RealForgeCommandRunner {
    /// Runs one forge CLI command with an explicit upper bound, in a new
    /// empty directory under `scratch_root`, with Git kept from reading any
    /// repository.
    async fn run_command_with_timeout(
        command: ForgeCommand,
        timeout: Duration,
        scratch_root: PathBuf,
    ) -> Result<ForgeCommandOutput, ForgeCommandError> {
        let neutral_directory = NeutralDirectory::create(scratch_root)
            .await
            .map_err(|error| ForgeCommandError::SpawnFailed {
                executable: command.executable.to_string(),
                message: format!("could not create the command's working directory: {error}"),
            })?;
        let result = Self::run_command_in(&command, timeout, &neutral_directory).await;
        neutral_directory.remove().await;

        result
    }

    /// Runs `command` in `neutral_directory` with the neutral Git
    /// environment, after the command's own environment.
    async fn run_command_in(
        command: &ForgeCommand,
        timeout: Duration,
        neutral_directory: &NeutralDirectory,
    ) -> Result<ForgeCommandOutput, ForgeCommandError> {
        let mut process = Command::new(command.executable);
        process.args(&command.arguments);
        process.kill_on_drop(true);
        process.current_dir(&neutral_directory.path);

        for (key, value) in &command.environment {
            process.env(key, value);
        }
        for variable in GIT_LOCATION_VARIABLES {
            process.env_remove(variable);
        }
        process.env("GIT_DIR", neutral_directory.path.join(NO_REPOSITORY));
        process.env("GIT_CONFIG_NOSYSTEM", "1");
        process.env("GIT_CEILING_DIRECTORIES", &neutral_directory.ceiling);

        let output = time::timeout(timeout, process.output())
            .await
            .map_err(|_| ForgeCommandError::TimedOut {
                executable: command.executable.to_string(),
                timeout,
            })?
            .map_err(|error| {
                if error.kind() == ErrorKind::NotFound {
                    return ForgeCommandError::ExecutableNotFound {
                        executable: command.executable.to_string(),
                    };
                }

                ForgeCommandError::SpawnFailed {
                    executable: command.executable.to_string(),
                    message: error.to_string(),
                }
            })?;

        Ok(ForgeCommandOutput {
            exit_code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        })
    }
}

impl ForgeCommandRunner for RealForgeCommandRunner {
    fn run(
        &self,
        command: ForgeCommand,
    ) -> ForgeFuture<Result<ForgeCommandOutput, ForgeCommandError>> {
        Box::pin(async move {
            Self::run_command_with_timeout(command, FORGE_COMMAND_TIMEOUT, std::env::temp_dir())
                .await
        })
    }
}

/// Empty directory one forge CLI command runs in, removed when it ends.
struct NeutralDirectory {
    /// Real path of the scratch location holding the directory: Git, told
    /// to stop here, never reads a repository at or above it.
    ceiling: PathBuf,
    /// Owner of the directory on disk, which removes it if dropped.
    directory: TempDir,
    /// Real path of the directory.
    path: PathBuf,
}

impl NeutralDirectory {
    /// Creates an empty directory under the real path of `scratch_root`,
    /// off the async threads.
    async fn create(scratch_root: PathBuf) -> io::Result<Self> {
        task::spawn_blocking(move || {
            let ceiling = scratch_root.canonicalize()?;
            if ceiling.to_string_lossy().contains(CEILING_SEPARATOR) {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "the scratch location's path holds a character Git reads as a list separator",
                ));
            }
            let directory = Builder::new()
                .prefix("agentty-forge-")
                .tempdir_in(&ceiling)?;
            let path = directory.path().to_path_buf();

            Ok(Self {
                ceiling,
                directory,
                path,
            })
        })
        .await
        .map_err(io::Error::other)?
    }

    /// Removes the directory, off the async threads. A directory that stays
    /// is empty scratch space the operating system clears later.
    async fn remove(self) {
        let _ = task::spawn_blocking(move || self.directory.close()).await;
    }
}

/// Extracts the best human-readable error detail from command output.
pub(crate) fn command_output_detail(output: &ForgeCommandOutput) -> String {
    let stderr_text = output.stderr.trim();
    if !stderr_text.is_empty() {
        return stderr_text.to_string();
    }

    let stdout_text = output.stdout.trim();
    if !stdout_text.is_empty() {
        return stdout_text.to_string();
    }

    "Unknown forge CLI error".to_string()
}

#[cfg(test)]
#[path = "command_test.rs"]
mod tests;
