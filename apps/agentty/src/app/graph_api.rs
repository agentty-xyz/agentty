//! Session API reads of graph proposals and execution graphs, built from the
//! snapshot the terminal inspector loads and with the wording and action
//! rules of the terminal's graph sidebar and inspector, and the session API's
//! snapshot-bound graph actions, which admit the terminal's own mutations.

use std::collections::{BTreeMap, BTreeSet};

use ag_protocol::{GraphProposalOutcome, GraphProposalResponse};
use ag_session::{
    ExecutionGraph, ExecutionGraphProgress, GraphNodeContinuation, GraphNodeStatus,
    GraphProposalState, GraphProposalVersionOutcome, NodePullRequest, NodePullRequestLine,
    NodePullRequestState, NodeStackPlace, SessionError, SessionGraph, SessionGraphAction,
    SessionGraphActionKind, SessionGraphActionRequest, SessionGraphCalls, SessionGraphEntry,
    SessionGraphNode, SessionGraphOutput, SessionGraphProposal, SessionGraphProposalPhase,
    SessionGraphRequirement, SessionGraphResources, SessionGraphSummary, SessionGraphs,
    SessionGraphsRequest, TASK_WORKTREE_LIMIT,
};

use crate::app::command_gateway::SessionMutation;
use crate::app::graph_view::{
    ACTION_UNAVAILABLE, GRAPH_CHANGED, GraphNodeChoice, GraphSelection, GraphSnapshot,
    GraphViewAction, graph_snapshot_token,
};
use crate::app::{App, SessionManager};
use crate::domain::agent::ReasoningLevel;
use crate::domain::session::Session;
use crate::presentation::execution_graph::{
    FOCUSED_REVIEW_NOTE, GraphActionTarget, GraphViewOutput, PROPOSAL_REPLY_HINT,
    QUESTION_REPLY_HINT, UNAVAILABLE_STATUS_LABEL, blocked_reason_labels, is_focused_review_graph,
    node_reasoning_level, outputs_awaiting_acceptance, outputs_take_replies,
};
use crate::presentation::graph_chat::{
    NodeStatus, edge_label, gate_label, graph_status_label, graph_summary, is_dependency_satisfied,
    proposal_preview, proposal_standing,
};

/// Error for a graph read naming a graph of another session.
const FOREIGN_GRAPH: &str = "Graph does not belong to this session";

/// What [`App::orchestrator_state`] reads of a session's orchestrator: the
/// provider calls it allotted and its pool while it is on, and whether it is
/// on, or `None` when the session never orchestrated.
type OrchestratorState = (Option<(u64, u64)>, Option<bool>);

impl App {
    /// Summarizes the proposal [`Self::summarized_proposal`] selects and,
    /// once it is approved, its graph's live progress, as the terminal's
    /// sidebar does.
    ///
    /// The summary only accompanies a session snapshot, so a failed read
    /// never fails the snapshot: an unreadable proposal leaves no summary,
    /// and unreadable progress leaves the proposal's summary with its status
    /// unavailable, as the sidebar keeps the chat and says so.
    ///
    /// It also counts the open pull requests of the session's nodes, which an
    /// unreadable record set leaves at zero.
    pub(super) async fn api_graph_summary(&self, session_id: &str) -> Option<SessionGraphSummary> {
        let proposal = match self.summarized_proposal(session_id).await {
            Ok(proposal) => proposal?,
            Err(error) => {
                tracing::warn!(session_id, %error, "Graph proposal summary unavailable");

                return None;
            }
        };
        let progress = match &proposal.version.approval {
            Some(approval) => {
                self.services
                    .execution_graph_progress(&approval.graph_id)
                    .await
            }
            None => Ok(None),
        };

        let mut summary = match progress {
            Ok(progress) => {
                let outputs_reachable = match (&proposal.version.approval, &progress) {
                    (Some(approval), Some(progress)) => {
                        self.graph_outputs_take_replies(session_id, &approval.graph_id, progress)
                            .await
                    }
                    _ => true,
                };

                graph_summary(&proposal, progress.as_ref(), outputs_reachable)
            }
            Err(error) => {
                tracing::warn!(session_id, %error, "Graph progress summary unavailable");

                SessionGraphSummary {
                    label: UNAVAILABLE_STATUS_LABEL.to_string(),
                    ..graph_summary(&proposal, None, true)
                }
            }
        };
        summary.open_node_pull_requests = self
            .session_node_pull_requests(session_id)
            .await
            .iter()
            .filter(|record| record.state == NodePullRequestState::Open)
            .count();

        Some(summary)
    }

