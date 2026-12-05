//! Canonical labels and formatting for workflow notices in session
//! transcripts.

use std::fmt;

/// Canonical labels for bracketed workflow notices appended to a session
/// transcript.
///
/// Session output rendering uses the same labels to recognize trailing
/// workflow notices, so producing notices through this enum keeps new labels
/// aligned with summary render ordering.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptNotice {
    /// Prompt `/apply` command status.
    Apply,
    /// Automatic focused-review addressing status.
    AutoAddress,
    /// An orchestrator turn the host started without the user, such as one
    /// that ended before it finished.
    AutomaticTurn,
    /// Automatic published-branch push result.
    BranchPush,
    /// Automatic published-branch push failure.
    BranchPushError,
    /// Session auto-commit result.
    Commit,
    /// Earlier turns compacted to fit the model's context window.
    Context,
    /// Failed compaction of earlier turns; the turn continued without them.
    ContextWarning,
    /// Agent-assisted auto-commit recovery attempt.
    CommitAssist,
    /// Session auto-commit failure.
    CommitError,
    /// Session auto-commit advisory, such as a commit that ran without a
    /// configured pre-commit hook or one Agentty skipped.
    CommitWarning,
    /// Follow-on session creation failure.
    ContinueError,
    /// A diagnostic the user asked for, such as a recording of provider
    /// exchanges, that is off.
    DiagnosticsWarning,
    /// Generic prompt submission failure.
    Error,
    /// Session fork creation failure.
    ForkError,
    /// Follow-up task execution failure.
    FollowUpTaskError,
    /// A graph directive of an orchestrator turn that the host applied, or
    /// one that waits for the user's confirmation.
    Graph,
    /// Graph directives of an orchestrator turn that the host did not
    /// apply.
    GraphRefused,
    /// Merge workflow progress.
    Merge,
    /// Merge workflow failure.
    MergeError,
    /// Main checkout changed during a provider turn.
    MainCheckoutWarning,
    /// The turn's answer stayed cut off at the model's output limit.
    OutputIncomplete,
    /// Prompt image-paste failure.
    PasteImageError,
    /// A graph node's draft pull request was opened, found, pushed to,
    /// finished, or not published.
    PullRequest,
    /// Queued prompt failure.
    QueueError,
    /// Session sync workflow progress.
    Rebase,
    /// Agent-assisted session sync recovery attempt.
    RebaseAssist,
    /// Session sync workflow failure.
    RebaseError,
    /// Reply submission failure.
    ReplyError,
    /// A prompt that waits because Agentty restarts once running work ends.
    Restart,
    /// Review-request creation result.
    ReviewRequest,
    /// Successful forge review-thread replies and resolution.
    ReviewComments,
    /// Partial or failed forge review-thread resolution.
    ReviewCommentsWarning,
    /// Review-request sync warning.
    ReviewRequestSyncWarning,
    /// Review-request watch enablement and automatic follow-up.
    ReviewWatch,
    /// Hint that the native sandbox may have blocked a command.
    Sandbox,
    /// Commands running without the native sandbox, with the fix.
    SandboxWarning,
    /// A graph node's note that the session document refused.
    SessionNotesWarning,
    /// Draft session start failure.
    StartError,
    /// Completed-turn metadata persistence failure.
    TurnMetadataError,
    /// A graph node's standalone worktree was created.
    Worktree,
}

impl TranscriptNotice {
    /// Returns the bracketed transcript prefix for this notice kind.
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Apply => "[Apply]",
            Self::AutoAddress => "[Auto Address]",
            Self::AutomaticTurn => "[Automatic Turn]",
            Self::BranchPush => "[Branch Push]",
            Self::BranchPushError => "[Branch Push Error]",
            Self::Commit => "[Commit]",
            Self::CommitAssist => "[Commit Assist]",
            Self::CommitError => "[Commit Error]",
            Self::CommitWarning => "[Commit Warning]",
            Self::Context => "[Context]",
            Self::ContextWarning => "[Context Warning]",
            Self::ContinueError => "[Continue Error]",
            Self::DiagnosticsWarning => "[Diagnostics Warning]",
            Self::Error => "[Error]",
            Self::ForkError => "[Fork Error]",
            Self::FollowUpTaskError => "[Follow-Up Task Error]",
            Self::Graph => "[Graph]",
            Self::GraphRefused => "[Graph Refused]",
            Self::Merge => "[Merge]",
            Self::MergeError => "[Merge Error]",
            Self::MainCheckoutWarning => "[Main Checkout Warning]",
            Self::OutputIncomplete => "[Incomplete Answer]",
            Self::PasteImageError => "[Paste Image Error]",
            Self::PullRequest => "[Pull Request]",
            Self::QueueError => "[Queue Error]",
            Self::Rebase => "[Sync]",
            Self::RebaseAssist => "[Sync Assist]",
            Self::RebaseError => "[Sync Error]",
            Self::ReplyError => "[Reply Error]",
            Self::Restart => "[Restart]",
            Self::ReviewRequest => "[Review Request]",
            Self::ReviewComments => "[Review Comments]",
            Self::ReviewCommentsWarning => "[Review Comments Warning]",
            Self::ReviewRequestSyncWarning => "[Review Request Sync Warning]",
            Self::ReviewWatch => "[Review Watch]",
            Self::Sandbox => "[Sandbox]",
            Self::SandboxWarning => "[Sandbox Warning]",
            Self::SessionNotesWarning => "[Session Notes Warning]",
            Self::StartError => "[Start Error]",
            Self::TurnMetadataError => "[Turn Metadata Error]",
            Self::Worktree => "[Worktree]",
        }
    }

    /// Formats one transcript notice as a newline-delimited paragraph.
    pub fn format(self, detail: impl fmt::Display) -> String {
        format!("\n{}\n", self.format_line(detail))
    }

    /// Formats one transcript notice as a single display line without
    /// paragraph separators.
    pub fn format_line(self, detail: impl fmt::Display) -> String {
        format!("{} {}", self.prefix(), detail)
    }
}

#[cfg(test)]
#[path = "transcript_notice_test.rs"]
mod tests;
