//! Snapshot-bound state for the generic graph inspector.

use std::collections::{BTreeMap, BTreeSet};

use ag_protocol::{ProtocolRequestProfile, parse_protocol_response_strict};
use ag_session::{
    EnvId, ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus, GraphBlockedReason,
    GraphCompletionGate, GraphContext, GraphExecutionRef, GraphNode, GraphNodePlacement,
    GraphNodeProgress, GraphNodeStatus, GraphProposalState, GraphResult, GraphResultState,
    GraphWorkspaceAccess, NodePullRequestLine, TASK_WORKTREE_LIMIT, TaskWorktreeId,
};
use ag_worker::GraphUtilityRunner;

use super::app_mode::ConfirmationViewMode;
use super::graph_chat::gate_label;
use super::graph_names::GraphNames;
use crate::domain::agent::ReasoningLevel;
use crate::domain::graph_resource::{ReclaimOffer, TaskWorktreeUsage, format_gib};
use crate::domain::input::InputState;
use crate::domain::node_commit::NodeCommitProgress;

/// A session's graph inspector. Editing retains the snapshot that owns the
/// action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphView {
    /// The commits the selected graph's nodes are making, by node id, as
    /// last read. Unlike the snapshot, they follow the commit as it goes, so
    /// no action is checked against them.
    pub(crate) commits: BTreeMap<String, NodeCommitProgress>,
    /// Current editor, if any.
    pub(crate) editor: Option<GraphEditor>,
    /// Current persisted graph definitions in creation order.
    pub(crate) graphs: Vec<ExecutionGraph>,
    /// Whether the session's orchestrator is on, or `None` when the session
    /// never orchestrated its graphs, so `O` has nothing to switch.
    pub(crate) is_orchestrating: Option<bool>,
    /// Selects the proposal instead of a launched execution graph.
    pub(crate) is_proposal_selected: bool,
    /// The ready worktree the selected node owns, which `d` can discard
    /// once the node is parked.
    pub(crate) kept_worktree: Option<KeptWorktree>,
    /// Purpose labels of the labeled graphs, by graph identity.
    pub(crate) labels: BTreeMap<String, String>,
    /// How every view names the session's graphs.
    pub(crate) names: GraphNames,
    /// Most recent action or refresh diagnostic.
    pub(crate) notice: String,
    /// Vertical offset in the editor's wrapped diagnostic.
    pub(crate) notice_scroll: u16,
    /// Provider calls the session's orchestrator allotted, and its pool,
    /// when the session orchestrates its graphs.
    pub(crate) orchestrator_calls: Option<(u64, u64)>,
    /// Exact results and display text derived once per snapshot load.
    pub(crate) outputs: Vec<GraphViewOutput>,
    /// Latest authoritative projection for the selected graph.
    pub(crate) progress: Option<ExecutionGraphProgress>,
    /// Latest retained proposal, shown read-only; chat replies act on it.
    pub(crate) proposal: Option<GraphProposalState>,
    /// What holds the session's node worktrees back while they wait for the
    /// user's decision to publish, with the key that opens it, such as
    /// `waits for your OK to publish (P)`.
    pub(crate) publish_hold: Option<String>,
    /// The pull requests of the selected graph's standalone nodes the host
    /// published, by node id. A node with none has no entry.
    pub(crate) pull_requests: BTreeMap<String, NodePullRequestLine>,
    /// Whether `f` is measuring what can be freed, whose listing then opens
    /// the confirmation.
    pub(crate) reclaim_loading: bool,
    /// The ignored worktree directories `f` listed, which a typed
    /// confirmation frees.
    pub(crate) reclaim_offer: Option<ReclaimOffer>,
    /// Whether the last frame drew the whole listing of `reclaim_offer`, so
    /// confirming deletes only what was on screen.
    pub(crate) reclaim_shown: ListingShown,
    /// Session view restored on exit.
    pub(crate) restore: ConfirmationViewMode,
    /// Vertical offset in node details and output.
    pub(crate) scroll: u16,
    /// Selected graph in creation order.
    pub(crate) selected_graph: usize,
    /// Selected node in declaration order.
    pub(crate) selected_node: usize,
    /// Selected output for inspection and acceptance.
    pub(crate) selected_output: usize,
    /// Whether the next load selects the node listed first rather than
    /// `selected_node`, as on opening the inspector or another graph.
    pub(crate) selects_first_node: bool,
    /// Task worktrees the session keeps, in any state.
    pub(crate) task_worktrees: TaskWorktreeUsage,
}

impl GraphView {
    /// Rows the confirmation lists at most; what does not fit is left out of
    /// what it deletes.
    pub(crate) const RECLAIM_LISTING_ROWS: usize = 10;

    pub(crate) fn new(restore: ConfirmationViewMode) -> Self {
        Self {
            commits: BTreeMap::new(),
            editor: None,
            graphs: Vec::new(),
            is_orchestrating: None,
            is_proposal_selected: true,
            kept_worktree: None,
            labels: BTreeMap::new(),
            names: GraphNames::default(),
            notice: String::new(),
            notice_scroll: 0,
            orchestrator_calls: None,
            outputs: Vec::new(),
            progress: None,
            proposal: None,
            publish_hold: None,
            pull_requests: BTreeMap::new(),
            reclaim_loading: false,
            reclaim_offer: None,
            reclaim_shown: ListingShown::default(),
            restore,
            scroll: 0,
            selected_graph: 0,
            selected_node: 0,
            selected_output: 0,
            selects_first_node: true,
            task_worktrees: TaskWorktreeUsage::default(),
        }
    }