    /// Whether a chat reply can reach the outputs of `graph_id` awaiting
    /// acceptance in `progress`, as `outputs_take_replies` decides among the
    /// session's graphs. An unreadable graph list leaves them reachable, as
    /// before several graphs existed.
    async fn graph_outputs_take_replies(
        &self,
        session_id: &str,
        graph_id: &str,
        progress: &ag_session::ExecutionGraphProgress,
    ) -> bool {
        let graphs = match self.services.db().graphs().list_graphs(session_id).await {
            Ok(graphs) => graphs,
            Err(error) => {
                tracing::warn!(session_id, %error, "Graph list unavailable for the summary");

                return true;
            }
        };

        graphs
            .iter()
            .position(|graph| graph.id == graph_id)
            .is_none_or(|position| outputs_take_replies(&graphs, position, progress))
    }

    /// The proposal the session snapshot's graph summary shows, and whose
    /// graph a session API reply may answer outputs of: the latest one while
    /// it is pending or approved, and otherwise, once it was canceled, the
    /// newest approved one, so a canceled later proposal never hides the
    /// graph that still waits.
    ///
    /// # Errors
    /// Returns a displayable error when a proposal read fails.
    pub(crate) async fn summarized_proposal(
        &self,
        session_id: &str,
    ) -> Result<Option<GraphProposalState>, String> {
        let proposals = self.services.db().graph_proposals();
        let latest = proposals
            .latest(session_id)
            .await
            .map_err(|error| error.to_string())?;
        if latest
            .as_ref()
            .is_none_or(|state| !state.version.is_cancelled || state.version.approval.is_some())
        {
            return Ok(latest);
        }

        Ok(proposals
            .list(session_id)
            .await
            .map_err(|error| error.to_string())?
            .into_iter()
            .rev()
            .find(|state| state.version.approval.is_some()))
    }

    /// Reads a session's graphs through the terminal inspector's snapshot
    /// load. A named graph must belong to the session; without one, the
    /// latest proposal's approved graph is selected, or else the first.
    pub(super) async fn api_session_graphs(
        &self,
        request: SessionGraphsRequest,
    ) -> Result<SessionGraphs, SessionError> {
        let node = request
            .node_id
            .as_deref()
            .map_or(GraphNodeChoice::Index(0), GraphNodeChoice::Id);
        let snapshot = self
            .load_graph_snapshot(
                request.session_id.as_str(),
                GraphSelection {
                    follows_approval: request.graph_id.is_none(),
                    graph_id: request.graph_id.as_deref(),
                    keeps_proposal: false,
                    node,
                },
            )
            .await
            .map_err(SessionError::Operation)?;
        if let Some(graph_id) = &request.graph_id
            && !snapshot.graphs.iter().any(|graph| graph.id == *graph_id)
        {
            return Err(SessionError::Operation(FOREIGN_GRAPH.to_string()));
        }
        let reasoning_level = self
            .sessions
            .session_for_id(&request.session_id)
            .map_or_default(Session::effective_reasoning_level);
        let orchestrator =
            Self::orchestrator_state(self.services.db(), request.session_id.as_str()).await;
        let records = self
            .session_node_pull_requests(request.session_id.as_str())
            .await;
        let mut lines = Vec::new();
        for graph in &snapshot.graphs {
            lines.push(self.node_pull_request_lines(graph, &records).await);
        }
        let pull_requests = lines
            .get(snapshot.selected_graph)
            .into_iter()
            .flatten()
            .map(|(record, line)| (record.node_id.as_str(), line))
            .collect::<BTreeMap<_, _>>();
        let graph = snapshot.graphs.get(snapshot.selected_graph).map(|graph| {
            api_graph(
                graph,
                &snapshot,
                &pull_requests,
                reasoning_level,
                orchestrator,
            )
        });
        let open_pull_requests = open_pull_requests(&records, &lines);
        let resources = self
            .api_graph_resources(request.session_id.as_str(), orchestrator)
            .await;

        Ok(SessionGraphs {
            graph,
            graphs: snapshot
                .graphs
                .iter()
                .map(|graph| SessionGraphEntry {
                    id: graph.id.clone(),
                    is_focused_review: is_focused_review_graph(graph),
                    label: snapshot.labels.get(&graph.id).cloned(),
                    revision: graph.revision,
                })
                .collect(),
            open_pull_requests,
            proposal: snapshot.proposal.map(api_graph_proposal),
            resources,
        })
    }

