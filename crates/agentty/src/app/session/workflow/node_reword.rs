//! Rewording the commits of a node branch whose messages are no longer in
//! their cleaned form, before the branch is published: a cleaner that
//! changed since the commits were made leaves messages that could mention
//! someone or reference an issue once a forge shows them.
//!
//! [`ag_session::reword_plan`] decides which commits change, and
//! `GitClient::reword_commits` rebuilds them and moves the branch in one
//! compare-and-set, so a crash leaves the old head or the new one. The host
//! holds the worktree's Env gate for writing from the reads that decide until
//! the branch moved, and rewords only commits it wrote: one with a commit it
//! did not write above it waits. A branch already pushed keeps its pull
//! request, since the next publishing run pushes the new head under the lease
//! of the commit pushed before.

use ag_session::{
    ExecutionGraph, NodePublishWait, NodePullRequestState, RewordCommit, RewordPlan,
    TaskWorktreeBase, TaskWorktreeId, reword_plan, reworded_wording,
};

use super::node_forge::write_node_notice;
use super::node_publish::is_identity;
use super::node_restack::{GraphRead, branch_ref, read_graph, write_lease};
use super::task::{SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER, node_fallback_message};
use crate::app::{AppServices, SessionError, SessionManager};
use crate::infra::db::{TaskWorktreeOwner, TaskWorktreeRow, TaskWorktreeState};

impl SessionManager {
    /// Rewords the unclean commit messages of the node branch of `id`, under
    /// its Env gate for writing, after reading again that it is settled, and
    /// returns what holds it back, or `None` when the branch is to be read
    /// again: it was reworded, or nothing needed rewording, or it is no longer
    /// in the state a reword needs, which the next read reports.
    ///
    /// Settled means its record ready with no restack stored, every node there
    /// done, nothing uncommitted, no Git operation under way, its branch
    /// checked out at the head the range is read to, the object store the
    /// one the host recorded, and every commit written and committed by the
    /// `identity` the decision allows. A pull request that merged or closed is
    /// left as it is, since a new head would begin another generation for
    /// finished work, and so is a branch another worktree without a pull
    /// request is built on, which a restack cannot move.
    pub(super) async fn reword_node_worktree(
        services: &AppServices,
        id: &TaskWorktreeId,
        identity: Option<&ag_session::CommitIdentity>,
    ) -> Result<Option<NodePublishWait>, SessionError> {
        let Some(_lease) = write_lease(services, id) else {
            return Ok(Some(NodePublishWait::WorktreeBusy));
        };
        let row = services
            .db()
            .task_worktrees()
            .load_task_worktree(id)
            .await?;
        let Some((owner, base_commit)) = row.as_ref().and_then(ready_owner_and_base) else {
            return Ok(None);
        };
        let graph_read = read_graph(services, owner).await?;
        let is_settled = graph_read
            .as_ref()
            .is_some_and(|(graph, progress)| graph.worktree_settled(progress, id));
        let folder = Self::task_worktree_folder(services.base_path(), id);
        let git_client = services.git_client();
        let head = git_client.ref_hash(folder.clone(), branch_ref(id)).await?;
        // The publishing read checked the object store before the gate was
        // given up; it is checked again, since writing objects and moving the
        // branch go to whatever repository the folder resolves to now.
        let common_dir = Self::session_common_dir(services, id.session_id.as_str()).await?;
        let is_checked_out = is_settled
            && git_client.head_hash(folder.clone()).await? == head
            && git_client.is_worktree_clean(folder.clone()).await?
            && git_client
                .in_progress_operation(folder.clone())
                .await?
                .is_none()
            && git_client
                .object_store_refusal(folder.clone(), common_dir)
                .await?
                .is_none();
        if !is_checked_out {
            return Ok(None);
        }
        let range = git_client
            .read_commit_range(folder.clone(), base_commit.clone(), head.clone())
            .await?;
        let ag_git::CommitRange::Commits(commits) = range else {
            return Ok(None);
        };
        // Only commits the allowed identity wrote and committed are rebuilt;
        // the next read reports the rest.
        let is_allowed = commits.iter().all(|commit| {
            is_identity(commit.author.as_ref(), identity)
                && is_identity(commit.committer.as_ref(), identity)
        });
        if !is_allowed {
            return Ok(None);
        }
        let commits = commits
            .into_iter()
            .map(|commit| match commit.message {
                ag_git::CommitMessage::Text(text) => RewordCommit::Message(text),
                ag_git::CommitMessage::Opaque => RewordCommit::Unreadable,
            })
            .collect::<Vec<_>>();
        let plan = reword_plan(
            &commits,
            SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER,
            &node_fallback_message(&id.worktree_id),
        );
        let (changed, messages) = match plan {
            RewordPlan::Clean => return Ok(None),
            RewordPlan::Foreign => return Ok(Some(NodePublishWait::ForeignUncleanCommit)),
            RewordPlan::Reword { changed, messages } => (changed, messages),
        };
        if let Some(wait) = Self::reword_hold(services, id, graph_read.as_ref()).await? {
            return Ok(Some(wait));
        }
        let outcome = git_client
            .reword_commits(folder, branch_ref(id), base_commit.clone(), head, messages)
            .await?;

        Ok(match outcome {
            ag_git::RewordOutcome::Reworded { .. } => {
                write_node_notice(services, id, &reworded_wording(&owner.node_id, changed));

                None
            }
            ag_git::RewordOutcome::HeadMoved => Some(NodePublishWait::UncleanCommitMessage),
            ag_git::RewordOutcome::Refused => Some(NodePublishWait::UnrewordableCommitHistory),
        })
    }

