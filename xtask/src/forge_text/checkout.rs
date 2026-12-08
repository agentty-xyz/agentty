//! The run's clone of the throwaway repository: the commits it makes and the
//! pushes it sends, with every argument handed to `git` as its own entry.

use std::fs;
use std::path::PathBuf;

use crate::forge_text::confine;
use crate::forge_text::host::{Host, Output};
use crate::validation::error_text;

/// Attempts to push a commit.
const ATTEMPTS: u64 = 5;

/// A clone of the throwaway repository whose `origin` is it.
pub(super) struct Checkout<'host> {
    host: &'host dyn Host,
    path: PathBuf,
    slug: String,
}

impl<'host> Checkout<'host> {
    pub(super) fn new(host: &'host dyn Host, path: PathBuf, slug: String) -> Self {
        Self { host, path, slug }
    }

    /// Refuses a clone that is not a repository of its own whose `origin` is
    /// the throwaway repository, since the run pushes there and merges there.
    ///
    /// # Errors
    /// Returns an error when the clone is not that repository.
    pub(super) fn check(&self) -> Result<(), String> {
        let top = self.git(&["rev-parse", "--show-toplevel"], "")?;
        let top = PathBuf::from(top).canonicalize().map_err(error_text)?;
        if top != self.path.canonicalize().map_err(error_text)? {
            return Err(format!(
                "{} is not a repository of its own",
                self.path.display()
            ));
        }
        let origin = self.git(&["remote", "get-url", "origin"], "")?;
        let endings = ["/", ":"].map(|separator| format!("{separator}{}", self.slug));
        let names_it = endings.iter().any(|ending| {
            origin.ends_with(ending.as_str()) || origin.ends_with(&format!("{ending}.git"))
        });
        if !names_it {
            return Err(format!("The origin of the clone is not {}", self.slug));
        }

        Ok(())
    }

    /// Commits the case file `key` with `message` on `branch`, which starts
    /// at `parent`, and pushes it. Returns the commit.
    ///
    /// # Errors
    /// Returns an error when a name is not plain, a step fails, or the push
    /// keeps failing.
    pub(super) fn commit_case(
        &self,
        branch: &str,
        parent: &str,
        directory: &str,
        (key, message): (&str, &str),
    ) -> Result<String, String> {
        confine::branch(branch)?;
        let relative = format!("{directory}/{branch}.txt");
        let file = confine::confined(&self.path, &relative)?;
        self.git(&["checkout", "-q", "-B", branch, parent], "")?;
        fs::create_dir_all(self.path.join(directory)).map_err(error_text)?;
        fs::write(&file, format!("{key}\n")).map_err(error_text)?;
        self.git(&["add", "--", &relative], "")?;
        self.git(&["commit", "-q", "--cleanup=verbatim", "-F", "-"], message)?;
        let oid = self.git(&["rev-parse", "HEAD"], "")?;
        self.push_branch(branch)?;

        Ok(oid)
    }

    /// Pushes `branch`, again after a pause when the forge refuses.
    ///
    /// # Errors
    /// Returns an error when the push keeps failing.
    pub(super) fn push_branch(&self, branch: &str) -> Result<(), String> {
        let refspec = format!("{branch}:refs/heads/{branch}");
        let mut stderr = String::new();
        for attempt in 0..ATTEMPTS {
            let output = self.run_git(&["push", "-q", "origin", &refspec], "")?;
            if output.success {
                return Ok(());
            }
            stderr = output.stderr;
            self.host.sleep(5 * (attempt + 1));
        }

        Err(format!("push kept failing: {}", tail(&stderr, 300)))
    }

    /// Runs `git` in the clone and returns its trimmed standard output.
    ///
    /// # Errors
    /// Returns an error when `git` cannot run or fails.
    pub(super) fn git(&self, arguments: &[&str], input: &str) -> Result<String, String> {
        let output = self.run_git(arguments, input)?;
        if !output.success {
            return Err(format!(
                "git {} failed: {}",
                arguments.first().copied().unwrap_or_default(),
                crate::forge_text::github::excerpt(&output.stderr, 500)
            ));
        }

        Ok(output.stdout.trim().to_string())
    }

    fn run_git(&self, arguments: &[&str], input: &str) -> Result<Output, String> {
        let mut full = vec!["-C".to_string(), self.path.to_string_lossy().into_owned()];
        full.extend(arguments.iter().map(ToString::to_string));

        self.host.run("git", &full, input)
    }
}

/// The last `limit` characters of `text`, trimmed.
fn tail(text: &str, limit: usize) -> String {
    let text = text.trim();
    let skipped = text.chars().count().saturating_sub(limit);

    text.chars().skip(skipped).collect()
}

#[cfg(test)]
#[path = "checkout_test.rs"]
mod tests;
