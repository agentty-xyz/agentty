//! Resolving the conflicts of a restack with a fixer node: where the
//! host would stop and tell the user, it hands the conflicts to a fixer.
//!
//! The restack stays stored. The branch moves to the new base with the old
//! changes applied there uncommitted, conflict markers included
//! (`GitClient::apply_commit_uncommitted`), the pull request's ledger counts
//! the fixer, up to [`MAX_FIX_ATTEMPTS`], and keeps the
//! `restack-fix:<onto commit>` key of the new base, and a fixer node joins
//! the graph with `expand_graph`; the host then sends
//! [`AppEvent::NodeRestackFixerAdded`], whose reducer step runs the graph.
//! The fixer works in the node's worktree, nothing is published from it
//! while the restack is stored, and Agentty commits what it leaves. Each
//! later publishing run asks [`settle_restack_fix`] how the restack goes on:
//! it waits while the fixer works, finishes when the fixer left a commit on
//! the new base with no conflict markers
//! (`GitClient::list_conflict_marker_files`), and otherwise puts the branch
//! back on its old commit, restores the old base, and says so. The ledger is
//! stored before the worktree changes, so a crash before the fixer joined the
//! graph leaves a restack that settles as abandoned, with the attempt spent;
//! one while the fixer is to run waits for it as any restack does.

use std::path::Path;

use ag_forge::ForgeKind;
use ag_protocol::TurnPrompt;
use ag_session::{
    ExecutionGraph, ExpandExecutionGraphRequest, GraphControlRequest, GraphNode, GraphNodeStatus,
    NodePullRequest, NodePullRequestNotice, NodePullRequestState, RESTACK_FIX_KEY_PREFIX,
    RestackFixFacts, RestackFixHead, RestackFixOutcome, RestackFixer, RestackPlan, TaskWorktreeId,
    restack_fix_failed_wording, restack_fix_finished_wording, restack_fix_key,
    restack_fix_started_wording, settle_restack_fix,
};
use ag_store::{NodeFollowUpLedger, TaskWorktreeRestack};
use tracing::warn;

use super::node_forge::write_node_notice;
use super::node_restack::{branch_ref, report_restack, with_latest_key};
use crate::app::node_follow_up::{
    FixerNodeSpec, MAX_FIX_ATTEMPTS, fixer_hold, fixer_node, fixer_node_id,
};
use crate::app::orchestrator::unsettled_nodes;
use crate::app::{AppEvent, AppServices, NodeRestackFixer, SessionError, SessionManager};
use crate::infra::db::TaskWorktreeRow;

/// Prompt template of a restack fixer node's first request.
const FIX_NODE_CONFLICT_PROMPT_TEMPLATE: &str =
    include_str!("../../template/fix_node_conflict_prompt.md");

/// What starting a fixer for the conflicts of one restack found.
struct FixStart {
    /// The attempt this fixer is, from 1: the ledger's count once stored.
    attempt: u32,
    /// The fixer node, with an empty request until the files are known.
    fixer: GraphNode,
    /// The graph the node belongs to, as read now.
    graph: ExecutionGraph,
    /// The ledger as read, which `next` replaces.
    ledger: NodeFollowUpLedger,
    /// The ledger that counts the fixer and keeps the restack's fix key.
    next: NodeFollowUpLedger,
    /// The top-level node whose worktree is restacked.
    owner: GraphNode,
    /// The node's open pull request.
    record: NodePullRequest,
}

/// A stored restack whose conflicts a fixer node resolves, with what the
/// host stored for it.
pub(super) struct RestackFix {
    /// The pull request's ledger, which holds the restack's fix key.
    ledger: NodeFollowUpLedger,
    /// The node's latest pull request.
    record: NodePullRequest,
    /// The stored restack: where the branch and its base were before.
    restack: TaskWorktreeRestack,
}