    /// The header's worktree use, such as ` | Worktrees 2/10, 1.4 GiB`,
    /// once the session keeps a task worktree or the selected graph names
    /// one; the space shows once a worktree is measured.
    pub(crate) fn worktree_use(&self) -> String {
        let names_worktree = self.graph().is_some_and(|graph| {
            graph
                .nodes
                .iter()
                .any(|node| matches!(node.env_id, EnvId::TaskWorktree(_)))
        });
        let used = self.task_worktrees.used();
        if used == 0 && !names_worktree {
            return String::new();
        }
        let space = self
            .task_worktrees
            .total()
            .map_or_default(|total| format!(", {}", total.label()));

        format!(" | Worktrees {used}/{TASK_WORKTREE_LIMIT}{space}")
    }

    /// The header's account of the session's orchestrator: its use of the
    /// provider-call pool, such as ` | Calls 48/200`, while it is on, and
    /// ` | Orchestrator off` while it is off.
    pub(crate) fn orchestrator_header(&self) -> String {
        match (self.is_orchestrating, self.orchestrator_calls) {
            (Some(false), _) => " | Orchestrator off".to_string(),
            (_, Some((used, limit))) => format!(" | Calls {used}/{limit}"),
            _ => String::new(),
        }
    }

    /// How every view names the selected graph, as [`GraphNames`] does.
    pub(crate) fn name(&self) -> Option<String> {
        self.graph().map(|graph| self.names.name(&graph.id))
    }

    /// How many items of the selected graph a chat reply can reach now:
    /// nodes waiting for answers, and outputs a dependent waits to see
    /// accepted unless [`outputs_take_replies`] says the graph must be
    /// resumed first.
    pub(crate) fn waiting_count(&self) -> usize {
        self.graph()
            .zip(self.progress.as_ref())
            .map_or(0, |(graph, progress)| {
                let reachable = outputs_take_replies(&self.graphs, self.selected_graph, progress);

                waiting_replies(graph, progress, reachable)
            })
    }

    /// Outputs of the selected graph awaiting acceptance that no chat reply
    /// can reach until the graph is resumed.
    pub(crate) fn outputs_needing_resume(&self) -> usize {
        self.graph()
            .zip(self.progress.as_ref())
            .map_or(0, |(_, progress)| {
                outputs_needing_resume(
                    progress,
                    outputs_take_replies(&self.graphs, self.selected_graph, progress),
                )
            })
    }

    pub(crate) fn graph(&self) -> Option<&ExecutionGraph> {
        if self.selected_proposal().is_some() {
            return None;
        }
        self.graphs.get(self.selected_graph)
    }

    pub(crate) fn selected_proposal(&self) -> Option<&GraphProposalState> {
        self.proposal.as_ref().filter(|_| self.is_proposal_selected)
    }

    pub(crate) fn node(&self) -> Option<&GraphNodeProgress> {
        self.progress.as_ref()?.nodes.get(self.selected_node)
    }

    /// The commit node `node_id` is making, while it makes one.
    pub(crate) fn commit_of(&self, node_id: &str) -> Option<&NodeCommitProgress> {
        self.commits.get(node_id)
    }

    /// The pull request of node `node_id`, once the host published it.
    pub(crate) fn pull_request_of(&self, node_id: &str) -> Option<&NodePullRequestLine> {
        self.pull_requests.get(node_id)
    }

    /// What the inspector says under node `node_id` in its list: its pull
    /// request, or, for a node with a worktree of its own that no pull
    /// request exists for yet, what holds publishing back while it waits for
    /// the user.
    pub(crate) fn row_note_of(&self, node_id: &str) -> Option<&str> {
        if let Some(line) = self.pull_request_of(node_id) {
            return Some(&line.text);
        }
        let node = self.graph()?.nodes.iter().find(|node| node.id == node_id)?;

        matches!(node.env_id, EnvId::TaskWorktree(_))
            .then_some(self.publish_hold.as_deref())
            .flatten()
    }

    /// The pull request of the selected node.
    pub(crate) fn selected_pull_request(&self) -> Option<&NodePullRequestLine> {
        let node = self.graph()?.nodes.get(self.selected_node)?;

        self.pull_request_of(&node.id)
    }

    /// The sentence saying which open pull requests stay where they are
    /// when the selected node's worktree goes, empty when it has none.
    pub(crate) fn node_stay_open_clause(&self) -> String {
        NodePullRequestLine::stay_open_clause(self.selected_pull_request())
    }

    /// The sentence saying which open pull requests stay where they are
    /// when the selected graph is canceled, empty when it has none.
    pub(crate) fn graph_stay_open_clause(&self) -> String {
        NodePullRequestLine::stay_open_clause(self.pull_requests.values())
    }

    /// Whether `v` has an address to open: the selected node's pull request
    /// has one, which the app checks against the remote before opening it.
    pub(crate) fn can_open_pull_request(&self) -> bool {
        self.selected_pull_request()
            .is_some_and(|line| line.url.is_some())
    }

