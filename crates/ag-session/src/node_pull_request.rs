//! Draft pull requests the host opens for the standalone worktrees of graph
//! nodes: where one stands, and whether a worktree is ready to publish.

use ag_forge::ReviewRequestState;

use crate::{
    EnvId, ExecutionGraph, ExecutionGraphProgress, ForgeKind, GraphNodeStatus, NodePublishProblem,
    NodeRemoteRefusal, SessionId, TaskWorktreeId,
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
    /// The state a pull request the forge reports in `state` is recorded in.
    #[must_use]
    pub fn of_forge(state: ReviewRequestState) -> Self {
        match state {
            ReviewRequestState::Open => Self::Open,
            ReviewRequestState::Merged => Self::Merged,
            ReviewRequestState::Closed => Self::Closed,
        }
    }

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

/// The name and email node commits are written and committed under, as
/// the user saw and allowed them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitIdentity {
    /// The name.
    pub name: String,
    /// The email.
    pub email: String,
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
    /// The identity node commits are published under, as the user saw it;
    /// a decision without one allows nothing.
    pub identity: Option<CommitIdentity>,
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
                            | GraphNodeStatus::Uncommitted
                    )
                )
            })
    }
}

/// What a node worktree's pull request starts from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodePublishBase {
    /// A branch of the repository, the session's base branch or the one a
    /// merged node's branch went into, which needs nothing else.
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
            // Allowing publishing names who the commits are published as.
            Some(decision) if decision.identity.is_none() => Self::Undecided,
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

/// What the host found about one node worktree itself, checking in this
/// order and stopping at the first that does not hold: its record is ready,
/// [`ExecutionGraph::worktree_settled`] holds, no host step holds it, its
/// folder pushes to the remote the session's decision covers, it is clean,
/// it checks out its own branch, its history is whole, its branch holds
/// commits since its base commit, and each of their messages is in its
/// cleaned form.
///
/// The messages checked are those of every commit from the base commit to
/// the head, whoever made it: the host, an agent that ran `git commit`
/// itself, or an earlier version of Agentty. The commits below the base
/// commit are the publisher's to check: it pushes only once the remote
/// holds the base commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NodePublishWorktree {
    /// Every condition holds.
    Publishable,
    /// Its record is still being created or removed.
    NotReady,
    /// Its owner has not succeeded, or nodes still work there.
    StillWorking,
    /// A host step holds it.
    Busy,
    /// Its folder's remote is not the one the session's decision covers,
    /// or Git would not push to it.
    OtherRemote,
    /// Its repository is shallow, so its history read can end early.
    Shallow,
    /// Its common Git directory, `found`, is not the one the host recorded
    /// for the session, `expected`.
    OtherRepository {
        /// The common Git directory the worktree names now.
        found: String,
        /// The one the host recorded.
        expected: String,
    },
    /// Its repository's `objects` is a symbolic link or no directory.
    LinkedObjects,
    /// Its repository's `objects/info` is a symbolic link.
    LinkedObjectsInfo,
    /// Its repository reads objects from other repositories through
    /// `objects/info/alternates`, so a push could carry their content.
    ObjectAlternates,
    /// Its repository reads objects from other places through
    /// `objects/info/http-alternates`.
    HttpObjectAlternates,
    /// Its branch holds more commits than the host reads.
    TooManyCommits,
    /// A commit on its branch is larger than the host reads.
    CommitTooLarge,
    /// A commit on its branch names a parent that is neither on the branch
    /// nor its base commit.
    ReachesBelowBase,
    /// It holds uncommitted changes.
    Uncommitted,
    /// It checks out another branch than its own.
    OtherBranch,
    /// Its branch holds nothing since its base commit.
    NoCommits,
    /// A commit message since its base commit is not in its cleaned form,
    /// and uncleaned history is never published.
    UncleanCommitMessage,
    /// A commit since its base commit, `commit`, is not written and
    /// committed by the identity the user allowed.
    OtherIdentity {
        /// The commit's ID.
        commit: String,
    },
}

