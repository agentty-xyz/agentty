//! The decisions of publishing one node worktree as a draft pull request,
//! pure, so every step of the publisher's order is a table test: what to do
//! for the record and the local head, what a push's outcome means, what the
//! remote branch's head means after a read, and which of a branch's pull
//! requests is this generation's.
//!
//! The host reads Git, the store, and the forge, and maps their answers to
//! these types: `ag-session` does not depend on `ag-git`. Every comparison
//! of commits or display ids is of whole strings, never a prefix.

use ag_forge::{ReviewRequestError, ReviewRequestHead, ReviewRequestState};

use crate::{ForgeKind, NodePullRequest, NodePullRequestState};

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
    /// Read the open pull request's state from the forge before pushing a
    /// new commit to it, then decide with [`Self::after_refresh`]: one
    /// merged or closed since the last read takes the next generation.
    RefreshPullRequest,
    /// Look up the branch's pull requests: the push landed.
    FindPullRequest,
    /// Nothing to do: the record is open on the local head, or finished
    /// on it or on its intent.
    Nothing,
}

impl NodePublishStep {
    /// Decides what to do for `record`, the latest generation of the
    /// worktree's record, if any, and `local_head`, the commit its branch
    /// holds.
    ///
    /// A new intent is never begun while the record's intent differs from
    /// its pushed commit: that intent is resolved against the remote first,
    /// so a push the host made and did not record is never read as someone
    /// else's.
    #[must_use]
    pub fn next(record: Option<&NodePullRequest>, local_head: &str) -> Self {
        let Some(record) = record else {
            return Self::Begin {
                generation: 1,
                previous_intent: None,
            };
        };
        let pushed = record.pushed_commit.as_deref();
        let Some(intended) = record.intended_commit.as_deref() else {
            // The store writes every record with its intent; one without is
            // left alone rather than guessed at.
            return Self::Nothing;
        };
        let resolved = pushed == Some(intended);
        match record.state {
            NodePullRequestState::Merged | NodePullRequestState::Closed => {
                if pushed == Some(local_head) || intended == local_head {
                    Self::Nothing
                } else {
                    Self::Begin {
                        generation: record.generation.saturating_add(1),
                        previous_intent: None,
                    }
                }
            }
            NodePullRequestState::Publishing => Self::ResolveIntent {
                intended: intended.to_string(),
            },
            NodePullRequestState::Pushed | NodePullRequestState::Open if !resolved => {
                Self::ResolveIntent {
                    intended: intended.to_string(),
                }
            }
            NodePullRequestState::Pushed if intended != local_head => Self::Begin {
                generation: record.generation,
                previous_intent: Some(intended.to_string()),
            },
            NodePullRequestState::Pushed => Self::FindPullRequest,
            NodePullRequestState::Open if intended != local_head => Self::RefreshPullRequest,
            NodePullRequestState::Open => Self::Nothing,
        }
    }

    /// Decides after [`Self::RefreshPullRequest`] found the open record's
    /// pull request in `state`: still open, push `local_head` in place;
    /// merged or closed, the host records that and the next call to
    /// [`Self::next`] begins the next generation.
    #[must_use]
    pub fn after_refresh(
        record: &NodePullRequest,
        local_head: &str,
        state: ReviewRequestState,
    ) -> Self {
        match state {
            ReviewRequestState::Open => match record.intended_commit.as_deref() {
                Some(intended) if intended != local_head => Self::Begin {
                    generation: record.generation,
                    previous_intent: Some(intended.to_string()),
                },
                _ => Self::Nothing,
            },
            ReviewRequestState::Merged | ReviewRequestState::Closed => Self::Nothing,
        }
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
    /// The remote hands pushes to a remote helper program.
    RemoteHelper,
    /// The remote's address is neither HTTPS, SSH, nor a local path.
    UnsafeAddress,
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
    /// The remote refused the update for a reason of its own, such as a
    /// hook or a protection rule, so the branch did not change.
    Rejected,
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
    /// [`Self::after_remote_read`].
    ReadRemote(NodeRemoteReadReason),
    /// Push the intent, expecting the remote branch to hold `expected`, or
    /// to be absent when that is `None`.
    Push {
        /// What the remote branch must hold.
        expected: Option<String>,
    },
    /// The intent is no longer in the local repository and not on the
    /// remote, so it never reached anyone: begin the local head in its
    /// place, in the same generation.
    ReplaceIntent,
    /// Store the problem and push nothing more.
    Stop(NodePublishProblem),
}

/// Why the publisher read the remote branch's head.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeRemoteReadReason {
    /// To resolve the record's intent before any push.
    BeforePush,
    /// The lease was refused; `retried` once the host already pushed once
    /// more after a refusal.
    LeaseRefused {
        /// Whether this refusal answered the one retry.
        retried: bool,
    },
    /// The push failed for another reason.
    PushFailed {
        /// Whether Git asked for credentials.
        needs_sign_in: bool,
    },
}