    /// The selected graph's nodes in the order the inspector lists them:
    /// each top-level node followed by its children. Only nodes with
    /// loaded progress are listed.
    pub(crate) fn node_order(&self) -> Vec<GraphNodePlacement> {
        let count = self
            .progress
            .as_ref()
            .map_or(0, |progress| progress.nodes.len());

        self.graph()
            .map_or_default(|graph| GraphNode::hierarchy_order(&graph.nodes))
            .into_iter()
            .filter(|placement| placement.index < count)
            .collect()
    }

    /// The node `j` (`forward`) or `k` selects next in [`Self::node_order`],
    /// wrapping around, or `None` when no node is listed.
    pub(crate) fn adjacent_node(&self, forward: bool) -> Option<usize> {
        let order = self.node_order();
        let count = order.len();
        if count == 0 {
            return None;
        }
        let position = order
            .iter()
            .position(|placement| placement.index == self.selected_node)
            .unwrap_or_default();
        let next = if forward {
            (position + 1) % count
        } else {
            (position + count - 1) % count
        };

        Some(order[next].index)
    }

    /// Reconciliation may update other branches, but never retarget a retained
    /// draft.
    pub(crate) fn can_reconcile_editor(&self, refreshed: &Self) -> bool {
        let Some(editor) = &self.editor else {
            return false;
        };
        let same_graph = self
            .graph()
            .zip(refreshed.graph())
            .is_some_and(|(original, current)| {
                original.id == current.id
                    && original.revision == current.revision
                    && original.session_id == current.session_id
            });
        if !same_graph {
            return false;
        }

        match editor.kind {
            GraphEditKind::Reply => {
                refreshed.can_continue()
                    && self
                        .node()
                        .zip(refreshed.node())
                        .is_some_and(|(original, current)| {
                            original.node_id == current.node_id
                                && original.executions.last() == current.executions.last()
                        })
            }
            GraphEditKind::Cancel => refreshed.can_cancel(),
            GraphEditKind::Withdraw => {
                refreshed.can_withdraw()
                    && self
                        .node()
                        .zip(refreshed.node())
                        .is_some_and(|(original, current)| original.node_id == current.node_id)
            }
            GraphEditKind::CancelNode => {
                refreshed.can_cancel_node()
                    && self
                        .node()
                        .zip(refreshed.node())
                        .is_some_and(|(original, current)| {
                            original.node_id == current.node_id
                                && original.executions.last() == current.executions.last()
                        })
            }
            GraphEditKind::ExtendBudget => {
                refreshed.can_extend_budget()
                    && refreshed.exhausted_budget() == self.exhausted_budget()
            }
            GraphEditKind::DiscardWorktree => {
                refreshed.can_discard_worktree() && refreshed.kept_worktree == self.kept_worktree
            }
            // The listing stays what the user confirms; freeing checks each
            // directory again.
            GraphEditKind::ReclaimSpace => refreshed.can_offer_reclaim(),
            GraphEditKind::ExtendPool => refreshed.can_extend_pool(),
        }
    }

    /// Whether `f` lists ignored worktree directories to free: the session
    /// keeps a standalone worktree, and no listing is being measured.
    pub(crate) fn can_offer_reclaim(&self) -> bool {
        self.task_worktrees.used() > 0 && !self.reclaim_loading
    }

    /// The most free space a node of the selected graph waits for, if any.
    pub(crate) fn disk_needed(&self) -> Option<u64> {
        self.progress
            .iter()
            .flat_map(|progress| &progress.nodes)
            .flat_map(|node| &node.blocked)
            .filter_map(|reason| match reason {
                GraphBlockedReason::DiskSpace { needed, .. } => Some(*needed),
                _ => None,
            })
            .max()
    }

    /// The selected graph, node, and output, which every action rule reads.
    pub(crate) fn action_target(&self) -> GraphActionTarget<'_> {
        GraphActionTarget {
            graph: self.graph(),
            node: self.selected_node,
            output: self.outputs.get(self.selected_output),
            progress: self.progress.as_ref(),
            session_ended: self
                .kept_worktree
                .as_ref()
                .is_some_and(|kept| kept.session_ended),
        }
    }

    /// See [`GraphActionTarget::exhausted_budget`].
    pub(crate) fn exhausted_budget(&self) -> Option<&str> {
        self.action_target().exhausted_budget()
    }

    /// See [`GraphActionTarget::can_extend_budget`].
    pub(crate) fn can_extend_budget(&self) -> bool {
        self.action_target().can_extend_budget()
    }

    /// Whether `b` raises the session's provider-call pool: the session's
    /// chat orchestrates its graphs and no spent budget is selected.
    pub(crate) fn can_extend_pool(&self) -> bool {
        self.action_target()
            .can_extend_pool(self.orchestrator_calls.is_some())
    }

    /// See [`GraphActionTarget::is_focused_review`].
    pub(crate) fn is_focused_review(&self) -> bool {
        self.action_target().is_focused_review()
    }

    /// See [`GraphActionTarget::can_resume`].
    pub(crate) fn can_resume(&self) -> bool {
        self.action_target().can_resume()
    }

    /// See [`GraphActionTarget::can_cancel`].
    pub(crate) fn can_cancel(&self) -> bool {
        self.action_target().can_cancel()
    }

    /// See [`GraphActionTarget::can_withdraw`].
    pub(crate) fn can_withdraw(&self) -> bool {
        self.action_target().can_withdraw()
    }

    /// See [`GraphActionTarget::withdrawal_preview`].
    pub(crate) fn withdrawal_preview(&self) -> Option<WithdrawalPreview> {
        self.action_target().withdrawal_preview()
    }

    /// See [`GraphActionTarget::can_cancel_node`].
    pub(crate) fn can_cancel_node(&self) -> bool {
        self.action_target().can_cancel_node()
    }

    /// Whether `d` discards the selected node's worktree: the node owns a
    /// worktree the session keeps, which only this terminal inspector
    /// discards, and has stopped, or the session has ended, so nothing runs
    /// there again.
    pub(crate) fn can_discard_worktree(&self) -> bool {
        self.action_target()
            .discardable_worktree()
            .zip(self.kept_worktree.as_ref())
            .is_some_and(|(owned, kept)| *owned == kept.id)
    }

    /// See [`GraphActionTarget::is_running_utility`].
    pub(crate) fn is_running_utility(&self) -> bool {
        self.action_target().is_running_utility()
    }

    /// See [`GraphActionTarget::can_continue`].
    pub(crate) fn can_continue(&self) -> bool {
        self.action_target().can_continue()
    }

    /// See [`GraphActionTarget::can_retry`].
    pub(crate) fn can_retry(&self) -> bool {
        self.action_target().can_retry()
    }

    /// See [`GraphActionTarget::can_accept`].
    pub(crate) fn can_accept(&self) -> bool {
        self.action_target().can_accept()
    }
}