/// Why a node worktree is not published yet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NodePublishWait {
    /// The user has not decided about publishing this session's nodes.
    AwaitingConsent,
    /// The user declined publishing this session's nodes.
    Declined,
    /// The user allowed publishing to another remote or repository than a
    /// push would use now.
    NotConsented,
    /// The remote is not on a forge Agentty publishes node pull requests to
    /// in this version.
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
    /// The session branch is published but does not hold the commit it
    /// starts from yet.
    SessionBaseNotPushed,
    /// The worktree it stacks on has no open pull request.
    BaseNotOpen,
    /// The pull request it stacks on was closed.
    BaseClosed,
    /// A commit message on its branch could mention someone or close an
    /// issue, and the host did not reword it: the branch changed while it
    /// did, or its pull request is finished.
    UncleanCommitMessage,
    /// A commit message on its branch could mention someone or close an
    /// issue, and the host cannot reword it without rewriting a commit it
    /// did not write.
    ForeignUncleanCommit,
    /// A commit message on its branch could mention someone or close an
    /// issue, and its history holds a commit the host does not rebuild, such
    /// as a merge.
    UnrewordableCommitHistory,
    /// A commit message on its branch could mention someone or close an
    /// issue, and another worktree without a pull request yet is built on
    /// its commits, which rewording would leave behind.
    UncleanCommitUnderDependents,
    /// The worktree it stacks on was pushed again, or its pull request
    /// merged, since this one started: it needs a rebase.
    NeedsRestack,
    /// A read the decision needs failed; the next check reads again.
    ReadFailed,
    /// A host step holds its worktree; the check reads it once that ends.
    WorktreeBusy,
    /// Its repository is shallow, so Agentty cannot read all it would
    /// publish.
    ShallowHistory,
    /// Its common Git directory, `found`, is not the one the host recorded
    /// for the session, `expected`, so a push could carry another
    /// repository's objects.
    OtherRepository {
        /// The common Git directory the worktree names now.
        found: String,
        /// The one the host recorded.
        expected: String,
    },
    /// Its repository's `objects` is a symbolic link or no directory.
    LinkedObjects,
    /// Its repository's `objects/info` is a symbolic link.
    LinkedObjectsInfo,
    /// Its repository reads objects from other repositories through
    /// `objects/info/alternates`, so a push could carry their content.
    ObjectAlternates,
    /// Its repository reads objects from other places through
    /// `objects/info/http-alternates`.
    HttpObjectAlternates,
    /// Its branch holds more commits than Agentty checks before publishing.
    TooManyCommits,
    /// A commit on its branch is larger than Agentty checks before
    /// publishing.
    CommitTooLarge,
    /// Its history reaches below the commit it started from another way,
    /// such as through a merge.
    ReachesBelowBase,
    /// The branch its pull request targets is not on the remote.
    BaseBranchAbsent,
    /// The branch its pull request targets is too far ahead of the commit
    /// it started from for Agentty to check that the remote holds it.
    BaseTooFar,
    /// A commit on its branch, `commit`, is not written and committed by the
    /// identity the user allowed publishing under.
    OtherIdentity {
        /// The commit's ID.
        commit: String,
    },
}

