//! Version discovery and auto-update helpers.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use async_trait::async_trait;
use rustix::process::{self, Pid, Signal};
use semver::Version;
use serde::Deserialize;
use serde_json::Value;
use tempfile::TempPath;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use tokio::process::{Child, Command};
use tokio::time;
use tracing::{debug, warn};

use crate::infra::cargo_install::CargoInstall;
use crate::infra::install_receipt::ShellInstallReceipt;

const AGENTTY_NPM_PACKAGE: &str = "agentty";
const NPM_REGISTRY_LATEST_URL: &str = "https://registry.npmjs.org/agentty/latest";
/// Shell installer of the newest Agentty release.
const SHELL_INSTALLER_URL: &str =
    "https://github.com/agentty-xyz/agentty/releases/latest/download/agentty-installer.sh";
/// Maximum runtime for each npm/curl version-discovery command.
const VERSION_LOOKUP_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum runtime for downloading the shell installer script.
const SHELL_INSTALLER_DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(1);
/// Maximum runtime for a package-manager global install or a shell-installer
/// run.
const VERSION_UPDATE_COMMAND_TIMEOUT: Duration = Duration::from_mins(5);
/// Maximum runtime for a `cargo`, `cargo-binstall`, or `brew` update, which
/// may compile Agentty from source.
const SOURCE_BUILD_UPDATE_COMMAND_TIMEOUT: Duration = Duration::from_mins(30);
/// Homebrew formula of the Agentty tap, qualified so another tap's formula of
/// the same name is never touched.
const HOMEBREW_FORMULA: &str = "agentty-xyz/tap/agentty";

/// Typed error returned by version infrastructure operations.
///
/// Wraps subprocess and I/O failures so callers can distinguish version
/// command errors without parsing opaque strings.
#[derive(Debug, thiserror::Error)]
pub(crate) enum VersionError {
    /// The running binary is none of the documented installs: one global
    /// package-manager install, an `npx` run, a shell install with a matching
    /// receipt, a crates.io `cargo` or `cargo-binstall` install, or a
    /// Homebrew install.
    #[error(
        "This binary is not a global npm, Bun, or pnpm install, an npx run, a shell install with \
         a matching receipt, a crates.io Cargo or cargo-binstall install, or a Homebrew install; \
         update it manually with the method that installed it"
    )]
    UnknownInstallation,

    /// The downloaded shell installer could not be staged in a temporary
    /// file.
    #[error("Failed to stage the shell installer: {message}")]
    InstallerStaging {
        /// Human-readable detail from the underlying I/O error.
        message: String,
    },

    /// A version command subprocess failed to launch or produce output.
    #[error("Failed to run `{command}`: {message}")]
    CommandSpawn {
        /// The program that was being launched (e.g. `"npm"`, `"curl"`).
        command: String,
        /// Human-readable detail from the underlying I/O error.
        message: String,
    },

    /// A version command exceeded its configured runtime bound.
    #[error("`{command}` timed out after {timeout:?}")]
    CommandTimedOut {
        /// The program that exceeded its deadline.
        command: String,
        /// Configured command deadline.
        timeout: Duration,
    },

    /// A version command subprocess exited with a non-zero status.
    #[error("`{command}` exited with status {status}")]
    NonZeroExit {
        /// The program that exited unsuccessfully.
        command: String,
        /// Stringified process exit status.
        status: String,
        /// Combined stderr output from the failed process.
        stderr: String,
    },

    /// A successful command returned a response that could not be decoded.
    #[error("Failed to parse `{provider}` version response")]
    ResponseParse {
        /// Command or service whose response was invalid.
        provider: &'static str,
    },
}

/// Minimal command output needed by version-resolution logic.
#[derive(Debug)]
struct VersionCommandOutput {
    status: String,
    stderr: String,
    stdout: String,
    success: bool,
}

impl VersionCommandOutput {
    /// Returns stdout for a successful command or a contextual exit error.
    fn successful_stdout(self, command: &str) -> Result<String, VersionError> {
        if self.success {
            return Ok(self.stdout);
        }

        Err(VersionError::NonZeroExit {
            command: command.to_string(),
            status: self.status,
            stderr: self.stderr,
        })
    }
}

