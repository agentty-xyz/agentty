//! The graph directives of an orchestrator turn: how the worker checks and
//! records them with the turn, and how the app applies each recorded one,
//! at most once, through the command gateway.
//!
//! A directive acts only on what its turn's brief showed: the worker
//! resolves each one against the turn's [`OrchestratorScope`] into the
//! exact execution, output, or revision it names, and records it `pending`,
//! or `refused` with the reason. The app then applies each pending one,
//! checking that its target is still the one the turn saw, writes a notice,
//! and records where it stands for the next turn's brief. A cancel is never
//! applied from a directive: it waits for the user's confirmation in the
//! terminal. Directives a restart left pending or unanswered are refused at
//! startup.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;

use ag_protocol::{
    GraphDirective, GraphDirectiveItem, GraphDirectiveKind, GraphProposal,
    InvalidGraphDirectiveReason, OrchestratorBriefOutcome, OrchestratorBriefOutcomeState,
    OrchestratorBriefWaitingItem, OrchestratorBriefWaitingKind,
};
use ag_session::{
    ContinueGraphNodeRequest, DirectiveBaseNode, DirectivePublication, DirectiveTarget,
    ExecutionGraphStatus, ExtendGraphBudgetRequest, GraphControlRequest, GraphExecutionRef,
    GraphNodeContinuation, GraphNodeStatus, GraphProposalCandidate, GraphProposalLimits,
    GraphProposalState, GraphResultRef, MAX_UNSETTLED_SESSION_NODES, ResumeExecutionGraphRequest,
    SessionError, StartExecutionGraphRequest, WithdrawGraphNodeRequest, directive_proposal,
};
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::app::command_gateway::{
    CommandDelivery, CommandInitiator, SessionCommand, SessionMutation,
};
use crate::app::graph_snapshot::SessionGraphSnapshot;
use crate::app::orchestrator_brief::{
    DirectiveRefusal, ForwardableMessage, OrchestratorScope, ScopedGraph, ScopedNode,
    turn_directives,
};
use crate::domain::session::{SessionId, Status};
use crate::domain::transcript_notice::TranscriptNotice;
use crate::infra::db::{
    AppRepositories, DbError, NewOrchestratorDirective, ORCHESTRATOR_PROPOSAL_PREFIX,
    OrchestratorDirectiveKey, OrchestratorDirectiveRecord, OrchestratorDirectiveState,
    PoolAllotment, PoolGrant,
};
use crate::presentation::app_mode::AppMode;
use crate::presentation::execution_graph::{
    OWNED_WORKTREE_CANCEL_DROPS, code_node_name, withdrawal_notice,
};

/// The request the nodes of a graph a turn without a message of the user's
/// own starts read, such as one answering questions.
const HOST_REQUEST: &str =
    "This work comes from the session's chat; each node's task says what to do.";

/// Who the host records as acting on a directive's behalf.
pub(crate) const ORCHESTRATOR_ACTOR: &str = "orchestrator";

/// Why a directive a restart left pending is refused.
pub(crate) const RESTART_REFUSAL: &str =
    "the application restarted before it applied this directive";

/// Longest model text a notice quotes, in characters.
const NOTICE_TEXT_MAX_CHARS: usize = 200;

/// One recorded directive: what it asked for, by the host-validated names
/// the turn's brief showed, and the exact action it resolved to.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct StoredDirective {
    /// The exact action, for a directive the host accepted.
    pub(crate) action: Option<DirectiveAction>,
    /// The handle of the graph it names, when the brief listed it.
    pub(crate) graph: Option<String>,
    /// Its kind, when it was well formed.
    pub(crate) kind: Option<GraphDirectiveKind>,
    /// The node it names, when the brief listed it in that graph.
    pub(crate) node: Option<String>,
}

/// The exact action a directive resolved to against its turn's brief.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub(crate) enum DirectiveAction {
    /// Accept the exact output version the brief listed as waiting.
    AcceptOutput {
        /// The output version.
        reference: Box<GraphResultRef>,
    },
    /// Answer the exact execution whose question the brief listed.
    AnswerNode {
        /// The asking execution.
        execution: GraphExecutionRef,
        /// The graph.
        graph_id: String,
        /// Whether `message` is the user's own message, forwarded.
        is_forwarded: bool,
        /// What the node reads as the answer.
        message: String,
        /// The asking node.
        node_id: String,
        /// The revision the brief showed.
        revision: NonZeroU64,
    },
    /// Ask the user to cancel the exact running execution.
    CancelNode {
        /// The execution to cancel.
        execution: GraphExecutionRef,
        /// The graph.
        graph_id: String,
        /// Whether the node works in a standalone worktree of its own.
        in_own_worktree: bool,
        /// The node.
        node_id: String,
        /// The revision the brief showed.
        revision: NonZeroU64,
    },
    /// Add calls from the session's pool to the graph's only budget.
    ExtendBudget {
        /// The budget.
        budget_id: String,
        /// Calls to add.
        calls: usize,
        /// The graph.
        graph_id: String,
        /// The revision the brief showed.
        revision: NonZeroU64,
    },
    /// Add the directive's nodes to the graph at the revision the brief
    /// showed.
    ExpandGraph {
        /// The graph.
        graph_id: String,
        /// The proposal the nodes converted to.
        proposal: Box<GraphProposal>,
        /// The shared request its nodes read.
        request: String,
        /// The revision the brief showed.
        revision: NonZeroU64,
    },
    /// Resume the paused graph at the revision the brief showed.
    ResumeGraph {
        /// The graph.
        graph_id: String,
        /// The revision the brief showed.
        revision: NonZeroU64,
    },
    /// Start a new graph of the directive's nodes.
    StartGraph {
        /// The proposal the nodes converted to.
        proposal: Box<GraphProposal>,
        /// The shared request its nodes read.
        request: String,
    },
    /// Withdraw a node that never started.
    WithdrawNode {
        /// The graph.
        graph_id: String,
        /// The node.
        node_id: String,
        /// The revision the brief showed.
        revision: NonZeroU64,
    },
}

/// What the worker records for a turn's directives, and the notice of the
/// ones it refused.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct RecordedDirectives {
    /// One row per directive the host read, in order.
    pub(crate) directives: Vec<NewOrchestratorDirective>,
    /// The bounded refusal notice, when it refused any or ignored some past
    /// the per-response bound.
    pub(crate) notice: Option<String>,
}

impl RecordedDirectives {
    /// Whether any recorded directive waits for the app to apply it.
    pub(crate) fn has_pending(&self) -> bool {
        self.directives
            .iter()
            .any(|directive| directive.state == OrchestratorDirectiveState::Pending)
    }
}