    /// Returns what holds a reword of `id`'s branch back although its commits
    /// are the host's own: a pull request that merged or closed, or another
    /// worktree built on its commits that has no pull request, which no
    /// restack moves onto reworded commits. `None` when neither.
    async fn reword_hold(
        services: &AppServices,
        id: &TaskWorktreeId,
        graph_read: Option<&GraphRead>,
    ) -> Result<Option<NodePublishWait>, SessionError> {
        let records = services.db().node_pull_requests();
        let record = records.load_node_pull_request(id).await?;
        if record.is_some_and(|record| {
            matches!(
                record.state,
                NodePullRequestState::Merged | NodePullRequestState::Closed
            )
        }) {
            return Ok(Some(NodePublishWait::UncleanCommitMessage));
        }
        let Some((graph, _)) = graph_read else {
            return Ok(None);
        };
        let rows = services
            .db()
            .task_worktrees()
            .list_task_worktrees(id.session_id.as_str())
            .await?;
        for row in rows {
            if is_built_on(graph, &row.id, id)
                && records.load_node_pull_request(&row.id).await?.is_none()
            {
                return Ok(Some(NodePublishWait::UncleanCommitUnderDependents));
            }
        }

        Ok(None)
    }
}

/// Whether `graph` bases the worktree `dependent` on the worktree `below`.
fn is_built_on(graph: &ExecutionGraph, dependent: &TaskWorktreeId, below: &TaskWorktreeId) -> bool {
    matches!(
        graph.task_worktree_base(dependent),
        Ok(TaskWorktreeBase::TaskWorktree(base)) if &base == below
    )
}

/// The owner and base commit of the worktree record `row` while it is ready
/// with no restack stored.
fn ready_owner_and_base(row: &TaskWorktreeRow) -> Option<(&TaskWorktreeOwner, &String)> {
    if row.state != TaskWorktreeState::Ready || row.restack.is_some() {
        return None;
    }

    Some((row.owner.as_ref()?, row.base_commit.as_ref()?))
}

#[cfg(test)]
#[path = "node_reword_test.rs"]
mod tests;
