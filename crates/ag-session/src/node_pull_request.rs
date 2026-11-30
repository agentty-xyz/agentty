//! Draft pull requests the host opens for the standalone worktrees of graph
//! nodes: where one stands, and whether a worktree is ready to publish.

use crate::{
    EnvId, ExecutionGraph, ExecutionGraphProgress, ForgeKind, GraphNodeStatus, SessionId,
    TaskWorktreeId,
};

/// Where the pull request of one generation of a node worktree stands. It
/// moves only forward: `Publishing`, `Pushed`, then `Open`, `Merged`, or
/// `Closed`, and from `Open` to `Merged` or `Closed`. A `Pushed` record
/// leaves only through a lookup that also finds merged and closed pull
/// requests, which records the one it found in its own state, so one a user
/// closed is never opened again. A new intent pushes again from
/// `Publishing`, `Pushed`, or `Open` without leaving the state. A merged or
/// closed generation is final; a new attempt at the node opens the next
/// generation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum NodePullRequestState {
    /// The host decided to push `intended_commit` and may not have yet.
    Publishing,
    /// The remote branch holds `pushed_commit`; no pull request is known.
    Pushed,
    /// A pull request is open on the forge.
    Open,
    /// The forge merged the pull request.
    Merged,
    /// The pull request was closed without merging; it stays closed.
    Closed,
}

impl NodePullRequestState {
    /// Whether a record in this state may move to `next`. Staying in
    /// `Publishing`, `Pushed`, or `Open` records a new intended or pushed
    /// commit.
    #[must_use]
    pub fn may_become(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Publishing, Self::Publishing | Self::Pushed)
                | (
                    Self::Pushed,
                    Self::Pushed | Self::Open | Self::Merged | Self::Closed
                )
                | (Self::Open, Self::Open | Self::Merged | Self::Closed)
        )
    }

    /// Whether the pull request is done with: merged or closed.
    #[must_use]
    pub fn is_final(self) -> bool {
        matches!(self, Self::Merged | Self::Closed)
    }
}

/// The pull request of one node worktree, which outlives the worktree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodePullRequest {
    /// Worktree whose branch the pull request carries; its session owns it.
    pub worktree: TaskWorktreeId,
    /// Which attempt at the worktree's node the record is for, from 1. A
    /// retried node keeps its worktree identity, which
    /// [`TaskWorktreeId::for_node`] derives, so its next pull request after
    /// a merged or closed one is the next generation.
    pub generation: u32,
    /// Graph of the worktree's owner node.
    pub graph_id: String,
    /// The worktree's top-level node.
    pub node_id: String,
    /// Where the pull request stands.
    pub state: NodePullRequestState,
    /// Host-worded reason publishing is stuck, if it is.
    pub problem: Option<String>,
    /// Remote the branch is pushed to.
    pub remote_name: String,
    /// Remote branch carrying the worktree's commit, named as the local one.
    pub head_branch: String,
    /// Branch the pull request asks to merge into.
    pub base_branch: String,
    /// Worktree whose pull request this one stacks on, if any.
    pub base_worktree: Option<TaskWorktreeId>,
    /// Commit the host decided to push.
    pub intended_commit: Option<String>,
    /// Commit the remote branch holds after the host's last push, which
    /// the next push expects there; a new generation starts with the
    /// previous one's.
    pub pushed_commit: Option<String>,
    /// The forge's identity of the pull request, such as `#12`.
    pub display_id: Option<String>,
    /// Forge that hosts the pull request.
    pub forge_kind: Option<ForgeKind>,
    /// Address of the pull request.
    pub web_url: Option<String>,
    /// Title the host opened the pull request with.
    pub title: Option<String>,
    /// Host-worded summary of the forge's status.
    pub status_summary: Option<String>,
    /// Whether the forge last showed the pull request as a draft.
    pub is_draft: bool,
    /// Forge stack the pull request was linked into, if any.
    pub stack_number: Option<u64>,
    /// When the host last read the pull request from the forge, in Unix
    /// seconds.
    pub last_refreshed_at: Option<i64>,
    /// When the record was created, in Unix seconds.
    pub created_at: i64,
    /// When the record last changed, in Unix seconds.
    pub updated_at: i64,
}

/// What one session's user decided about publishing its node worktrees.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionNodePublish {
    /// Session the decision is for.
    pub session_id: SessionId,
    /// Remote the user agreed to push to.
    pub remote_name: String,
    /// The normalized URL of the repository that remote resolved to when
    /// the user decided, as the confirmation named it.
    pub repository_url: String,
    /// Whether the user allowed publishing.
    pub is_enabled: bool,
    /// When the user decided, in Unix seconds.
    pub decided_at: i64,
}