    /// What the session's graphs spend and may do, as the terminal inspector's
    /// header shows it. A figure that cannot be read shows nothing, since the
    /// header only informs.
    async fn api_graph_resources(
        &self,
        session_id: &str,
        (calls, is_orchestrating): OrchestratorState,
    ) -> SessionGraphResources {
        let usage = SessionManager::task_worktree_usage(&self.services, session_id).await;
        let decision = self
            .services
            .db()
            .node_pull_requests()
            .load_session_node_publish(session_id)
            .await
            .ok()
            .flatten();

        SessionGraphResources {
            calls: calls.map(|(allotted, limit)| SessionGraphCalls { allotted, limit }),
            is_orchestrated: is_orchestrating == Some(true),
            is_publishing_allowed: decision
                .is_some_and(|decision| decision.is_enabled && decision.identity.is_some()),
            worktrees_limit: TASK_WORKTREE_LIMIT,
            worktrees_used: usage.used(),
        }
    }

    /// Builds the mutation a session API graph action admits: the one the
    /// terminal inspector admits for the same action with the same node and
    /// output selected. The graph must belong to the session and still match
    /// the snapshot the action was chosen from, and the action must be one
    /// that snapshot offers.
    pub(super) async fn api_graph_action_mutation(
        &self,
        request: SessionGraphActionRequest,
    ) -> Result<SessionMutation, String> {
        let SessionGraphActionRequest {
            action,
            graph_id,
            session_id,
            snapshot: token,
        } = request;
        // The node, output, and spent budget the action names, if any.
        let (node_id, output_id, budget_id, action) = match action {
            SessionGraphAction::Accept { node_id, output_id } => (
                Some(node_id),
                Some(output_id),
                None,
                Ok(GraphViewAction::Accept),
            ),
            SessionGraphAction::Cancel => (None, None, None, Ok(GraphViewAction::Cancel)),
            SessionGraphAction::ExtendBudget {
                additional_calls,
                budget_id,
            } => (
                None,
                None,
                Some(budget_id),
                GraphViewAction::extend_budget(additional_calls),
            ),
            SessionGraphAction::ExtendPool { additional_calls } => (
                None,
                None,
                None,
                GraphViewAction::extend_pool(additional_calls),
            ),
            SessionGraphAction::Reply { message, node_id } => {
                (Some(node_id), None, None, GraphViewAction::reply(&message))
            }
            SessionGraphAction::Resume => (None, None, None, Ok(GraphViewAction::Resume)),
            SessionGraphAction::Retry { node_id } => (
                Some(node_id),
                None,
                None,
                Ok(GraphViewAction::Continue(GraphNodeContinuation::Retry)),
            ),
            SessionGraphAction::SetOrchestrator { is_enabled } => (
                None,
                None,
                None,
                Ok(GraphViewAction::SetOrchestrator(is_enabled)),
            ),
            SessionGraphAction::Withdraw { node_id } => {
                (Some(node_id), None, None, Ok(GraphViewAction::Withdraw))
            }
        };
        let snapshot = self
            .load_graph_snapshot(
                session_id.as_str(),
                GraphSelection {
                    follows_approval: false,
                    graph_id: Some(&graph_id),
                    keeps_proposal: false,
                    node: node_id
                        .as_deref()
                        .map_or(GraphNodeChoice::Index(0), GraphNodeChoice::Id),
                },
            )
            .await?;
        let graph = snapshot
            .graphs
            .get(snapshot.selected_graph)
            .filter(|graph| graph.id == graph_id)
            .ok_or(FOREIGN_GRAPH)?;
        let progress = snapshot.progress.as_ref();
        // The pool and the orchestrator belong to the session, which the
        // graph does not carry, so they are read as the terminal's header
        // reads them.
        let orchestrator = Self::orchestrator_state(self.services.db(), session_id.as_str()).await;
        if snapshot_token(graph, progress, orchestrator) != token {
            return Err(GRAPH_CHANGED.into());
        }
        let action = action?;
        let output = output_id
            .map(|output_id| {
                snapshot
                    .outputs
                    .iter()
                    .find(|output| output.result.reference.id == output_id)
                    .ok_or(ACTION_UNAVAILABLE)
            })
            .transpose()?;
        let target = api_target(graph, snapshot.selected_node, output, progress);
        // An unknown node selects the first one, which the action must not
        // reach instead.
        let names_target_node = node_id.is_none_or(|node_id| {
            target
                .node_progress()
                .is_some_and(|node| node.node_id == node_id)
        });
        if !names_target_node {
            return Err(ACTION_UNAVAILABLE.into());
        }
        // An extension adds calls to the budget it names, which the
        // terminal offers with a node that waits for it selected.
        let target = budget_id.map_or(Ok(target), |budget_id| {
            target
                .with_exhausted_budget(&budget_id)
                .ok_or(ACTION_UNAVAILABLE)
        })?;
        refuse_unoffered_session_action(&action, target, orchestrator)?;

        action.mutation(target)
    }
}

