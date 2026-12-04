//! Bounded snapshot of the visible chat's graph proposal and execution.

use std::fmt::{Debug, Write as _};
use std::time::{Duration, Instant};

use ag_protocol::GraphProposalOutcome;
use ag_session::{
    ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus, GraphBlockedReason,
    GraphCompletionGate, GraphContext, GraphDependency, GraphExecutionRef, GraphNode,
    GraphNodeStatus, GraphProposalChoice, GraphProposalState, GraphProposalVersionOutcome,
    QuestionItem, SessionGraphApproval, SessionGraphProposalPhase, SessionGraphSummary, SessionId,
    push_numbered_questions,
};

use super::execution_graph::{outputs_awaiting_acceptance, takes_revision_guidance};

/// Short chat report for a settled proposal version. Clarification questions
/// are listed as the record of what was asked and answered in the session
/// question panel; the graph itself is shown only in the sidebar and
/// inspector.
pub(crate) fn proposal_chat_notice(state: &GraphProposalState) -> String {
    let version = state.version.number;
    if state.version.is_cancelled {
        return format!("Graph proposal v{version} cancelled.");
    }
    match &state.version.outcome {
        GraphProposalVersionOutcome::Generating => format!("Generating graph proposal v{version}…"),
        GraphProposalVersionOutcome::Failed(error) => {
            format!("Graph proposal v{version} failed: {error}. Reply to revise or cancel it.")
        }
        GraphProposalVersionOutcome::Generated { launch, response } => match &response.outcome {
            GraphProposalOutcome::Clarification { questions } => {
                let mut text = format!("Graph proposal v{version} needs your input:");
                push_numbered_questions(&mut text, questions);

                text
            }
            GraphProposalOutcome::Proposal { .. } => launch.as_ref().map_or_else(
                || {
                    format!(
                        "Graph proposal v{version} is unresolved. Reply to revise or cancel it."
                    )
                },
                |launch| {
                    let what = proposed_nodes_summary(state, &launch.graph.nodes);

                    format!(
                        "Graph proposal v{version} ready: {what}. Reply to approve, revise, or \
                         cancel it."
                    )
                },
            ),
        },
    }
}

/// Says what a resolved version with `nodes` proposes, such as `2 nodes`,
/// ``2 nodes · new graph `research` ``, or ``1 new node for `research` ``.
/// Names are code spans, so a label cannot add Markdown to the transcript.
pub(crate) fn proposed_nodes_summary(state: &GraphProposalState, nodes: &[GraphNode]) -> String {
    let nodes = added_nodes(state, nodes).len();
    let noun = if nodes == 1 { "node" } else { "nodes" };

    match ProposalTarget::of(state) {
        ProposalTarget::Expansion { name, .. } => {
            format!("{nodes} new {noun} for {}", code_span(&name))
        }
        ProposalTarget::NewGraph(Some(label)) => {
            format!("{nodes} {noun} · new graph {}", code_span(&label))
        }
        ProposalTarget::NewGraph(None) => format!("{nodes} {noun}"),
    }
}

/// Chat message announcing that node `node_id` of the graph the user knows
/// as `graph_name` has an output waiting for approval, after the output it
/// refers to, with the same reply guidance as the sidebar.
pub(crate) fn output_approval_notice(
    graph_name: &str,
    node_id: &str,
    output: &str,
    takes_revision: bool,
) -> String {
    let action = if takes_revision {
        "reply in chat to accept or revise it"
    } else {
        "reply in chat to accept it"
    };
    let output = output.trim();
    let mut text = String::new();
    if !output.is_empty() {
        let _ = write!(text, "{output}\n\n");
    }
    let _ = write!(
        text,
        "{} of {} awaits your approval; {action}.",
        code_span(node_id),
        code_span(graph_name)
    );

    text
}