/// The previous generation of a later generation's record, whose intent a
/// finished pull request may have left unresolved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NodePredecessor<'facts> {
    /// Its intent.
    pub intended: &'facts str,
    /// Its pushed commit, which this generation carried forward as its
    /// lease.
    pub pushed: Option<&'facts str>,
}

/// What the publisher knew when it read the remote branch's head.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NodeRemoteRead<'facts> {
    /// What the push expects the remote branch to hold: the record's pushed
    /// commit, `None` before a first push.
    pub expected: Option<&'facts str>,
    /// Whether the intent's commit is still in the local repository.
    pub intent_present: bool,
    /// The intent being published.
    pub intended: &'facts str,
    /// The previous generation, when this record is a later one.
    pub predecessor: Option<NodePredecessor<'facts>>,
    /// Why the host read.
    pub reason: NodeRemoteReadReason,
    /// What the remote branch holds now, `None` when it is absent.
    pub remote_head: Option<&'facts str>,
}

impl NodePushNext {
    /// Decides from what a push did.
    #[must_use]
    pub fn after_push(outcome: NodePushOutcome) -> Self {
        match outcome {
            NodePushOutcome::Pushed | NodePushOutcome::AlreadyThere => Self::RecordPushed,
            NodePushOutcome::LeaseRefused => {
                Self::ReadRemote(NodeRemoteReadReason::LeaseRefused { retried: false })
            }
            NodePushOutcome::Failed { needs_sign_in } => {
                Self::ReadRemote(NodeRemoteReadReason::PushFailed { needs_sign_in })
            }
            NodePushOutcome::Rejected => Self::Stop(NodePublishProblem::RemoteRejected),
        }
    }

    /// Decides from what the remote branch holds now.
    ///
    /// - The intent is there: record it.
    /// - Before any push: push, expecting the record's pushed commit, or
    ///   replace an intent that is gone locally, which never left.
    /// - After a failed push: the failure's problem.
    /// - After a refused lease, once: an absent branch is pushed expecting it
    ///   absent, and one at the expected commit is pushed expecting it. One at
    ///   the previous generation's intent counts as the host's own only while
    ///   this generation still expects the commit it carried forward, before it
    ///   recorded a push of its own. Any other commit is someone else's, and so
    ///   is anything after the one retry.
    #[must_use]
    pub fn after_remote_read(read: NodeRemoteRead<'_>) -> Self {
        if read.remote_head == Some(read.intended) {
            return Self::RecordPushed;
        }
        match read.reason {
            NodeRemoteReadReason::BeforePush if !read.intent_present => Self::ReplaceIntent,
            NodeRemoteReadReason::BeforePush => Self::Push {
                expected: read.expected.map(str::to_string),
            },
            NodeRemoteReadReason::PushFailed {
                needs_sign_in: true,
            } => Self::Stop(NodePublishProblem::SignInNeeded),
            NodeRemoteReadReason::PushFailed {
                needs_sign_in: false,
            } => Self::Stop(NodePublishProblem::PushFailed),
            NodeRemoteReadReason::LeaseRefused { retried: true } => {
                Self::Stop(NodePublishProblem::ForeignRemoteBranch)
            }
            NodeRemoteReadReason::LeaseRefused { retried: false } => {
                let carried = read.predecessor.filter(|predecessor| {
                    predecessor.pushed.is_some() && predecessor.pushed == read.expected
                });
                match read.remote_head {
                    None => Self::Push { expected: None },
                    Some(head)
                        if Some(head) == read.expected
                            || carried.is_some_and(|carried| carried.intended == head) =>
                    {
                        Self::Push {
                            expected: Some(head.to_string()),
                        }
                    }
                    Some(_) => Self::Stop(NodePublishProblem::ForeignRemoteBranch),
                }
            }
        }
    }
}

