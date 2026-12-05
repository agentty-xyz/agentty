//! How the application process ends: with an exit code, or by replacing
//! itself with the installed Agentty binary.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::{env, fs};

/// Executable and arguments a restart runs again, resolved at launch.
///
/// The executable is the launch's `argv[0]` made absolute, without resolving
/// links: a relative name is joined to the launch directory and a bare name
/// is looked up on `PATH`. Installers update the path the user ran, not the
/// file it pointed to: Homebrew moves its `bin` link to the new version's
/// cellar and removes the old one, and the shell installer and Cargo rename
/// a new file over the old path. [`env::current_exe`] is only the fallback:
/// on Linux it reads `/proc/self/exe`, which names the replaced file, now
/// deleted, and on macOS it can name the old cellar's resolved path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestartCommand {
    /// Arguments after `argv[0]`, unchanged.
    arguments: Vec<OsString>,
    /// Absolute path of the executable to run.
    executable: PathBuf,
    /// The launch's `argv[0]`, passed on unchanged.
    program: OsString,
}

impl RestartCommand {
    /// Resolves the command of this launch from its arguments, working
    /// directory, and `PATH`.
    pub fn capture() -> Self {
        Self::resolve(
            env::args_os().collect(),
            env::current_dir().ok().as_deref(),
            env::var_os("PATH").as_deref(),
            env::current_exe().ok(),
            is_executable_file,
        )
    }

    /// Returns the arguments after `argv[0]`.
    pub fn arguments(&self) -> &[OsString] {
        &self.arguments
    }

    /// Returns the absolute path of the executable to run.
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    /// Returns the launch's `argv[0]`.
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    /// Resolves `argv` against `current_dir` and `search_path`, falling back
    /// to `current_exe` and then to `argv[0]` as given.
    fn resolve(
        argv: Vec<OsString>,
        current_dir: Option<&Path>,
        search_path: Option<&OsStr>,
        current_exe: Option<PathBuf>,
        is_executable: impl Fn(&Path) -> bool,
    ) -> Self {
        let mut argv = argv.into_iter();
        let program = argv.next().unwrap_or_default();
        let executable = Self::locate(&program, current_dir, search_path, is_executable)
            .or(current_exe)
            .unwrap_or_else(|| PathBuf::from(&program));

        Self {
            arguments: argv.collect(),
            executable,
            program,
        }
    }

    /// Returns the absolute path `program` names, as a shell would run it.
    fn locate(
        program: &OsStr,
        current_dir: Option<&Path>,
        search_path: Option<&OsStr>,
        is_executable: impl Fn(&Path) -> bool,
    ) -> Option<PathBuf> {
        let program_path = Path::new(program);
        if program_path.is_absolute() {
            return Some(program_path.to_path_buf());
        }
        if program.as_encoded_bytes().contains(&b'/') {
            return current_dir.map(|directory| directory.join(program_path));
        }
        if program.is_empty() {
            return None;
        }

        env::split_paths(search_path?)
            .map(|directory| directory.join(program_path))
            .find(|candidate| candidate.is_absolute() && is_executable(candidate))
    }
}

/// Returns whether `path` is a regular file someone may execute.
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// Process boundary that replaces the running process.
#[cfg_attr(test, mockall::automock)]
pub trait ProcessReplacer {
    /// Replaces this process with `command`, keeping its process ID, and
    /// returns only when that fails, with the reason.
    fn replace(&self, command: &RestartCommand) -> io::Error;
}

/// Production replacer backed by `execvp`.
pub struct ExecProcessReplacer;

impl ProcessReplacer for ExecProcessReplacer {
    fn replace(&self, command: &RestartCommand) -> io::Error {
        Command::new(command.executable())
            .arg0(command.program())
            .args(command.arguments())
            .exec()
    }
}

/// How the application process ends once its runtime has stopped.
#[derive(Debug, PartialEq)]
pub enum Exit {
    /// Exit with this code.
    Code(ExitCode),
    /// Replace this process with the installed binary, as the user
    /// confirmed.
    Restart,
}

impl Exit {
    /// Exit with success, as after the user quits.
    pub const SUCCESS: Self = Self::Code(ExitCode::SUCCESS);

    /// Ends the process as `self` says, running `command` for a restart.
    ///
    /// Call this only after the async runtime has shut down: the application
    /// shutdown has then stopped its workers, closed the database, restored
    /// the terminal, and released the instance lock, and dropping the async
    /// runtime has dropped every remaining task, whose guards kill the
    /// process groups of agents and commands still running. Replacing the
    /// process runs no destructor, so
    /// anything still owned here would outlive it.
    pub fn finish(self, command: &RestartCommand) -> ExitCode {
        self.finish_with(command, &ExecProcessReplacer, &mut io::stderr())
    }

    /// Ends the process through `replacer`, printing a failed replacement to
    /// `stderr` and exiting with failure, on the terminal already restored.
    fn finish_with(
        self,
        command: &RestartCommand,
        replacer: &dyn ProcessReplacer,
        stderr: &mut dyn Write,
    ) -> ExitCode {
        match self {
            Self::Code(code) => code,
            Self::Restart => {
                let error = replacer.replace(command);
                let _ = writeln!(
                    stderr,
                    "Failed to restart Agentty from `{}`: {error}. Start it again to use the \
                     installed version.",
                    command.executable().display()
                );

                ExitCode::FAILURE
            }
        }
    }
}

#[cfg(test)]
#[path = "process_restart_test.rs"]
mod tests;