impl SessionManager {
    /// Hands the conflicts of the rebase `plan` began to a fixer node,
    /// instead of stopping and telling the user, and returns whether the
    /// restack stays stored for the fixer's settling. The caller holds the
    /// worktree's Env gate for writing and has read a rebase that stopped for
    /// conflicts and is still under way.
    ///
    /// Nothing changes when the pull request is not open, its fixers are
    /// used up, its graph cannot take another node, or the fixer could not be
    /// built. Otherwise the ledger is stored first, the rebase is aborted, the
    /// branch moves onto the new base with the node's changes applied there
    /// uncommitted, and the fixer joins the graph; a step that fails after the
    /// ledger puts the branch back on its old commit, which leaves the caller
    /// to abandon the restack, with the attempt spent. A branch that cannot be
    /// put back stays stored for the settling to abandon.
    pub(super) async fn start_restack_fix(
        services: &AppServices,
        plan: &RestackPlan,
    ) -> Result<bool, SessionError> {
        let id = &plan.worktree;
        let row = services
            .db()
            .task_worktrees()
            .load_task_worktree(id)
            .await?;
        let Some((start, from_commit)) = Self::restack_fix_start(services, plan, row).await? else {
            return Ok(false);
        };
        let stored = services
            .db()
            .node_pull_requests()
            .record_node_follow_up(id, start.record.generation, &start.ledger, &start.next)
            .await?;
        if !stored {
            return Ok(false);
        }
        let folder = Self::task_worktree_folder(services.base_path(), id);
        let git_client = services.git_client();
        if let Err(error) = git_client.abort_rebase(folder.clone()).await {
            warn!(%error, "Aborting a conflicted node rebase to resolve it failed");

            return Ok(false);
        }
        let (fixer, files) = match Self::move_to_fixer(services, plan, &start, &from_commit).await {
            Ok(moved) => moved,
            Err(error) => {
                warn!(error, "Handing a node's conflicts to a fixer failed");
                // A branch that cannot be put back stays restacked, which the
                // next settling abandons, since no fixer holds it.
                let is_restored =
                    Self::restore_branch(services, &folder, id.branch(), &from_commit).await;

                return Ok(!is_restored);
            }
        };
        let wording = restack_fix_started_wording(
            &start.owner.id,
            &plan.onto_ref,
            files.len(),
            &fixer,
            (start.attempt, MAX_FIX_ATTEMPTS),
        );
        write_node_notice(services, id, &wording);
        // The reducer may already be gone during shutdown.
        let _ = services
            .event_sender()
            .send(AppEvent::NodeRestackFixerAdded(NodeRestackFixer {
                fixer,
                graph_id: start.graph.id.clone(),
                node_id: start.owner.id.clone(),
                session_id: id.session_id.clone(),
            }));

        Ok(true)
    }

    /// Reads what a fixer for the restack of `row` needs and plans the ledger
    /// that counts it, with the commit the branch held before the restack;
    /// `None` when a fixer cannot be started now.
    async fn restack_fix_start(
        services: &AppServices,
        plan: &RestackPlan,
        row: Option<TaskWorktreeRow>,
    ) -> Result<Option<(FixStart, String)>, SessionError> {
        let id = &plan.worktree;
        let records = services.db().node_pull_requests();
        let record = records
            .load_node_pull_request(id)
            .await?
            .filter(|record| record.state == NodePullRequestState::Open);
        let from_commit = row.and_then(|row| Some(row.restack?.from_commit));
        let (Some(record), Some(from_commit)) = (record, from_commit) else {
            return Ok(None);
        };
        let ledger = records
            .load_node_follow_up(id, record.generation)
            .await?
            .unwrap_or_default();
        // A ledger with no room for the key leaves the conflict to the user.
        let attempt = ledger.fix_attempt_count.saturating_add(1);
        let next = with_latest_key(
            &ledger,
            RESTACK_FIX_KEY_PREFIX,
            &restack_fix_key(&plan.onto_commit),
        );
        let Some(mut next) = next else {
            return Ok(None);
        };
        let snapshot = services
            .session_graph_snapshot(id.session_id.as_str())
            .await
            .map_err(|error| SessionError::Workflow(error.to_string()))?;
        let unsettled = unsettled_nodes(&snapshot);
        let found = snapshot
            .graphs
            .into_iter()
            .find(|(graph, _)| graph.id == record.graph_id);
        let Some((graph, Some(progress))) = found else {
            return Ok(None);
        };
        let owner = graph.nodes.iter().find(|node| node.id == record.node_id);
        let hold = fixer_hold(ledger.fix_attempt_count, (progress.status, unsettled), true);
        let (Some(owner), None) = (owner, hold) else {
            return Ok(None);
        };
        next.fix_attempt_count = attempt;
        // A fixer that could never be built is found before the worktree
        // changes.
        let objective = format!(
            "Resolve the conflicts of node \"{}\" with {}",
            owner.id, plan.onto_ref
        );
        let Ok(fixer) = fixer_node(&FixerNodeSpec {
            attempt,
            definition: &owner.definition,
            generation: record.generation,
            graph_nodes: &graph.nodes,
            objective: &objective,
            owner,
            request: &TurnPrompt::from_agent_data(String::new()),
        }) else {
            return Ok(None);
        };
        let start = FixStart {
            attempt,
            fixer,
            owner: owner.clone(),
            graph,
            ledger,
            next,
            record,
        };

        Ok(Some((start, from_commit)))
    }