/// Which of a branch's pull requests is this generation's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NodePullRequestChoice {
    /// An open one into the record's base: record it as open.
    Adopt(ReviewRequestHead),
    /// A merged or closed one into the record's base: record it as
    /// finished, never create another.
    Finished(ReviewRequestHead),
    /// None: create the draft.
    Create,
}

impl NodePullRequestChoice {
    /// Chooses from `found`, the branch's pull requests newest first, those
    /// into `base_branch`: an open one first, then a finished one that is
    /// not an earlier generation's, and `Create` when neither exists. An
    /// earlier generation's open one, which a user reopened, is adopted.
    #[must_use]
    pub fn choose(
        found: &[ReviewRequestHead],
        base_branch: &str,
        earlier_display_ids: &[String],
    ) -> Self {
        let into_base = || {
            found
                .iter()
                .filter(|head| head.target_branch == base_branch)
        };
        if let Some(open) = into_base().find(|head| head.state == ReviewRequestState::Open) {
            return Self::Adopt(open.clone());
        }

        into_base()
            .find(|head| !earlier_display_ids.contains(&head.display_id))
            .map_or(Self::Create, |finished| Self::Finished(finished.clone()))
    }
}

/// Why the host stopped publishing a node worktree, in its own wording.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodePublishProblem {
    /// The remote is not configured.
    RemoteNotConfigured,
    /// The host recorded no remote when the session started, and never
    /// takes one from the repository's configuration later.
    RemoteNotRecorded,
    /// The user has not confirmed the remote the host recorded when the
    /// session started, so nothing is pushed to it.
    RemoteNotConfirmed,
    /// The remote pushes to another URL than it is read from.
    PushUrlDiffers,
    /// The remote has several URLs.
    SeveralUrls,
    /// The remote is a mirror.
    Mirror,
    /// The remote hands pushes to a remote helper program.
    RemoteHelper,
    /// The remote's address is neither HTTPS, SSH, nor a local path, so
    /// the host does not speak it.
    UnsafeAddress,
    /// The remote refused the push for a reason of its own.
    RemoteRejected,
    /// The base commit is not on the remote base branch, so local commits
    /// nobody pushed would be published.
    BaseCommitNotOnRemote,
    /// The remote branch holds a commit the host did not push.
    ForeignRemoteBranch,
    /// The remote branch could not be read.
    RemoteReadFailed,
    /// Git or the forge asked for credentials.
    SignInNeeded,
    /// The push failed.
    PushFailed,
    /// A forge call failed.
    ForgeCallFailed,
    /// The forge's command-line tool is not installed.
    ForgeCliMissing,
    /// The forge or its command-line tool is older than the versions node
    /// pull requests were checked against, or reports one that cannot be
    /// read.
    ForgeVersion,
    /// The repository stores files with Git LFS, which a push of one commit
    /// does not upload.
    UsesGitLfs,
    /// Another write of the record went first.
    LostStoreRace,
}

