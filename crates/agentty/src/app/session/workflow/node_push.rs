//! Pushing a node worktree that may be published: its head commit, by
//! object ID, under the lease its record keeps, once the remote's base
//! branch holds the commit the worktree started from.
//!
//! It runs inside the hold of the worktree's Env gate that read the
//! worktree, so the commit pushed is the head that hold read, and takes no
//! gate of its own. [`ag_session::NodePublishStep`] and
//! [`ag_session::NodePushNext`] decide each step; this module reads Git and
//! the store for them and writes what they decide, and hands the forge's
//! steps to [`super::node_forge`].

use std::path::PathBuf;

use ag_forge::ForgeRemote;
use ag_session::{
    NodePredecessor, NodePublishProblem, NodePublishStep, NodePublishWait, NodePullRequest,
    NodePullRequestNotice, NodePullRequestState, NodePushNext, NodePushOutcome, NodeRemoteRead,
    NodeRemoteReadReason, TaskWorktreeBase, TaskWorktreeId,
};
use ag_store::{NODE_PUBLISH_PROBLEM_MAX_CHARS, NodePublishIntent, NodePublishTransition};

use super::node_forge::write_node_notice;
use super::node_publish::NODE_PUBLISH_REMOTE;
use crate::app::branch_publish::has_authentication_error_keywords;
use crate::app::node_pull_request::NodePublishStatus;
use crate::app::session::remote_branch_name_from_upstream_ref;
use crate::app::{AppServices, SessionError, SessionManager};
use crate::infra::db::{TaskWorktreeOwner, TaskWorktreeRow};

/// A node worktree that may be published, as one hold of its gate read it.
pub(super) struct ReadyWorktree<'run> {
    /// What its pull request starts from.
    pub(super) base: TaskWorktreeBase,
    /// The commit it started from.
    pub(super) base_commit: &'run str,
    /// Its directory.
    pub(super) folder: PathBuf,
    /// The forge repository its remote names, whose commands run in
    /// `folder`.
    pub(super) forge: ForgeRemote,
    /// The head commit whose history the hold read.
    pub(super) head: String,
    /// The node that owns it.
    pub(super) owner: &'run TaskWorktreeOwner,
    /// Its record.
    pub(super) row: &'run TaskWorktreeRow,
    /// The address its remote reaches, the session's, which every network
    /// command names literally, with the repository's configuration
    /// ignored.
    pub(super) url: String,
    /// The common Git directory the host recorded for its repository, whose
    /// objects the push and its reads use.
    pub(super) common_dir: PathBuf,
    /// The identity its commits were found written and committed by, the
    /// one the decision allows.
    pub(super) identity: Option<ag_session::CommitIdentity>,
    /// The node worktree its pull request is stacked on, which is not its
    /// graph's base once that base merged and the branch moved off it.
    pub(super) stacked_on: Option<TaskWorktreeId>,
}

/// How publishing one worktree ends before its record is open or finished
/// on the head.
pub(super) enum Halt {
    /// The worktree's status is this.
    Status(NodePublishStatus),
    /// A read or write failed.
    Failed(SessionError),
}

impl From<SessionError> for Halt {
    fn from(error: SessionError) -> Self {
        Self::Failed(error)
    }
}

impl From<ag_store::DbError> for Halt {
    fn from(error: ag_store::DbError) -> Self {
        Self::Failed(error.into())
    }
}

impl From<ag_git::GitError> for Halt {
    fn from(error: ag_git::GitError) -> Self {
        Self::Failed(error.into())
    }
}

impl SessionManager {
    /// Pushes `ready`'s head unless its record already holds it, and
    /// returns its status: ready, a wait, or the problem that stopped it,
    /// which an unfinished record keeps. A read or write that fails is an
    /// error.
    pub(super) async fn push_node_worktree(
        services: &AppServices,
        ready: &ReadyWorktree<'_>,
    ) -> Result<NodePublishStatus, SessionError> {
        match Self::push_steps(services, ready).await {
            Ok(()) => Ok(NodePublishStatus::Ready {
                base: ready.base_commit.to_string(),
                head: ready.head.clone(),
                identity: ready.identity.clone(),
            }),
            Err(Halt::Status(status)) => Ok(status),
            Err(Halt::Failed(error)) => Err(error),
        }
    }