/// External process and filesystem boundary for version discovery and
/// updates.
#[cfg_attr(test, mockall::automock)]
#[async_trait]
trait VersionCommandRunner: Send + Sync {
    /// Resolves installation links without relying on path naming conventions.
    fn canonicalize_path(&self, path: &Path) -> Option<PathBuf>;

    /// Creates an empty private temporary file that is deleted when the
    /// returned path is dropped.
    fn create_temp_file(&self) -> Result<TempPath, VersionError>;

    /// Reads one file, returning `None` when it cannot be read.
    fn read_file(&self, path: &Path) -> Option<Vec<u8>>;

    /// Runs one command with extra environment variables over the inherited
    /// environment and returns normalized output for parsing.
    ///
    /// A run that times out or is dropped kills the command.
    async fn run_command(
        &self,
        program: &str,
        args: Vec<String>,
        envs: Vec<(String, String)>,
        timeout: Duration,
    ) -> Result<VersionCommandOutput, VersionError>;

    /// Runs one installer that may compile, such as `cargo` or `brew`, like
    /// [`Self::run_command`], from the root directory and in its own process
    /// group.
    ///
    /// Cargo reads `.cargo/config.toml` from the working directory and its
    /// ancestors, so the installer never inherits a project's directory. A
    /// run that times out or is dropped sends `SIGTERM` to the group, which
    /// stops a build's compiler processes and a package manager's helpers
    /// too.
    async fn run_installer(
        &self,
        program: &str,
        args: Vec<String>,
        timeout: Duration,
    ) -> Result<VersionCommandOutput, VersionError>;

    /// Runs the script at `script` with `sh` like [`Self::run_command`], in
    /// its own process group.
    ///
    /// A run that times out or is dropped sends `SIGTERM` to that group
    /// instead of killing `sh` alone, so the script's traps can remove its
    /// temporary files and its children stop with it.
    async fn run_shell_script(
        &self,
        script: &str,
        envs: Vec<(String, String)>,
        timeout: Duration,
    ) -> Result<VersionCommandOutput, VersionError>;
}

/// Production command runner backed by [`tokio::process::Command`].
struct RealVersionCommandRunner;

#[async_trait]
impl VersionCommandRunner for RealVersionCommandRunner {
    fn canonicalize_path(&self, path: &Path) -> Option<PathBuf> {
        std::fs::canonicalize(path).ok()
    }

    fn create_temp_file(&self) -> Result<TempPath, VersionError> {
        create_temp_file_in(&std::env::temp_dir())
    }

    fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        std::fs::read(path).ok()
    }

    async fn run_command(
        &self,
        program: &str,
        args: Vec<String>,
        envs: Vec<(String, String)>,
        timeout: Duration,
    ) -> Result<VersionCommandOutput, VersionError> {
        run_version_command_with_timeout(
            program,
            args,
            envs,
            timeout,
            Interruption::KillProcess,
            None,
        )
        .await
    }

    async fn run_installer(
        &self,
        program: &str,
        args: Vec<String>,
        timeout: Duration,
    ) -> Result<VersionCommandOutput, VersionError> {
        run_version_command_with_timeout(
            program,
            args,
            Vec::new(),
            timeout,
            Interruption::TerminateGroup,
            Some(Path::new("/")),
        )
        .await
    }

    async fn run_shell_script(
        &self,
        script: &str,
        envs: Vec<(String, String)>,
        timeout: Duration,
    ) -> Result<VersionCommandOutput, VersionError> {
        run_version_command_with_timeout(
            "sh",
            vec![script.to_string()],
            envs,
            timeout,
            Interruption::TerminateGroup,
            None,
        )
        .await
    }
}

/// Creates the installer staging file in `directory`.
fn create_temp_file_in(directory: &Path) -> Result<TempPath, VersionError> {
    tempfile::Builder::new()
        .prefix("agentty-installer-")
        .suffix(".sh")
        .tempfile_in(directory)
        .map(tempfile::NamedTempFile::into_temp_path)
        .map_err(|error| VersionError::InstallerStaging {
            message: error.to_string(),
        })
}