impl NodePublishWait {
    /// The host's wording of the wait, for the inspector and the chat.
    #[must_use]
    pub fn wording(&self) -> String {
        let fixed = match self {
            Self::OtherRepository { found, expected } => {
                return format!(
                    "its Git directory `{found}` is not `{expected}`, the repository Agentty \
                     recorded for this session"
                );
            }
            Self::OtherIdentity { commit } => {
                return format!(
                    "its commit `{commit}` is not written and committed by the identity you \
                     allowed publishing under"
                );
            }
            Self::LinkedObjects => {
                "its repository's `objects` is a link or no directory, so a push could carry \
                 another repository's objects"
            }
            Self::LinkedObjectsInfo => {
                "its repository's `objects/info` is a link, so a push could carry another \
                 repository's objects"
            }
            Self::AwaitingConsent => "waits for you to allow publishing this session's nodes",
            Self::Declined => "publishing is off for this session",
            Self::NotConsented => {
                "waits for you to allow publishing to the repository the remote now points at"
            }
            Self::ForgeNotSupported => {
                "node pull requests are not available for this remote's forge yet"
            }
            Self::WorktreeNotReady => "waits for its worktree",
            Self::NodesStillWork => "waits for its nodes to finish",
            Self::Uncommitted => "its worktree holds uncommitted changes",
            Self::OtherBranch => "its worktree is not on its own branch",
            Self::NothingToPublish => "has no commits to publish",
            Self::SessionNotPublished => "waits for the session branch to be published",
            Self::SessionBaseNotPushed => {
                "waits for the session branch to hold the commit it starts from"
            }
            Self::BaseNotOpen => "waits for the pull request it builds on",
            Self::BaseClosed => "the pull request it builds on was closed",
            Self::UncleanCommitMessage => {
                "a commit message on its branch is not safe to publish as written"
            }
            Self::ForeignUncleanCommit => {
                "a commit message on its branch is not safe to publish as written, and Agentty \
                 does not reword commits it did not write"
            }
            Self::UnrewordableCommitHistory => {
                "a commit message on its branch is not safe to publish as written, and its history \
                 holds a commit Agentty does not rebuild, such as a merge"
            }
            Self::UncleanCommitUnderDependents => {
                "a commit message on its branch is not safe to publish as written, and work built \
                 on its commits has no pull request to move to the reworded ones"
            }
            Self::NeedsRestack => "needs to be rebased onto the work it builds on",
            Self::ReadFailed => {
                "Agentty could not read what publishing needs and tries again later"
            }
            Self::WorktreeBusy => "waits for Agentty to finish another step in its worktree",
            Self::ShallowHistory => {
                "its repository is shallow, so Agentty cannot read all it would publish"
            }
            Self::ObjectAlternates => {
                "its repository reads objects of other repositories through \
                 `objects/info/alternates`, which a push could carry"
            }
            Self::HttpObjectAlternates => {
                "its repository reads objects from elsewhere through \
                 `objects/info/http-alternates`, which a push could carry"
            }
            Self::TooManyCommits => {
                "its branch holds more commits than Agentty checks before publishing"
            }
            Self::CommitTooLarge => {
                "a commit on its branch is larger than Agentty checks before publishing"
            }
            Self::ReachesBelowBase => {
                "its history reaches below the commit it started from another way"
            }
            Self::BaseBranchAbsent => "waits for the branch it targets to be on the remote",
            Self::BaseTooFar => {
                "the branch it targets is too far ahead of where it started for Agentty to check"
            }
        };

        fixed.to_string()
    }
}

/// Whether a node worktree may be published now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NodePublishReadiness {
    /// Everything holds; the host may push and open the pull request.
    Ready,
    /// The first condition that does not hold.
    Wait(NodePublishWait),
}

/// The stages of deciding whether a node worktree may be published, in
/// their one order: the forge, the remote, the user's decision, the
/// worktree, and what its pull request starts from. Each stage is reached
/// only through the one before it and returns the next or what holds the
/// worktree back, so a host stops at the first and reads nothing a later
/// stage needs: on a remote Agentty cannot publish to it never reads, or
/// asks for, the user's decision.
#[derive(Debug)]
#[must_use]
pub struct NodePublishCheck {
    _stage: (),
}

impl NodePublishCheck {
    /// Admits a remote on `forge`. Only GitHub is admitted in this version:
    /// the cleaners leave other forges' references and commands intact.
    ///
    /// # Errors
    /// Returns [`NodePublishWait::ForgeNotSupported`] for any other forge,
    /// or none.
    pub fn forge(forge: Option<ForgeKind>) -> Result<NodePublishOnForge, NodePublishWait> {
        match forge {
            Some(ForgeKind::GitHub) => Ok(NodePublishOnForge { _stage: () }),
            Some(ForgeKind::GitLab) | None => Err(NodePublishWait::ForgeNotSupported),
        }
    }
}

/// A remote on an admitted forge, whose push setup comes next.
#[derive(Debug)]
#[must_use]
pub struct NodePublishOnForge {
    _stage: (),
}

impl NodePublishOnForge {
    /// Admits the remote unless Git `refusal` keeps the host from pushing
    /// to it, before the user is asked about it.
    ///
    /// # Errors
    /// Returns the problem the refusal stands for.
    pub fn remote(
        self,
        refusal: Option<NodeRemoteRefusal>,
    ) -> Result<NodePublishOnRemote, NodePublishProblem> {
        match refusal {
            None => Ok(NodePublishOnRemote { _stage: () }),
            Some(refusal) => Err(refusal.into()),
        }
    }
}

/// A remote the host can push to, whose user's decision comes next.
#[derive(Debug)]
#[must_use]
pub struct NodePublishOnRemote {
    _stage: (),
}

impl NodePublishOnRemote {
    /// Goes on when `consent` allows this remote and repository.
    ///
    /// # Errors
    /// Returns the wait for a decision that is missing, declined, or for
    /// another remote or repository.
    pub fn consent(
        self,
        consent: NodePublishConsent,
    ) -> Result<NodePublishConsented, NodePublishWait> {
        match consent {
            NodePublishConsent::Allowed => Ok(NodePublishConsented { _stage: () }),
            NodePublishConsent::Undecided => Err(NodePublishWait::AwaitingConsent),
            NodePublishConsent::Declined => Err(NodePublishWait::Declined),
            NodePublishConsent::OtherRemote => Err(NodePublishWait::NotConsented),
        }
    }
}