    /// Takes the steps the record, the remote, and the forge call for. The
    /// step is decided before anything else is read, so a record already
    /// open or finished on the head reaches no network, and what a push
    /// needs is checked once, before the run's first push. Each step that
    /// goes on has changed the record, and none goes on once the record is
    /// open or finished on the head.
    async fn push_steps(services: &AppServices, ready: &ReadyWorktree<'_>) -> Result<(), Halt> {
        let records = services.db().node_pull_requests();
        let mut target = None;
        loop {
            let record = records.load_node_pull_request(&ready.row.id).await?;
            match (
                NodePublishStep::next(record.as_ref(), &ready.head),
                record.as_ref(),
            ) {
                (NodePublishStep::FindPullRequest, Some(record)) => {
                    Self::open_node_pull_request(services, ready, record).await?;
                }
                (NodePublishStep::RefreshPullRequest, Some(record)) => {
                    Self::refresh_node_pull_request(services, ready, record).await?;
                }
                (NodePublishStep::ResolveIntent { intended }, Some(record)) => {
                    if let Some(problem) = NodePublishProblem::holding_push(record, &ready.head) {
                        return Err(Halt::Status(NodePublishStatus::Problem(problem)));
                    }
                    if target.is_none() {
                        target =
                            Some(Self::check_before_push(services, ready, Some(record)).await?);
                    }
                    Self::resolve_and_push(services, ready, record, &intended).await?;
                }
                (
                    NodePublishStep::Begin {
                        generation,
                        previous_intent,
                    },
                    record,
                ) => {
                    let branch = match target.take() {
                        Some(branch) => branch,
                        None => Self::check_before_push(services, ready, record).await?,
                    };
                    let intent = node_intent(ready, generation, branch.clone());
                    target = Some(branch);
                    applied(records.begin_node_publish(&intent, previous_intent).await?)?;
                }
                // A record without an intent is never resolved, and only a
                // record leads to anything else.
                (
                    NodePublishStep::Nothing
                    | NodePublishStep::FindPullRequest
                    | NodePublishStep::RefreshPullRequest
                    | NodePublishStep::ResolveIntent { .. },
                    _,
                ) => return Ok(()),
            }
        }
    }

    /// Checks what a push of `ready`'s head needs before any push, and
    /// returns the branch its pull request targets: no file of the head
    /// stored through LFS, and the commit it started from on that branch of
    /// the remote.
    async fn check_before_push(
        services: &AppServices,
        ready: &ReadyWorktree<'_>,
        record: Option<&NodePullRequest>,
    ) -> Result<String, Halt> {
        if services
            .git_client()
            .tracks_lfs_files(ready.folder.clone(), ready.head.clone())
            .await?
        {
            return Err(stop(services, record, NodePublishProblem::UsesGitLfs, None).await);
        }
        let base_branch = Self::node_target_branch(services, ready).await?;
        Self::check_remote_base(services, ready, &base_branch, record).await?;

        Ok(base_branch)
    }

    /// Returns the branch the pull request of `ready` targets.
    pub(super) async fn node_target_branch(
        services: &AppServices,
        ready: &ReadyWorktree<'_>,
    ) -> Result<String, SessionError> {
        let target = match &ready.base {
            TaskWorktreeBase::SessionBranch => services
                .db()
                .sessions()
                .load_session_published_upstream_ref(ready.row.id.session_id.as_str())
                .await?
                .map(|upstream| remote_branch_name_from_upstream_ref(&upstream)),
            TaskWorktreeBase::BaseBranch | TaskWorktreeBase::TaskWorktree(_) => {
                ready.row.base_ref.clone()
            }
        };

        target.ok_or_else(|| SessionError::Workflow("the worktree names no base branch".into()))
    }

    /// Goes on only when the remote's `base_branch` holds the commit `ready`
    /// started from, so the push publishes no commit below it. The tip the
    /// remote advertises is fetched by its ID and walked through objects
    /// the host hashed, never through a local ref or Git's own ancestry
    /// answer.
    async fn check_remote_base(
        services: &AppServices,
        ready: &ReadyWorktree<'_>,
        base_branch: &str,
        record: Option<&NodePullRequest>,
    ) -> Result<(), Halt> {
        let git_client = services.git_client();
        let fetched = git_client
            .fetch_branch_tip(
                ready.common_dir.clone(),
                ready.url.clone(),
                base_branch.to_string(),
            )
            .await;
        let problem = match fetched {
            Ok(Some(tip)) => match git_client
                .commit_reaches(ready.folder.clone(), ready.base_commit.to_string(), tip)
                .await?
            {
                ag_git::CommitReach::Reaches => return Ok(()),
                ag_git::CommitReach::DoesNotReach => NodePublishProblem::BaseCommitNotOnRemote,
                ag_git::CommitReach::TooFar => {
                    return Err(waiting(NodePublishWait::BaseTooFar));
                }
            },
            Ok(None) => return Err(waiting(NodePublishWait::BaseBranchAbsent)),
            Err(error) => read_problem(&error),
        };

        Err(stop(services, record, problem, None).await)
    }