    /// Moves the node's branch onto the new base of `plan`, applies the
    /// changes of `from_commit` since the old base there, uncommitted, and
    /// adds the fixer asked to resolve the files that conflict. Returns the
    /// fixer's identity and those files.
    async fn move_to_fixer(
        services: &AppServices,
        plan: &RestackPlan,
        start: &FixStart,
        from_commit: &str,
    ) -> Result<(String, Vec<String>), String> {
        let folder = Self::task_worktree_folder(services.base_path(), &plan.worktree);
        let git_client = services.git_client();
        git_client
            .reset_to_commit(
                folder.clone(),
                plan.worktree.branch(),
                plan.onto_commit.clone(),
            )
            .await
            .map_err(|error| error.to_string())?;
        let files = git_client
            .apply_commit_uncommitted(folder, plan.from_base.clone(), from_commit.to_string())
            .await
            .map_err(|error| error.to_string())?;
        if files.is_empty() {
            return Err("applying the node's changes left no conflict".into());
        }
        let fixer = Self::add_restack_fixer(services, plan, start, &files).await?;

        Ok((fixer, files))
    }

    /// Puts the branch of `folder` back on `commit`, discarding what the
    /// worktree holds beyond it, and returns whether it did.
    async fn restore_branch(
        services: &AppServices,
        folder: &Path,
        branch: String,
        commit: &str,
    ) -> bool {
        let restored = services
            .git_client()
            .reset_to_commit(folder.to_path_buf(), branch, commit.to_string())
            .await;
        if let Err(error) = &restored {
            warn!(%error, "Putting a node branch back on its old commit failed");
        }

        restored.is_ok()
    }

    /// Adds the fixer of `start`, asked to resolve `files`, to the node's
    /// graph, and returns its identity.
    async fn add_restack_fixer(
        services: &AppServices,
        plan: &RestackPlan,
        start: &FixStart,
        files: &[String],
    ) -> Result<String, String> {
        let notice = NodePullRequestNotice::of_record(&start.record)
            .ok_or("the node's pull request has no address")?;
        let request =
            build_fix_node_conflict_prompt(notice.forge, &start.owner.id, &plan.onto_ref, files);
        let mut fixer = start.fixer.clone();
        fixer.request = request;
        let id = format!("node-fixer:{}:{}", plan.worktree.session_id, fixer.id);
        let fixer_id = fixer.id.clone();
        let expansion = ExpandExecutionGraphRequest {
            graph: GraphControlRequest {
                graph_id: start.graph.id.clone(),
                revision: start.graph.revision,
            },
            id,
            nodes: vec![fixer],
        };
        services
            .db()
            .graphs()
            .expand_graph(&expansion)
            .await
            .map_err(|error| error.to_string())?;

        Ok(fixer_id)
    }