/// Retained proposal details for the scrollable inspector, as Markdown.
///
/// Captured request and instruction text, plus multi-line objectives,
/// generation errors, and clarification questions, is block-quoted so its own
/// Markdown structure, such as fences or headings, cannot reshape the preview.
pub(crate) fn proposal_preview(state: &GraphProposalState) -> String {
    let version = state.version.number;
    let limits = &state.limits;
    let mut text = format!(
        "## Graph proposal v{version}\n\n**Model:** `{}/{}` · **Permission:** {}\n**Limits:** {} \
         nodes · {} edges · {} bytes · {} generations · {} provider calls per generation · {} \
         execution provider calls\n\n### Request\n\n{}\n\n### Status\n\n",
        state.agent.kind(),
        state.agent.model().as_str(),
        state.permission.display_label(),
        limits.nodes,
        limits.edges,
        limits.bytes,
        limits.generations,
        limits.generation_provider_calls,
        limits.provider_calls,
        block_quote(&state.input.request.text)
    );
    if state.version.is_cancelled {
        text.push_str("Cancelled. No graph was launched.");

        return text;
    }
    if let Some(approval) = &state.version.approval {
        let _ = write!(
            text,
            "Approved exact version {version}; graph `{}`. Graph output acceptance remains \
             separate.",
            approval.graph_id
        );

        return text;
    }
    match &state.version.outcome {
        GraphProposalVersionOutcome::Generating => {
            text.push_str("Generating preview. The sidebar updates automatically.\n");
        }
        GraphProposalVersionOutcome::Failed(error) => {
            let _ = writeln!(text, "Generation failed:{}", inline_or_quoted(error));
        }
        GraphProposalVersionOutcome::Generated { launch, response } => match &response.outcome {
            GraphProposalOutcome::Clarification { questions } => {
                text.push_str("Clarification required before preview:");
                push_preview_questions(&mut text, questions);
                text.push('\n');
            }
            GraphProposalOutcome::Proposal { .. } => {
                if let Some(launch) = launch {
                    match ProposalTarget::of(state) {
                        ProposalTarget::Expansion { base, name } => {
                            let _ = write!(
                                text,
                                "Adds nodes to {} (graph `{}`) after revision {}; its {} existing \
                                 nodes stay unchanged.\n\n",
                                code_span(&name),
                                base.id,
                                base.revision,
                                base.nodes.len()
                            );
                        }
                        ProposalTarget::NewGraph(Some(label)) => {
                            let _ = write!(
                                text,
                                "Starts a new graph labeled {}.\n\n",
                                code_span(&label)
                            );
                        }
                        ProposalTarget::NewGraph(None) => {}
                    }
                    push_launch_preview(&mut text, added_nodes(state, &launch.graph.nodes));
                }
            }
        },
    }
    text.push_str(
        "\n---\nReply in chat to approve, revise, or cancel a pending proposal. Approval of this \
         graph does not accept outputs produced later.",
    );

    text
}

/// Human-readable completion gate shared by proposal and execution views.
pub(crate) fn gate_label(gate: &GraphCompletionGate) -> String {
    match gate {
        GraphCompletionGate::ExecutionSucceeded => "successful execution without questions".into(),
        GraphCompletionGate::ResultValidated { output_name } => format!("validated {output_name}"),
        GraphCompletionGate::ResultAccepted { output_name } => format!("accepted {output_name}"),
    }
}

/// Summary row of a cancelled proposal.
pub(crate) const CANCELLED_LABEL: &str = "Cancelled. No graph was launched.";

/// Summary row of an approved proposal whose graph progress is not read yet.
pub(crate) const STARTING_LABEL: &str = "Approved; loading execution status";

/// Summary row of a proposal version that is still generating.
pub(crate) const GENERATING_LABEL: &str = "Generating preview...";

/// Summary row of a proposal waiting for clarification answers.
pub(crate) const NEEDS_INPUT_LABEL: &str = "Needs your input";

/// Summary row of a resolved proposal, and status of a node output, that
/// waits for the user's approval.
pub(crate) const AWAITING_APPROVAL_LABEL: &str = "Awaiting your approval";

/// Summary row of a proposal the host could not resolve.
const UNRESOLVED_LABEL: &str = "Unresolved. Reply to revise or cancel it.";

/// Summary row of a proposal whose generation failed with `error`.
pub(crate) fn generation_failed_label(error: &str) -> String {
    format!("Generation failed: {error}")
}

/// Tells the user how to act on `node_id`'s output that waits for their
/// approval; a reply to a paused graph resumes it before acting.
pub(crate) fn approval_request(node_id: &str, takes_revision: bool, is_paused: bool) -> String {
    let action = if takes_revision {
        "reply in chat to accept or revise it"
    } else {
        "reply in chat to accept it"
    };
    let resume = if is_paused {
        " and resume the graph"
    } else {
        ""
    };

    format!("{node_id} awaits your approval; {action}{resume}")
}

/// User-facing label of an overall graph status.
pub(crate) fn graph_status_label(status: ExecutionGraphStatus) -> &'static str {
    match status {
        ExecutionGraphStatus::Running => "Running",
        ExecutionGraphStatus::Blocked => "Blocked",
        ExecutionGraphStatus::Paused => "Paused",
        ExecutionGraphStatus::Completed => "Completed",
        ExecutionGraphStatus::Failed => "Failed",
        ExecutionGraphStatus::Cancelled => "Canceled",
    }
}

/// Status of one node as the graph views show it: its live state, or a
/// pending acceptance of its output by the user.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NodeStatus {
    /// A dependent waits for the user to accept this node's output.
    AwaitingApproval,
    /// Live execution state reported by the graph.
    Live(GraphNodeStatus),
}

impl NodeStatus {
    /// Returns the user-facing label for this status.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::AwaitingApproval => AWAITING_APPROVAL_LABEL,
            Self::Live(GraphNodeStatus::Pending) => "Waiting",
            Self::Live(GraphNodeStatus::Queued | GraphNodeStatus::Running) => "Working",
            Self::Live(GraphNodeStatus::AwaitingAnswers) => "Needs your input",
            Self::Live(GraphNodeStatus::Succeeded) => "Done",
            Self::Live(GraphNodeStatus::Failed) => "Failed",
            Self::Live(GraphNodeStatus::Uncommitted) => "Uncommitted",
            Self::Live(GraphNodeStatus::Cancelled) => "Canceled",
            Self::Live(GraphNodeStatus::Withdrawn) => "Withdrawn",
        }
    }
}