impl OrchestratorScope {
    /// Resolves `directive` into the exact action it asks for on what the
    /// brief showed.
    ///
    /// # Errors
    /// Returns why the directive is refused: it names something the brief
    /// did not list, or asks for what its target did not allow then.
    pub(crate) fn resolve(
        &self,
        directive: &GraphDirective,
    ) -> Result<DirectiveAction, DirectiveRefusal> {
        self.check(directive)?;
        if directive.kind == GraphDirectiveKind::StartGraph {
            return self.resolve_structural(directive, None);
        }
        // `check` accepts only kinds the host applies, each of which but
        // `start_graph` names a listed graph, and a listed node where the
        // kind names one.
        let (handle, graph) = directive
            .graph
            .as_deref()
            .and_then(|handle| self.graph(handle).map(|graph| (handle, graph)))
            .ok_or(DirectiveRefusal::KindUnavailable)?;
        let node = directive
            .node
            .as_deref()
            .and_then(|node| graph.nodes.get(node).map(|scoped| (node, scoped)));

        match directive.kind {
            GraphDirectiveKind::ResumeGraph => {
                if graph.status != ExecutionGraphStatus::Paused {
                    return Err(DirectiveRefusal::NotPaused);
                }

                Ok(DirectiveAction::ResumeGraph {
                    graph_id: graph.graph_id.clone(),
                    revision: graph.revision,
                })
            }
            GraphDirectiveKind::ExtendBudget => Self::resolve_extension(directive, graph),
            GraphDirectiveKind::ExpandGraph => {
                self.resolve_structural(directive, Some((handle, graph)))
            }
            // Node kinds, which `check` already refused without a listed
            // node.
            kind => {
                let (node_id, node) = node.ok_or(DirectiveRefusal::UnknownNode)?;

                self.resolve_node(kind, directive, graph, node_id, node)
            }
        }
    }

    /// Resolves a `start_graph` directive, or an `expand_graph` directive
    /// of the `listed` graph, into the proposal its nodes convert to, with
    /// the user's message as the request every node reads.
    fn resolve_structural(
        &self,
        directive: &GraphDirective,
        listed: Option<(&str, &ScopedGraph)>,
    ) -> Result<DirectiveAction, DirectiveRefusal> {
        // The user's words, unless a later message was steered in, which
        // may retract them; a turn answering questions has none of its own.
        let request = self
            .forwardable
            .as_ref()
            .and_then(ForwardableMessage::unsteered)
            .unwrap_or(HOST_REQUEST)
            .to_string();
        // The bound a `/graph` request has.
        if request.len() > GraphProposalLimits::default().bytes {
            return Err(DirectiveRefusal::RequestTooLong);
        }
        let Some((handle, graph)) = listed else {
            let target = DirectiveTarget::NewGraph {
                label: directive.label.as_deref(),
            };
            let proposal = directive_proposal(&directive.nodes, &self.agent_ids, target)
                .map_err(DirectiveRefusal::Nodes)?;

            return Ok(DirectiveAction::StartGraph {
                proposal: Box::new(proposal),
                request,
            });
        };
        if graph.status == ExecutionGraphStatus::Cancelled {
            return Err(DirectiveRefusal::SettledGraph);
        }
        let nodes = graph
            .nodes
            .iter()
            .map(|(id, node)| {
                (
                    id.clone(),
                    DirectiveBaseNode {
                        is_top_level: node.is_top_level,
                        output: node.output.clone(),
                    },
                )
            })
            .collect();
        let target = DirectiveTarget::Expansion {
            handle,
            nodes: &nodes,
            revision: graph.revision.get(),
        };
        let proposal = directive_proposal(&directive.nodes, &self.agent_ids, target)
            .map_err(DirectiveRefusal::Nodes)?;

        Ok(DirectiveAction::ExpandGraph {
            graph_id: graph.graph_id.clone(),
            proposal: Box::new(proposal),
            request,
            revision: graph.revision,
        })
    }

    /// Resolves a directive of `kind` on the listed node `node_id` of
    /// `graph`.
    fn resolve_node(
        &self,
        kind: GraphDirectiveKind,
        directive: &GraphDirective,
        graph: &ScopedGraph,
        node_id: &str,
        node: &ScopedNode,
    ) -> Result<DirectiveAction, DirectiveRefusal> {
        let (graph_id, revision, node_id) =
            (graph.graph_id.clone(), graph.revision, node_id.to_string());
        match kind {
            GraphDirectiveKind::WithdrawNode => {
                if node.execution.is_some() || node.status != GraphNodeStatus::Pending {
                    return Err(DirectiveRefusal::NodeStarted);
                }

                Ok(DirectiveAction::WithdrawNode {
                    graph_id,
                    node_id,
                    revision,
                })
            }
            GraphDirectiveKind::CancelNode => {
                let execution = node
                    .execution
                    .clone()
                    .filter(|_| {
                        matches!(
                            node.status,
                            GraphNodeStatus::Queued | GraphNodeStatus::Running
                        )
                    })
                    .ok_or(DirectiveRefusal::NodeNotRunning)?;

                Ok(DirectiveAction::CancelNode {
                    execution,
                    graph_id,
                    in_own_worktree: node.in_own_worktree,
                    node_id,
                    revision,
                })
            }
            GraphDirectiveKind::AnswerNode => {
                let execution = node.question.clone().ok_or(DirectiveRefusal::NoQuestion)?;
                let (message, is_forwarded) = self.answer_of(directive)?;

                Ok(DirectiveAction::AnswerNode {
                    execution,
                    graph_id,
                    is_forwarded,
                    message,
                    node_id,
                    revision,
                })
            }
            // Accepting an output: `resolve` handles every kind that names
            // no node, so it is the only one left.
            _ if !self.is_user_turn => Err(DirectiveRefusal::UserTurnOnly),
            _ => match node.outputs.as_slice() {
                [reference] => Ok(DirectiveAction::AcceptOutput {
                    reference: Box::new(reference.clone()),
                }),
                [] => Err(DirectiveRefusal::NoOutput),
                _ => Err(DirectiveRefusal::SeveralOutputs),
            },
        }
    }

    /// What an `answer_node` directive sends, and whether it forwards the
    /// user's own message: a written answer is cleaned, bounded, and marked
    /// as the orchestrator's.
    fn answer_of(&self, directive: &GraphDirective) -> Result<(String, bool), DirectiveRefusal> {
        let Some(text) = &directive.text else {
            // Only the user's own words are forwarded, so a turn answering
            // questions, or one a later message was steered into, has
            // nothing to forward.
            let message = self
                .forwardable
                .as_ref()
                .and_then(ForwardableMessage::unsteered)
                .ok_or(DirectiveRefusal::NotForwardable)?;

            return Ok((message.to_string(), true));
        };
        let answer = cleaned_text(text);
        if answer.is_empty() || answer.len() > GraphDirective::TEXT_MAX_BYTES {
            return Err(DirectiveRefusal::InvalidAnswer);
        }

        Ok((answer, false))
    }

    /// Resolves an `extend_budget` directive on `graph`.
    fn resolve_extension(
        directive: &GraphDirective,
        graph: &ScopedGraph,
    ) -> Result<DirectiveAction, DirectiveRefusal> {
        let calls = directive
            .calls
            .filter(|calls| (1..=GraphDirective::MAX_CALLS).contains(calls))
            .ok_or(DirectiveRefusal::CallsOutOfRange)?;
        if matches!(
            graph.status,
            ExecutionGraphStatus::Completed | ExecutionGraphStatus::Cancelled
        ) {
            return Err(DirectiveRefusal::SettledGraph);
        }
        let budget_id = graph.budget_id.clone().ok_or(DirectiveRefusal::NoBudget)?;

        Ok(DirectiveAction::ExtendBudget {
            budget_id,
            // Bounded by `MAX_CALLS`, so it fits.
            calls: usize::try_from(calls).unwrap_or(usize::MAX),
            graph_id: graph.graph_id.clone(),
            revision: graph.revision,
        })
    }