/// How an unfinished version subprocess stops when its run times out or is
/// dropped.
enum Interruption {
    /// `SIGKILL` to the direct child only.
    KillProcess,
    /// `SIGTERM` to the child's own process group; see [`TerminatingChild`].
    TerminateGroup,
}

/// Runs one cancellable version subprocess with an explicit deadline,
/// stopping it as `interruption` says when it does not finish, from
/// `directory` when given and the inherited working directory otherwise.
async fn run_version_command_with_timeout(
    program: &str,
    args: Vec<String>,
    envs: Vec<(String, String)>,
    timeout: Duration,
    interruption: Interruption,
    directory: Option<&Path>,
) -> Result<VersionCommandOutput, VersionError> {
    let mut process = Command::new(program);
    process.args(&args).envs(envs).stdin(Stdio::null());
    if let Some(directory) = directory {
        process.current_dir(directory);
    }
    let run = async {
        match interruption {
            Interruption::KillProcess => process.kill_on_drop(true).output().await,
            Interruption::TerminateGroup => TerminatingChild::output(&mut process).await,
        }
    };

    let output = time::timeout(timeout, run)
        .await
        .map_err(|_| VersionError::CommandTimedOut {
            command: program.to_string(),
            timeout,
        })?
        .map_err(|error| VersionError::CommandSpawn {
            command: program.to_string(),
            message: error.to_string(),
        })?;

    Ok(VersionCommandOutput {
        status: output.status.to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
    })
}

/// Child leading its own process group, which receives `SIGTERM` when the
/// child is dropped before it is seen to exit.
///
/// `kill_on_drop` would send `SIGKILL` to the direct child alone: a shell
/// script could not run its `EXIT` and `TERM` traps, and its own children
/// would keep running. The child stays unreaped until the drop checks it, so
/// its process group ID cannot name an unrelated group, and Tokio reaps it
/// once it exits.
///
/// Output goes to unnamed temporary files rather than pipes: after the drop,
/// nothing reads a pipe, and a shell reporting its terminated child on a
/// closed pipe would die of `SIGPIPE` before its traps run.
struct TerminatingChild(Child);

impl TerminatingChild {
    /// Spawns `process` in a new process group and collects its output.
    async fn output(process: &mut Command) -> io::Result<Output> {
        let stdout = tempfile::tempfile()?;
        let stderr = tempfile::tempfile()?;
        process
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?)
            .process_group(0);
        let mut child = Self(process.spawn()?);
        let status = child.0.wait().await?;

        Ok(Output {
            status,
            stderr: Self::read_capture(stderr).await?,
            stdout: Self::read_capture(stdout).await?,
        })
    }

    /// Reads one captured output file from its start.
    async fn read_capture(capture: std::fs::File) -> io::Result<Vec<u8>> {
        let mut capture = tokio::fs::File::from_std(capture);
        let mut bytes = Vec::new();
        capture.rewind().await?;
        capture.read_to_end(&mut bytes).await?;

        Ok(bytes)
    }
}

impl Drop for TerminatingChild {
    fn drop(&mut self) {
        if let Ok(None) = self.0.try_wait()
            && let Some(group) = self
                .0
                .id()
                .and_then(|pid| i32::try_from(pid).ok())
                .and_then(Pid::from_raw)
        {
            let _ = process::kill_process_group(group, Signal::TERM);
        }
    }
}

/// What [`run_update`] did for a recognized installation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UpdateOutcome {
    /// An `npx` run: nothing was installed because `npx` fetches the latest
    /// release on each run.
    AlwaysLatest,
    /// The original installer replaced the running binary with the latest
    /// release; a restart runs it.
    Installed,
}

/// Updates the running binary through its original installer, the single
/// entry point the periodic auto-update uses.
///
/// The installer is the one that owns the binary: the matching global package
/// manager, else the shell installer its receipt names, else the `cargo` or
/// `cargo-binstall` install Cargo's record shows, else Homebrew. An `npx` run
/// installs nothing and reports [`UpdateOutcome::AlwaysLatest`]. Any other
/// binary yields [`VersionError::UnknownInstallation`] for a manual update.
pub(crate) async fn run_update() -> Result<UpdateOutcome, VersionError> {
    let executable = std::env::current_exe().ok();
    let receipt = ShellInstallReceipt::host_path();

    run_update_with_runner(
        executable.as_deref(),
        receipt.as_deref(),
        &RealVersionCommandRunner,
    )
    .await
}