/// Names what a dependency waits for, omitting the source of an output gate
/// when it is the node drawn directly above.
pub(crate) fn edge_label(dependency: &GraphDependency, previous: Option<&str>) -> String {
    let source = dependency.node_id.as_str();
    let from = if previous == Some(source) {
        String::new()
    } else {
        format!(" from {source}")
    };

    match &dependency.gate {
        GraphCompletionGate::ExecutionSucceeded => format!("after {source}"),
        GraphCompletionGate::ResultValidated { output_name } => {
            format!("needs {output_name}{from}")
        }
        GraphCompletionGate::ResultAccepted { output_name } => {
            format!("needs {output_name} accepted{from}")
        }
    }
}

/// A dependency is satisfied once its source succeeded and the dependent no
/// longer reports it as a blocking gate.
pub(crate) fn is_dependency_satisfied(
    progress: Option<&ExecutionGraphProgress>,
    node: &GraphNode,
    dependency: &GraphDependency,
) -> bool {
    let Some(progress) = progress else {
        return false;
    };
    let source_succeeded = progress.nodes.iter().any(|state| {
        state.node_id == dependency.node_id && state.status == GraphNodeStatus::Succeeded
    });

    source_succeeded
        && progress
            .nodes
            .iter()
            .find(|state| state.node_id == node.id)
            .is_some_and(|state| {
                !state.blocked.iter().any(|reason| {
                    matches!(
                        reason,
                        GraphBlockedReason::Dependency { node_id, .. } if *node_id == dependency.node_id
                    )
                })
            })
}

/// Leading cells of every row a terminal graph view draws for a child, so it
/// sits under its parent.
pub(crate) const CHILD_INDENT: &str = "  ";

/// How far a parent's children are, for the progress line the terminal's
/// graph views show for the parent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ChildrenProgress {
    /// Children that succeeded.
    pub(crate) done: usize,
    /// Children whose latest execution failed.
    pub(crate) failed: usize,
    /// Children of the parent.
    pub(crate) total: usize,
    /// Children that are queued or running.
    pub(crate) working: usize,
}

impl ChildrenProgress {
    /// Counts the children of `parent_id` among `nodes` from the live
    /// `progress`; `None` when it has no children. Children of an unapproved
    /// or unloaded graph count as waiting.
    pub(crate) fn of(
        nodes: &[GraphNode],
        progress: Option<&ExecutionGraphProgress>,
        parent_id: &str,
    ) -> Option<Self> {
        let statuses = nodes
            .iter()
            .filter(|node| node.parent_id.as_deref() == Some(parent_id))
            .map(|child| {
                progress
                    .and_then(|progress| {
                        progress
                            .nodes
                            .iter()
                            .find(|state| state.node_id == child.id)
                    })
                    .map_or(GraphNodeStatus::Pending, |state| state.status)
            })
            // A withdrawn child is no longer part of the deliverable.
            .filter(|status| *status != GraphNodeStatus::Withdrawn)
            .collect::<Vec<_>>();
        if statuses.is_empty() {
            return None;
        }
        let count = |matches: fn(GraphNodeStatus) -> bool| {
            statuses.iter().filter(|status| matches(**status)).count()
        };

        Some(Self {
            done: count(|status| status == GraphNodeStatus::Succeeded),
            failed: count(|status| {
                matches!(
                    status,
                    GraphNodeStatus::Failed | GraphNodeStatus::Uncommitted
                )
            }),
            total: statuses.len(),
            working: count(|status| {
                matches!(status, GraphNodeStatus::Queued | GraphNodeStatus::Running)
            }),
        })
    }

    /// Whether any child is still queued or running.
    pub(crate) fn is_working(self) -> bool {
        self.working > 0
    }

    /// Whether any child failed.
    pub(crate) fn has_failed(self) -> bool {
        self.failed > 0
    }

    /// Says how many children still work, or else how many are done, and
    /// how many failed, such as `1 of 2 children working · 1 failed`.
    pub(crate) fn label(self) -> String {
        let noun = if self.total == 1 { "child" } else { "children" };
        let mut label = if self.is_working() {
            format!("{} of {} {noun} working", self.working, self.total)
        } else {
            format!("{} of {} {noun} done", self.done, self.total)
        };
        if self.has_failed() {
            let _ = write!(label, " · {} failed", self.failed);
        }

        label
    }
}