    /// The names `directive` gives that the brief listed, so a record
    /// never keeps a name the model made up.
    fn listed_names(&self, directive: &GraphDirective) -> (Option<String>, Option<String>) {
        let graph = directive
            .graph
            .as_deref()
            .and_then(|handle| self.graph(handle).map(|graph| (handle, graph)));
        let node = graph.and_then(|(_, graph)| {
            directive
                .node
                .as_ref()
                .filter(|node| graph.nodes.contains_key(*node))
                .cloned()
        });

        (graph.map(|(handle, _)| handle.to_string()), node)
    }

    /// Checks each of the turn's directive `items` the host reads and
    /// returns the rows to record with the turn, and the notice of the
    /// ones it refused, grouped by reason with counts.
    pub(crate) fn record_directives(&self, items: &[GraphDirectiveItem]) -> RecordedDirectives {
        let (read, past_bound) = turn_directives(items);
        let mut directives = Vec::with_capacity(read.len());
        let mut reasons = Vec::<(String, usize)>::new();
        let mut structural = 0;
        let mut expanded = BTreeSet::new();
        for (position, item) in (0_u32..).zip(read) {
            let (stored, refusal) = match item {
                GraphDirectiveItem::Directive(directive) => {
                    let (graph, node) = self.listed_names(directive);
                    let resolved = batch_limit(directive, &mut structural, &mut expanded)
                        .and_then(|()| self.resolve(directive));
                    let (action, refusal) = match resolved {
                        Ok(action) => (Some(action), None),
                        Err(refusal) => (
                            None,
                            Some(format!(
                                "`{}`: {}",
                                directive.kind.as_str(),
                                refusal.reason()
                            )),
                        ),
                    };

                    (
                        StoredDirective {
                            action,
                            graph,
                            kind: Some(directive.kind),
                            node,
                        },
                        refusal,
                    )
                }
                GraphDirectiveItem::Invalid(invalid) => (
                    StoredDirective::default(),
                    Some(
                        match invalid.reason {
                            InvalidGraphDirectiveReason::TooManyNodes => {
                                "a directive with more than 8 nodes"
                            }
                            _ => "a malformed directive",
                        }
                        .to_string(),
                    ),
                ),
            };
            if let Some(reason) = &refusal {
                match reasons.iter_mut().find(|(known, _)| known == reason) {
                    Some((_, count)) => *count += 1,
                    None => reasons.push((reason.clone(), 1)),
                }
            }
            directives.push(NewOrchestratorDirective {
                detail: refusal.unwrap_or_default(),
                directive: serde_json::to_string(&stored).unwrap_or_default(),
                position,
                state: if stored.action.is_some() {
                    OrchestratorDirectiveState::Pending
                } else {
                    OrchestratorDirectiveState::Refused
                },
            });
        }
        let refused = reasons.iter().map(|(_, count)| count).sum::<usize>() + past_bound;
        let notice = (refused > 0).then(|| {
            let mut lines = vec![format!(
                "The host refused {refused} of this turn's {} graph directive(s):",
                items.len()
            )];
            lines.extend(
                reasons
                    .into_iter()
                    .map(|(reason, count)| format!("- {count} × {reason}")),
            );
            if past_bound > 0 {
                lines.push(format!(
                    "- {past_bound} more past the limit of {} per response",
                    GraphDirective::MAX_PER_RESPONSE
                ));
            }

            lines.join("\n")
        });

        RecordedDirectives { directives, notice }
    }
}

/// Counts `directive` against a response's bounds on structural
/// directives: at most [`GraphDirective::MAX_STRUCTURAL_PER_RESPONSE`] in
/// all, and one expansion per graph.
///
/// # Errors
/// Returns the bound `directive` exceeds.
fn batch_limit(
    directive: &GraphDirective,
    structural: &mut usize,
    expanded: &mut BTreeSet<String>,
) -> Result<(), DirectiveRefusal> {
    if !is_structural(directive.kind) {
        return Ok(());
    }
    if *structural == GraphDirective::MAX_STRUCTURAL_PER_RESPONSE {
        return Err(DirectiveRefusal::TooManyStructural);
    }
    *structural += 1;
    if directive.kind == GraphDirectiveKind::ExpandGraph
        && let Some(handle) = &directive.graph
        && !expanded.insert(handle.clone())
    {
        return Err(DirectiveRefusal::SecondExpansion);
    }

    Ok(())
}

/// Whether directives of `kind` add nodes.
fn is_structural(kind: GraphDirectiveKind) -> bool {
    matches!(
        kind,
        GraphDirectiveKind::StartGraph | GraphDirectiveKind::ExpandGraph
    )
}

/// What a notice says of an answer to `target`, and how the node reads it:
/// a forwarded `message` as the user's own reply, and a written one framed
/// as the orchestrator's.
fn answer_continuation(
    target: &str,
    is_forwarded: bool,
    message: &str,
) -> (String, GraphNodeContinuation) {
    if is_forwarded {
        return (
            format!("Forwarded your message to {target} as its answer."),
            GraphNodeContinuation::Reply {
                attachments: Vec::new(),
                message: message.to_string(),
            },
        );
    }
    let quote = quoted(message);
    // The notice quotes a bounded line; the node's own conversation holds
    // the whole answer.
    let shortened = if quote.ends_with('…') {
        " (shortened here; the node's conversation in the graph view has all of it)"
    } else {
        ""
    };

    (
        format!("Answered {target} for the chat: {quote}{shortened}"),
        GraphNodeContinuation::OrchestratorReply {
            message: message.to_string(),
        },
    )
}

/// `count` nodes, in words.
fn node_count(count: usize) -> String {
    if count == 1 {
        "1 node".to_string()
    } else {
        format!("{count} nodes")
    }
}

/// The identity of the proposal the directive `key` publishes.
fn proposal_id(key: &OrchestratorDirectiveKey) -> String {
    format!(
        "{ORCHESTRATOR_PROPOSAL_PREFIX}{}:{}",
        key.batch_id, key.position
    )
}

/// A session that can run graphs now, as a structural directive captures
/// it.
struct RunnableSession {
    /// The provider and model every node runs with.
    agent: ag_session::AgentSelection,
    /// The session's worktree, whose catalog resolves agents.
    folder: std::path::PathBuf,
    /// The session.
    session_id: SessionId,
}

/// A structural directive's proposal, captured to publish, with the
/// launch that starts it.
struct Publication {
    /// Whether it adds to an existing graph.
    is_expansion: bool,
    /// The launch approval starts.
    launch: StartExecutionGraphRequest,
    /// The resolved proposal state.
    state: GraphProposalState,
}

/// How many nodes of `snapshot`'s graphs still have to run or settle: those
/// pending, queued, running, or waiting for answers, in graphs neither
/// completed nor canceled.
pub(crate) fn unsettled_nodes(snapshot: &SessionGraphSnapshot) -> usize {
    snapshot
        .graphs
        .iter()
        .filter_map(|(_, progress)| progress.as_ref())
        .filter(|progress| {
            !matches!(
                progress.status,
                ExecutionGraphStatus::Completed | ExecutionGraphStatus::Cancelled
            )
        })
        .flat_map(|progress| &progress.nodes)
        .filter(|node| {
            matches!(
                node.status,
                GraphNodeStatus::Pending
                    | GraphNodeStatus::Queued
                    | GraphNodeStatus::Running
                    | GraphNodeStatus::AwaitingAnswers
            )
        })
        .count()
}

