//! The machine the collector runs on: child processes, the clock, and the
//! collecting process's id.

use std::path::Path;
use std::process::{self, Command};
use std::time::SystemTime;

/// What the collector asks of the machine.
///
/// [`collect`](crate::collect) asks the real machine. A caller's tests
/// implement the trait and call [`collect_with`](crate::collect_with), as a
/// rule to script `ps`, `lsof`, `du`, and `gh` and to pass `git` and `rm`
/// through.
pub trait Host {
    /// Runs `program` with `arguments` in `directory` and returns its
    /// standard output. The collector runs `git`, `ps`, `lsof`, `du`, `rm`,
    /// and, unless the collection is offline, `gh`.
    ///
    /// # Errors
    /// Returns an error when the program cannot start or exits
    /// unsuccessfully.
    fn output(&self, program: &str, arguments: &[&str], directory: &Path)
    -> Result<String, String>;

    /// Returns the time the idle windows are counted back from.
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    /// Returns the id of the collecting process, whose own ancestors hold
    /// the locks the collector may release.
    fn pid(&self) -> u32 {
        process::id()
    }
}

/// The real machine.
pub(crate) struct SystemHost;

impl Host for SystemHost {
    fn output(
        &self,
        program: &str,
        arguments: &[&str],
        directory: &Path,
    ) -> Result<String, String> {
        let output = Command::new(program)
            .args(arguments)
            .current_dir(directory)
            .output()
            .map_err(|error| format!("Failed to run {program}: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "{program} {} failed: {}",
                arguments.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }

        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

#[cfg(test)]
#[path = "host_test.rs"]
mod tests;