/// Where `state`'s current version stands, with the summary row the
/// sidebar shows for it before its graph's progress is read.
pub(crate) fn proposal_standing(state: &GraphProposalState) -> (SessionGraphProposalPhase, String) {
    let version = &state.version;
    if version.is_cancelled {
        return (SessionGraphProposalPhase::Cancelled, CANCELLED_LABEL.into());
    }
    if version.approval.is_some() {
        return (SessionGraphProposalPhase::Approved, STARTING_LABEL.into());
    }

    match &version.outcome {
        GraphProposalVersionOutcome::Generating => (
            SessionGraphProposalPhase::Generating,
            GENERATING_LABEL.into(),
        ),
        GraphProposalVersionOutcome::Failed(error) => (
            SessionGraphProposalPhase::Failed,
            generation_failed_label(error),
        ),
        GraphProposalVersionOutcome::Generated { launch, response } => match &response.outcome {
            GraphProposalOutcome::Clarification { .. } => (
                SessionGraphProposalPhase::NeedsInput,
                NEEDS_INPUT_LABEL.into(),
            ),
            GraphProposalOutcome::Proposal { .. } if launch.is_some() => (
                SessionGraphProposalPhase::AwaitingApproval,
                AWAITING_APPROVAL_LABEL.into(),
            ),
            GraphProposalOutcome::Proposal { .. } => (
                SessionGraphProposalPhase::Unresolved,
                UNRESOLVED_LABEL.into(),
            ),
        },
    }
}

/// What the chat summarizes about the latest `proposal` and, once
/// approved, the live `progress` of the graph it launched, with the
/// sidebar's wording. A cancelled proposal reports no progress, and outputs
/// await approval only while `outputs_reachable`, as
/// [`outputs_take_replies`](super::execution_graph::outputs_take_replies)
/// decides.
pub(crate) fn graph_summary(
    proposal: &GraphProposalState,
    progress: Option<&ExecutionGraphProgress>,
    outputs_reachable: bool,
) -> SessionGraphSummary {
    let (phase, label) = proposal_standing(proposal);
    let nodes = launched_graph_nodes(proposal);
    let mut summary = SessionGraphSummary {
        awaiting_approval: Vec::new(),
        done: 0,
        label,
        open_node_pull_requests: 0,
        phase,
        status: None,
        total: nodes.len(),
        version: proposal.version.number,
    };
    let Some(progress) = progress.filter(|_| phase != SessionGraphProposalPhase::Cancelled) else {
        return summary;
    };
    let is_paused = progress.status == ExecutionGraphStatus::Paused;
    // An output no reply reaches until the graph resumes awaits no approval
    // a reply could give.
    summary.awaiting_approval = outputs_awaiting_acceptance(progress)
        .into_iter()
        .filter(|_| outputs_reachable)
        .map(|(producer, _)| {
            let takes_revision = takes_revision_guidance(nodes, progress, &producer.node_id);

            SessionGraphApproval {
                node_id: producer.node_id.clone(),
                takes_revision,
                text: approval_request(&producer.node_id, takes_revision, is_paused),
            }
        })
        .collect();
    summary.done = progress
        .nodes
        .iter()
        .filter(|state| state.status == GraphNodeStatus::Succeeded)
        .count();
    summary.total = summary
        .total
        .saturating_sub(withdrawn_count(Some(progress)));
    summary.label = graph_status_label(progress.status).to_string();
    summary.status = Some(progress.status);

    summary
}

/// Nodes `progress` reports withdrawn, which progress counters leave out:
/// they never run, so they are neither done nor still to do.
pub(crate) fn withdrawn_count(progress: Option<&ExecutionGraphProgress>) -> usize {
    progress.map_or(0, |progress| {
        progress
            .nodes
            .iter()
            .filter(|state| state.status == GraphNodeStatus::Withdrawn)
            .count()
    })
}

/// Tells the user that the output of node `node_id` of the graph they know
/// as `graph_name` no longer awaits approval because the work waiting for it
/// was withdrawn, so chat replies no longer reach it.
pub(crate) fn withdrawn_approval_notice(graph_name: &str, node_id: &str) -> String {
    format!(
        "{} of {} no longer awaits your approval: the work waiting for its output was withdrawn, \
         so chat replies no longer reach it.",
        code_span(node_id),
        code_span(graph_name)
    )
}

/// Returns the resolved nodes of a proposal that is not cancelled, or none.
pub(crate) fn launched_graph_nodes(state: &GraphProposalState) -> &[GraphNode] {
    match &state.version.outcome {
        GraphProposalVersionOutcome::Generated {
            launch: Some(launch),
            ..
        } if !state.version.is_cancelled => launch.graph.nodes.as_slice(),
        _ => &[],
    }
}

/// Where the current version of a proposal puts its nodes, as the graph
/// views name it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ProposalTarget<'a> {
    /// More nodes for the captured graph `base`, which the user knows as
    /// `name`, as [`ag_session::GraphProposalCandidate::name`] names it.
    Expansion {
        base: &'a ExecutionGraph,
        name: String,
    },
    /// A new graph with this purpose label, if any; also a version that has
    /// not resolved a proposal yet.
    NewGraph(Option<String>),
}

impl<'a> ProposalTarget<'a> {
    /// Reads the target of `state`'s current version from its resolved
    /// proposal.
    pub(crate) fn of(state: &'a GraphProposalState) -> Self {
        if let Some(candidate) = state.expanded_candidate() {
            return Self::Expansion {
                base: &candidate.graph,
                name: candidate.name(),
            };
        }
        let proposal = match &state.version.outcome {
            GraphProposalVersionOutcome::Generated { response, .. } => match &response.outcome {
                GraphProposalOutcome::Proposal { proposal } => Some(proposal),
                GraphProposalOutcome::Clarification { .. } => None,
            },
            _ => None,
        };
        // An expansion was answered above; an invalid target names no label.
        let label = proposal.and_then(|proposal| match state.choice(proposal) {
            Ok(GraphProposalChoice::NewGraph { label }) => label,
            _ => None,
        });

        Self::NewGraph(label)
    }
}