    /// Reads whether the stored restack of `row` is one a fixer resolves:
    /// the latest pull request's ledger holds the fix key of the commit the
    /// restack moves the branch onto. `None` for a restack a crash
    /// interrupted, or one that is none.
    pub(super) async fn restack_fix_of(
        services: &AppServices,
        row: &TaskWorktreeRow,
        restack: TaskWorktreeRestack,
    ) -> Result<Option<RestackFix>, SessionError> {
        let onto = row.base_commit.as_deref().unwrap_or_default();
        // A rebase still under way is ended as any restack a crash cut off.
        let folder = Self::task_worktree_folder(services.base_path(), &row.id);
        let operation = services.git_client().in_progress_operation(folder).await?;
        if operation == Some(ag_git::InProgressGitOperation::Rebase) {
            return Ok(None);
        }
        let records = services.db().node_pull_requests();
        let Some(record) = records.load_node_pull_request(&row.id).await? else {
            return Ok(None);
        };
        let ledger = records
            .load_node_follow_up(&row.id, record.generation)
            .await?
            .unwrap_or_default();

        Ok(ledger
            .handled_keys
            .contains(&restack_fix_key(onto))
            .then_some(RestackFix {
                ledger,
                record,
                restack,
            }))
    }

    /// Settles the stored restack of `row`, which `fix` describes, as
    /// [`settle_restack_fix`] decides from the worktree and the graph now,
    /// and returns how. The caller holds the worktree's Env gate for writing.
    ///
    /// Finishing clears the stored restack, which keeps the new base.
    /// Abandoning puts the branch back on its old commit, discarding what the
    /// worktree holds, restores the old base, and says so.
    pub(super) async fn settle_restack_fix(
        services: &AppServices,
        row: &TaskWorktreeRow,
        fix: &RestackFix,
    ) -> Result<RestackFixOutcome, SessionError> {
        let id = &row.id;
        let onto = row.base_commit.clone().unwrap_or_default();
        let node = row
            .owner
            .as_ref()
            .map_or("", |owner| owner.node_id.as_str());
        let onto_ref = row.base_ref.as_deref().unwrap_or_default();
        let facts = Self::restack_fix_facts(services, row, fix, &onto).await?;
        let outcome = settle_restack_fix(&facts);
        let task_worktrees = services.db().task_worktrees();
        match outcome {
            RestackFixOutcome::Wait => {}
            RestackFixOutcome::Finish => {
                task_worktrees.finish_task_worktree_restack(id).await?;
                write_node_notice(services, id, &restack_fix_finished_wording(node, onto_ref));
            }
            RestackFixOutcome::Abandon => {
                let folder = Self::task_worktree_folder(services.base_path(), id);
                services
                    .git_client()
                    .reset_to_commit(folder, id.branch(), fix.restack.from_commit.clone())
                    .await?;
                let wording = restack_fix_failed_wording(node, onto_ref);
                Self::record_restack_conflict(services, id, &onto, &wording).await?;
                task_worktrees.abandon_task_worktree_restack(id).await?;
            }
        }

        Ok(outcome)
    }

    /// Reads what [`settle_restack_fix`] decides from: the fixer in the
    /// graph as it is now, and the worktree's branch.
    async fn restack_fix_facts(
        services: &AppServices,
        row: &TaskWorktreeRow,
        fix: &RestackFix,
        onto: &str,
    ) -> Result<RestackFixFacts, SessionError> {
        let graphs = services.db().graphs();
        let graph_id = &fix.record.graph_id;
        let progress = graphs.progress(graph_id).await?;
        let graph = graphs.load_graph(graph_id, None).await?;
        let fixer = fixer_node_id(&row.id, fix.record.generation, fix.ledger.fix_attempt_count);
        let is_fixer_added = graph
            .as_ref()
            .is_some_and(|graph| graph.nodes.iter().any(|node| node.id == fixer));
        // Only the fixer's own state counts: another node waiting in the
        // worktree is held back until the restack ends, so waiting for it would
        // never end.
        let fixer_status = progress
            .as_ref()
            .and_then(|progress| progress.nodes.iter().find(|node| node.node_id == fixer))
            .map(|node| node.status);
        let fixer = if !is_fixer_added {
            RestackFixer::Missing
        } else if is_pending(fixer_status) {
            RestackFixer::Working
        } else {
            RestackFixer::Settled
        };
        let folder = Self::task_worktree_folder(services.base_path(), &row.id);
        let git_client = services.git_client();
        let head = git_client
            .ref_hash(folder.clone(), branch_ref(&row.id))
            .await?;
        let is_dirty = !git_client.is_worktree_clean(folder.clone()).await?
            || git_client
                .in_progress_operation(folder.clone())
                .await?
                .is_some();
        let head_reaches_onto = git_client
            .is_ancestor(folder.clone(), onto.to_string(), head.clone())
            .await?;
        let head_state = if !head_reaches_onto {
            RestackFixHead::Away
        } else if head == onto {
            RestackFixHead::AtBase
        } else {
            RestackFixHead::Ahead
        };
        // Only a commit on the new base can hold markers its fixer left.
        let has_conflict_markers = head_state == RestackFixHead::Ahead
            && !git_client
                .list_conflict_marker_files(folder, onto.to_string(), head)
                .await?
                .is_empty();

        Ok(RestackFixFacts {
            fixer,
            has_conflict_markers,
            head: head_state,
            is_dirty,
        })
    }

