//! The decisions of publishing one node worktree as a draft pull request,
//! pure, so every step of the publisher's order is a table test: what to do
//! for the record and the local head, what a push's outcome means, what the
//! remote branch's head means after a refused or failed push, and which of
//! a branch's pull requests is this generation's.
//!
//! The host reads Git, the store, and the forge, and maps their answers to
//! these types: `ag-session` does not depend on `ag-git`.

use ag_forge::{ReviewRequestHead, ReviewRequestState};

use crate::{NodePullRequest, NodePullRequestState};

/// What the publisher does next for one node worktree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NodePublishStep {
    /// Record the local head as the intent of `generation`: a first or next
    /// generation when `previous_intent` is `None`, or a new intent for the
    /// same generation replacing `previous_intent`, which pushes it again.
    Begin {
        /// The generation the intent is for.
        generation: u32,
        /// The intent the record holds now, which the new one replaces.
        previous_intent: Option<String>,
    },
    /// Read the remote branch's head before anything else: the record's
    /// intent may already be pushed.
    ResolveIntent {
        /// The intent to resolve.
        intended: String,
    },
    /// Look up the branch's pull requests: the push landed.
    FindPullRequest,
    /// Nothing to do: the record is open on the local head, or finished
    /// on it.
    Nothing,
}

/// Decides what to do for `record`, the latest generation of the
/// worktree's record, if any, and `local_head`, the commit its branch holds.
///
/// A new intent is never begun while the record's intent differs from its
/// pushed commit: that intent is resolved against the remote first, so a
/// push the host made and did not record is never read as someone else's.
#[must_use]
pub fn next_publish_step(record: Option<&NodePullRequest>, local_head: &str) -> NodePublishStep {
    let Some(record) = record else {
        return NodePublishStep::Begin {
            generation: 1,
            previous_intent: None,
        };
    };
    let pushed = record.pushed_commit.as_deref();
    if record.state.is_final() {
        if pushed == Some(local_head) {
            return NodePublishStep::Nothing;
        }

        return NodePublishStep::Begin {
            generation: record.generation.saturating_add(1),
            previous_intent: None,
        };
    }
    let Some(intended) = record.intended_commit.as_deref() else {
        // The store writes every record with its intent; one without is
        // left alone rather than guessed at.
        return NodePublishStep::Nothing;
    };
    if record.state == NodePullRequestState::Publishing || pushed != Some(intended) {
        return NodePublishStep::ResolveIntent {
            intended: intended.to_string(),
        };
    }
    if intended != local_head {
        return NodePublishStep::Begin {
            generation: record.generation,
            previous_intent: Some(intended.to_string()),
        };
    }

    match record.state {
        NodePullRequestState::Pushed => NodePublishStep::FindPullRequest,
        _ => NodePublishStep::Nothing,
    }
}

/// Why the host does not push a remote, as `ag-git` refuses one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeRemoteRefusal {
    /// No such remote is configured.
    NotConfigured,
    /// Pushes go to another URL than reads come from.
    PushUrlDiffers,
    /// The remote has several URLs.
    SeveralUrls,
    /// The remote is a mirror.
    Mirror,
}

/// What a push of one commit under its lease did, as the host maps it from
/// `ag-git`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodePushOutcome {
    /// The remote branch now holds the commit.
    Pushed,
    /// The remote branch held the commit, so nothing was sent. This proves
    /// only that the branch holds the commit, never that the lease held.
    AlreadyThere,
    /// The remote branch did not hold the expected value.
    LeaseRefused,
    /// The remote is not one the host pushes to.
    RemoteRefused(NodeRemoteRefusal),
    /// The push failed for another reason, which may have left the commit
    /// on the remote.
    Failed {
        /// Whether Git asked for credentials.
        needs_sign_in: bool,
    },
}

/// What the publisher does after a push or a read of the remote's head.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NodePushNext {
    /// Record the intent as pushed.
    RecordPushed,
    /// Read the remote branch's head, then decide with
    /// [`after_remote_read`].
    ReadRemote,
    /// Push the intent, expecting the remote branch to hold `expected`, or
    /// to be absent when that is `None`.
    Push {
        /// What the remote branch must hold.
        expected: Option<String>,
    },
    /// Store the problem and push nothing more.
    Stop(NodePublishProblem),
}

/// Decides from what a push did.
#[must_use]
pub fn after_push(outcome: NodePushOutcome) -> NodePushNext {
    match outcome {
        NodePushOutcome::Pushed | NodePushOutcome::AlreadyThere => NodePushNext::RecordPushed,
        NodePushOutcome::LeaseRefused | NodePushOutcome::Failed { .. } => NodePushNext::ReadRemote,
        NodePushOutcome::RemoteRefused(refusal) => {
            NodePushNext::Stop(NodePublishProblem::from(refusal))
        }
    }
}

/// What the publisher knew when it read the remote branch's head.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NodeRemoteRead<'facts> {
    /// The intent being published.
    pub intended: &'facts str,
    /// What the push expects the remote branch to hold: the record's pushed
    /// commit, `None` before a first push.
    pub expected: Option<&'facts str>,
    /// The intent of the previous generation, when this record is a later
    /// generation; a finished record may leave one unresolved.
    pub previous_intended: Option<&'facts str>,
    /// What the remote branch holds now, `None` when it is absent.
    pub remote_head: Option<&'facts str>,
    /// The push that made the host read, `None` when it read before any
    /// push to resolve the record's intent.
    pub after: Option<NodePushOutcome>,
    /// Whether the host already pushed once more after a refused lease.
    pub already_retried: bool,
}