/// The graph, node, and output an inspector action applies to, with the
/// rules for which actions apply. The terminal inspector and the session
/// API share these rules, so both offer the same actions.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GraphActionTarget<'a> {
    /// The selected graph, or `None` while a proposal is selected.
    pub(crate) graph: Option<&'a ExecutionGraph>,
    /// Position of the selected node in declaration order.
    pub(crate) node: usize,
    /// The selected output of the selected node.
    pub(crate) output: Option<&'a GraphViewOutput>,
    /// Live progress of the selected graph.
    pub(crate) progress: Option<&'a ExecutionGraphProgress>,
    /// Whether the session merged or was canceled, so none of its nodes
    /// runs again.
    pub(crate) session_ended: bool,
}

impl<'a> GraphActionTarget<'a> {
    /// The selected node's live progress.
    pub(crate) fn node_progress(&self) -> Option<&'a GraphNodeProgress> {
        self.progress?.nodes.get(self.node)
    }

    /// The spent budget an extension adds calls to: the selected node's, or
    /// else the first one a pending node waits for.
    pub(crate) fn exhausted_budget(&self) -> Option<&'a str> {
        self.node_progress()
            .and_then(Self::node_exhausted_budget)
            .or_else(|| {
                self.progress?
                    .nodes
                    .iter()
                    .find_map(Self::node_exhausted_budget)
            })
    }

    /// This target with the first node that waits for the spent
    /// `budget_id` selected, so [`Self::exhausted_budget`] names exactly
    /// that budget, or `None` when no node waits for it.
    pub(crate) fn with_exhausted_budget(self, budget_id: &str) -> Option<Self> {
        let node = self
            .progress?
            .nodes
            .iter()
            .position(|node| Self::node_exhausted_budget(node) == Some(budget_id))?;

        Some(Self { node, ..self })
    }

    /// Whether the user can add provider calls: a pending node waits for a
    /// spent budget of a graph that can still run.
    pub(crate) fn can_extend_budget(&self) -> bool {
        !self.is_focused_review() && self.can_cancel() && self.exhausted_budget().is_some()
    }

    /// Whether the user can raise the session's provider-call pool: its
    /// chat orchestrates its graphs, which `is_orchestrating` says, and no
    /// spent budget is selected, since `b` then extends that budget.
    pub(crate) fn can_extend_pool(&self, is_orchestrating: bool) -> bool {
        is_orchestrating && !self.can_extend_budget()
    }

    /// Focused reviews have a host coordinator and must start a new generation.
    pub(crate) fn is_focused_review(&self) -> bool {
        self.graph.is_some_and(is_focused_review_graph)
    }

    pub(crate) fn can_resume(&self) -> bool {
        !self.is_focused_review()
            && self
                .progress
                .is_some_and(|progress| matches!(progress.status, ExecutionGraphStatus::Paused))
    }

    pub(crate) fn can_cancel(&self) -> bool {
        self.progress.is_some_and(|progress| {
            !matches!(
                progress.status,
                ExecutionGraphStatus::Cancelled | ExecutionGraphStatus::Completed
            )
        })
    }

    /// Whether the selected node can be withdrawn: it never started, and its
    /// graph can still run. Storage refuses it when a dependent started.
    pub(crate) fn can_withdraw(&self) -> bool {
        !self.is_focused_review()
            && self.can_cancel()
            && self.node_progress().is_some_and(|node| {
                node.status == GraphNodeStatus::Pending && node.executions.is_empty()
            })
    }

    /// What withdrawing the selected node would take that is not withdrawn
    /// yet, and whether the graph would then have nothing left to run.
    pub(crate) fn withdrawal_preview(&self) -> Option<WithdrawalPreview> {
        let node = self.graph?.nodes.get(self.node)?;
        let progress = self.progress?;
        let is_withdrawn = |node_id: &str| {
            progress
                .nodes
                .iter()
                .any(|state| state.node_id == node_id && state.status == GraphNodeStatus::Withdrawn)
        };
        let steps = self
            .graph?
            .withdrawal_closure(&node.id)
            .into_iter()
            .filter(|step| !is_withdrawn(&step.node_id))
            .collect::<Vec<_>>();
        let completes = progress.nodes.iter().all(|state| {
            matches!(
                state.status,
                GraphNodeStatus::Succeeded | GraphNodeStatus::Withdrawn
            ) || steps.iter().any(|step| step.node_id == state.node_id)
        });
        let (children, others): (Vec<_>, Vec<_>) = steps.into_iter().skip(1).partition(|step| {
            step.link
                .as_ref()
                .is_some_and(|link| link.is_child && link.via == node.id)
        });
        let ids = |steps: Vec<ag_session::GraphWithdrawalStep>| {
            steps.into_iter().map(|step| step.node_id).collect()
        };

        Some(WithdrawalPreview {
            children: ids(children),
            completes,
            node_id: node.id.clone(),
            others: ids(others),
        })
    }

    /// The worktree the selected node owns: it is a standalone node of a
    /// graph its user drives.
    pub(crate) fn owned_worktree(&self) -> Option<&'a TaskWorktreeId> {
        let node = self.graph?.nodes.get(self.node)?;
        let EnvId::TaskWorktree(worktree) = &node.env_id else {
            return None;
        };

        (!self.is_focused_review() && node.parent_id.is_none()).then_some(worktree)
    }

    /// The worktree `d` may discard: the one the selected node owns once it
    /// has stopped, or at all once the session has ended.
    pub(crate) fn discardable_worktree(&self) -> Option<&'a TaskWorktreeId> {
        self.parked_worktree()
            .or_else(|| self.owned_worktree().filter(|_| self.session_ended))
    }

    /// The worktree the selected node owns once it has stopped: it is a
    /// standalone node that ran and succeeded, failed, or was canceled.
    pub(crate) fn parked_worktree(&self) -> Option<&'a TaskWorktreeId> {
        let worktree = self.owned_worktree()?;
        let parked = self.node_progress().is_some_and(|progress| {
            matches!(
                progress.status,
                GraphNodeStatus::Succeeded
                    | GraphNodeStatus::Failed
                    | GraphNodeStatus::Uncommitted
                    | GraphNodeStatus::Cancelled
            ) && !progress.executions.is_empty()
        });

        parked.then_some(worktree)
    }

    /// Whether the selected node owns a worktree of its own, whose
    /// uncommitted changes go with it when canceling it removes it.
    pub(crate) fn owns_worktree(&self) -> bool {
        self.graph
            .and_then(|graph| graph.nodes.get(self.node))
            .is_some_and(|node| {
                node.parent_id.is_none() && matches!(node.env_id, EnvId::TaskWorktree(_))
            })
    }

    /// Whether the selected node's queued or running task-conversation
    /// execution can be canceled while the rest of its graph keeps running.
    pub(crate) fn can_cancel_node(&self) -> bool {
        self.can_cancel_running_node()
            && matches!(
                self.node_progress().and_then(|node| node.executions.last()),
                Some(GraphExecutionRef::TaskAttempt { .. })
            )
    }

    /// Whether the selected node runs as a fresh utility, which stops only
    /// with its graph.
    pub(crate) fn is_running_utility(&self) -> bool {
        self.can_cancel_running_node()
            && matches!(
                self.node_progress().and_then(|node| node.executions.last()),
                Some(GraphExecutionRef::UtilityRun { .. })
            )
    }

    /// Whether the selected node accepts reply or revision guidance here. A
    /// node awaiting answers asked in session chat; the chat reply answers it.
    pub(crate) fn can_continue(&self) -> bool {
        let Some(graph) = self.graph else {
            return false;
        };
        let Some(node) = graph.nodes.get(self.node) else {
            return false;
        };
        let Some(progress) = self.progress else {
            return false;
        };
        let Some(current) = self.node_progress() else {
            return false;
        };

        !self.is_focused_review()
            && progress.status != ExecutionGraphStatus::Cancelled
            && matches!(
                current.status,
                GraphNodeStatus::Succeeded
                    | GraphNodeStatus::Failed
                    | GraphNodeStatus::Uncommitted
                    | GraphNodeStatus::Cancelled
            )
            && !current.executions.is_empty()
            && takes_revision_guidance(&graph.nodes, progress, &node.id)
    }

    pub(crate) fn can_retry(&self) -> bool {
        !self.is_focused_review()
            && self
                .progress
                .is_some_and(|progress| progress.status != ExecutionGraphStatus::Cancelled)
            && self.node_progress().is_some_and(|node| {
                matches!(
                    node.status,
                    GraphNodeStatus::Failed
                        | GraphNodeStatus::Uncommitted
                        | GraphNodeStatus::Cancelled
                ) && !node.executions.is_empty()
            })
    }

    pub(crate) fn can_accept(&self) -> bool {
        self.progress
            .is_some_and(|progress| progress.status != ExecutionGraphStatus::Cancelled)
            && self
                .node_progress()
                .is_some_and(|node| node.status == GraphNodeStatus::Succeeded)
            && self
                .output
                .is_some_and(|output| output.result.state == GraphResultState::Validated)
    }

    /// Whether the selected node is queued or running in a graph that can
    /// still run and that its user drives.
    fn can_cancel_running_node(&self) -> bool {
        !self.is_focused_review()
            && self.can_cancel()
            && self.node_progress().is_some_and(|node| {
                matches!(
                    node.status,
                    GraphNodeStatus::Queued | GraphNodeStatus::Running
                )
            })
    }

    fn node_exhausted_budget(node: &GraphNodeProgress) -> Option<&str> {
        node.blocked.iter().find_map(|reason| match reason {
            GraphBlockedReason::BudgetExhausted(id) => Some(id.as_str()),
            _ => None,
        })
    }
}