/// Refuses a pool extension or an orchestrator switch the terminal's header
/// would not offer, given the session's `orchestrator` state.
fn refuse_unoffered_session_action(
    action: &GraphViewAction,
    target: GraphActionTarget<'_>,
    (calls, is_orchestrating): OrchestratorState,
) -> Result<(), String> {
    let is_offered = match action {
        GraphViewAction::ExtendPool(_) => target.can_extend_pool(calls.is_some()),
        GraphViewAction::SetOrchestrator(_) => is_orchestrating.is_some(),
        _ => true,
    };

    if is_offered {
        Ok(())
    } else {
        Err(ACTION_UNAVAILABLE.into())
    }
}

/// The token of `graph`, which also covers the session's call pool limit and
/// orchestrator switch, which `orchestrator` carries.
fn snapshot_token(
    graph: &ExecutionGraph,
    progress: Option<&ExecutionGraphProgress>,
    (calls, is_orchestrating): OrchestratorState,
) -> String {
    graph_snapshot_token(
        graph,
        progress,
        (calls.map(|(_, limit)| limit), is_orchestrating),
    )
}

/// What the graph of `target` takes as a whole, given what its session's
/// orchestrator is, and the spent budget an extension adds calls to while it
/// takes one. The pool is judged at `pool_target`, the node an extension
/// that names none selects.
fn graph_actions(
    target: GraphActionTarget<'_>,
    pool_target: GraphActionTarget<'_>,
    (calls, is_orchestrating): OrchestratorState,
) -> (Vec<SessionGraphActionKind>, Option<String>) {
    let can_extend_budget = target.can_extend_budget();
    let actions = offered_actions([
        (SessionGraphActionKind::Cancel, target.can_cancel()),
        (SessionGraphActionKind::ExtendBudget, can_extend_budget),
        (
            SessionGraphActionKind::ExtendPool,
            pool_target.can_extend_pool(calls.is_some()),
        ),
        (SessionGraphActionKind::Resume, target.can_resume()),
        (
            SessionGraphActionKind::SetOrchestrator,
            is_orchestrating.is_some(),
        ),
    ]);
    let exhausted_budget = target
        .exhausted_budget()
        .filter(|_| can_extend_budget)
        .map(str::to_string);

    (actions, exhausted_budget)
}