/// Decides from what the remote branch holds now. Every comparison is of
/// full object IDs, never a prefix.
///
/// - The intent is there: record it.
/// - Before any push: push, expecting the record's pushed commit.
/// - After a failed push: the failure's problem.
/// - After a refused lease, once: an absent branch is pushed expecting it
///   absent, one at the previous generation's intent or at the expected commit
///   is pushed expecting that commit; any other commit is someone else's, and
///   so is anything after the one retry.
#[must_use]
pub fn after_remote_read(read: NodeRemoteRead<'_>) -> NodePushNext {
    if read.remote_head == Some(read.intended) {
        return NodePushNext::RecordPushed;
    }
    match read.after {
        None => NodePushNext::Push {
            expected: read.expected.map(str::to_string),
        },
        Some(NodePushOutcome::Failed { needs_sign_in }) => NodePushNext::Stop(if needs_sign_in {
            NodePublishProblem::SignInNeeded
        } else {
            NodePublishProblem::PushFailed
        }),
        Some(_) if read.already_retried => {
            NodePushNext::Stop(NodePublishProblem::ForeignRemoteBranch)
        }
        Some(_) => match read.remote_head {
            None => NodePushNext::Push { expected: None },
            Some(head) if Some(head) == read.previous_intended || Some(head) == read.expected => {
                NodePushNext::Push {
                    expected: Some(head.to_string()),
                }
            }
            Some(_) => NodePushNext::Stop(NodePublishProblem::ForeignRemoteBranch),
        },
    }
}

/// Which of a branch's pull requests is this generation's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NodePullRequestChoice {
    /// An open one: record it as open.
    Adopt(ReviewRequestHead),
    /// A merged or closed one: record it as finished, never create another.
    Finished(ReviewRequestHead),
    /// None: create the draft.
    Create,
}

/// Chooses from `found`, the branch's pull requests newest first, leaving
/// out `earlier_display_ids`, those of the worktree's earlier generations:
/// an open one first, then a finished one, and `Create` only when neither
/// exists.
#[must_use]
pub fn choose_pull_request(
    found: &[ReviewRequestHead],
    earlier_display_ids: &[String],
) -> NodePullRequestChoice {
    let mut current = found
        .iter()
        .filter(|head| !earlier_display_ids.contains(&head.display_id));
    let mut finished = None;
    for head in current.by_ref() {
        if head.state == ReviewRequestState::Open {
            return NodePullRequestChoice::Adopt(head.clone());
        }
        finished.get_or_insert_with(|| head.clone());
    }

    finished.map_or(
        NodePullRequestChoice::Create,
        NodePullRequestChoice::Finished,
    )
}

/// Why the host stopped publishing a node worktree, in its own wording.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodePublishProblem {
    /// The remote is not configured.
    RemoteNotConfigured,
    /// The remote pushes to another URL than it is read from.
    PushUrlDiffers,
    /// The remote has several URLs.
    SeveralUrls,
    /// The remote is a mirror.
    Mirror,
    /// The branch the pull request targets is missing on the remote.
    BaseBranchMissing,
    /// The base commit is not on the remote base branch, so local commits
    /// nobody pushed would be published.
    BaseCommitNotOnRemote,
    /// The remote branch holds a commit the host did not push.
    ForeignRemoteBranch,
    /// Git or the forge asked for credentials.
    SignInNeeded,
    /// The push failed.
    PushFailed,
    /// A forge call failed.
    ForgeCallFailed,
    /// The repository stores files with Git LFS, which a push of one commit
    /// does not upload.
    UsesGitLfs,
    /// Another write of the record went first.
    LostStoreRace,
}

impl NodePublishProblem {
    /// The host's wording, at most 300 characters, holding nothing the
    /// remote, the forge, or the model wrote.
    #[must_use]
    pub fn wording(self) -> &'static str {
        match self {
            Self::RemoteNotConfigured => "the remote `origin` is not configured",
            Self::PushUrlDiffers => {
                "the remote `origin` pushes to another URL than it is read from"
            }
            Self::SeveralUrls => "the remote `origin` has several URLs",
            Self::Mirror => "the remote `origin` is a mirror",
            Self::BaseBranchMissing => "the branch it targets is missing on the remote",
            Self::BaseCommitNotOnRemote => {
                "it starts from local commits that are not on the remote, which it would publish"
            }
            Self::ForeignRemoteBranch => {
                "its remote branch holds a commit Agentty did not push, so Agentty left it alone"
            }
            Self::SignInNeeded => "Git or the forge asks you to sign in",
            Self::PushFailed => "pushing its branch failed",
            Self::ForgeCallFailed => "the forge did not answer as expected",
            Self::UsesGitLfs => "the repository uses Git LFS, which Agentty does not publish",
            Self::LostStoreRace => "another step changed its record first",
        }
    }
}

impl From<NodeRemoteRefusal> for NodePublishProblem {
    fn from(refusal: NodeRemoteRefusal) -> Self {
        match refusal {
            NodeRemoteRefusal::NotConfigured => Self::RemoteNotConfigured,
            NodeRemoteRefusal::PushUrlDiffers => Self::PushUrlDiffers,
            NodeRemoteRefusal::SeveralUrls => Self::SeveralUrls,
            NodeRemoteRefusal::Mirror => Self::Mirror,
        }
    }
}

#[cfg(test)]
#[path = "node_publish_test.rs"]
mod tests;
