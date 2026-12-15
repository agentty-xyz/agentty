//! The running processes, read once before anything is removed.

use std::collections::HashMap;
use std::iter;
use std::path::{Path, PathBuf};

use crate::host::Host;

/// What the running processes are and touch.
#[derive(Default)]
pub(crate) struct Running {
    /// Command line of every process.
    commands: Vec<String>,
    /// Working directory of every process `lsof` lists.
    directories: Vec<PathBuf>,
    /// Parent of every process, by pid.
    parents: HashMap<u32, u32>,
}

impl Running {
    /// Lists the processes with `ps -axo pid=,ppid=,command=` and their
    /// working directories with `lsof -d cwd -Fn`.
    ///
    /// # Errors
    /// Returns an error when either listing fails.
    pub(crate) fn read(host: &dyn Host, directory: &Path) -> Result<Self, String> {
        let processes = host.output("ps", &["-axo", "pid=,ppid=,command="], directory)?;
        let directories = host.output("lsof", &["-d", "cwd", "-Fn"], directory)?;
        let mut running = Self {
            directories: directories
                .lines()
                .filter_map(|line| line.strip_prefix('n'))
                .map(PathBuf::from)
                .collect(),
            ..Self::default()
        };
        for (pid, parent, command) in processes.lines().filter_map(Self::process) {
            running.parents.insert(pid, parent);
            running.commands.push(command.to_owned());
        }

        Ok(running)
    }

    /// Returns whether a process works in `path` or names it in its command.
    /// A command names `path` where no character that continues a file name
    /// follows it: a letter, a digit, `-`, `_`, or `.`.
    pub(crate) fn uses(&self, path: &Path) -> bool {
        let name = path.to_string_lossy();

        self.directories
            .iter()
            .any(|directory| directory.starts_with(path))
            || self.commands.iter().any(|command| {
                command
                    .match_indices(name.as_ref())
                    .any(|(start, matched)| {
                        command[start + matched.len()..]
                            .chars()
                            .next()
                            .is_none_or(|next| {
                                !(next.is_alphanumeric() || ['-', '_', '.'].contains(&next))
                            })
                    })
            })
    }

    /// Returns whether `pid` runs and is neither `process` nor one of its
    /// ancestors.
    pub(crate) fn runs_apart_from(&self, pid: u32, process: u32) -> bool {
        let mut lineage = iter::successors(Some(process), |pid| self.parents.get(pid).copied())
            .take(self.parents.len() + 1);

        self.parents.contains_key(&pid) && lineage.all(|ancestor| ancestor != pid)
    }

    /// Splits one `ps` line into the pid, the parent's pid, and the command.
    fn process(line: &str) -> Option<(u32, u32, &str)> {
        let (pid, rest) = line.trim_start().split_once(char::is_whitespace)?;
        let rest = rest.trim_start();
        let (parent, command) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));

        Some((
            pid.parse().ok()?,
            parent.parse().ok()?,
            command.trim_start(),
        ))
    }
}

#[cfg(test)]
#[path = "running_test.rs"]
mod tests;