/// What the node of `target` takes.
fn node_actions(target: GraphActionTarget<'_>) -> Vec<SessionGraphActionKind> {
    offered_actions([
        (SessionGraphActionKind::Reply, target.can_continue()),
        (SessionGraphActionKind::Retry, target.can_retry()),
        (SessionGraphActionKind::Withdraw, target.can_withdraw()),
    ])
}

/// The actions whose flag is set, in the given order.
fn offered_actions<const COUNT: usize>(
    actions: [(SessionGraphActionKind, bool); COUNT],
) -> Vec<SessionGraphActionKind> {
    actions
        .into_iter()
        .filter_map(|(action, is_offered)| is_offered.then_some(action))
        .collect()
}

/// The action target of node `node` and `output` of `graph`, as the API
/// sees it: it never discards worktrees, so the session's end does not
/// matter.
fn api_target<'a>(
    graph: &'a ExecutionGraph,
    node: usize,
    output: Option<&'a GraphViewOutput>,
    progress: Option<&'a ExecutionGraphProgress>,
) -> GraphActionTarget<'a> {
    GraphActionTarget {
        graph: Some(graph),
        node,
        output,
        progress,
        session_ended: false,
    }
}

/// The open pull requests among `records`, as the lines of the graphs they
/// belong to show them, `lines` being the records and lines of each graph in
/// creation order. A record no graph lists a node for, such as one of a node
/// the graph's current revision no longer holds, follows them in the store's
/// order and shows only the stack number the forge gave it, since its
/// graph's stacks are not read.
fn open_pull_requests(
    records: &[NodePullRequest],
    lines: &[Vec<(&NodePullRequest, NodePullRequestLine)>],
) -> Vec<NodePullRequestLine> {
    let listed = lines
        .iter()
        .flatten()
        .filter(|(_, line)| line.state == NodePullRequestState::Open)
        .map(|(_, line)| line.clone());
    let unlisted = records
        .iter()
        .filter(|record| record.state == NodePullRequestState::Open)
        .filter(|record| {
            !lines
                .iter()
                .flatten()
                .any(|(listed, _)| std::ptr::eq(*listed, *record))
        })
        .map(|record| {
            let place = record
                .stack_number
                .map_or(NodeStackPlace::Alone, NodeStackPlace::Stack);

            NodePullRequestLine::of(record, place)
        });

    listed.chain(unlisted).collect()
}

