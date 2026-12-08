//! Process boundary of the live check: `gh` and `git` run with their
//! arguments as separate entries, and waiting goes through the same boundary
//! so tests never sleep.

use std::io::{self, ErrorKind, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::validation::error_text;

/// What a finished process left behind.
pub(super) struct Output {
    /// Standard error, lossily decoded.
    pub(super) stderr: String,
    /// Standard output, lossily decoded.
    pub(super) stdout: String,
    /// Whether the process exited with status zero.
    pub(super) success: bool,
}

/// Processes and waiting.
#[cfg_attr(test, mockall::automock)]
pub(super) trait Host {
    /// Runs `program` with `arguments`, feeding it `input` on standard input
    /// (nothing when empty),
    /// and returns what it printed once it exited.
    ///
    /// # Errors
    /// Returns an error when the process cannot be started or fed.
    fn run(&self, program: &str, arguments: &[String], input: &str) -> Result<Output, String>;

    /// Waits for `seconds`.
    fn sleep(&self, seconds: u64);
}

/// Host adapter that starts real processes.
pub(super) struct ProcessHost;

impl Host for ProcessHost {
    fn run(&self, program: &str, arguments: &[String], input: &str) -> Result<Output, String> {
        let mut child = Command::new(program)
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(error_text)?;
        let mut pipe = child.stdin.take().ok_or("Standard input is not open")?;
        // A process that exits before reading its input still explains itself
        // on standard error.
        let written = pipe.write_all(input.as_bytes());
        drop(pipe);
        written.or_else(tolerate_closed_pipe).map_err(error_text)?;
        let finished = child.wait_with_output().map_err(error_text)?;

        Ok(Output {
            stderr: String::from_utf8_lossy(&finished.stderr).into_owned(),
            stdout: String::from_utf8_lossy(&finished.stdout).into_owned(),
            success: finished.status.success(),
        })
    }

    fn sleep(&self, seconds: u64) {
        std::thread::sleep(Duration::from_secs(seconds));
    }
}

/// A write that finds the pipe closed is no failure of its own.
fn tolerate_closed_pipe(error: io::Error) -> io::Result<()> {
    if error.kind() == ErrorKind::BrokenPipe {
        return Ok(());
    }

    Err(error)
}

#[cfg(test)]
#[path = "host_test.rs"]
mod tests;