/// The resolved `nodes` that `state` proposes: all of them for a new graph,
/// or those after the chosen graph's captured nodes for an expansion.
fn added_nodes<'a>(state: &GraphProposalState, nodes: &'a [GraphNode]) -> &'a [GraphNode] {
    let existing = match ProposalTarget::of(state) {
        ProposalTarget::Expansion { base, .. } => base.nodes.len(),
        ProposalTarget::NewGraph(_) => 0,
    };

    nodes.get(existing..).unwrap_or_default()
}

/// Appends numbered clarification questions, quoting multi-line question text
/// like other captured text.
fn push_preview_questions(text: &mut String, questions: &[QuestionItem]) {
    for (index, question) in questions.iter().enumerate() {
        let mut question_text = question.text.clone();
        if !question.options.is_empty() {
            let _ = write!(question_text, " ({})", question.options.join(" / "));
        }
        let _ = write!(text, "\n{}.{}", index + 1, inline_or_quoted(&question_text));
    }
}

/// Appends one section per proposed node, keeping long captured
/// instructions after the short summary fields. Children follow their
/// parent, numbered under it, such as `1.2.`.
fn push_launch_preview(text: &mut String, nodes: &[GraphNode]) {
    let _ = write!(
        text,
        "Awaiting approval of this exact version. Nodes have not launched.\n\n### Nodes ({})\n",
        nodes.len()
    );
    let (mut parent_number, mut child_number) = (0, 0);
    for placement in GraphNode::hierarchy_order(nodes) {
        let node = &nodes[placement.index];
        let number = if placement.is_child {
            child_number += 1;
            format!("{parent_number}.{child_number}")
        } else {
            parent_number += 1;
            child_number = 0;
            parent_number.to_string()
        };
        let parent = node.parent_id.as_ref().map_or_else(String::new, |parent| {
            format!("- **Parent:** `{}`\n", inline_literal(parent))
        });
        let execution = &node.execution;
        let dependencies = node
            .dependencies
            .iter()
            .map(|dependency| {
                format!(
                    "`{}` ({})",
                    inline_literal(&dependency.node_id),
                    inline_literal(&gate_label(&dependency.gate))
                )
            })
            .collect::<Vec<_>>();
        let inputs = node
            .inputs
            .iter()
            .map(|input| {
                format!(
                    "`{}` ← `{}.{}`",
                    inline_literal(&input.name),
                    inline_literal(&input.producer_node_id),
                    inline_literal(&input.output_name)
                )
            })
            .collect::<Vec<_>>();
        let outputs = node
            .outputs
            .iter()
            .map(|output| {
                format!(
                    "`{}` ({})",
                    inline_literal(&output.name),
                    variant_words(&output.schema)
                )
            })
            .collect::<Vec<_>>();
        let context = match &execution.context {
            GraphContext::Fresh => "fresh".to_string(),
            GraphContext::TaskConversation { task_id } => {
                format!("task `{}`", inline_literal(task_id))
            }
        };
        let _ = write!(
            text,
            "\n#### {number}. {} · {}\n\n{parent}- **Objective:**{}\n- **Access:** {} · \
             **Context:** {} · **Effects:** {} · **Schema:** {}\n- **Requires:** {}\n- \
             **Inputs:** {}\n- **Outputs:** {}\n\n**Captured instructions** (`{}`)\n\n{}\n",
            inline_literal(&node.id),
            inline_literal(&node.definition.name),
            inline_or_quoted(&node.objective),
            variant_words(&execution.workspace_access),
            context,
            variant_words(&execution.post_processing),
            variant_words(&execution.response_profile),
            list_or_none(&dependencies),
            list_or_none(&inputs),
            list_or_none(&outputs),
            inline_literal(&node.definition.id),
            block_quote(&node.definition.prompt)
        );
    }
}

/// `value` as an inline code span, as [`inline_literal`] keeps it inert.
pub(crate) fn code_span(value: &str) -> String {
    format!("`{}`", inline_literal(value))
}

/// Keeps a captured name on one line and neutralizes backticks, so an
/// identifier such as `inspect\n```text` cannot open a fence or end its code
/// span. Line breaks and other control characters become spaces, and each
/// backtick becomes the look-alike `ˋ`.
fn inline_literal(value: &str) -> String {
    value
        .chars()
        .map(|character| match character {
            '`' => 'ˋ',
            character if character.is_control() => ' ',
            character => character,
        })
        .collect()
}

/// Keeps one-line captured text inline after its label and block-quotes
/// multi-line text so its own Markdown, such as a code fence, cannot reshape
/// the preview.
fn inline_or_quoted(value: &str) -> String {
    if value.contains('\n') {
        return format!("\n\n{}\n", block_quote(value));
    }

    format!(" {value}")
}