impl NodePublishProblem {
    /// The host's wording for a worktree published to `remote_name`, holding
    /// nothing the forge or the model wrote and naming no forge.
    #[must_use]
    pub fn wording(self, remote_name: &str) -> String {
        match self {
            Self::RemoteNotConfigured => format!("the remote `{remote_name}` is not configured"),
            Self::RemoteNotRecorded => format!(
                "Agentty did not record the remote `{remote_name}` when the session started"
            ),
            Self::RemoteNotConfirmed => {
                format!("the remote `{remote_name}` is not confirmed yet; confirm the remote first")
            }
            Self::PushUrlDiffers => {
                format!("the remote `{remote_name}` pushes to another URL than it is read from")
            }
            Self::SeveralUrls => format!("the remote `{remote_name}` has several URLs"),
            Self::Mirror => format!("the remote `{remote_name}` is a mirror"),
            Self::RemoteHelper => {
                format!("the remote `{remote_name}` hands pushes to a remote helper program")
            }
            Self::UnsafeAddress => {
                format!("the remote `{remote_name}` is not an HTTPS or SSH address")
            }
            Self::RemoteRejected => format!("the remote `{remote_name}` rejected its push"),
            Self::BaseCommitNotOnRemote => "it starts from local commits that are not on the \
                                            remote, which it would publish"
                .to_string(),
            Self::ForeignRemoteBranch => "its remote branch holds a commit Agentty did not push, \
                                          so Agentty left it alone"
                .to_string(),
            Self::RemoteReadFailed => {
                format!("Agentty could not read its branch on the remote `{remote_name}`")
            }
            Self::SignInNeeded => "Git or the forge asks you to sign in".to_string(),
            Self::PushFailed => "pushing its branch failed".to_string(),
            Self::ForgeCallFailed => "the forge did not answer as expected".to_string(),
            Self::ForgeCliMissing => "the forge's command-line tool is not installed".to_string(),
            Self::ForgeVersion => "the forge or its command-line tool is older than Agentty \
                                   checked node pull requests against, or its version cannot be \
                                   read; see Forge Authentication in the docs for the minimums"
                .to_string(),
            Self::UsesGitLfs => {
                "the repository uses Git LFS, which Agentty does not publish".to_string()
            }
            Self::LostStoreRace => "another step changed its record first".to_string(),
        }
    }

    /// The problem stored on `record` that holds back another push of
    /// `local_head`: the remote rejected a push of that same intent, or its
    /// branch holds a commit the host did not push. Pushing the same commit
    /// again would meet the same answer, so the host waits for a new head.
    /// Read from the stored wording, which begins with the host's own.
    #[must_use]
    pub fn holding_push(record: &NodePullRequest, local_head: &str) -> Option<Self> {
        if record.intended_commit.as_deref() != Some(local_head) {
            return None;
        }
        let stored = record.problem.as_deref()?;

        [Self::RemoteRejected, Self::ForeignRemoteBranch]
            .into_iter()
            .find(|problem| stored.starts_with(&problem.wording(&record.remote_name)))
    }

    /// The problem a forge call that failed with `error` stands for: sign-in
    /// when the forge's command-line tool is not signed in for the host, its
    /// absence when it is not installed, and a failed call otherwise. What
    /// the forge said is never part of it.
    #[must_use]
    pub fn of_forge_error(error: &ReviewRequestError) -> Self {
        match error {
            ReviewRequestError::AuthenticationRequired { .. } => Self::SignInNeeded,
            ReviewRequestError::CliNotInstalled { .. } => Self::ForgeCliMissing,
            ReviewRequestError::HostResolutionFailed { .. }
            | ReviewRequestError::UnsupportedRemote { .. }
            | ReviewRequestError::OperationFailed { .. } => Self::ForgeCallFailed,
            ReviewRequestError::UnsupportedVersion { .. } => Self::ForgeVersion,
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
            NodeRemoteRefusal::RemoteHelper => Self::RemoteHelper,
            NodeRemoteRefusal::UnsafeAddress => Self::UnsafeAddress,
        }
    }
}