/// A session whose user allowed publishing, whose worktrees come next.
#[derive(Clone, Copy, Debug)]
#[must_use]
pub struct NodePublishConsented {
    _stage: (),
}

impl NodePublishConsented {
    /// Goes on when `worktree` is publishable.
    ///
    /// # Errors
    /// Returns the wait the worktree's own state holds it in.
    pub fn worktree(
        self,
        worktree: NodePublishWorktree,
    ) -> Result<NodePublishWorktreeChecked, NodePublishWait> {
        Err(match worktree {
            NodePublishWorktree::Publishable => {
                return Ok(NodePublishWorktreeChecked { _stage: () });
            }
            NodePublishWorktree::NotReady => NodePublishWait::WorktreeNotReady,
            NodePublishWorktree::StillWorking => NodePublishWait::NodesStillWork,
            NodePublishWorktree::Busy => NodePublishWait::WorktreeBusy,
            NodePublishWorktree::OtherRemote => NodePublishWait::NotConsented,
            NodePublishWorktree::Shallow => NodePublishWait::ShallowHistory,
            NodePublishWorktree::OtherRepository { found, expected } => {
                NodePublishWait::OtherRepository { found, expected }
            }
            NodePublishWorktree::LinkedObjects => NodePublishWait::LinkedObjects,
            NodePublishWorktree::OtherIdentity { commit } => {
                NodePublishWait::OtherIdentity { commit }
            }
            NodePublishWorktree::LinkedObjectsInfo => NodePublishWait::LinkedObjectsInfo,
            NodePublishWorktree::ObjectAlternates => NodePublishWait::ObjectAlternates,
            NodePublishWorktree::HttpObjectAlternates => NodePublishWait::HttpObjectAlternates,
            NodePublishWorktree::TooManyCommits => NodePublishWait::TooManyCommits,
            NodePublishWorktree::CommitTooLarge => NodePublishWait::CommitTooLarge,
            NodePublishWorktree::ReachesBelowBase => NodePublishWait::ReachesBelowBase,
            NodePublishWorktree::Uncommitted => NodePublishWait::Uncommitted,
            NodePublishWorktree::OtherBranch => NodePublishWait::OtherBranch,
            NodePublishWorktree::NoCommits => NodePublishWait::NothingToPublish,
            NodePublishWorktree::UncleanCommitMessage => NodePublishWait::UncleanCommitMessage,
        })
    }
}

/// A publishable worktree, whose base comes last.
#[derive(Debug)]
#[must_use]
pub struct NodePublishWorktreeChecked {
    _stage: (),
}

impl NodePublishWorktreeChecked {
    /// Decides from what the pull request starts from.
    pub fn base(self, base: NodePublishBase) -> NodePublishReadiness {
        let wait = match base {
            NodePublishBase::Trunk
            | NodePublishBase::SessionBranch {
                published: true,
                holds_base: true,
            }
            | NodePublishBase::Dependency {
                state: Some(NodePullRequestState::Open),
                on_pushed_commit: true,
            } => return NodePublishReadiness::Ready,
            NodePublishBase::SessionBranch {
                published: false, ..
            } => NodePublishWait::SessionNotPublished,
            NodePublishBase::SessionBranch {
                published: true,
                holds_base: false,
            } => NodePublishWait::SessionBaseNotPushed,
            NodePublishBase::Dependency {
                state: Some(NodePullRequestState::Open),
                on_pushed_commit: false,
            }
            | NodePublishBase::Dependency {
                state: Some(NodePullRequestState::Merged),
                ..
            } => NodePublishWait::NeedsRestack,
            NodePublishBase::Dependency {
                state: Some(NodePullRequestState::Closed),
                ..
            } => NodePublishWait::BaseClosed,
            NodePublishBase::Dependency {
                state: None | Some(NodePullRequestState::Publishing | NodePullRequestState::Pushed),
                ..
            } => NodePublishWait::BaseNotOpen,
        };

        NodePublishReadiness::Wait(wait)
    }
}

#[cfg(test)]
#[path = "node_pull_request_test.rs"]
mod tests;