    /// Resolves `record`'s intent `intended` against the remote branch and
    /// pushes it when the decisions say so.
    async fn resolve_and_push(
        services: &AppServices,
        ready: &ReadyWorktree<'_>,
        record: &NodePullRequest,
        intended: &str,
    ) -> Result<(), Halt> {
        let records = services.db().node_pull_requests();
        let mut next = NodePushNext::ReadRemote(NodeRemoteReadReason::BeforePush);
        let mut refused_before = false;
        let mut rejection = None;
        // A refused lease is read once more at most, so the decisions end.
        loop {
            next = match next {
                NodePushNext::ReadRemote(mut reason) => {
                    if let NodeRemoteReadReason::LeaseRefused { retried } = &mut reason {
                        *retried = refused_before;
                        refused_before = true;
                    }
                    Self::read_remote(services, ready, record, intended, reason).await?
                }
                NodePushNext::Push { expected } if intended == ready.head => {
                    let (outcome, remote_lines) =
                        push_outcome(Self::push_head(services, ready, record, expected).await);
                    rejection = remote_lines;

                    NodePushNext::after_push(outcome)
                }
                // Only the head this hold read is ever pushed: an older
                // intent the remote lacks never left, so the head replaces
                // it. The record keeps its base branch, which the pull
                // request of its generation, once there is one, targets.
                NodePushNext::Push { .. } | NodePushNext::ReplaceIntent => {
                    let intent = node_intent(ready, record.generation, record.base_branch.clone());

                    return applied(
                        records
                            .begin_node_publish(&intent, Some(intended.to_string()))
                            .await?,
                    );
                }
                NodePushNext::RecordPushed => {
                    let transition = records
                        .record_node_pushed(&ready.row.id, record.generation, intended)
                        .await?;
                    if transition == NodePublishTransition::Applied
                        && record.state == NodePullRequestState::Open
                        && let Some(notice) = NodePullRequestNotice::of_record(record)
                    {
                        write_node_notice(services, &record.worktree, &notice.pushed_again());
                    }

                    return applied(transition);
                }
                NodePushNext::Stop(problem) => {
                    let detail = rejection
                        .as_deref()
                        .filter(|_| problem == NodePublishProblem::RemoteRejected);

                    return Err(stop(services, Some(record), problem, detail).await);
                }
            };
        }
    }

    /// Reads the remote branch's head and decides from it, with the previous
    /// generation when a refused lease may have met its intent.
    async fn read_remote(
        services: &AppServices,
        ready: &ReadyWorktree<'_>,
        record: &NodePullRequest,
        intended: &str,
        reason: NodeRemoteReadReason,
    ) -> Result<NodePushNext, Halt> {
        let remote_head = services
            .git_client()
            .remote_branch_head(
                ready.common_dir.clone(),
                ready.url.clone(),
                record.head_branch.clone(),
            )
            .await;
        let remote_head = match remote_head {
            Ok(remote_head) => remote_head,
            Err(error) => return Ok(NodePushNext::Stop(read_problem(&error))),
        };
        // Only a refused lease may have met the previous generation's intent.
        let previous = if matches!(reason, NodeRemoteReadReason::LeaseRefused { .. })
            && record.generation > 1
        {
            services
                .db()
                .node_pull_requests()
                .load_node_pull_request_generation(&ready.row.id, record.generation - 1)
                .await?
        } else {
            None
        };
        let predecessor = previous.as_ref().and_then(|previous| {
            Some(NodePredecessor {
                intended: previous.intended_commit.as_deref()?,
                pushed: previous.pushed_commit.as_deref(),
            })
        });

        Ok(NodePushNext::after_remote_read(NodeRemoteRead {
            expected: record.pushed_commit.as_deref(),
            // An intent other than the head is replaced, present or not.
            intent_present: intended == ready.head,
            intended,
            predecessor,
            reason,
            remote_head: remote_head.as_deref(),
        }))
    }

    /// Pushes `ready`'s head to `record`'s branch, expecting the remote
    /// branch to hold `expected`.
    async fn push_head(
        services: &AppServices,
        ready: &ReadyWorktree<'_>,
        record: &NodePullRequest,
        expected: Option<String>,
    ) -> Result<ag_git::CommitPushOutcome, ag_git::GitError> {
        services
            .git_client()
            .push_commit_with_lease(
                ready.common_dir.clone(),
                ready.url.clone(),
                ready.head.clone(),
                record.head_branch.clone(),
                expected,
            )
            .await
    }
}