/// What the chat says about the pull request of a node, in the host's
/// words: the display id as the record holds it (`#12`, `!12`) and the
/// forge's own noun, never rebuilt from the other forge's.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NodePullRequestNotice<'facts> {
    /// The pull request's display id, as stored.
    pub display_id: &'facts str,
    /// The forge that hosts it.
    pub forge: ForgeKind,
    /// Whether the forge last showed it as a draft.
    pub is_draft: bool,
    /// The id of the node that owns its worktree.
    pub node: &'facts str,
}

impl<'facts> NodePullRequestNotice<'facts> {
    /// The notice of the pull request `record` holds, once it has one.
    #[must_use]
    pub fn of_record(record: &'facts NodePullRequest) -> Option<Self> {
        Some(Self {
            display_id: record.display_id.as_deref()?,
            forge: record.forge_kind?,
            is_draft: record.is_draft,
            node: &record.node_id,
        })
    }

    /// The host opened the draft into `base_branch` at `web_url`.
    #[must_use]
    pub fn opened(&self, base_branch: &str, web_url: &str) -> String {
        format!(
            "Opened draft {} for node \"{}\" into {base_branch}: {web_url}",
            self.display_id, self.node
        )
    }

    /// A lookup found the open pull request at `web_url`, which the host
    /// adopted.
    #[must_use]
    pub fn found(&self, web_url: &str) -> String {
        format!(
            "Found {} {} for node \"{}\": {web_url}",
            self.forge.review_request_name(),
            self.display_id,
            self.node
        )
    }

    /// The host pushed a new commit of the node to its open pull request.
    #[must_use]
    pub fn pushed_again(&self) -> String {
        format!(
            "Pushed node \"{}\" again to {} {}",
            self.node,
            self.noun(),
            self.display_id
        )
    }

    /// The pull request was merged, or closed when `merged` is `false`,
    /// which the host never reopens.
    #[must_use]
    pub fn finished(&self, merged: bool) -> String {
        let capitalized = match (self.is_draft, self.forge) {
            (true, _) => "Draft",
            (false, ForgeKind::GitHub) => "Pull request",
            (false, ForgeKind::GitLab) => "Merge request",
        };
        let outcome = if merged {
            "was merged"
        } else {
            "was closed and will not be reopened"
        };

        format!(
            "{capitalized} {} for node \"{}\" {outcome}",
            self.display_id, self.node
        )
    }

    /// The worktree of the node was removed because the pull request was
    /// merged: nothing of it was left that the merge did not take.
    #[must_use]
    pub fn worktree_removed(&self) -> String {
        format!(
            "Removed the worktree of node \"{}\": {} {} was merged",
            self.node,
            self.noun(),
            self.display_id
        )
    }

    /// The pull request, which merged, was the base of node `node`, whose
    /// branch moved onto `onto_ref`, the branch it merged into.
    #[must_use]
    pub fn rebased_after_merge(&self, node: &str, onto_ref: &str) -> String {
        format!(
            "Rebased node \"{node}\" onto {onto_ref} after {} {} merged",
            self.noun(),
            self.display_id
        )
    }

    /// The forge did not let the host change the base of this pull request
    /// to `base_branch`, which its node's branch moved onto.
    #[must_use]
    pub fn retarget_failed(&self, base_branch: &str) -> String {
        format!(
            "Could not change the base of {} {} of node \"{}\" to {base_branch}: its branch was \
             rebased onto it, but the {} keeps its old base.",
            self.noun(),
            self.display_id,
            self.node,
            self.noun()
        )
    }

    /// The node `node` was not published, for the reason `problem` words.
    #[must_use]
    pub fn not_published(node: &str, problem: &str) -> String {
        format!("Node \"{node}\" was not published: {problem}")
    }

    /// What the pull request is called: a draft while it is one, else the
    /// forge's own noun.
    #[must_use]
    pub fn noun(&self) -> &'static str {
        if self.is_draft {
            "draft"
        } else {
            self.forge.review_request_name()
        }
    }
}

#[cfg(test)]
#[path = "node_publish_test.rs"]
mod tests;
