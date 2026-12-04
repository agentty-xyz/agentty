//! Freeing a node's worktree once its pull request merged.
//!
//! [`SessionManager::reconcile_task_worktrees`] asks, for each ready worktree
//! whose latest pull request record is merged, whether the merge proves that
//! nothing in the worktree is missing from the forge. It does when the
//! node's work has stopped, the forge still shows the pull request merged at
//! the commit Agentty pushed last, and, as removal then checks under the
//! cleanup lane, the local branch points at that commit and its checkout is
//! clean. Then the worktree and its branch go, and the chat says so once.
//! Otherwise the worktree stays and its record says why, in the words the
//! graph view shows after the pull request.

use ag_forge::ReviewRequestState;
use ag_session::{
    ExecutionGraph, ExecutionGraphProgress, GraphNodeStatus, NodePullRequest,
    NodePullRequestNotice, NodePullRequestState, TranscriptNotice,
};
use ag_store::NODE_PUBLISH_PROBLEM_MAX_CHARS;
use tracing::warn;

use super::task_worktree_removal::{
    TaskWorktreeRemoval, TaskWorktreeRemovalReason, owner_progress,
};
use crate::app::node_pull_request_sync::forge_remote;
use crate::app::{AppEvent, AppServices, SessionError, SessionManager};
use crate::infra::db::{TaskWorktreeRetirementCheck, TaskWorktreeRow, TaskWorktreeState};

/// What the merged pull request of a ready node worktree lets its reconcile
/// pass do.
pub(super) struct MergedNode {
    /// How to remove the worktree, when the merge was proven.
    pub(super) plan: Option<(TaskWorktreeRemovalReason, TaskWorktreeRetirementCheck)>,
    /// The worktree's latest pull request record, merged.
    pub(super) record: NodePullRequest,
}

impl SessionManager {
    /// The merged pull request of the ready worktree `row`, with the removal
    /// it proves, or `None` when its latest record is not merged. When the
    /// merge cannot be proven the worktree stays, and its record says why.
    ///
    /// A stopped node, or an ended session, comes first, so a worktree its
    /// node still works in costs no forge read.
    pub(super) async fn merged_node(
        services: &AppServices,
        row: &TaskWorktreeRow,
        graphs: &[(ExecutionGraph, ExecutionGraphProgress)],
        session_ended: bool,
    ) -> Option<MergedNode> {
        if row.state != TaskWorktreeState::Ready {
            return None;
        }
        let loaded = services
            .db()
            .node_pull_requests()
            .load_node_pull_request(&row.id)
            .await;
        let mut record = match loaded {
            Ok(Some(record)) if record.state == NodePullRequestState::Merged => record,
            Ok(_) => return None,
            Err(error) => {
                warn!(%error, "Loading a node's pull request to free its worktree failed");

                return None;
            }
        };
        let plan = match Self::prove_merge(services, (row, graphs, session_ended), &record).await {
            Ok(plan) => Some(plan),
            Err(why) => {
                Self::note_worktree_kept(services, &mut record, Some(&why)).await;

                None
            }
        };

        Some(MergedNode { plan, record })
    }