/// Supported global package managers. Local and transient installs are manual.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PackageManager {
    Npm,
    Bun,
    Pnpm,
}

impl PackageManager {
    fn program(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Bun => "bun",
            Self::Pnpm => "pnpm",
        }
    }

    fn discovery_args(self) -> Vec<String> {
        let args = match self {
            Self::Npm => vec!["root", "--global"],
            Self::Pnpm => vec!["list", "--global", "--depth", "0", "--json"],
            Self::Bun => vec!["pm", "bin", "--global"],
        };

        args.into_iter().map(str::to_string).collect()
    }

    fn update_args(self) -> Vec<String> {
        let operation = match self {
            Self::Npm => "i",
            Self::Bun | Self::Pnpm => "add",
        };

        [operation, "-g", "agentty@latest"]
            .into_iter()
            .map(str::to_string)
            .collect()
    }
}

/// Matches the current binary to its installer before mutation.
///
/// Every check compares the binary's resolved location with what the
/// installer itself reports or records, never a path name alone, and the first
/// proof decides:
///
/// 1. Package managers take precedence: exactly one match updates through it
///    and several matches are ambiguous.
/// 2. A shell-installer receipt at `receipt` that proves this binary selects
///    the shell installer; see [`ShellInstallReceipt::for_update`].
/// 3. Cargo's install record below the binary's root selects `cargo install`,
///    or `cargo-binstall` when its manifest also lists Agentty; see
///    [`CargoInstall::for_update`].
/// 4. A binary inside Homebrew's cellar for the Agentty formula selects `brew
///    upgrade`.
/// 5. A binary inside the `npm` cache's `npx` directory is an `npx` run.
async fn run_update_with_runner(
    executable: Option<&Path>,
    receipt: Option<&Path>,
    command_runner: &dyn VersionCommandRunner,
) -> Result<UpdateOutcome, VersionError> {
    let executable = executable
        .and_then(|path| command_runner.canonicalize_path(path))
        .ok_or(VersionError::UnknownInstallation)?;
    match matching_package_managers(&executable, command_runner)
        .await
        .as_slice()
    {
        [manager] => {
            return run_package_update_with_runner(*manager, command_runner)
                .await
                .map(|_| UpdateOutcome::Installed);
        }
        [] => {}
        _ => return Err(VersionError::UnknownInstallation),
    }
    if let Some(receipt) = receipt
        .and_then(|path| command_runner.read_file(path))
        .and_then(|contents| {
            ShellInstallReceipt::for_update(&contents, &executable, |path| {
                command_runner.canonicalize_path(path)
            })
        })
    {
        return run_shell_update_with_runner(&receipt, command_runner)
            .await
            .map(|_| UpdateOutcome::Installed);
    }
    if let Some(install) =
        CargoInstall::for_update(&executable, |path| command_runner.read_file(path))
    {
        return run_cargo_update_with_runner(&install, command_runner)
            .await
            .map(|_| UpdateOutcome::Installed);
    }
    if is_homebrew_install(&executable, command_runner).await {
        return run_homebrew_update_with_runner(command_runner)
            .await
            .map(|_| UpdateOutcome::Installed);
    }
    if is_npx_run(&executable, command_runner).await {
        return Ok(UpdateOutcome::AlwaysLatest);
    }

    Err(VersionError::UnknownInstallation)
}

