//! What a graph node's automatic commit is doing, which the graph inspector
//! shows beside the node instead of the session chat.

/// The step a node's commit is on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NodeCommitStep {
    /// Staging the changes, running the `pre-commit` hook, and committing.
    Committing,
    /// A commit assistance run is repairing the failure of the latest
    /// attempt.
    Resolving {
        /// Attempt number, from 1.
        attempt: usize,
        /// Most attempts the commit makes before it fails.
        max_attempts: usize,
    },
}

/// One failed commit attempt, as the inspector lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NodeCommitAttempt {
    /// First line of the failure, which the assistance run then repairs.
    pub(crate) error: String,
    /// Most attempts the commit makes before it fails.
    pub(crate) max_attempts: usize,
    /// Attempt number, from 1.
    pub(crate) number: usize,
}

/// The live state of one node's commit: its step and the attempts that
/// failed so far.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NodeCommitProgress {
    /// Failed attempts in order.
    pub(crate) attempts: Vec<NodeCommitAttempt>,
    /// Step the commit is on.
    pub(crate) step: NodeCommitStep,
}

impl NodeCommitProgress {
    /// The commit's first step, before any attempt failed.
    pub(crate) fn start() -> Self {
        Self {
            attempts: Vec::new(),
            step: NodeCommitStep::Committing,
        }
    }

    /// The step in words, as the node's row appends it to the node's
    /// status.
    pub(crate) fn label(&self) -> String {
        match self.step {
            NodeCommitStep::Committing => "committing".to_string(),
            NodeCommitStep::Resolving {
                attempt,
                max_attempts,
            } => format!("fixing a commit failure, attempt {attempt}/{max_attempts}"),
        }
    }

    /// The node details' lines for the commit: the step, then each failed
    /// attempt with its first error line.
    pub(crate) fn detail_lines(&self) -> Vec<String> {
        let mut lines = vec![format!("Commit: {}", self.label())];
        lines.extend(self.attempts.iter().map(|attempt| {
            format!(
                "Commit attempt {}/{} failed: {}",
                attempt.number, attempt.max_attempts, attempt.error
            )
        }));

        lines
    }
}

#[cfg(test)]
#[path = "node_commit_test.rs"]
mod tests;