/// Prefixes every line so captured text renders as an inert quote.
fn block_quote(text: &str) -> String {
    text.lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Spells a unit enum variant such as `SharedRead` as `shared read`.
fn variant_words(value: &impl Debug) -> String {
    format!("{value:?}")
        .chars()
        .enumerate()
        .fold(String::new(), |mut words, (index, character)| {
            if character.is_uppercase() && index > 0 {
                words.push(' ');
            }
            words.push(character.to_ascii_lowercase());

            words
        })
}

fn list_or_none(items: &[String]) -> String {
    if items.is_empty() {
        return "none".into();
    }

    items.join(", ")
}

/// How the composer names a pending proposal that the next reply answers.
pub(crate) const PROPOSAL_REPLY_TITLE: &str = "proposal";

/// Identifies one item waiting for a chat reply, stable while it waits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum GraphReplyTarget {
    /// An exact output version a pending node waits to see accepted.
    Output {
        /// The output version's result identity.
        result_id: String,
    },
    /// The session's pending proposal, whichever version is current.
    Proposal {
        /// The proposal identity.
        proposal_id: String,
    },
    /// The exact node execution that asked questions.
    Question {
        /// The asking execution.
        execution: GraphExecutionRef,
    },
}

/// An orchestrator cancel that waits for the user's confirmation in the
/// terminal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OrchestratorConfirmation {
    /// The batch of the turn that asked for it.
    pub(crate) batch_id: String,
    /// Its position in that batch.
    pub(crate) position: u32,
    /// The question the terminal asks.
    pub(crate) question: String,
}

/// Which waiting item a chat message may answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum GraphReplyBinding {
    /// The session API: the message answers only an item the session
    /// snapshot exposes, chosen without the terminal's `n` choice.
    Api,
    /// A composer that has not loaded the session's waiting items yet: the
    /// message answers the item the composer names now.
    Next,
    /// The item the composer named when the user sent the message, or
    /// `None` when it named none.
    Shown(Option<GraphReplyTarget>),
}

/// One item waiting for a chat reply, as the composer names it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GraphReplyItem {
    /// The item's identity.
    pub(crate) target: GraphReplyTarget,
    /// How the composer names it, such as `research › inspect` or
    /// `proposal`.
    pub(crate) title: String,
}

/// The item the next chat reply answers, with its place among the waiting
/// items, for the composer title.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GraphReplyTitle<'a> {
    /// How many items wait.
    pub(crate) count: usize,
    /// The item the next reply answers, or `None` when it reaches the
    /// session's orchestrator.
    pub(crate) item: Option<&'a GraphReplyItem>,
    /// Zero-based position of `item` among the waiting items.
    pub(crate) position: usize,
}

impl GraphReplyTitle<'_> {
    /// The composer title's lead, such as `Reply to research › inspect (1/2)`,
    /// or `Chat (2 waiting)` while the next message reaches the session's
    /// orchestrator; the position shows only while several items wait.
    pub(crate) fn label(&self) -> String {
        let Some(item) = self.item else {
            return format!("Chat ({} waiting)", self.count);
        };
        if self.count < 2 {
            return format!("Reply to {}", item.title);
        }

        format!(
            "Reply to {} ({}/{})",
            item.title,
            self.position + 1,
            self.count
        )
    }
}

/// One graph a proposal launched, as the sidebar lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GraphChatGraph {
    /// The graph at its current revision.
    pub(crate) graph: ExecutionGraph,
    /// Its purpose label, if it has one.
    pub(crate) label: Option<String>,
    /// How every view names it, as
    /// [`GraphNames`](crate::presentation::graph_names::GraphNames) does.
    pub(crate) name: String,
    /// Whether a chat reply can reach its outputs awaiting acceptance, as
    /// [`outputs_take_replies`](crate::presentation::execution_graph::outputs_take_replies)
    /// decides; otherwise they need a resume first.
    pub(crate) outputs_reachable: bool,
    /// Its live progress, once read.
    pub(crate) progress: Option<ExecutionGraphProgress>,
}

impl GraphChatGraph {
    /// Whether the graph settled for now, completed or canceled, so the
    /// sidebar collapses it to one line.
    pub(crate) fn is_settled(&self) -> bool {
        self.progress.as_ref().is_some_and(|progress| {
            matches!(
                progress.status,
                ExecutionGraphStatus::Completed | ExecutionGraphStatus::Cancelled
            )
        })
    }
}

/// Whether a graph with `progress` is running or has a node queued or
/// running; a graph reports `Failed` while siblings keep working.
fn is_working(progress: Option<&ExecutionGraphProgress>) -> bool {
    progress.is_some_and(|progress| {
        progress.status == ExecutionGraphStatus::Running
            || progress.nodes.iter().any(|node| {
                matches!(
                    node.status,
                    GraphNodeStatus::Queued | GraphNodeStatus::Running
                )
            })
    })
}

/// Latest proposal and live execution status shown beside regular chat.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GraphChatSnapshot {
    pub(crate) error: Option<String>,
    /// Every graph a proposal launched, in creation order.
    pub(crate) graphs: Vec<GraphChatGraph>,
    /// Live progress of the graph the latest proposal launched or extends.
    pub(crate) progress: Option<ExecutionGraphProgress>,
    pub(crate) proposal: GraphProposalState,
}