/// Display conversion never changes the stored body or acceptance reference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GraphViewOutput {
    pub(crate) body: String,
    pub(crate) result: GraphResult,
    display: Option<String>,
}

impl GraphViewOutput {
    pub(crate) fn new(result: GraphResult, body: String) -> Self {
        let schema = result.reference.schema;
        let display = if matches!(
            schema,
            ProtocolRequestProfile::SessionTurn | ProtocolRequestProfile::UtilityPrompt
        ) {
            parse_protocol_response_strict(&body, schema)
                .ok()
                .map(|response| response.to_display_text())
        } else {
            serde_json::from_str::<serde_json::Value>(&body)
                .and_then(|value| serde_json::to_string_pretty(&value))
                .ok()
                .map(|json| format!("```json\n{json}\n```"))
        };

        Self {
            body,
            result,
            display,
        }
    }

    pub(crate) fn display(&self) -> &str {
        self.display.as_deref().unwrap_or(&self.body)
    }
}

/// Status shown for a graph whose progress the host cannot read.
pub(crate) const UNAVAILABLE_STATUS_LABEL: &str = "Unavailable";

/// Hint shown while the latest proposal waits for the user's decision.
pub(crate) const PROPOSAL_REPLY_HINT: &str = "reply in chat to approve, revise, or cancel";

