//! Records of `git worktree list --porcelain`.

use std::path::PathBuf;

/// One worktree Git has on record.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Worktree {
    /// Local branch, absent when `HEAD` is detached.
    pub(crate) branch: Option<String>,
    /// Reason of its lock, empty when the lock gives none, absent without a
    /// lock.
    pub(crate) lock: Option<String>,
    /// Absolute path of the checkout.
    pub(crate) path: PathBuf,
}

impl Worktree {
    /// Parses the porcelain listing, in order.
    pub(crate) fn parse(listing: &str) -> Vec<Self> {
        listing
            .split("\n\n")
            .filter_map(|block| {
                let mut path = None;
                let mut branch = None;
                let mut lock = None;
                for line in block.lines() {
                    if let Some(value) = line.strip_prefix("worktree ") {
                        path = Some(PathBuf::from(value));
                    } else if let Some(value) = line.strip_prefix("branch refs/heads/") {
                        branch = Some(value.to_owned());
                    } else if let Some(value) = line.strip_prefix("locked") {
                        lock = Some(value.trim_start().to_owned());
                    }
                }

                path.map(|path| Self { branch, lock, path })
            })
            .collect()
    }

    /// Returns the process its lock names as `pid <n>`, a word of its own,
    /// which is how a harness marks the worktrees of its agents.
    pub(crate) fn locking_pid(&self) -> Option<u32> {
        let lock = self.lock.as_ref()?;

        lock.match_indices("pid ").find_map(|(start, word)| {
            if lock[..start]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
            {
                return None;
            }
            let digits: String = lock[start + word.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();

            digits.parse().ok()
        })
    }
}

#[cfg(test)]
#[path = "worktree_test.rs"]
mod tests;