    /// Records that the restack onto `onto_commit` of `worktree` did not go
    /// through, with `wording` as its problem: the commit goes into the open
    /// pull request's follow-up ledger, in place of an earlier conflict's, and
    /// the problem on the record, which the chat shows once.
    pub(super) async fn record_restack_conflict(
        services: &AppServices,
        worktree: &TaskWorktreeId,
        onto_commit: &str,
        wording: &str,
    ) -> Result<(), SessionError> {
        let records = services.db().node_pull_requests();
        if let Some(record) = records.load_node_pull_request(worktree).await?
            && record.state == NodePullRequestState::Open
            && let Some(ledger) = records
                .load_node_follow_up(worktree, record.generation)
                .await?
        {
            // A full ledger, or one another write moved first, leaves this
            // conflict to be tried again, which only repeats the rebase.
            if let Some(next) = with_latest_key(
                &ledger,
                ag_session::RESTACK_CONFLICT_KEY_PREFIX,
                &ag_session::restack_conflict_key(onto_commit),
            ) {
                let _stored = records
                    .record_node_follow_up(worktree, record.generation, &ledger, &next)
                    .await?;
            } else {
                warn!("A node's follow-up ledger is full; its conflict is not kept");
            }
        }

        report_restack(services, worktree, wording).await
    }
}

/// Whether a node in `status` has still to run or settle, or is unknown to
/// the progress read.
fn is_pending(status: Option<GraphNodeStatus>) -> bool {
    matches!(
        status,
        None | Some(
            GraphNodeStatus::Pending
                | GraphNodeStatus::AwaitingAnswers
                | GraphNodeStatus::Queued
                | GraphNodeStatus::Running
                | GraphNodeStatus::Uncommitted
        )
    )
}

/// Builds a restack fixer node's first request for the conflicts of `files`
/// with `onto_ref`, in the worktree of node `node_id` on `forge_kind`.
///
/// The file names stay inside one collision-safe fence, so a name never
/// reads as instructions.
pub(crate) fn build_fix_node_conflict_prompt(
    forge_kind: ForgeKind,
    node_id: &str,
    onto_ref: &str,
    files: &[String],
) -> TurnPrompt {
    let file_data = files.join("\n");
    let fence = ag_protocol::diff_fence(&file_data);
    // The fenced data goes in last, so nothing in it is ever replaced.
    let text = FIX_NODE_CONFLICT_PROMPT_TEMPLATE
        .trim_end()
        .replace(
            "{{ review_request_name }}",
            forge_kind.review_request_name(),
        )
        .replace("{{ node_id }}", node_id)
        .replace("{{ onto_ref }}", onto_ref)
        .replace(
            "{{ fenced_conflicted_files }}",
            &format!("{fence}text\n{file_data}\n{fence}"),
        );

    TurnPrompt::from_agent_data(text)
}

#[cfg(test)]
#[path = "node_restack_fix_test.rs"]
mod tests;