impl GraphChatSnapshot {
    /// Returns whether the sidebar animates this snapshot: a preview is
    /// generating, or the graph the proposal launched or any listed graph
    /// [is working](is_working).
    pub(crate) fn is_animating(&self) -> bool {
        let version = &self.proposal.version;
        let is_generating = !version.is_cancelled
            && matches!(version.outcome, GraphProposalVersionOutcome::Generating);
        let is_proposal_graph_working = !version.is_cancelled && is_working(self.progress.as_ref());

        is_generating
            || is_proposal_graph_working
            || self
                .graphs
                .iter()
                .any(|graph| is_working(graph.progress.as_ref()))
    }

    /// Whether the sidebar lists the session's graphs instead of showing the
    /// latest proposal with its graph: the session has several graphs, or
    /// one graph that the latest proposal neither launched nor adds to, such
    /// as while a proposal for a new graph is pending or after the latest
    /// proposal was canceled.
    pub(crate) fn lists_graphs(&self) -> bool {
        match self.graphs.as_slice() {
            [] => false,
            [only] => !self.proposal_concerns(&only.graph.id),
            _ => true,
        }
    }

    /// The purpose label of the graph the latest proposal launched, adds
    /// nodes to, or proposes, if it has one.
    pub(crate) fn proposal_graph_label(&self) -> Option<String> {
        let label_of = |graph_id: &str| {
            self.graphs
                .iter()
                .find(|entry| entry.graph.id == graph_id)
                .and_then(|entry| entry.label.clone())
        };
        if let Some(approval) = &self.proposal.version.approval {
            return label_of(&approval.graph_id);
        }

        match ProposalTarget::of(&self.proposal) {
            ProposalTarget::Expansion { base, .. } => label_of(&base.id),
            ProposalTarget::NewGraph(label) => label,
        }
    }

    /// Whether the latest proposal is not canceled and launched `graph_id`
    /// or adds nodes to it.
    pub(crate) fn proposal_concerns(&self, graph_id: &str) -> bool {
        let version = &self.proposal.version;
        let launched_it = version
            .approval
            .as_ref()
            .is_some_and(|approval| approval.graph_id == graph_id);
        let extends_it = self
            .proposal
            .expanded_candidate()
            .is_some_and(|candidate| candidate.graph.id == graph_id);

        !version.is_cancelled && (launched_it || extends_it)
    }
}

/// What one refresh reads for the visible session: the sidebar snapshot,
/// which needs a proposal, and the items waiting for a chat reply, which
/// graphs started without one can have too.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct GraphChatRead {
    /// The oldest orchestrator cancel that waits for the user's
    /// confirmation, with the question to ask.
    pub(crate) confirmation: Option<OrchestratorConfirmation>,
    /// Whether the session's chat orchestrates its graphs, so a message
    /// reaches the orchestrator unless the user moved it to an item.
    pub(crate) is_orchestrated: bool,
    /// Items waiting for a chat reply, in the order they arose.
    pub(crate) replies: Vec<GraphReplyItem>,
    /// The sidebar snapshot, once the session has a proposal.
    pub(crate) snapshot: Option<GraphChatSnapshot>,
}

/// Keeps only the visible session. Session updates and proposal creation
/// invalidate the snapshot; proposals, waiting items, and failed reads also
/// refresh once per second for live status. It also keeps which waiting item
/// the user moved the next reply to.
#[derive(Debug, Default)]
pub(crate) struct GraphChatCache {
    /// The orchestrator cancel the open confirmation asks about, with its
    /// session, until the user answers it.
    asked: Option<(SessionId, OrchestratorConfirmation)>,
    /// The waiting item the user moved the next reply to with `n`.
    choice: Option<GraphReplyTarget>,
    /// The orchestrator cancel that waits for the user's confirmation.
    confirmation: Option<OrchestratorConfirmation>,
    /// Whether the session's chat orchestrates its graphs.
    is_orchestrated: bool,
    is_stale: bool,
    refreshed_at: Option<Instant>,
    replies: Vec<GraphReplyItem>,
    retry: bool,
    session_id: Option<SessionId>,
    snapshot: Option<GraphChatSnapshot>,
    update_version: u64,
}

impl GraphChatCache {
    pub(crate) fn snapshot(&self, session_id: &str) -> Option<&GraphChatSnapshot> {
        self.snapshot
            .as_ref()
            .filter(|_| self.is_session(session_id))
    }

    /// The item the next chat reply in `session_id` answers, as the composer
    /// names it: the one the user moved to while it still waits, or else
    /// the one that arose first.
    ///
    /// In an orchestrated session the next message reaches the session's
    /// orchestrator until the user moves it to an item, so the title names
    /// no item then.
    pub(crate) fn reply_title(&self, session_id: &str) -> Option<GraphReplyTitle<'_>> {
        if !self.is_session(session_id) || self.replies.is_empty() {
            return None;
        }
        let chosen = self.choice.as_ref().and_then(|choice| {
            self.replies
                .iter()
                .position(|reply| reply.target == *choice)
        });
        let position = match chosen {
            Some(position) => Some(position),
            None if self.is_orchestrated => None,
            None => Some(0),
        };