/// The selected `graph` of `snapshot` with what the inspector shows about
/// each node; task-conversation nodes run with the session's
/// `reasoning_level`, and the session's `orchestrator` decides which of its
/// actions the graph takes.
fn api_graph(
    graph: &ExecutionGraph,
    snapshot: &GraphSnapshot,
    pull_requests: &BTreeMap<&str, &NodePullRequestLine>,
    reasoning_level: ReasoningLevel,
    orchestrator: OrchestratorState,
) -> SessionGraph {
    let progress = snapshot.progress.as_ref();
    let awaited = progress.map_or_default(|progress| {
        outputs_awaiting_acceptance(progress)
            .into_iter()
            .map(|(producer, _)| producer.node_id.clone())
            .collect::<BTreeSet<_>>()
    });
    let nodes = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(index, node)| {
            let state = progress
                .and_then(|progress| progress.nodes.iter().find(|state| state.node_id == node.id));
            let awaits_approval = awaited.contains(&node.id);
            let live_status = state.map_or(GraphNodeStatus::Pending, |state| state.status);
            let status = if awaits_approval {
                NodeStatus::AwaitingApproval
            } else {
                NodeStatus::Live(live_status)
            };
            let previous = index
                .checked_sub(1)
                .map(|previous| graph.nodes[previous].id.as_str());

            let target = api_target(graph, index, None, progress);
            let actions = node_actions(target);
            // What a withdrawal takes is listed only where it is offered.
            let withdraws = if actions.contains(&SessionGraphActionKind::Withdraw) {
                target
                    .withdrawal_preview()
                    .map_or_default(|preview| preview.taken())
            } else {
                Vec::new()
            };

            SessionGraphNode {
                actions,
                awaits_approval,
                blocked: state.map_or_default(blocked_reason_labels),
                hint: (live_status == GraphNodeStatus::AwaitingAnswers)
                    .then_some(QUESTION_REPLY_HINT.to_string()),
                is_withdrawn: live_status == GraphNodeStatus::Withdrawn,
                node: node.clone(),
                progress: state.cloned(),
                pull_request: pull_requests
                    .get(node.id.as_str())
                    .map(|line| (*line).clone()),
                reasoning_level: node_reasoning_level(node, reasoning_level),
                requirements: node
                    .dependencies
                    .iter()
                    .map(|dependency| SessionGraphRequirement {
                        gate: gate_label(&dependency.gate),
                        is_satisfied: is_dependency_satisfied(progress, node, dependency),
                        label: edge_label(dependency, previous),
                        node_id: dependency.node_id.clone(),
                    })
                    .collect(),
                status_label: status.label().to_string(),
                withdraws,
            }
        })
        .collect();
    let is_focused_review = is_focused_review_graph(graph);
    // Which graph actions apply does not depend on the selected node, but
    // the spent budget does, as the terminal's inspector shows it.
    let (actions, exhausted_budget) = graph_actions(
        api_target(graph, snapshot.selected_node, None, progress),
        // A pool extension names no node, so admission selects the first.
        api_target(graph, 0, None, progress),
        orchestrator,
    );

    SessionGraph {
        actions,
        exhausted_budget,
        id: graph.id.clone(),
        is_focused_review,
        label: snapshot.labels.get(&graph.id).cloned(),
        node_id: progress
            .and_then(|progress| progress.nodes.get(snapshot.selected_node))
            .map(|node| node.node_id.clone()),
        nodes,
        note: is_focused_review.then_some(FOCUSED_REVIEW_NOTE.to_string()),
        outputs: snapshot
            .outputs
            .iter()
            .map(|output| SessionGraphOutput {
                actions: offered_actions([(
                    SessionGraphActionKind::Accept,
                    api_target(graph, snapshot.selected_node, Some(output), progress).can_accept(),
                )]),
                body: output.body.clone(),
                display: output.display().to_string(),
                result: output.result.clone(),
            })
            .collect(),
        revision: graph.revision,
        snapshot: snapshot_token(graph, progress, orchestrator),
        status: progress.map(|progress| progress.status),
        status_label: progress
            .map_or(UNAVAILABLE_STATUS_LABEL, |progress| {
                graph_status_label(progress.status)
            })
            .to_string(),
    }
}

/// The latest proposal with its preview and, while it waits for the user,
/// how to act on it.
fn api_graph_proposal(state: GraphProposalState) -> SessionGraphProposal {
    let (phase, _) = proposal_standing(&state);
    let is_pending = !matches!(
        phase,
        SessionGraphProposalPhase::Approved | SessionGraphProposalPhase::Cancelled
    );
    let questions = match &state.version.outcome {
        GraphProposalVersionOutcome::Generated {
            response:
                GraphProposalResponse {
                    outcome: GraphProposalOutcome::Clarification { questions },
                },
            ..
        } => questions.clone(),
        _ => Vec::new(),
    };

    SessionGraphProposal {
        hint: is_pending.then_some(PROPOSAL_REPLY_HINT.to_string()),
        phase,
        preview: proposal_preview(&state),
        questions,
        state,
    }
}
