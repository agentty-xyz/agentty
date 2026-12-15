//! What GitHub says about the pull requests of a worktree's branch: how a
//! squash merge shows, which leaves the branch's commits off `origin/main`.

use std::path::Path;

use serde::Deserialize;

use crate::host::Host;

/// What is known about the pull requests of a worktree's branch. Among
/// several pull requests of one branch the later variant decides.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum PullRequest {
    /// GitHub was not asked.
    Unasked,
    /// GitHub gave no answer that reads.
    Unknown,
    /// The branch has none.
    Missing,
    /// It was closed without a merge.
    Closed,
    /// It merged from a commit other than the worktree's `HEAD`.
    MergedElsewhere,
    /// It is open, also while it waits in a merge queue.
    Open,
    /// It merged from the worktree's `HEAD`.
    Merged,
}

impl PullRequest {
    /// Asks `gh pr list --head <branch> --state all --json state,headRefOid`
    /// in `worktree` and reads the answer against `head`, the commit of the
    /// worktree. A `gh` that is missing, fails, or prints anything else
    /// answers [`PullRequest::Unknown`].
    pub(crate) fn ask(host: &dyn Host, worktree: &Path, branch: &str, head: &str) -> Self {
        let arguments = [
            "pr",
            "list",
            "--head",
            branch,
            "--state",
            "all",
            "--json",
            "state,headRefOid",
        ];
        let Ok(answer) = host.output("gh", &arguments, worktree) else {
            return Self::Unknown;
        };
        let Ok(entries) = serde_json::from_str::<Vec<Entry>>(&answer) else {
            return Self::Unknown;
        };

        entries
            .iter()
            .map(|entry| entry.read(head))
            .max()
            .unwrap_or(Self::Missing)
    }

    /// Returns why a worktree with commits that are not on `origin/main`
    /// stays, or `None` when its pull request merged from its `HEAD`: then
    /// those commits have landed.
    pub(crate) fn unmerged(self) -> Option<&'static str> {
        match self {
            Self::Unasked => Some("it holds commits that are not on origin/main"),
            Self::Unknown => {
                Some("it holds commits that are not on origin/main, and GitHub could not be asked")
            }
            Self::Missing => {
                Some("it holds commits that are not on origin/main and has no pull request")
            }
            Self::Closed => Some("its pull request was closed unmerged"),
            Self::MergedElsewhere => Some("its HEAD differs from its merged pull request's head"),
            Self::Open => Some("its pull request is open"),
            Self::Merged => None,
        }
    }
}

/// One pull request of `gh pr list --json state,headRefOid`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    head_ref_oid: String,
    state: State,
}

impl Entry {
    /// Reads the pull request against `head`, the commit of the worktree.
    fn read(&self, head: &str) -> PullRequest {
        match self.state {
            State::Closed => PullRequest::Closed,
            State::Merged if self.head_ref_oid == head => PullRequest::Merged,
            State::Merged => PullRequest::MergedElsewhere,
            State::Open => PullRequest::Open,
        }
    }
}

/// State of a pull request, as GitHub spells it.
#[derive(Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum State {
    Closed,
    Merged,
    Open,
}

#[cfg(test)]
#[path = "pull_request_test.rs"]
mod tests;