/// Hint shown while the selected node waits for answers to its questions.
pub(crate) const QUESTION_REPLY_HINT: &str = "reply in chat to answer";

/// Note shown for a focused review graph, which only the review workflow
/// drives.
pub(crate) const FOCUSED_REVIEW_NOTE: &str = "Focused review: use Regenerate review in session \
                                              view for a new generation with checkpoints. Generic \
                                              retry/resume/reply is unavailable.";

/// Why `node` cannot dispatch, each reason as the inspector says it.
pub(crate) fn blocked_reason_labels(node: &GraphNodeProgress) -> Vec<String> {
    node.blocked
        .iter()
        .map(|reason| blocked_reason_label(&node.node_id, reason))
        .collect()
}

/// Why node `node_id` cannot dispatch, as the inspector says it.
fn blocked_reason_label(node_id: &str, reason: &GraphBlockedReason) -> String {
    match reason {
        GraphBlockedReason::Withdrawn(withdrawal) if withdrawal.requested_node_id == node_id => {
            format!("Withdrawn by {}", withdrawal.actor)
        }
        GraphBlockedReason::Withdrawn(withdrawal) => format!(
            "Withdrawn by {} along with {}",
            withdrawal.actor, withdrawal.requested_node_id
        ),
        GraphBlockedReason::Dependency { gate, node_id } => {
            format!("{node_id}: {}", gate_label(gate))
        }
        GraphBlockedReason::EnvironmentBusy => "Workspace is busy".into(),
        GraphBlockedReason::AwaitingDispatch => "Waiting for worker capacity or workspace".into(),
        GraphBlockedReason::BudgetExhausted(name) => {
            format!("Provider-call budget exhausted: {name}")
        }
        GraphBlockedReason::ResumeRequired => "Paused; resume required".into(),
        GraphBlockedReason::WriterCapacity { limit, running } => {
            format!("Waiting for build capacity ({running} of {limit} writers running)")
        }
        GraphBlockedReason::WorktreeLimit { limit, used } => {
            format!("Waiting for a worktree ({used} of {limit} in use)")
        }
        GraphBlockedReason::AwaitingParentWorktree => "Waiting for its parent's worktree".into(),
        GraphBlockedReason::WorktreeConflict(message) => message.clone(),
        GraphBlockedReason::DiskSpace {
            free,
            needed,
            unmeasured,
        } => format!(
            "Waiting for disk space ({} free, {} needed{})",
            format_gib(*free),
            format_gib(*needed),
            unmeasured_note(*unmeasured)
        ),
    }
}

/// How a disk wait counts `unmeasured` worktrees not measured yet, such as
/// `, counting 3 worktrees not measured yet`, or nothing for none.
pub(crate) fn unmeasured_note(unmeasured: usize) -> String {
    match unmeasured {
        0 => String::new(),
        1 => ", counting 1 worktree not measured yet".to_string(),
        count => format!(", counting {count} worktrees not measured yet"),
    }
}

/// Tells the user which nodes withdrawing `node_id` took out of `graph`, as
/// `progress` reports them: the node itself, then its children, then every
/// other node that went with it, each named by `name`.
pub(crate) fn withdrawal_notice(
    graph: Option<&ExecutionGraph>,
    progress: Option<&ExecutionGraphProgress>,
    node_id: &str,
    name: fn(&str) -> String,
) -> String {
    let (children, others): (Vec<_>, Vec<_>) = progress
        .into_iter()
        .flat_map(|progress| &progress.nodes)
        .filter(|node| {
            node.node_id != node_id
                && node.blocked.iter().any(|reason| {
                    matches!(
                        reason,
                        GraphBlockedReason::Withdrawn(withdrawal)
                            if withdrawal.requested_node_id == node_id
                    )
                })
        })
        .map(|node| node.node_id.as_str())
        .partition(|id| {
            graph.is_some_and(|graph| {
                graph
                    .nodes
                    .iter()
                    .any(|node| node.id == *id && node.parent_id.as_deref() == Some(node_id))
            })
        });
    let node = name(node_id);
    if children.is_empty() && others.is_empty() {
        return format!("Withdrew {node}; it will not run.");
    }
    let names = |ids: Vec<&str>| ids.into_iter().map(name).collect::<Vec<_>>();

    format!(
        "{}.",
        withdrawal_summary("Withdrew", &node, &names(children), &names(others))
    )
}