impl ExecutionGraph {
    /// Whether the work in task worktree `worktree` is done for now, by
    /// `progress` of this graph's revision: its top-level node succeeded and
    /// no node working there is pending, awaiting answers, queued, or
    /// running. Nodes that failed, were canceled, or were withdrawn hold
    /// nothing up. Progress of another revision, which may hold nodes this
    /// one lacks, settles nothing.
    #[must_use]
    pub fn worktree_settled(
        &self,
        progress: &ExecutionGraphProgress,
        worktree: &TaskWorktreeId,
    ) -> bool {
        if progress.revision != self.revision || progress.graph_id != self.id {
            return false;
        }
        let env = EnvId::TaskWorktree(worktree.clone());
        let status = |node_id: &str| {
            progress
                .nodes
                .iter()
                .find(|node| node.node_id == node_id)
                .map(|node| node.status)
        };
        let mut nodes = self
            .nodes
            .iter()
            .filter(|node| node.env_id == env)
            .peekable();
        let owner_succeeded = self
            .nodes
            .iter()
            .filter(|node| node.env_id == env && node.parent_id.is_none())
            .any(|owner| status(&owner.id) == Some(GraphNodeStatus::Succeeded));

        owner_succeeded
            && nodes.peek().is_some()
            && nodes.all(|node| {
                !matches!(
                    status(&node.id),
                    None | Some(
                        GraphNodeStatus::Pending
                            | GraphNodeStatus::AwaitingAnswers
                            | GraphNodeStatus::Queued
                            | GraphNodeStatus::Running
                    )
                )
            })
    }
}

/// What a node worktree's pull request starts from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodePublishBase {
    /// The session's base branch, which needs nothing else.
    Trunk,
    /// The session branch, which needs the session published first, with
    /// this worktree's base commit in what it pushed.
    SessionBranch {
        /// Whether the session branch is published.
        published: bool,
        /// Whether the base commit is in what the session pushed, so the
        /// pull request carries none of the session's unpushed work.
        holds_base: bool,
    },
    /// The branch of another node worktree, whose pull request must be open
    /// on the commit this worktree started from.
    Dependency {
        /// Where the dependency's pull request stands, if it has one.
        state: Option<NodePullRequestState>,
        /// Whether this worktree's base commit is the one the dependency
        /// last pushed.
        on_pushed_commit: bool,
    },
}

/// The user's decision for a session, against what a push would use now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodePublishConsent {
    /// The user has not decided.
    Undecided,
    /// The user declined.
    Declined,
    /// The user allowed this remote and repository.
    Allowed,
    /// The user allowed another remote, or the remote now resolves to
    /// another repository.
    OtherRemote,
}

impl NodePublishConsent {
    /// Holds `decision` against the remote `remote_name` a push would use
    /// and the normalized URL `repository_url` it resolves to now: consent
    /// covers exactly the remote and repository the user saw.
    #[must_use]
    pub fn of(
        decision: Option<&SessionNodePublish>,
        remote_name: &str,
        repository_url: &str,
    ) -> Self {
        match decision {
            None => Self::Undecided,
            Some(decision) if !decision.is_enabled => Self::Declined,
            Some(decision)
                if decision.remote_name == remote_name
                    && decision.repository_url == repository_url =>
            {
                Self::Allowed
            }
            Some(_) => Self::OtherRemote,
        }
    }
}

/// What the host does after a push of `intended` was refused by its lease,
/// from what the remote branch holds now, read from the remote itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodePushRecovery {
    /// The remote holds the intended commit: an earlier push landed, so the
    /// host records it as pushed.
    AlreadyPushed,
    /// The remote branch is missing: the host pushes again, expecting it
    /// absent.
    PushAgain,
    /// The remote holds a commit the host did not intend: someone else
    /// pushed, so the host stores a problem and pushes nothing more.
    Foreign,
}

impl NodePushRecovery {
    /// Decides from the intended commit and the remote branch's head.
    #[must_use]
    pub fn after_lease_refusal(intended: &str, remote_head: Option<&str>) -> Self {
        match remote_head {
            Some(head) if head == intended => Self::AlreadyPushed,
            None => Self::PushAgain,
            Some(_) => Self::Foreign,
        }
    }
}

/// What the host found about one node worktree itself, checking in this
/// order and stopping at the first that does not hold: its record is ready,
/// [`ExecutionGraph::worktree_settled`] holds, it is clean with no Git
/// operation in progress, it checks out its own branch, its branch holds
/// commits since its base commit, and each of their messages is in its
/// cleaned form.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodePublishWorktree {
    /// Every condition holds.
    Publishable,
    /// Its record is still being created or removed.
    NotReady,
    /// Its owner has not succeeded, or nodes still work there.
    StillWorking,
    /// It holds uncommitted changes or a Git operation in progress.
    Uncommitted,
    /// It checks out another branch than its own.
    OtherBranch,
    /// Its branch holds nothing since its base commit.
    NoCommits,
    /// A commit message since its base commit is not in its cleaned form,
    /// and uncleaned history is never published.
    UncleanCommitMessage,
}

/// What the host found before publishing one node worktree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NodePublishFacts {
    /// The user's decision for the session, against the remote and
    /// repository a push would use now.
    pub consent: NodePublishConsent,
    /// The forge the remote is on, if the host recognizes it.
    pub forge: Option<ForgeKind>,
    /// The worktree itself.
    pub worktree: NodePublishWorktree,
    /// What the pull request starts from.
    pub base: NodePublishBase,
}