/// The graph and revision an `expand_graph` directive adds `proposal` to,
/// with the `request` its nodes read.
struct ExpansionTarget<'a> {
    graph_id: &'a str,
    proposal: &'a GraphProposal,
    request: &'a str,
    revision: NonZeroU64,
}

/// Reads a recorded directive; a row that cannot be read reads as one that
/// names nothing.
pub(crate) fn stored_directive(record: &OrchestratorDirectiveRecord) -> StoredDirective {
    serde_json::from_str(&record.directive).unwrap_or_default()
}

/// Where a recorded directive stands, as a brief reports it.
pub(crate) fn brief_outcome(record: &OrchestratorDirectiveRecord) -> OrchestratorBriefOutcome {
    let stored = stored_directive(record);

    OrchestratorBriefOutcome {
        detail: record.detail.clone(),
        graph: stored.graph,
        kind: stored.kind,
        node: stored.node,
        state: match record.state {
            OrchestratorDirectiveState::Applied | OrchestratorDirectiveState::Confirmed => {
                OrchestratorBriefOutcomeState::Applied
            }
            OrchestratorDirectiveState::Refused => OrchestratorBriefOutcomeState::Refused,
            OrchestratorDirectiveState::Declined => OrchestratorBriefOutcomeState::Declined,
            OrchestratorDirectiveState::Pending
            | OrchestratorDirectiveState::AwaitingConfirmation => {
                OrchestratorBriefOutcomeState::AwaitingConfirmation
            }
        },
    }
}

/// A cancel that waits for the user's confirmation, as a brief's waiting
/// item.
pub(crate) fn confirmation_item(
    record: &OrchestratorDirectiveRecord,
) -> OrchestratorBriefWaitingItem {
    let stored = stored_directive(record);

    OrchestratorBriefWaitingItem {
        graph: stored.graph,
        kind: OrchestratorBriefWaitingKind::Confirmation,
        node: stored.node,
        text: "Canceling this node waits for the user's confirmation in the terminal.".to_string(),
    }
}

/// The action identity of the directive `key`: a UUID derived from its
/// batch and position, so a redelivered directive applies nothing twice.
fn action_id(key: &OrchestratorDirectiveKey) -> String {
    let half = |salt: u8| {
        let mut hasher = DefaultHasher::new();
        (salt, &key.batch_id, key.position).hash(&mut hasher);

        u128::from(hasher.finish())
    };

    uuid::Uuid::from_u128((half(0) << 64) | half(1)).to_string()
}

/// `text` without hidden characters, trimmed.
fn cleaned_text(text: &str) -> String {
    text.chars()
        .filter(|character| !ag_protocol::is_hidden_character(*character))
        .collect::<String>()
        .trim()
        .to_string()
}