/// The intent to push `ready`'s head in `generation` into `base_branch`.
pub(super) fn node_intent(
    ready: &ReadyWorktree<'_>,
    generation: u32,
    base_branch: String,
) -> NodePublishIntent {
    NodePublishIntent {
        worktree: ready.row.id.clone(),
        generation,
        graph_id: ready.owner.graph_id.clone(),
        node_id: ready.owner.node_id.clone(),
        remote_name: NODE_PUBLISH_REMOTE.to_string(),
        head_branch: ready.row.id.branch(),
        base_branch,
        base_worktree: ready.stacked_on.clone(),
        intended_commit: ready.head.clone(),
    }
}

/// Goes on after a transition that applied; one the store refused, because
/// another write went first, stops this run, and the next decides again.
pub(super) fn applied(transition: NodePublishTransition) -> Result<(), Halt> {
    match transition {
        NodePublishTransition::Applied => Ok(()),
        NodePublishTransition::Refused(_) => Err(Halt::Status(NodePublishStatus::Problem(
            NodePublishProblem::LostStoreRace,
        ))),
    }
}

/// The wait `wait` as a halt.
pub(super) fn waiting(wait: NodePublishWait) -> Halt {
    Halt::Status(NodePublishStatus::Wait(wait))
}

/// Stores `problem` on `record`, followed by `detail` when there is one,
/// unless there is no record or it is a merged or closed generation, which
/// a problem of the next one does not belong to, and says so in the chat
/// when the record held another. Returns it as the worktree's status.
pub(super) async fn stop(
    services: &AppServices,
    record: Option<&NodePullRequest>,
    problem: NodePublishProblem,
    detail: Option<&str>,
) -> Halt {
    let Some(record) = record.filter(|record| !record.state.is_final()) else {
        return Halt::Status(NodePublishStatus::Problem(problem));
    };
    let mut wording = problem.wording(&record.remote_name);
    if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
        wording = format!("{wording}: {detail}");
    }
    let wording = wording
        .chars()
        .take(NODE_PUBLISH_PROBLEM_MAX_CHARS)
        .collect::<String>();
    let stored = services
        .db()
        .node_pull_requests()
        .record_node_publish_problem(&record.worktree, record.generation, Some(wording.clone()))
        .await;
    match stored {
        Err(error) => return error.into(),
        Ok(true) if record.problem.as_deref() != Some(wording.as_str()) => {
            let notice = NodePullRequestNotice::not_published(&record.node_id, &wording);
            write_node_notice(services, &record.worktree, &notice);
        }
        Ok(_) => {}
    }

    Halt::Status(NodePublishStatus::Problem(problem))
}

/// The problem a remote read that failed with `error` stands for, which is
/// logged: sign-in when Git asked for credentials.
fn read_problem(error: &ag_git::GitError) -> NodePublishProblem {
    tracing::warn!(%error, "Reading a node branch's remote failed");

    if needs_sign_in(error) {
        NodePublishProblem::SignInNeeded
    } else {
        NodePublishProblem::RemoteReadFailed
    }
}

/// Whether Git's `error` asked for credentials it could not get, such as
/// "could not read Username" when terminal prompts are disabled.
fn needs_sign_in(error: &ag_git::GitError) -> bool {
    has_authentication_error_keywords(&error.to_string().to_ascii_lowercase())
}

/// What a push did, as the decisions read it, with what the remote said
/// when it rejected the push. A failure may have left the commit on the
/// remote, which the next read finds, and asked for credentials when Git
/// said so; a timeout is a failure like any other. A failure is logged.
fn push_outcome(
    pushed: Result<ag_git::CommitPushOutcome, ag_git::GitError>,
) -> (NodePushOutcome, Option<String>) {
    match pushed {
        Ok(ag_git::CommitPushOutcome::Pushed) => (NodePushOutcome::Pushed, None),
        Ok(ag_git::CommitPushOutcome::AlreadyThere) => (NodePushOutcome::AlreadyThere, None),
        Ok(ag_git::CommitPushOutcome::LeaseRefused) => (NodePushOutcome::LeaseRefused, None),
        Ok(ag_git::CommitPushOutcome::Rejected { remote_lines }) => {
            tracing::warn!(%remote_lines, "The remote rejected a node branch's push");

            (NodePushOutcome::Rejected, Some(remote_lines))
        }
        Err(error) => {
            tracing::warn!(%error, "Pushing a node branch failed");

            (
                NodePushOutcome::Failed {
                    needs_sign_in: needs_sign_in(&error),
                },
                None,
            )
        }
    }
}

#[cfg(test)]
#[path = "node_push_test.rs"]
pub(super) mod tests;