/// Names `node_id` as it is, for a status line.
pub(crate) fn plain_node_name(node_id: &str) -> String {
    node_id.to_string()
}

/// Names `node_id` in a code span, for a transcript notice.
pub(crate) fn code_node_name(node_id: &str) -> String {
    format!("`{}`", node_id.replace('`', "'"))
}

/// `verb` and `node_id`, then the `children` and the `others` a withdrawal
/// takes with it, each group only when it has nodes.
fn withdrawal_summary(verb: &str, node_id: &str, children: &[String], others: &[String]) -> String {
    let mut parts = vec![format!("{verb} {node_id}")];
    if !children.is_empty() {
        parts.push(format!("its children {}", children.join(", ")));
    }
    if !others.is_empty() {
        parts.push(format!(
            "the nodes that could no longer run: {}",
            others.join(", ")
        ));
    }

    parts.join("; ")
}

/// What withdrawing the selected node would take, as its confirmation
/// lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WithdrawalPreview {
    /// Children of the node, which go with it.
    pub(crate) children: Vec<String>,
    /// Whether nothing would be left to run, so the graph completes.
    pub(crate) completes: bool,
    /// The node to withdraw.
    pub(crate) node_id: String,
    /// Other nodes that could no longer run.
    pub(crate) others: Vec<String>,
}

impl WithdrawalPreview {
    /// Every other node the withdrawal takes: the children, then the nodes
    /// that could no longer run.
    pub(crate) fn taken(&self) -> Vec<String> {
        self.children.iter().chain(&self.others).cloned().collect()
    }

    /// Whether the withdrawal asks first: it takes more than the node, or
    /// leaves the graph nothing to run.
    pub(crate) fn needs_confirmation(&self) -> bool {
        self.completes || !self.children.is_empty() || !self.others.is_empty()
    }

    /// The confirmation's question, grouped as the notice groups the nodes.
    pub(crate) fn prompt(&self) -> String {
        let mut prompt = format!(
            "{}.",
            withdrawal_summary("Withdraw", &self.node_id, &self.children, &self.others)
        );
        if self.completes {
            prompt.push_str(" Nothing else is left to run, so the graph then completes.");
        }
        prompt.push_str(" Enter withdraws for good; Esc keeps them.");

        prompt
    }
}

/// Whether `graph` is a focused review, which a host coordinator drives,
/// rather than work the session's user asked a graph to do.
pub(crate) fn is_focused_review_graph(graph: &ExecutionGraph) -> bool {
    graph.nodes.iter().any(|node| {
        node.execution.response_profile == ProtocolRequestProfile::FocusedReview
            && node.execution.workspace_access == GraphWorkspaceAccess::BackgroundRead
    })
}

/// Lists validated outputs whose acceptance a pending dependent waits for,
/// with their succeeded producer, in producer declaration order. Running and
/// blocked graphs list them, and so do paused graphs, whose outputs still
/// wait on the user while dispatch waits for a resume.
pub(crate) fn outputs_awaiting_acceptance(
    progress: &ExecutionGraphProgress,
) -> Vec<(&GraphNodeProgress, &GraphResult)> {
    if !matches!(
        progress.status,
        ExecutionGraphStatus::Running
            | ExecutionGraphStatus::Blocked
            | ExecutionGraphStatus::Paused
    ) {
        return Vec::new();
    }
    let awaited_gates = progress
        .nodes
        .iter()
        .flat_map(|dependent| &dependent.blocked)
        .filter_map(|reason| match reason {
            GraphBlockedReason::Dependency {
                gate: GraphCompletionGate::ResultAccepted { output_name },
                node_id,
            } => Some((node_id.as_str(), output_name.as_str())),
            _ => None,
        })
        .collect::<BTreeSet<_>>();

    progress
        .nodes
        .iter()
        .filter(|producer| producer.status == GraphNodeStatus::Succeeded)
        .flat_map(|producer| {
            producer
                .results
                .iter()
                .filter(|result| {
                    result.state == GraphResultState::Validated
                        && awaited_gates.contains(&(
                            producer.node_id.as_str(),
                            result.reference.output_name.as_str(),
                        ))
                })
                .map(move |result| (producer, result))
        })
        .collect()
}

/// Whether a chat reply can reach the outputs awaiting acceptance of the
/// graph at `position` among the session's `graphs`, in creation order,
/// whose progress is `progress`. It can, except in a paused graph other than
/// the newest working one, which must be resumed first, so a reply never
/// resumes an older graph the user did not mean. Focused reviews are not
/// working graphs.
pub(crate) fn outputs_take_replies(
    graphs: &[ExecutionGraph],
    position: usize,
    progress: &ExecutionGraphProgress,
) -> bool {
    progress.status != ExecutionGraphStatus::Paused
        || graphs
            .iter()
            .rposition(|graph| !is_focused_review_graph(graph))
            .is_none_or(|newest| newest == position)
}