/// Returns every global package manager whose Agentty install is
/// `executable`.
async fn matching_package_managers(
    executable: &Path,
    command_runner: &dyn VersionCommandRunner,
) -> Vec<PackageManager> {
    let mut matches = Vec::new();
    for manager in [
        PackageManager::Npm,
        PackageManager::Bun,
        PackageManager::Pnpm,
    ] {
        let Ok(output) = command_runner
            .run_command(
                manager.program(),
                manager.discovery_args(),
                Vec::new(),
                VERSION_LOOKUP_COMMAND_TIMEOUT,
            )
            .await
        else {
            continue;
        };
        let Ok(directory) = output.successful_stdout(manager.program()) else {
            continue;
        };
        let candidates = match manager {
            PackageManager::Pnpm => {
                let Ok(packages) = serde_json::from_str::<Vec<Value>>(&directory) else {
                    continue;
                };

                packages
                    .iter()
                    .filter_map(|package| {
                        package["dependencies"][AGENTTY_NPM_PACKAGE]["path"].as_str()
                    })
                    .map(Path::new)
                    .filter(|path| path.is_absolute())
                    .map(|path| path.join("node_modules/.bin_real/agentty"))
                    .collect::<Vec<_>>()
            }
            PackageManager::Npm | PackageManager::Bun => {
                let directory = Path::new(directory.trim());
                if !directory.is_absolute() {
                    continue;
                }
                let package = if manager == PackageManager::Bun {
                    let Some(launcher) =
                        command_runner.canonicalize_path(&directory.join("agentty"))
                    else {
                        continue;
                    };
                    let Some(package) = launcher.parent() else {
                        continue;
                    };

                    package.to_path_buf()
                } else {
                    directory.join(AGENTTY_NPM_PACKAGE)
                };

                vec![package.join("node_modules/.bin_real/agentty")]
            }
        };
        if candidates.iter().any(|candidate| {
            command_runner.canonicalize_path(candidate).as_deref() == Some(executable)
        }) {
            matches.push(manager);
        }
    }

    matches
}

/// Runs one identified global installer through the injected command boundary.
async fn run_package_update_with_runner(
    manager: PackageManager,
    command_runner: &dyn VersionCommandRunner,
) -> Result<String, VersionError> {
    let output = command_runner
        .run_command(
            manager.program(),
            manager.update_args(),
            Vec::new(),
            VERSION_UPDATE_COMMAND_TIMEOUT,
        )
        .await?;

    output.successful_stdout(manager.program())
}

/// Reinstalls the latest crates.io release into the install root that owns the
/// running binary: `cargo-binstall` when it installed Agentty, else
/// `cargo install --locked`.
///
/// The root comes from the binary's resolved location and goes to the command
/// as one argument, so the new binary replaces exactly the running one. The
/// installer runs from the filesystem root, not the inherited directory, so
/// the `.cargo/config.toml` of the project Agentty was started in cannot steer
/// it. A recorded `cargo-binstall` install whose installer is no longer on
/// `PATH`, such as a stale manifest entry, falls back to `cargo install`.
async fn run_cargo_update_with_runner(
    install: &CargoInstall,
    command_runner: &dyn VersionCommandRunner,
) -> Result<String, VersionError> {
    let root = install
        .root()
        .to_str()
        .ok_or(VersionError::UnknownInstallation)?;
    if install.is_binstall() {
        let binstall = run_installer_with_runner(
            command_runner,
            "cargo-binstall",
            &["--no-confirm", "--root", root, AGENTTY_NPM_PACKAGE],
        )
        .await;
        if !matches!(binstall, Err(VersionError::CommandSpawn { .. })) {
            return binstall;
        }
    }

    run_installer_with_runner(
        command_runner,
        "cargo",
        &["install", AGENTTY_NPM_PACKAGE, "--locked", "--root", root],
    )
    .await
}

/// Runs one installer through the injected boundary and returns its stdout.
async fn run_installer_with_runner(
    command_runner: &dyn VersionCommandRunner,
    program: &str,
    args: &[&str],
) -> Result<String, VersionError> {
    let output = command_runner
        .run_installer(
            program,
            args.iter().map(ToString::to_string).collect(),
            SOURCE_BUILD_UPDATE_COMMAND_TIMEOUT,
        )
        .await?;

    output.successful_stdout(program)
}

/// Returns whether `executable` lives in the cellar `brew` reports for the
/// Agentty formula, so Homebrew owns it.
async fn is_homebrew_install(executable: &Path, command_runner: &dyn VersionCommandRunner) -> bool {
    let Some(cellar) = lookup_path(command_runner, "brew", &["--cellar", HOMEBREW_FORMULA]).await
    else {
        return false;
    };

    cellar.file_name() == Some(OsStr::new(AGENTTY_NPM_PACKAGE)) && executable.starts_with(&cellar)
}