/// Why a node worktree is not published yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodePublishWait {
    /// The user has not decided about publishing this session's nodes.
    AwaitingConsent,
    /// The user declined publishing this session's nodes.
    Declined,
    /// The user allowed publishing to another remote or repository than a
    /// push would use now.
    NotConsented,
    /// The remote is not on GitHub, the only forge whose text the cleaners
    /// are tested for in this version.
    ForgeNotSupported,
    /// The worktree is still being created or removed.
    WorktreeNotReady,
    /// Its owner has not succeeded, or nodes still work there.
    NodesStillWork,
    /// It holds uncommitted changes or a Git operation in progress.
    Uncommitted,
    /// It checks out another branch than its own.
    OtherBranch,
    /// Its branch holds nothing to publish.
    NothingToPublish,
    /// The session branch it starts from is not published.
    SessionNotPublished,
    /// The worktree it stacks on has no open pull request.
    BaseNotOpen,
    /// The review request it stacks on was closed.
    BaseClosed,
    /// A commit message on its branch could mention someone or close an
    /// issue.
    UncleanCommitMessage,
    /// The worktree it stacks on was pushed again since this one started.
    NeedsRestack,
}

impl NodePublishWait {
    /// The host's wording of the wait, for the inspector and the chat.
    #[must_use]
    pub fn wording(self) -> &'static str {
        match self {
            Self::AwaitingConsent => "waits for you to allow publishing this session's nodes",
            Self::Declined => "publishing is off for this session",
            Self::NotConsented => {
                "waits for you to allow publishing to the repository the remote now points at"
            }
            Self::ForgeNotSupported => {
                "node pull requests are available for GitHub remotes in this version"
            }
            Self::WorktreeNotReady => "waits for its worktree",
            Self::NodesStillWork => "waits for its nodes to finish",
            Self::Uncommitted => "its worktree holds uncommitted changes",
            Self::OtherBranch => "its worktree is not on its own branch",
            Self::NothingToPublish => "has no commits to publish",
            Self::SessionNotPublished => "waits for the session branch to be published",
            Self::BaseNotOpen => "waits for the pull request it builds on",
            Self::BaseClosed => "the review request it builds on was closed",
            Self::UncleanCommitMessage => {
                "a commit message on its branch is not safe to publish as written"
            }
            Self::NeedsRestack => "needs to be rebased onto the work it builds on",
        }
    }
}

/// Whether a node worktree may be published now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodePublishReadiness {
    /// Everything holds; the host may push and open the pull request.
    Ready,
    /// The first condition that does not hold.
    Wait(NodePublishWait),
}

impl NodePublishReadiness {
    /// Decides from `facts`, checking consent first, then the forge, then
    /// the worktree, then its base.
    #[must_use]
    pub fn decide(facts: NodePublishFacts) -> Self {
        let consent_wait = match facts.consent {
            NodePublishConsent::Undecided => Some(NodePublishWait::AwaitingConsent),
            NodePublishConsent::Declined => Some(NodePublishWait::Declined),
            NodePublishConsent::OtherRemote => Some(NodePublishWait::NotConsented),
            NodePublishConsent::Allowed => None,
        };
        let forge_wait =
            (facts.forge != Some(ForgeKind::GitHub)).then_some(NodePublishWait::ForgeNotSupported);
        let worktree_wait = match facts.worktree {
            NodePublishWorktree::Publishable => None,
            NodePublishWorktree::NotReady => Some(NodePublishWait::WorktreeNotReady),
            NodePublishWorktree::StillWorking => Some(NodePublishWait::NodesStillWork),
            NodePublishWorktree::Uncommitted => Some(NodePublishWait::Uncommitted),
            NodePublishWorktree::OtherBranch => Some(NodePublishWait::OtherBranch),
            NodePublishWorktree::NoCommits => Some(NodePublishWait::NothingToPublish),
            NodePublishWorktree::UncleanCommitMessage => {
                Some(NodePublishWait::UncleanCommitMessage)
            }
        };
        let base_wait = match facts.base {
            NodePublishBase::Trunk
            | NodePublishBase::SessionBranch {
                published: true,
                holds_base: true,
            }
            | NodePublishBase::Dependency {
                state: Some(NodePullRequestState::Open),
                on_pushed_commit: true,
            } => None,
            NodePublishBase::SessionBranch { .. } => Some(NodePublishWait::SessionNotPublished),
            NodePublishBase::Dependency {
                state: Some(NodePullRequestState::Open),
                on_pushed_commit: false,
            }
            | NodePublishBase::Dependency {
                state: Some(NodePullRequestState::Merged),
                ..
            } => Some(NodePublishWait::NeedsRestack),
            NodePublishBase::Dependency {
                state: Some(NodePullRequestState::Closed),
                ..
            } => Some(NodePublishWait::BaseClosed),
            NodePublishBase::Dependency { .. } => Some(NodePublishWait::BaseNotOpen),
        };

        consent_wait
            .or(forge_wait)
            .or(worktree_wait)
            .or(base_wait)
            .map_or(Self::Ready, Self::Wait)
    }
}

#[cfg(test)]
#[path = "node_pull_request_test.rs"]
mod tests;