/// Outputs of `progress` awaiting acceptance that no reply can reach until
/// the graph is resumed: all of them unless `outputs_reachable`.
pub(crate) fn outputs_needing_resume(
    progress: &ExecutionGraphProgress,
    outputs_reachable: bool,
) -> usize {
    if outputs_reachable || progress.status == ExecutionGraphStatus::Cancelled {
        return 0;
    }

    outputs_awaiting_acceptance(progress).len()
}

/// Counts what in `graph` a chat reply can reach now: task-conversation
/// nodes waiting for answers, and outputs a dependent waits to see accepted
/// when `outputs_reachable`. A canceled graph waits for nothing.
pub(crate) fn waiting_replies(
    graph: &ExecutionGraph,
    progress: &ExecutionGraphProgress,
    outputs_reachable: bool,
) -> usize {
    if progress.status == ExecutionGraphStatus::Cancelled {
        return 0;
    }
    let outputs = if outputs_reachable {
        outputs_awaiting_acceptance(progress).len()
    } else {
        0
    };
    let questions = graph
        .nodes
        .iter()
        .zip(&progress.nodes)
        .filter(|(node, state)| {
            state.status == GraphNodeStatus::AwaitingAnswers
                && matches!(
                    node.execution.context,
                    GraphContext::TaskConversation { .. }
                )
        })
        .count();

    outputs + questions
}

/// Whether reply guidance can still revise a node's output: the node runs in
/// a task conversation, and no output of it was accepted or reached a started
/// dependent, which storage treats as final.
pub(crate) fn takes_revision_guidance(
    nodes: &[GraphNode],
    progress: &ExecutionGraphProgress,
    node_id: &str,
) -> bool {
    let state = |id: &str| progress.nodes.iter().find(|state| state.node_id == id);
    let is_task_conversation = nodes.iter().any(|node| {
        node.id == node_id
            && matches!(
                node.execution.context,
                GraphContext::TaskConversation { .. }
            )
    });
    let is_accepted = state(node_id).is_some_and(|producer| {
        producer
            .results
            .iter()
            .any(|result| result.state == GraphResultState::Accepted)
    });
    let is_consumed = nodes.iter().any(|dependent| {
        dependent
            .dependencies
            .iter()
            .any(|dependency| dependency.node_id == node_id)
            && state(&dependent.id).is_some_and(|started| !started.executions.is_empty())
    });

    is_task_conversation && !is_accepted && !is_consumed
}

/// Reasoning effort `node` runs with: task conversations follow the session's
/// `session_level`, while fresh utility nodes use the utility runner's fixed
/// level.
pub(crate) fn node_reasoning_level(
    node: &GraphNode,
    session_level: ReasoningLevel,
) -> ReasoningLevel {
    match node.execution.context {
        GraphContext::Fresh => GraphUtilityRunner::REASONING_LEVEL,
        GraphContext::TaskConversation { .. } => session_level,
    }
}

/// Whether the last frame drew a whole listing, which the renderer records
/// through a shared reference; views compare equal whatever it holds.
#[derive(Clone, Debug, Default)]
pub(crate) struct ListingShown(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl ListingShown {
    /// Whether the last frame drew the whole listing.
    pub(crate) fn get(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Records whether this frame drew the whole listing.
    pub(crate) fn set(&self, shown: bool) {
        self.0.store(shown, std::sync::atomic::Ordering::SeqCst);
    }
}

impl PartialEq for ListingShown {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for ListingShown {}

/// Explicit text entry separate from ordinary session chat.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GraphEditor {
    pub(crate) input: InputState,
    pub(crate) kind: GraphEditKind,
    /// A rejected draft must explicitly reconcile its original bindings before
    /// resubmission.
    pub(crate) needs_reconciliation: bool,
}

/// The ready worktree the selected node owns.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct KeptWorktree {
    /// Whether its branch holds commits since its base commit, or its
    /// checkout is on another commit, so discarding it asks first.
    pub(crate) holds_commits: bool,
    /// Whether its folder holds uncommitted changes, so discarding it asks
    /// first.
    pub(crate) holds_uncommitted: bool,
    /// The worktree.
    pub(crate) id: TaskWorktreeId,
    /// Whether its session merged or was canceled, so `d` discards it
    /// whatever its nodes were doing.
    pub(crate) session_ended: bool,
}

/// What a confirmation to cancel a node that owns its standalone worktree
/// says the cancel drops, as the inspector and the chat's cancel ask it.
pub(crate) const OWNED_WORKTREE_CANCEL_DROPS: &str =
    "Its worktree goes with the changes it has not committed, unless it holds commits";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GraphEditKind {
    Cancel,
    /// Typed confirmation that cancels the selected running node.
    CancelNode,
    /// Typed confirmation that discards the selected node's worktree with
    /// the commits on its branch.
    DiscardWorktree,
    /// Number of provider calls to add to the exhausted budget.
    ExtendBudget,
    /// Typed confirmation that frees the listed ignored worktree
    /// directories.
    ReclaimSpace,
    /// Number of provider calls to add to the session's pool, which the
    /// session's chat allots from.
    ExtendPool,
    Reply,
    /// Confirmation of a withdrawal that takes more than the selected node
    /// or leaves the graph nothing to run.
    Withdraw,
}

#[cfg(test)]
#[path = "execution_graph_test.rs"]
pub(crate) mod tests;