/// Upgrades the Agentty formula through Homebrew.
async fn run_homebrew_update_with_runner(
    command_runner: &dyn VersionCommandRunner,
) -> Result<String, VersionError> {
    run_installer_with_runner(command_runner, "brew", &["upgrade", HOMEBREW_FORMULA]).await
}

/// Returns whether `executable` lives in the `_npx` directory of the `npm`
/// cache, where `npx` keeps the packages it runs.
async fn is_npx_run(executable: &Path, command_runner: &dyn VersionCommandRunner) -> bool {
    lookup_path(command_runner, "npm", &["config", "get", "cache"])
        .await
        .is_some_and(|cache| executable.starts_with(cache.join("_npx")))
}

/// Runs a lookup command that prints one absolute directory and returns its
/// resolved path, or `None` when the command is missing, fails, or prints
/// anything else.
async fn lookup_path(
    command_runner: &dyn VersionCommandRunner,
    program: &str,
    args: &[&str],
) -> Option<PathBuf> {
    let output = command_runner
        .run_command(
            program,
            args.iter().map(ToString::to_string).collect(),
            Vec::new(),
            VERSION_LOOKUP_COMMAND_TIMEOUT,
        )
        .await
        .ok()?;
    let stdout = output.successful_stdout(program).ok()?;
    let path = Path::new(stdout.trim());

    path.is_absolute()
        .then(|| command_runner.canonicalize_path(path))
        .flatten()
}

/// Reinstalls the latest release into the receipt's prefix by downloading the
/// shell installer to a temporary file and then running it with `sh`.
///
/// The script is never piped into a shell, and dropping the staging path
/// deletes it on every return path, including cancellation. A timeout or
/// cancellation sends `SIGTERM` to the installer's process group, so its
/// traps remove its work directory and staged binary.
async fn run_shell_update_with_runner(
    receipt: &ShellInstallReceipt,
    command_runner: &dyn VersionCommandRunner,
) -> Result<String, VersionError> {
    let installer = command_runner.create_temp_file()?;
    let installer_path = installer
        .to_str()
        .ok_or_else(|| VersionError::InstallerStaging {
            message: format!("non-UTF-8 path {}", installer.display()),
        })?
        .to_string();
    let download_args = [
        "--proto",
        "=https",
        "--tlsv1.2",
        "--fail",
        "--location",
        "--silent",
        "--show-error",
        "--output",
        &installer_path,
        SHELL_INSTALLER_URL,
    ];
    command_runner
        .run_command(
            "curl",
            download_args.into_iter().map(str::to_string).collect(),
            Vec::new(),
            SHELL_INSTALLER_DOWNLOAD_TIMEOUT,
        )
        .await?
        .successful_stdout("curl")?;
    // Name the receipt's prefix explicitly and clear an inherited unmanaged
    // target so the installer replaces exactly the binary the receipt proved.
    let installer_envs = vec![
        (
            "AGENTTY_INSTALL_DIR".to_string(),
            receipt.install_prefix().to_string_lossy().into_owned(),
        ),
        ("AGENTTY_NO_MODIFY_PATH".to_string(), "1".to_string()),
        ("AGENTTY_UNMANAGED_INSTALL".to_string(), String::new()),
    ];
    let output = command_runner
        .run_shell_script(
            &installer_path,
            installer_envs,
            VERSION_UPDATE_COMMAND_TIMEOUT,
        )
        .await?;

    output.successful_stdout("sh")
}

/// Returns the version tag (`vX.Y.Z`) that `executable --version` reports,
/// or `None` when it cannot run or reports no version.
///
/// This tells whether the binary on disk was replaced since this process
/// started, without any network lookup.
pub(crate) async fn installed_version_tag(executable: &Path) -> Option<String> {
    installed_version_tag_with_runner(executable, &RealVersionCommandRunner).await
}