    /// The removal the merge of `record` proves for the worktree of `row`,
    /// or why it does not.
    async fn prove_merge(
        services: &AppServices,
        (row, graphs, session_ended): (
            &TaskWorktreeRow,
            &[(ExecutionGraph, ExecutionGraphProgress)],
            bool,
        ),
        record: &NodePullRequest,
    ) -> Result<(TaskWorktreeRemovalReason, TaskWorktreeRetirementCheck), String> {
        // Only a worktree nothing can use again goes without its owner's
        // word: an ended session's, or one recorded without an owner. An
        // owner the session's graphs do not show keeps it.
        let check = if session_ended || row.owner.is_none() {
            TaskWorktreeRetirementCheck::Unconditional
        } else {
            let Some(owner) = owner_progress(row, graphs) else {
                return Err("its node could not be found".to_string());
            };
            if !matches!(
                owner.status,
                GraphNodeStatus::Succeeded
                    | GraphNodeStatus::Failed
                    | GraphNodeStatus::Cancelled
                    | GraphNodeStatus::Withdrawn
            ) {
                return Err("its node has not stopped".to_string());
            }

            TaskWorktreeRetirementCheck::OwnerParked {
                execution: owner.executions.last().cloned(),
            }
        };
        let (Some(notice), Some(web_url)) =
            (NodePullRequestNotice::of_record(record), &record.web_url)
        else {
            return Err("its record does not name the pull request".to_string());
        };
        let subject = format!("{} {}", notice.noun(), notice.display_id);
        let client = services.review_request_client();
        let read = match forge_remote(client.as_ref(), notice.forge, web_url) {
            Ok(remote) => {
                client
                    .review_request_head(remote, notice.display_id.to_string())
                    .await
            }
            Err(error) => Err(error),
        };
        let head = read.map_err(|error| {
            let detail = error.detail_message();
            warn!(error = detail, "Reading a merged node pull request failed");

            format!("{subject} could not be read from the forge")
        })?;
        if head.state != ReviewRequestState::Merged {
            return Err(format!("the forge no longer shows {subject} as merged"));
        }
        if record.pushed_commit.as_deref() != Some(head.head_commit.as_str()) {
            return Err(format!(
                "{subject} merged from a commit Agentty did not push"
            ));
        }

        Ok((
            TaskWorktreeRemovalReason::Integrated {
                merged_head: head.head_commit,
            },
            check,
        ))
    }

    /// Settles what the removal attempt `removal` of the worktree whose
    /// `merged` record it read means for the record and the chat: a removed
    /// worktree clears any reason it was kept, and a worktree a merge proved
    /// says once in the chat that it went; one the merge proved but that
    /// stays says why.
    pub(super) async fn settle_merged_node(
        services: &AppServices,
        merged: &mut MergedNode,
        reason: &TaskWorktreeRemovalReason,
        removal: &Result<TaskWorktreeRemoval, SessionError>,
    ) {
        let record = &mut merged.record;
        let integrated = matches!(reason, TaskWorktreeRemovalReason::Integrated { .. });
        let Ok(removal) = removal else {
            return;
        };
        if removal.frees_place() {
            Self::note_worktree_kept(services, record, None).await;
            if integrated && let Some(notice) = NodePullRequestNotice::of_record(&*record) {
                // The reducer may already be gone during shutdown.
                let _ = services
                    .event_sender()
                    .send(AppEvent::SessionWorkflowNoticeWritten {
                        notice: TranscriptNotice::Worktree.format(notice.worktree_removed()),
                        session_id: record.worktree.session_id.clone(),
                    });
            }
        } else if integrated && let Some(why) = removal.why_kept() {
            Self::note_worktree_kept(services, record, Some(&why)).await;
        }
    }

    /// Stores `why`, or clears the reason with `None`, as the problem of the
    /// merged `record`, which the graph view shows after the pull request,
    /// unless it holds it already; `record` then holds it too.
    async fn note_worktree_kept(
        services: &AppServices,
        record: &mut NodePullRequest,
        why: Option<&str>,
    ) {
        let why: Option<String> =
            why.map(|why| why.chars().take(NODE_PUBLISH_PROBLEM_MAX_CHARS).collect());
        if record.problem == why {
            return;
        }
        let stored = services
            .db()
            .node_pull_requests()
            .record_node_publish_problem(&record.worktree, record.generation, why.clone())
            .await;
        match stored {
            // A record that is no longer the latest keeps what it holds.
            Ok(was_stored) => {
                if was_stored {
                    record.problem = why;
                }
            }
            Err(error) => warn!(%error, "Storing why a node's worktree was kept failed"),
        }
    }
}

#[cfg(test)]
#[path = "task_worktree_integration_test.rs"]
mod tests;