        Some(GraphReplyTitle {
            count: self.replies.len(),
            item: position.map(|position| &self.replies[position]),
            position: position.unwrap_or_default(),
        })
    }

    /// The orchestrator cancel of `session_id` that waits for the user's
    /// confirmation, with the question to ask.
    pub(crate) fn confirmation(&self, session_id: &str) -> Option<&OrchestratorConfirmation> {
        self.confirmation
            .as_ref()
            .filter(|_| self.is_session(session_id))
    }

    /// Records that the terminal asks about `confirmation` of `session_id`,
    /// unless it already asks about one, and returns whether it does now.
    pub(crate) fn ask(
        &mut self,
        session_id: &SessionId,
        confirmation: OrchestratorConfirmation,
    ) -> bool {
        if self.asked.is_some() {
            return false;
        }
        self.asked = Some((session_id.clone(), confirmation));

        true
    }

    /// Takes the confirmation the terminal asked about, once it is answered.
    pub(crate) fn take_asked(&mut self) -> Option<(SessionId, OrchestratorConfirmation)> {
        self.asked.take()
    }

    /// Whether `session_id`'s chat orchestrates its graphs, as last read.
    pub(crate) fn is_orchestrated(&self, session_id: &str) -> bool {
        self.is_orchestrated && self.is_session(session_id)
    }

    /// Which waiting item a composer message in `session_id` may answer: the
    /// one the composer names now, or none when it names none. Before
    /// anything was read for that session, the composer showed nothing
    /// about waiting items, so the message answers the next one.
    pub(crate) fn reply_binding(&self, session_id: &str) -> GraphReplyBinding {
        if !self.is_session(session_id) || self.refreshed_at.is_none() {
            return GraphReplyBinding::Next;
        }

        GraphReplyBinding::Shown(
            self.reply_title(session_id)
                .and_then(|title| title.item)
                .map(|item| item.target.clone()),
        )
    }

    /// The waiting item the user moved the next reply in `session_id` to.
    pub(crate) fn choice(&self, session_id: &str) -> Option<&GraphReplyTarget> {
        self.choice.as_ref().filter(|_| self.is_session(session_id))
    }

    /// Moves the next reply in `session_id` to the waiting item after the
    /// one it answers now, wrapping around. Returns whether it moved, which
    /// needs at least two waiting items.
    ///
    /// In an orchestrated session the orchestrator comes first, so one
    /// waiting item is enough to move to it, and the last one moves back
    /// to the orchestrator.
    pub(crate) fn choose_next_reply(&mut self, session_id: &str) -> bool {
        let is_orchestrated = self.is_orchestrated(session_id);
        let Some(title) = self
            .reply_title(session_id)
            .filter(|title| is_orchestrated || title.count > 1)
        else {
            return false;
        };
        let next = match title.item {
            None => Some(0),
            Some(_) if is_orchestrated && title.position + 1 == title.count => None,
            Some(_) => Some((title.position + 1) % title.count),
        };
        self.choice = next.map(|next| self.replies[next].target.clone());

        true
    }

    /// Forces the next refresh, for proposal writes that do not change the
    /// session update version.
    pub(crate) fn invalidate(&mut self) {
        self.is_stale = true;
    }

    pub(crate) fn needs_refresh(&self, session_id: &str, version: u64, now: Instant) -> bool {
        self.is_stale
            || !self.is_session(session_id)
            || self.update_version != version
            || ((self.snapshot.is_some() || !self.replies.is_empty() || self.retry)
                && self
                    .refreshed_at
                    .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1)))
    }

    /// Retains the last snapshot and waiting items on failure, clearly
    /// marking the snapshot as stale.
    pub(crate) fn complete(
        &mut self,
        session_id: SessionId,
        version: u64,
        now: Instant,
        result: Result<GraphChatRead, String>,
    ) -> bool {
        if self.session_id.as_ref() != Some(&session_id) {
            self.choice = None;
            self.confirmation = None;
            self.is_orchestrated = false;
            self.replies.clear();
            self.snapshot = None;
        }
        self.is_stale = false;
        self.session_id = Some(session_id);
        self.update_version = version;
        self.refreshed_at = Some(now);
        self.retry = result.is_err();
        match result {
            Ok(read) => {
                let changed = self.snapshot != read.snapshot
                    || self.replies != read.replies
                    || self.is_orchestrated != read.is_orchestrated;
                self.confirmation = read.confirmation;
                self.is_orchestrated = read.is_orchestrated;
                self.snapshot = read.snapshot;
                self.replies = read.replies;

                changed
            }
            Err(error) => {
                if let Some(snapshot) = &mut self.snapshot {
                    snapshot.error = Some(error);
                }

                true
            }
        }
    }

    /// Whether the cache holds what was read for `session_id`.
    fn is_session(&self, session_id: &str) -> bool {
        self.session_id.as_ref().is_some_and(|id| id == session_id)
    }
}

#[cfg(test)]
#[path = "graph_chat_test.rs"]
mod tests;