/// Runs the installed-version probe through an injected command boundary.
async fn installed_version_tag_with_runner(
    executable: &Path,
    command_runner: &dyn VersionCommandRunner,
) -> Option<String> {
    let output = command_runner
        .run_command(
            executable.to_str()?,
            vec!["--version".to_string()],
            Vec::new(),
            VERSION_LOOKUP_COMMAND_TIMEOUT,
        )
        .await
        .ok()?;
    let stdout = output.successful_stdout("agentty").ok()?;
    let version = parse_version(stdout.split_whitespace().last()?)?;

    Some(version_tag(&version))
}

#[derive(Debug, Deserialize)]
struct NpmRegistryLatestResponse {
    version: String,
}

/// Returns the latest npmjs version tag (`vX.Y.Z`) for `agentty`.
pub async fn latest_npm_version_tag() -> Option<String> {
    latest_npm_version_tag_with_runner(&RealVersionCommandRunner).await
}

/// Runs latest-version discovery through an injected command boundary.
async fn latest_npm_version_tag_with_runner(
    command_runner: &dyn VersionCommandRunner,
) -> Option<String> {
    let result = fetch_latest_npm_version_tag(command_runner).await;

    latest_version_from_result(result)
}

/// Converts one lookup result while retaining diagnostics.
fn latest_version_from_result(result: Result<String, VersionError>) -> Option<String> {
    match result {
        Ok(version_tag) => Some(version_tag),
        Err(error) => {
            warn!(%error, "Failed to discover latest npm version");

            None
        }
    }
}

/// Returns `true` when `candidate_version` is newer than `current_version`.
pub(crate) fn is_newer_than_current_version(
    current_version: &str,
    candidate_version: &str,
) -> bool {
    let Some(current_version) = parse_version(current_version) else {
        return false;
    };

    let Some(candidate_version) = parse_version(candidate_version) else {
        return false;
    };

    candidate_version > current_version
}

async fn fetch_latest_npm_version_tag(
    command_runner: &dyn VersionCommandRunner,
) -> Result<String, VersionError> {
    match fetch_latest_version_with_npm_cli(command_runner).await {
        Ok(latest_version) => return Ok(version_tag(&latest_version)),
        Err(error) => {
            debug!(%error, "npm CLI version lookup failed; trying registry fallback");
        }
    }

    let latest_version = fetch_latest_version_with_registry_curl(command_runner).await?;

    Ok(version_tag(&latest_version))
}

async fn fetch_latest_version_with_npm_cli(
    command_runner: &dyn VersionCommandRunner,
) -> Result<Version, VersionError> {
    let output = command_runner
        .run_command(
            "npm",
            vec![
                "view".to_string(),
                AGENTTY_NPM_PACKAGE.to_string(),
                "version".to_string(),
                "--json".to_string(),
            ],
            Vec::new(),
            VERSION_LOOKUP_COMMAND_TIMEOUT,
        )
        .await?;
    let stdout = output.successful_stdout("npm")?;

    parse_npm_cli_version_response(&stdout).ok_or(VersionError::ResponseParse { provider: "npm" })
}

fn parse_npm_cli_version_response(response: &str) -> Option<Version> {
    let version: String = serde_json::from_str(response).ok()?;

    parse_version(&version)
}

async fn fetch_latest_version_with_registry_curl(
    command_runner: &dyn VersionCommandRunner,
) -> Result<Version, VersionError> {
    let output = command_runner
        .run_command(
            "curl",
            vec!["-fsSL".to_string(), NPM_REGISTRY_LATEST_URL.to_string()],
            Vec::new(),
            VERSION_LOOKUP_COMMAND_TIMEOUT,
        )
        .await?;
    let stdout = output.successful_stdout("curl")?;

    parse_registry_latest_response(&stdout).ok_or(VersionError::ResponseParse {
        provider: "npm registry",
    })
}

fn parse_registry_latest_response(response: &str) -> Option<Version> {
    let payload: NpmRegistryLatestResponse = serde_json::from_str(response).ok()?;

    parse_version(&payload.version)
}

fn parse_version(version: &str) -> Option<Version> {
    let normalized_version = version.strip_prefix('v').unwrap_or(version);

    Version::parse(normalized_version).ok()
}

fn version_tag(version: &Version) -> String {
    format!("v{version}")
}

#[cfg(test)]
#[path = "version_test.rs"]
mod tests;