/// `text` as a notice may quote it: cleaned, on one line, without code
/// spans, and bounded.
fn quoted(text: &str) -> String {
    let line = cleaned_text(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('`', "'");
    let mut quoted = line.chars().take(NOTICE_TEXT_MAX_CHARS).collect::<String>();
    if quoted.len() < line.len() {
        quoted.push('…');
    }

    quoted
}

/// How a notice names the node `node` of the graph `graph`.
fn target_name(stored: &StoredDirective) -> String {
    match (&stored.node, &stored.graph) {
        (Some(node), Some(graph)) => format!("`{node}` of `{graph}`"),
        (None, Some(graph)) => format!("`{graph}`"),
        _ => "a graph".to_string(),
    }
}

/// What applying one directive came to.
struct Applied {
    /// The account the next brief reports and the notice states.
    detail: String,
    /// Whether the store already moved the directive to its new state.
    is_settled: bool,
    /// Where it stands now.
    state: OrchestratorDirectiveState,
}

impl Applied {
    /// A directive the host applied, with `detail`.
    fn done(detail: String) -> Self {
        Self {
            detail,
            is_settled: false,
            state: OrchestratorDirectiveState::Applied,
        }
    }

    /// A directive the host refused when it applied it, because `reason`.
    fn refused(reason: impl Into<String>) -> Self {
        Self {
            detail: quoted(&reason.into()),
            is_settled: false,
            state: OrchestratorDirectiveState::Refused,
        }
    }
}

impl App {
    /// Refuses every directive a previous run of the application left
    /// pending or waiting for a confirmation, so none is applied or asked
    /// late.
    ///
    /// # Errors
    /// Returns an error when the refusal cannot be recorded, which fails
    /// startup like the other recoveries.
    pub(crate) async fn refuse_leftover_orchestrator_directives(
        repositories: &AppRepositories,
    ) -> Result<(), DbError> {
        repositories
            .session_orchestration()
            .refuse_unsettled_orchestrator_directives(RESTART_REFUSAL)
            .await
            .map(|_| ())
    }

    /// Applies each pending directive of the batch `batch_id` of
    /// `session_id` in the order its turn sent them, writing a notice for
    /// each and recording where it stands. A pending directive of any other
    /// batch stays as it is, so none is applied after a later message. When
    /// the orchestrator reads off, which refused the batch as it persisted
    /// or as it was switched off, nothing applies and the chat says so.
    pub(crate) async fn apply_orchestrator_directives(
        &mut self,
        session_id: &SessionId,
        batch_id: &str,
    ) {
        let is_off = self
            .services
            .db()
            .session_orchestration()
            .load_session_orchestration(session_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|orchestration| !orchestration.is_enabled);
        if is_off {
            self.append_output_for_session(
                session_id,
                &TranscriptNotice::GraphRefused.format(
                    "The orchestrator is off, so the graph directives of the turn that just \
                     finished were not applied.",
                ),
            )
            .await;
            self.settle_orchestrator_batch(session_id, batch_id).await;

            return;
        }
        let pending = match self
            .services
            .db()
            .session_orchestration()
            .orchestrator_directives(session_id, OrchestratorDirectiveState::Pending)
            .await
        {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(%error, "pending orchestrator directives could not be read");

                return;
            }
        };
        // Node directives apply first, in order, then the ones that add
        // nodes, so a batch never makes its own targets stale.
        let (structural, others): (Vec<_>, Vec<_>) = pending
            .iter()
            .filter(|record| record.key.batch_id == batch_id)
            .partition(|record| stored_directive(record).kind.is_some_and(is_structural));
        for record in others.into_iter().chain(structural) {
            Box::pin(self.apply_orchestrator_directive(session_id, record)).await;
        }
        self.settle_orchestrator_batch(session_id, batch_id).await;
    }

    /// Ends the application of the batch `batch_id` of `session_id`: the
    /// chat is drawn again, and an automatic turn that applied nothing no
    /// longer counts toward the automatic turns in a row; a user turn's
    /// batch has none.
    async fn settle_orchestrator_batch(&mut self, session_id: &SessionId, batch_id: &str) {
        self.graph_chat.invalidate();
        if let Err(error) = self
            .services
            .db()
            .session_orchestration()
            .settle_automatic_turn(session_id, batch_id)
            .await
        {
            tracing::warn!(%error, "an automatic turn could not be settled");
        }
    }

    /// Applies one pending directive and records and announces where it
    /// stands.
    async fn apply_orchestrator_directive(
        &mut self,
        session_id: &SessionId,
        record: &OrchestratorDirectiveRecord,
    ) {
        let stored = stored_directive(record);
        let applied = match &stored.action {
            Some(action) => {
                self.apply_directive_action(session_id, &record.key, &stored, action)
                    .await
            }
            None => Applied::refused("the recorded directive could not be read"),
        };
        if !applied.is_settled
            && let Err(error) = self
                .services
                .db()
                .session_orchestration()
                .settle_orchestrator_directive(
                    &record.key,
                    OrchestratorDirectiveState::Pending,
                    applied.state,
                    &applied.detail,
                )
                .await
        {
            tracing::warn!(%error, "an orchestrator directive's outcome could not be recorded");
        }
        let notice = match applied.state {
            OrchestratorDirectiveState::Refused => TranscriptNotice::GraphRefused.format(format!(
                "`{}` on {}: {}",
                stored.kind.map_or("directive", GraphDirectiveKind::as_str),
                target_name(&stored),
                applied.detail
            )),
            _ => TranscriptNotice::Graph.format(&applied.detail),
        };
        self.append_output_for_session(session_id, &notice).await;
    }

    /// Applies `action`, checking first that its target is still the one
    /// the turn saw.
    async fn apply_directive_action(
        &mut self,
        session_id: &SessionId,
        key: &OrchestratorDirectiveKey,
        stored: &StoredDirective,
        action: &DirectiveAction,
    ) -> Applied {
        let target = target_name(stored);
        let action_id = action_id(key);
        match action {
            DirectiveAction::WithdrawNode {
                graph_id,
                node_id,
                revision,
            } => {
                let control = GraphControlRequest {
                    graph_id: graph_id.clone(),
                    revision: *revision,
                };

                self.apply_withdrawal(action_id, control, node_id, &target)
                    .await
            }
            DirectiveAction::CancelNode {
                execution,
                graph_id,
                node_id,
                ..
            } => {
                self.ask_cancel(session_id, graph_id, node_id, execution, &target)
                    .await
            }
            DirectiveAction::AnswerNode {
                execution,
                graph_id,
                is_forwarded,
                message,
                node_id,
                revision,
            } => {
                let (account, kind) = answer_continuation(&target, *is_forwarded, message);
                let request = ContinueGraphNodeRequest {
                    action_id,
                    execution: execution.clone(),
                    graph_id: graph_id.clone(),
                    kind,
                    node_id: node_id.clone(),
                    revision: *revision,
                };

                self.apply_answer(session_id, request, account).await
            }
            DirectiveAction::AcceptOutput { reference } => {
                self.apply_acceptance(session_id, reference, &target).await
            }
            DirectiveAction::StartGraph { proposal, request } => {
                self.apply_start(session_id, key, proposal, request).await
            }
            DirectiveAction::ExpandGraph {
                graph_id,
                proposal,
                request,
                revision,
            } => {
                let target = ExpansionTarget {
                    graph_id,
                    proposal,
                    request,
                    revision: *revision,
                };

                self.apply_expansion(session_id, key, target).await
            }
            DirectiveAction::ResumeGraph { graph_id, revision } => {
                let control = GraphControlRequest {
                    graph_id: graph_id.clone(),
                    revision: *revision,
                };

                self.apply_resume(control, &target).await
            }
            DirectiveAction::ExtendBudget {
                budget_id,
                calls,
                graph_id,
                revision,
            } => {
                let request = ExtendGraphBudgetRequest {
                    action_id,
                    additional_calls: *calls,
                    budget_id: budget_id.clone(),
                    graph: GraphControlRequest {
                        graph_id: graph_id.clone(),
                        revision: *revision,
                    },
                };

                self.extend_graph_budget_from_pool(session_id, key, &target, &request)
                    .await
            }
        }
    }

    /// Starts a new graph of `proposal`'s nodes from the session's pool:
    /// its budget is allotted up to a generated proposal's call limit, less
    /// when the pool has less, but at least one call per node. The proposal
    /// is written and approved in one store step, then launched as an
    /// approved proposal is.
    async fn apply_start(
        &mut self,
        session_id: &SessionId,
        key: &OrchestratorDirectiveKey,
        proposal: &GraphProposal,
        request: &str,
    ) -> Applied {
        let nodes = proposal.nodes.len();
        let session = match self.session_runs_graphs(session_id) {
            Ok(session) => session,
            Err(reason) => return Applied::refused(reason),
        };
        if let Err(reason) = self.unsettled_room(session_id, nodes).await {
            return Applied::refused(reason);
        }
        let orchestration = match self
            .services
            .db()
            .session_orchestration()
            .load_session_orchestration(session_id)
            .await
        {
            Ok(Some(orchestration)) => orchestration,
            Ok(None) => return Applied::refused("the session no longer orchestrates its graphs"),
            Err(error) => return Applied::refused(error.to_string()),
        };
        let limit = orchestration.provider_call_pool_limit;
        let left = limit.saturating_sub(orchestration.provider_call_allotted_count);
        let normal = u64::try_from(GraphProposalLimits::default().provider_calls).unwrap_or(0);
        let calls = normal.min(left);
        if calls < u64::try_from(nodes).unwrap_or(u64::MAX) {
            return Applied::refused(format!(
                "the session's pool has {left} calls left, and a new graph needs at least one per \
                 node; raise it from the graph view"
            ));
        }
        let ordinal = match self.services.launched_graph_ids(session_id).await {
            Ok(launched) => launched.len() + 1,
            Err(error) => return Applied::refused(error),
        };
        let publication = match self
            .directive_state(&session, key, proposal, request, None, calls)
            .await
        {
            Ok(publication) => publication,
            Err(reason) => return Applied::refused(reason),
        };
        let label = proposal
            .target
            .as_ref()
            .and_then(|target| target.label.clone())
            .unwrap_or_default();
        let detail = format!(
            "Started graph {ordinal} \"{}\": {}, {calls} calls ({} of {limit} left). It is \
             `graph-{ordinal}` at revision 1.",
            quoted(&label),
            node_count(nodes),
            left - calls
        );

        self.publish_directive(publication, key, calls, detail)
            .await
    }

    /// Adds `proposal`'s nodes to the graph `graph_id`, while it is still at
    /// the `revision` the brief showed and can take more work, then runs
    /// them as an approved expansion does. Its calls come from the graph's
    /// own budget, not the pool.
    async fn apply_expansion(
        &mut self,
        session_id: &SessionId,
        key: &OrchestratorDirectiveKey,
        target: ExpansionTarget<'_>,
    ) -> Applied {
        let ExpansionTarget {
            graph_id,
            proposal,
            request,
            revision,
        } = target;
        let session = match self.session_runs_graphs(session_id) {
            Ok(session) => session,
            Err(reason) => return Applied::refused(reason),
        };
        if let Err(reason) = self.unsettled_room(session_id, proposal.nodes.len()).await {
            return Applied::refused(reason);
        }
        let candidate = match self.services.proposal_candidates(session_id).await {
            Ok((candidates, _)) => candidates
                .into_iter()
                .find(|candidate| candidate.graph.id == graph_id),
            Err(error) => return Applied::refused(error.to_string()),
        };
        let Some(candidate) = candidate else {
            return Applied::refused("the graph can no longer take more work");
        };
        if candidate.graph.revision != revision {
            return Applied::refused("the graph changed since the chat saw it");
        }
        let (handle, name) = (candidate.handle(), candidate.name());
        let publication = match self
            .directive_state(
                &session,
                key,
                proposal,
                request,
                Some(candidate),
                GraphProposalLimits::default().provider_calls,
            )
            .await
        {
            Ok(publication) => publication,
            Err(reason) => return Applied::refused(reason),
        };
        let next = publication.launch.graph.revision;
        let detail = format!(
            "Added {} to \"{}\"; `{handle}` is now at revision {next}.",
            node_count(proposal.nodes.len()),
            quoted(&name)
        );

        self.publish_directive(publication, key, 0, detail).await
    }

    /// The proposal state a structural directive publishes, captured now:
    /// the session's agent and enabled catalog, the expanded graph's stored
    /// `candidate`, and `calls` for a new graph's budget.
    async fn directive_state(
        &self,
        session: &RunnableSession,
        key: &OrchestratorDirectiveKey,
        proposal: &GraphProposal,
        request: &str,
        candidate: Option<GraphProposalCandidate>,
        calls: impl TryInto<usize>,
    ) -> Result<Publication, String> {
        let is_expansion = candidate.is_some();
        let definitions = self
            .enabled_agent_definitions(&session.folder)
            .await
            .map_err(|error| error.to_string())?;

        DirectivePublication {
            agent: session.agent,
            candidate,
            definitions,
            id: proposal_id(key),
            proposal: proposal.clone(),
            provider_calls: calls.try_into().unwrap_or(0),
            request: request.to_string(),
            session_id: session.session_id.clone(),
        }
        .state()
        .map(|(state, launch)| Publication {
            is_expansion,
            launch,
            state,
        })
    }

    /// Writes and approves `state` with `calls` from the pool in one store
    /// step, recording the directive applied with `detail`, then launches
    /// it as an approved proposal launches.
    async fn publish_directive(
        &mut self,
        publication: Publication,
        key: &OrchestratorDirectiveKey,
        calls: u64,
        detail: String,
    ) -> Applied {
        let Publication {
            is_expansion,
            launch,
            state,
        } = publication;
        let allotment = PoolAllotment {
            calls,
            detail: detail.clone(),
            directive: key.clone(),
        };
        let grant = self
            .services
            .db()
            .graph_proposals()
            .publish(&state, &allotment)
            .await;
        match grant {
            Ok(PoolGrant::Granted { .. }) => {}
            Ok(PoolGrant::Short { left }) => {
                return Applied::refused(format!(
                    "the session's pool has {left} calls left; raise it from the graph view"
                ));
            }
            Ok(PoolGrant::Settled) => return self.settled_directive(key, &state).await,
            Err(error) => return Applied::refused(error.to_string()),
        }
        self.publish_session_change();
        let launched = if is_expansion {
            self.continue_expanded_graph(&launch.graph).await
        } else {
            self.start_api_execution_graph(launch).await
        };
        // The graph is published either way; the record and the notice
        // say it did not start, as the inspector shows.
        let detail = match launched {
            Ok(()) => detail,
            Err(error) => {
                let amended = format!("{detail} It did not start: {}", quoted(&error.to_string()));
                if let Err(error) = self
                    .services
                    .db()
                    .session_orchestration()
                    .settle_orchestrator_directive(
                        key,
                        OrchestratorDirectiveState::Applied,
                        OrchestratorDirectiveState::Applied,
                        &amended,
                    )
                    .await
                {
                    tracing::warn!(%error, "a graph's failed launch could not be recorded");
                }

                amended
            }
        };

        Applied {
            detail,
            is_settled: true,
            state: OrchestratorDirectiveState::Applied,
        }
    }

    /// What a directive another delivery already settled records, so the
    /// notice says where it stands rather than that it just applied.
    async fn settled_directive(
        &self,
        key: &OrchestratorDirectiveKey,
        state: &GraphProposalState,
    ) -> Applied {
        let repository = self.services.db().session_orchestration();
        for recorded in [
            OrchestratorDirectiveState::Applied,
            OrchestratorDirectiveState::Refused,
        ] {
            let found = repository
                .orchestrator_directives(&state.input.session_id, recorded)
                .await
                .ok()
                .and_then(|records| records.into_iter().find(|record| record.key == *key));
            if let Some(record) = found {
                return Applied {
                    detail: record.detail,
                    is_settled: true,
                    state: record.state,
                };
            }
        }

        Applied {
            detail: "Another delivery already settled this directive.".to_string(),
            is_settled: true,
            state: OrchestratorDirectiveState::Refused,
        }
    }

    /// Whether the session can run graphs now, which a `/graph` approval
    /// needs too, or the reason the model reads; checked before anything is
    /// spent, so a graph that cannot run never takes calls from the pool.
    fn session_runs_graphs(&mut self, session_id: &SessionId) -> Result<RunnableSession, String> {
        self.sessions.sync_session_from_handle(session_id);
        let session = self
            .sessions
            .session_for_id(session_id)
            .ok_or_else(|| "the session is not loaded".to_string())?;
        if matches!(
            session.status,
            Status::Draft
                | Status::Review
                | Status::AgentReview
                | Status::Watching
                | Status::InProgress
        ) && !session.is_draft_session()
        {
            return Ok(RunnableSession {
                agent: session.agent,
                folder: session.folder.clone(),
                session_id: session_id.clone(),
            });
        }

        Err(format!(
            "the session cannot run graphs while it is {}",
            session.status.to_string().to_lowercase()
        ))
    }

    /// Whether the session's graphs have room for `adding` more unsettled
    /// nodes, or the reason the model reads, saying how many still fit.
    async fn unsettled_room(&self, session_id: &SessionId, adding: usize) -> Result<(), String> {
        let snapshot = self
            .services
            .session_graph_snapshot(session_id)
            .await
            .map_err(|error| error.to_string())?;
        let unsettled = unsettled_nodes(&snapshot);
        if unsettled + adding > MAX_UNSETTLED_SESSION_NODES {
            return Err(format!(
                "the session's graphs have {unsettled} nodes still to run or settle, and at most \
                 {MAX_UNSETTLED_SESSION_NODES} may, so {} more fit",
                MAX_UNSETTLED_SESSION_NODES.saturating_sub(unsettled)
            ));
        }

        Ok(())
    }

    /// Asks the user to confirm canceling `execution` of `node_id`, unless
    /// the user is already asked about it or it no longer runs, so one
    /// execution never piles up confirmations.
    async fn ask_cancel(
        &self,
        session_id: &SessionId,
        graph_id: &str,
        node_id: &str,
        execution: &GraphExecutionRef,
        target: &str,
    ) -> Applied {
        let awaiting = self
            .services
            .db()
            .session_orchestration()
            .orchestrator_directives(session_id, OrchestratorDirectiveState::AwaitingConfirmation)
            .await;
        let is_asked = match awaiting {
            Ok(awaiting) => awaiting.iter().any(|record| {
                matches!(
                    stored_directive(record).action,
                    Some(DirectiveAction::CancelNode { execution: ref asked, .. })
                        if asked == execution
                )
            }),
            Err(error) => return Applied::refused(error.to_string()),
        };
        if is_asked {
            return Applied::refused("the user is already asked to confirm this cancel");
        }
        if !self.runs_execution(graph_id, node_id, execution).await {
            return Applied::refused("the node is no longer running");
        }

        Applied {
            detail: format!(
                "The chat asks to cancel {target}, which is running. Confirm or decline it in the \
                 terminal."
            ),
            is_settled: false,
            state: OrchestratorDirectiveState::AwaitingConfirmation,
        }
    }

    /// Withdraws `node_id`, which never started, and its unstarted
    /// dependents, under `action_id`.
    async fn apply_withdrawal(
        &mut self,
        action_id: String,
        graph: GraphControlRequest,
        node_id: &str,
        target: &str,
    ) -> Applied {
        let graph_id = graph.graph_id.clone();
        let mutation = SessionMutation::WithdrawExecutionGraphNode {
            request: WithdrawGraphNodeRequest {
                action_id,
                actor: ORCHESTRATOR_ACTOR.to_string(),
                graph,
                node_id: node_id.to_string(),
            },
        };
        if let Err(error) = self.admit_orchestrator_mutation(mutation).await {
            return Applied::refused(error.to_string());
        }
        let definition = self
            .services
            .db()
            .graphs()
            .load_graph(&graph_id, None)
            .await;
        let progress = self.services.execution_graph_progress(&graph_id).await;
        let account = withdrawal_notice(
            definition.ok().flatten().as_ref(),
            progress.ok().flatten().as_ref(),
            node_id,
            code_node_name,
        );

        Applied::done(format!("{account} The chat asked for this in {target}."))
    }

    /// Sends `request`'s answer to the execution that asked, while it still
    /// waits for one, and gives `account` of it.
    async fn apply_answer(
        &mut self,
        session_id: &SessionId,
        request: ContinueGraphNodeRequest,
        account: String,
    ) -> Applied {
        let waits = self
            .services
            .session_graph_snapshot(session_id)
            .await
            .map(|snapshot| {
                self.services
                    .awaiting_nodes_in(&snapshot)
                    .iter()
                    .any(|node| node.execution == request.execution)
            });
        match waits {
            Ok(true) => {}
            Ok(false) => return Applied::refused("the node no longer waits for this answer"),
            Err(error) => return Applied::refused(error.to_string()),
        }
        let mutation = SessionMutation::ContinueExecutionGraphNode {
            request: Box::new(request),
        };
        if let Err(error) = self.admit_orchestrator_mutation(mutation).await {
            return Applied::refused(error.to_string());
        }

        Applied::done(account)
    }

    /// Accepts the exact output version `reference`, while it still waits
    /// for acceptance.
    async fn apply_acceptance(
        &mut self,
        session_id: &SessionId,
        reference: &GraphResultRef,
        target: &str,
    ) -> Applied {
        let waits = match self.services.session_graph_snapshot(session_id).await {
            Ok(snapshot) => self
                .services
                .awaiting_outputs_in(&snapshot)
                .await
                .map(|outputs| {
                    outputs
                        .iter()
                        .any(|(output, _)| output.reference == *reference)
                }),
            Err(error) => Err(error.to_string()),
        };
        match waits {
            Ok(true) => {}
            Ok(false) => return Applied::refused("the output no longer waits for acceptance"),
            Err(error) => return Applied::refused(error),
        }
        let mutation = SessionMutation::AcceptExecutionGraphResult {
            reference: Box::new(reference.clone()),
        };
        if let Err(error) = self.admit_orchestrator_mutation(mutation).await {
            return Applied::refused(error.to_string());
        }

        Applied::done(format!(
            "Accepted output `{}` of {target}, as you asked.",
            reference.output_name
        ))
    }

    /// Resumes `graph`, while it is still paused at the revision the turn
    /// saw.
    async fn apply_resume(&mut self, graph: GraphControlRequest, target: &str) -> Applied {
        match self
            .services
            .execution_graph_progress(&graph.graph_id)
            .await
        {
            Ok(Some(progress))
                if progress.status == ExecutionGraphStatus::Paused
                    && progress.revision == graph.revision => {}
            Ok(_) => {
                return Applied::refused(
                    "the graph is no longer paused at the revision the chat saw",
                );
            }
            Err(error) => return Applied::refused(error.to_string()),
        }
        let mutation = SessionMutation::ResumeExecutionGraph {
            request: ResumeExecutionGraphRequest { graph },
        };
        if let Err(error) = self.admit_orchestrator_mutation(mutation).await {
            return Applied::refused(error.to_string());
        }

        Applied::done(format!("Resumed {target}."))
    }

    /// Adds a directive's calls from the session's pool to a graph's
    /// budget. It does not go through the command gateway's budget
    /// mutation, because the pool, the extension, and the directive's state
    /// change in one store transaction, but it makes the same checks: a
    /// completed graph takes no calls. A grant hands the calls to the
    /// graph's live driver and tells paired devices to refetch.
    async fn extend_graph_budget_from_pool(
        &mut self,
        session_id: &SessionId,
        key: &OrchestratorDirectiveKey,
        target: &str,
        request: &ExtendGraphBudgetRequest,
    ) -> Applied {
        match self
            .services
            .execution_graph_progress(&request.graph.graph_id)
            .await
        {
            Ok(Some(progress)) if progress.status != ExecutionGraphStatus::Completed => {}
            Ok(_) => return Applied::refused("the graph has completed and needs no more calls"),
            Err(error) => return Applied::refused(error.to_string()),
        }
        let detail = format!(
            "Added {} calls to {target} from the session's pool.",
            request.additional_calls
        );
        let grant = self
            .services
            .db()
            .session_orchestration()
            .extend_graph_budget_from_pool(key, session_id, request, &detail)
            .await;
        match grant {
            Ok(PoolGrant::Granted { left }) => {
                self.services.add_live_budget_calls(
                    &request.graph.graph_id,
                    &request.budget_id,
                    request.additional_calls,
                );
                self.publish_session_change();

                Applied {
                    detail: format!("{detail} {left} calls are left in the pool."),
                    is_settled: true,
                    state: OrchestratorDirectiveState::Applied,
                }
            }
            Ok(PoolGrant::Short { left }) => Applied::refused(format!(
                "the session's pool has {left} calls left; raise it from the graph view"
            )),
            Ok(PoolGrant::Settled) => Applied {
                detail,
                is_settled: true,
                state: OrchestratorDirectiveState::Applied,
            },
            Err(error) => Applied::refused(error.to_string()),
        }
    }

    /// The oldest cancel of `session_id` that waits for the user's
    /// confirmation, with the question the terminal asks. A cancel whose
    /// execution has since ended is closed as moot instead of being asked.
    pub(crate) async fn pending_orchestrator_confirmation(
        &self,
        session_id: &SessionId,
    ) -> Option<(OrchestratorDirectiveKey, String)> {
        let awaiting = self
            .services
            .db()
            .session_orchestration()
            .orchestrator_directives(session_id, OrchestratorDirectiveState::AwaitingConfirmation)
            .await
            .ok()?;
        for record in awaiting {
            let stored = stored_directive(&record);
            let Some(DirectiveAction::CancelNode {
                execution,
                graph_id,
                in_own_worktree,
                node_id,
                ..
            }) = &stored.action
            else {
                continue;
            };
            if !self.runs_execution(graph_id, node_id, execution).await {
                self.close_moot_cancel(session_id, &record.key, &stored)
                    .await;

                continue;
            }
            let worktree = if *in_own_worktree {
                let open_pull_requests = self
                    .stay_open_clause(session_id.as_str(), Some((graph_id, node_id)))
                    .await;

                format!(
                    " {OWNED_WORKTREE_CANCEL_DROPS}.{}",
                    if open_pull_requests.is_empty() {
                        String::new()
                    } else {
                        format!(" {open_pull_requests}")
                    }
                )
            } else {
                String::new()
            };

            return Some((
                record.key,
                format!(
                    "The session's chat asks to cancel {}, which is running. Canceling stops its \
                     turn, which then produces no result.{worktree}",
                    target_name(&stored)
                ),
            ));
        }

        None
    }

    /// Whether `node_id` of `graph_id` still runs, or waits to run,
    /// `execution` as its latest execution, so canceling it means something.
    async fn runs_execution(
        &self,
        graph_id: &str,
        node_id: &str,
        execution: &GraphExecutionRef,
    ) -> bool {
        self.services
            .execution_graph_progress(graph_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|progress| {
                progress.nodes.iter().any(|node| {
                    node.node_id == node_id
                        && node.executions.last() == Some(execution)
                        && matches!(
                            node.status,
                            GraphNodeStatus::Queued | GraphNodeStatus::Running
                        )
                })
            })
    }

    /// Closes the cancel `key` of `session_id`, whose execution ended while
    /// it waited for the user, so nothing is asked or reported as kept.
    async fn close_moot_cancel(
        &self,
        session_id: &SessionId,
        key: &OrchestratorDirectiveKey,
        stored: &StoredDirective,
    ) {
        let detail = format!(
            "Closed the chat's request to cancel {}: it stopped running before you answered, so \
             there is nothing to cancel.",
            target_name(stored)
        );
        match self
            .services
            .db()
            .session_orchestration()
            .settle_orchestrator_directive(
                key,
                OrchestratorDirectiveState::AwaitingConfirmation,
                OrchestratorDirectiveState::Refused,
                &detail,
            )
            .await
        {
            Ok(true) => {
                self.append_output_for_session(
                    session_id,
                    &TranscriptNotice::Graph.format(&detail),
                )
                .await;
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%error, "a moot orchestrator cancel could not be closed");
            }
        }
    }

    /// Applies the user's answer to the open orchestrator cancel
    /// confirmation and returns to the session view.
    pub(crate) async fn answer_orchestrator_cancel(&mut self, is_confirmed: bool) {
        if let AppMode::Confirmation {
            restore_view: Some(restore_view),
            ..
        } = &self.mode
        {
            self.mode = restore_view.clone().into_view_mode();
        }
        let Some((session_id, confirmation)) = self.graph_chat.take_asked() else {
            return;
        };
        let key = OrchestratorDirectiveKey {
            batch_id: confirmation.batch_id,
            position: confirmation.position,
        };
        self.decide_orchestrator_cancel(&session_id, &key, is_confirmed)
            .await;
    }

    /// Applies the user's answer to the cancel `key` of `session_id`
    /// waits for: a confirmation cancels exactly the execution the chat
    /// saw running, and anything else declines it. Each answer counts once.
    pub(crate) async fn decide_orchestrator_cancel(
        &mut self,
        session_id: &SessionId,
        key: &OrchestratorDirectiveKey,
        is_confirmed: bool,
    ) {
        let repository = self.services.db().session_orchestration();
        let Some(record) = repository
            .orchestrator_directives(session_id, OrchestratorDirectiveState::AwaitingConfirmation)
            .await
            .ok()
            .and_then(|awaiting| awaiting.into_iter().find(|record| record.key == *key))
        else {
            return;
        };
        let stored = stored_directive(&record);
        if let Some(DirectiveAction::CancelNode {
            execution,
            graph_id,
            node_id,
            ..
        }) = &stored.action
            && !self.runs_execution(graph_id, node_id, execution).await
        {
            self.close_moot_cancel(session_id, key, &stored).await;
            self.graph_chat.invalidate();

            return;
        }
        let target = target_name(&stored);
        let (state, detail) = match (&stored.action, is_confirmed) {
            (
                Some(DirectiveAction::CancelNode {
                    execution,
                    graph_id,
                    node_id,
                    revision,
                    ..
                }),
                true,
            ) => {
                let mutation = SessionMutation::CancelExecutionGraphNode {
                    request: Box::new(ag_session::CancelGraphNodeRequest {
                        execution: execution.clone(),
                        graph: GraphControlRequest {
                            graph_id: graph_id.clone(),
                            revision: *revision,
                        },
                        node_id: node_id.clone(),
                    }),
                };
                // The user's confirmation, which said what the cancel drops,
                // lets the worktree of exactly this execution go with it, as
                // the inspector's cancel does.
                self.confirm_orchestrator_owner_cancel(graph_id, node_id, execution)
                    .await;
                // The user's confirmation admits the cancel, not the chat.
                let admitted = Box::pin(self.admit_session_command(SessionCommand::new(
                    CommandInitiator::SessionView,
                    CommandDelivery::Admission {
                        request: mutation,
                        response_tx: None,
                    },
                )))
                .await;
                match admitted {
                    Ok(()) => (
                        OrchestratorDirectiveState::Confirmed,
                        format!("Canceled {target}, as you confirmed."),
                    ),
                    Err(error) => (
                        OrchestratorDirectiveState::Refused,
                        format!("`cancel_node` on {target}: {}", quoted(&error.to_string())),
                    ),
                }
            }
            _ => (
                OrchestratorDirectiveState::Declined,
                format!("Kept {target} running, as you chose."),
            ),
        };
        let notice = if state == OrchestratorDirectiveState::Refused {
            TranscriptNotice::GraphRefused.format(&detail)
        } else {
            TranscriptNotice::Graph.format(&detail)
        };
        if let Err(error) = self
            .services
            .db()
            .session_orchestration()
            .settle_orchestrator_directive(
                key,
                OrchestratorDirectiveState::AwaitingConfirmation,
                state,
                &detail,
            )
            .await
        {
            tracing::warn!(%error, "an orchestrator cancel's answer could not be recorded");
        }
        self.append_output_for_session(session_id, &notice).await;
        self.graph_chat.invalidate();
    }

    /// Records the user's confirmed cancel of `node_id` of `graph_id` in
    /// the worktree ledger, as the inspector's cancel does, while its latest
    /// execution is still `execution`.
    async fn confirm_orchestrator_owner_cancel(
        &self,
        graph_id: &str,
        node_id: &str,
        execution: &GraphExecutionRef,
    ) {
        let definition = self.services.db().graphs().load_graph(graph_id, None).await;
        let progress = self.services.execution_graph_progress(graph_id).await;
        if let (Ok(Some(graph)), Ok(Some(progress))) = (definition, progress)
            && let Some(node) = graph.nodes.iter().find(|node| node.id == node_id)
            && let Some(state) = progress.nodes.iter().find(|state| {
                state.node_id == node_id && state.executions.last() == Some(execution)
            })
        {
            self.confirm_owner_cancel(node, state);
        }
    }

    /// Admits `mutation` through the command gateway as the session's
    /// orchestrator.
    async fn admit_orchestrator_mutation(
        &mut self,
        mutation: SessionMutation,
    ) -> Result<(), SessionError> {
        Box::pin(self.admit_session_command(SessionCommand::new(
            CommandInitiator::Orchestrator,
            CommandDelivery::Admission {
                request: mutation,
                response_tx: None,
            },
        )))
        .await
    }
}

#[cfg(test)]
#[path = "orchestrator_test.rs"]
pub(crate) mod tests;
