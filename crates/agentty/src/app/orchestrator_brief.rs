//! The status brief that a user chat turn or an automatic turn of an
//! orchestrated session reads, and the scope of targets that turn's graph
//! directives may name.
//!
//! A session orchestrates its graphs once the approval of its first graph
//! proposal switched orchestration on. Each user chat turn of such a
//! session then carries a brief, and so does each automatic turn, built at
//! turn start from this session's own graphs only: the graphs a new graph
//! request may extend, with their nodes as the inspector projects them, what
//! waits for a reply, the session document's newest entries, the agent catalog,
//! and the shared limits. Every string from a node, a note, a question, an
//! error, or a repository agent is untrusted; the adapter that renders the
//! brief strips hidden characters and escapes it. The scope keeps exactly the
//! handles and identifiers the bounded brief lists, so a directive can name
//! nothing the turn was not shown.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ag_protocol::{
    GraphDirective, GraphDirectiveItem, GraphDirectiveKind, OrchestratorBrief,
    OrchestratorBriefAgent, OrchestratorBriefCount, OrchestratorBriefEvent, OrchestratorBriefGraph,
    OrchestratorBriefLimits, OrchestratorBriefNode, OrchestratorBriefNote,
    OrchestratorBriefOutcome, OrchestratorBriefWaitingItem,
};
use ag_session::{
    AgentDefinitionSummary, DirectiveNodeRefusal, EnvId, ExecutionGraphProgress,
    ExecutionGraphStatus, GraphBlockedReason, GraphExecutionRef, GraphNodeProgress,
    GraphNodeStatus, GraphProposalCandidate, GraphResultRef, GraphWorkspaceAccess, NodePullRequest,
    NodePullRequestLine, NodeStackPlace, SessionDocumentAuthor, SessionDocumentEntry, SessionError,
    TASK_WORKTREE_LIMIT,
};
use ag_worker::GraphWriterUse;
use async_trait::async_trait;

use crate::app::AppServices;
use crate::app::automatic_turn::AUTOMATIC_DIRECTIVE_KINDS;
use crate::app::graph_reply::PendingGraphReply;
use crate::app::graph_snapshot::SessionGraphSnapshot;
use crate::app::orchestration_event::{brief_event, node_target};
use crate::app::orchestrator::{brief_outcome, confirmation_item};
use crate::domain::session::SessionId;
use crate::infra::db::{
    DbError, OrchestrationEventRecord, OrchestratorDirectiveState, ReportedOrchestratorDirective,
    SessionOrchestration,
};
use crate::presentation::execution_graph::blocked_reason_labels;

/// Directive kinds the host applies: every kind.
pub(crate) const APPLIED_DIRECTIVE_KINDS: &[GraphDirectiveKind] = &[
    GraphDirectiveKind::StartGraph,
    GraphDirectiveKind::ExpandGraph,
    GraphDirectiveKind::WithdrawNode,
    GraphDirectiveKind::CancelNode,
    GraphDirectiveKind::AnswerNode,
    GraphDirectiveKind::AcceptOutput,
    GraphDirectiveKind::ResumeGraph,
    GraphDirectiveKind::ExtendBudget,
];

/// Builds the brief of an orchestrator turn, for the session worker.
#[async_trait]
pub(crate) trait OrchestratorBriefSource: Send + Sync {
    /// Returns the brief and its scope for a user chat turn of
    /// `session_id` whose agents resolve in `folder`, or `None` when the
    /// session does not orchestrate its graphs or its status cannot be
    /// read, so the turn runs as a plain chat turn.
    async fn orchestrator_turn(
        &self,
        session_id: &SessionId,
        folder: &Path,
    ) -> Option<OrchestratorTurn>;

    /// Returns the brief and its scope for the automatic turn `batch_id`
    /// of `session_id`: it lists the events the turn holds and offers only
    /// the directives an automatic turn may send. `None` as for a user
    /// turn.
    async fn automatic_turn(
        &self,
        session_id: &SessionId,
        folder: &Path,
        batch_id: &str,
    ) -> Option<OrchestratorTurn>;

    /// Names, as `[Graph]` notices name nodes, the queued and running graph
    /// nodes of `session_id` that write in its session worktree, which a
    /// read-only orchestrator turn waits for. Empty when none does or the
    /// graphs cannot be read, so the wait notice names no one.
    async fn session_worktree_writers(&self, session_id: &SessionId) -> Vec<String>;
}

/// Which events a brief lists.
#[derive(Clone, Copy)]
enum BriefEvents<'a> {
    /// The events no turn claimed, or that an automatic turn released, for
    /// a user turn, which claims them when it persists.
    Unclaimed,
    /// The events the automatic turn of this batch holds.
    Held(&'a str),
}

/// A brief and the scope of the turn that reads it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OrchestratorTurn {
    /// The report the turn reads.
    pub(crate) brief: OrchestratorBrief,
    /// What the turn's directives may name.
    pub(crate) scope: OrchestratorScope,
}

/// The targets one orchestrator turn's directives may name: exactly the
/// graph handles, node identifiers, and agent identifiers its brief lists,
/// each with what the brief showed of it, and the directive kinds the host
/// applies on it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct OrchestratorScope {
    /// Agents the brief listed.
    pub(crate) agent_ids: BTreeSet<String>,
    /// Graphs the brief listed, by handle.
    pub(crate) graphs: BTreeMap<String, ScopedGraph>,
    /// Directive kinds the host applies on the turn.
    pub(crate) kinds: Vec<GraphDirectiveKind>,
    /// Whether the turn answers a message the user wrote, which accepting
    /// an output needs.
    pub(crate) is_user_turn: bool,
    /// The message a forwarding answer may send: only a message the user
    /// wrote, verbatim, and only while no later message was steered into
    /// the turn.
    pub(crate) forwardable: Option<ForwardableMessage>,
    /// Directives the brief reported, with the state it reported.
    pub(crate) reported: Vec<ReportedOrchestratorDirective>,
    /// Settlement events the brief showed, which the turn claims.
    pub(crate) events: Vec<i64>,
    /// The batch of an automatic turn, chosen when it was queued: its
    /// events carry it from then on, and its directives carry it too.
    /// `None` for a user turn, whose batch is chosen when it persists.
    pub(crate) automatic_batch: Option<String>,
}

/// The message of a user's turn a forwarding answer may send, until a
/// later message is steered into the turn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ForwardableMessage {
    /// The steering count when the turn started.
    pub(crate) steered_at_start: u64,
    /// The session's steering count.
    pub(crate) steered: SteeredPrompts,
    /// The message, as the user wrote it.
    pub(crate) text: String,
}

impl ForwardableMessage {
    /// The message, unless a later one was steered into the turn since it
    /// started, so it no longer is what the user last said.
    pub(crate) fn unsteered(&self) -> Option<&str> {
        (self.steered.count() == self.steered_at_start).then_some(self.text.as_str())
    }
}

/// What a session worker's user chat turns and automatic turns need when
/// the session orchestrates its graphs.
#[derive(Clone)]
pub(crate) struct TurnOrchestration {
    /// Builds the status brief of a user chat turn or an automatic turn.
    pub(crate) briefs: Arc<dyn OrchestratorBriefSource>,
    /// Counts the prompts steered into the session's running turns, so a
    /// turn can tell that a later message reached it.
    pub(crate) steered: SteeredPrompts,
}

impl TurnOrchestration {
    /// Orchestration whose briefs come from `briefs`, with nothing steered
    /// yet.
    pub(crate) fn new(briefs: Arc<dyn OrchestratorBriefSource>) -> Self {
        Self {
            briefs,
            steered: SteeredPrompts::default(),
        }
    }
}

/// How many prompts were steered into a session's running turns.
#[derive(Clone, Debug, Default)]
pub(crate) struct SteeredPrompts(Arc<AtomicU64>);

impl SteeredPrompts {
    /// Prompts steered so far.
    pub(crate) fn count(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    /// Counts one more steered prompt.
    pub(crate) fn record(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl PartialEq for SteeredPrompts {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SteeredPrompts {}

/// One graph a brief listed, under its handle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ScopedGraph {
    /// The graph's only budget, which an extension adds to, if it has
    /// exactly one.
    pub(crate) budget_id: Option<String>,
    /// The host's identity of the graph.
    pub(crate) graph_id: String,
    /// Nodes the brief listed, by identifier.
    pub(crate) nodes: BTreeMap<String, ScopedNode>,
    /// Revision the brief showed.
    pub(crate) revision: NonZeroU64,
    /// Status the brief showed.
    pub(crate) status: ExecutionGraphStatus,
}

/// One node a brief listed, as it showed it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ScopedNode {
    /// Its latest execution, if it started.
    pub(crate) execution: Option<GraphExecutionRef>,
    /// Whether it works in a standalone worktree of its own.
    pub(crate) in_own_worktree: bool,
    /// Whether it is a top-level node, which a node an expansion adds may
    /// be a step of.
    pub(crate) is_top_level: bool,
    /// The one output a node an expansion adds may read, when it has
    /// exactly one.
    pub(crate) output: Option<String>,
    /// Its outputs the brief listed as waiting for acceptance.
    pub(crate) outputs: Vec<GraphResultRef>,
    /// The execution whose question the brief listed as waiting.
    pub(crate) question: Option<GraphExecutionRef>,
    /// Status the brief showed.
    pub(crate) status: GraphNodeStatus,
}

/// What a waiting item of a node asks for, as the brief lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum WaitTarget {
    /// The exact output version that waits for acceptance.
    Output(Box<GraphResultRef>),
    /// The exact execution that waits for an answer.
    Question(GraphExecutionRef),
}

/// One waiting item a brief shows, with what it targets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefWaiting {
    /// The identity of the item's graph, if it has one.
    pub(crate) graph_id: Option<String>,
    /// The item as the brief shows it, before its graph handle is filled.
    pub(crate) item: OrchestratorBriefWaitingItem,
    /// What a directive acting on the item targets, if one may.
    pub(crate) target: Option<WaitTarget>,
}

/// Why a directive names something its turn may not act on, or asks for
/// what its target no longer allows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DirectiveRefusal {
    /// The extension asks for a number of calls out of range.
    CallsOutOfRange,
    /// The answer is empty or too long.
    InvalidAnswer,
    /// The host does not apply the directive's kind yet.
    KindUnavailable,
    /// The graph has no single budget to extend.
    NoBudget,
    /// No output of the node waits for acceptance.
    NoOutput,
    /// The node does not wait for an answer.
    NoQuestion,
    /// The node is neither queued nor running.
    NodeNotRunning,
    /// The node started, so it can no longer be withdrawn.
    NodeStarted,
    /// The graph is not paused.
    NotPaused,
    /// Several outputs of the node wait for acceptance.
    SeveralOutputs,
    /// The graph completed or was canceled.
    SettledGraph,
    /// A node names an agent the brief did not list.
    UnknownAgent,
    /// The directive names a graph the brief did not list, or none.
    UnknownGraph,
    /// The directive names a node its graph did not list, or none.
    UnknownNode,
    /// A `start_graph` directive names an existing graph.
    UnexpectedGraph,
    /// A forwarding answer has no message of the user's to forward: the
    /// turn answers questions, or a later message was steered into it.
    NotForwardable,
    /// Only a turn answering the user's own message may do this.
    UserTurnOnly,
    /// A structural directive's nodes do not fit.
    Nodes(DirectiveNodeRefusal),
    /// The response already sent the most structural directives.
    TooManyStructural,
    /// The response already expands this graph.
    SecondExpansion,
    /// The user's message is longer than a graph request may be.
    RequestTooLong,
}

impl DirectiveRefusal {
    /// How the transcript explains the refusal.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::CallsOutOfRange => "it asks for a number of calls outside 1 to 100",
            Self::InvalidAnswer => "its answer is empty or longer than 2048 bytes",
            Self::KindUnavailable => "the host does not apply this kind of directive yet",
            Self::NoBudget => "the graph has no single budget to extend",
            Self::NoOutput => "no output of the node waits for acceptance",
            Self::NoQuestion => "the node does not wait for an answer",
            Self::NodeNotRunning => "the node is neither queued nor running",
            Self::NodeStarted => "the node started, so it can only be canceled",
            Self::NotPaused => "the graph is not paused",
            Self::SeveralOutputs => {
                "several outputs of the node wait; accept them from the graph view"
            }
            Self::SettledGraph => "the graph completed or was canceled",
            Self::UnknownAgent => "it names an agent the status did not list",
            Self::UnknownGraph => "it names a graph the status did not list",
            Self::UnknownNode => "it names a node the status did not list",
            Self::UnexpectedGraph => "a new graph names no existing graph",
            Self::NotForwardable => {
                "only a message the user wrote in this turn, unchanged, can be forwarded; write \
                 the answer in `text` instead"
            }
            Self::UserTurnOnly => "only a turn answering your own message may do this",
            Self::Nodes(refusal) => refusal.reason(),
            Self::TooManyStructural => {
                "at most 2 `start_graph` or `expand_graph` directives fit in one response"
            }
            Self::SecondExpansion => "one `expand_graph` per graph fits in one response",
            Self::RequestTooLong => "the message is longer than a graph's request may be",
        }
    }
}

/// The directives of a turn's response the host reads: at most
/// [`GraphDirective::MAX_PER_RESPONSE`], in order, with how many past that
/// bound it counts without reading.
pub(crate) fn turn_directives(items: &[GraphDirectiveItem]) -> (&[GraphDirectiveItem], usize) {
    let read = items.len().min(GraphDirective::MAX_PER_RESPONSE);

    (&items[..read], items.len() - read)
}

impl OrchestratorScope {
    /// Returns the graph a directive's handle names, as the brief showed it.
    pub(crate) fn graph(&self, handle: &str) -> Option<&ScopedGraph> {
        self.graphs.get(handle)
    }

    /// Checks that `directive` uses a kind the turn may use and names only
    /// targets its brief listed. Whether the targets still accept the
    /// action is for the host to check when it applies the directive.
    ///
    /// # Errors
    /// Returns the first reason the directive is refused.
    pub(crate) fn check(&self, directive: &GraphDirective) -> Result<(), DirectiveRefusal> {
        if !self.kinds.contains(&directive.kind) {
            return Err(DirectiveRefusal::KindUnavailable);
        }
        if directive.kind == GraphDirectiveKind::StartGraph {
            if directive.graph.is_some() {
                return Err(DirectiveRefusal::UnexpectedGraph);
            }
        } else {
            let graph = directive
                .graph
                .as_deref()
                .and_then(|handle| self.graph(handle))
                .ok_or(DirectiveRefusal::UnknownGraph)?;
            let names_node = matches!(
                directive.kind,
                GraphDirectiveKind::WithdrawNode
                    | GraphDirectiveKind::CancelNode
                    | GraphDirectiveKind::AnswerNode
                    | GraphDirectiveKind::AcceptOutput
            );
            if names_node
                && !directive
                    .node
                    .as_ref()
                    .is_some_and(|node| graph.nodes.contains_key(node))
            {
                return Err(DirectiveRefusal::UnknownNode);
            }
        }
        if directive
            .nodes
            .iter()
            .any(|node| !self.agent_ids.contains(&node.agent_id))
        {
            return Err(DirectiveRefusal::UnknownAgent);
        }

        Ok(())
    }

    /// Keeps exactly what `brief` lists, after its bounds: of `graphs`, by
    /// handle, the listed graphs and their listed nodes, and of `targets`,
    /// aligned with the waiting items before the bounds, the targets of the
    /// items still listed.
    fn of(
        brief: &OrchestratorBrief,
        mut graphs: BTreeMap<String, ScopedGraph>,
        targets: &[Option<WaitTarget>],
        reported: Vec<ReportedOrchestratorDirective>,
    ) -> Self {
        let mut scoped = BTreeMap::new();
        // Every listed graph has its scope, since both come from the same
        // sources.
        scoped.extend(brief.graphs.iter().filter_map(|listed| {
            let mut graph = graphs.remove(&listed.handle)?;
            graph
                .nodes
                .retain(|id, _| listed.nodes.iter().any(|node| node.id == *id));

            Some((listed.handle.clone(), graph))
        }));
        for (item, target) in brief.waiting.iter().zip(targets) {
            if let (Some(handle), Some(node_id), Some(target)) = (&item.graph, &item.node, target)
                && let Some(node) = scoped
                    .get_mut(handle)
                    .and_then(|graph| graph.nodes.get_mut(node_id))
            {
                match target {
                    WaitTarget::Output(reference) => node.outputs.push((**reference).clone()),
                    WaitTarget::Question(execution) => node.question = Some(execution.clone()),
                }
            }
        }

        Self {
            agent_ids: brief.agents.iter().map(|agent| agent.id.clone()).collect(),
            graphs: scoped,
            forwardable: None,
            is_user_turn: false,
            kinds: brief.directive_kinds.clone(),
            reported,
            events: Vec::new(),
            automatic_batch: None,
        }
    }
}

/// What the host read for one brief.
pub(crate) struct BriefSources {
    /// Agents of the session's catalog.
    pub(crate) agents: Vec<AgentDefinitionSummary>,
    /// The batch of the automatic turn the brief is for; `None` for a user
    /// turn.
    pub(crate) automatic_batch: Option<String>,
    /// Cancels that wait for the user's confirmation, as waiting items.
    pub(crate) confirmations: Vec<OrchestratorBriefWaitingItem>,
    /// Newest entries of the session document, oldest first.
    pub(crate) entries: Vec<SessionDocumentEntry>,
    /// The graphs a new graph request may extend, in creation order.
    pub(crate) graphs: Vec<BriefGraph>,
    /// Whether a graph changed while the host read it.
    pub(crate) is_partial: bool,
    /// Graphs the candidate selection left out.
    pub(crate) omitted_graphs: usize,
    /// What settled since a turn last claimed it, oldest first, with each
    /// event's identity.
    pub(crate) events: Vec<(i64, OrchestratorBriefEvent)>,
    /// Unclaimed events past those read, which a later brief shows.
    pub(crate) omitted_events: u64,
    /// The session's pool and turns.
    pub(crate) orchestration: SessionOrchestration,
    /// Where the directives no brief reported yet stand, oldest first.
    pub(crate) outcomes: Vec<OrchestratorBriefOutcome>,
    /// The directives those outcomes report, with their states.
    pub(crate) reported: Vec<ReportedOrchestratorDirective>,
    /// What waits for a reply, in the order it arose.
    pub(crate) waiting: Vec<BriefWaiting>,
    /// Task worktrees the session keeps.
    pub(crate) worktrees: usize,
    /// The shared writer pool's use.
    pub(crate) writers: GraphWriterUse,
}

/// One candidate graph with its live projection.
pub(crate) struct BriefGraph {
    /// Its budgets' identities.
    pub(crate) budget_ids: Vec<String>,
    /// Provider calls its budgets have left.
    pub(crate) calls_left: u64,
    /// The candidate, with its ordinal, label, and snapshot.
    pub(crate) candidate: GraphProposalCandidate,
    /// Its nodes as the inspector projects them.
    pub(crate) progress: ExecutionGraphProgress,
    /// The host's account of each node's pull request, by node id; a node
    /// whose branch has none is not listed.
    pub(crate) pull_requests: BTreeMap<String, String>,
}

impl BriefSources {
    /// Builds the bounded brief and the scope of what it lists.
    pub(crate) fn into_turn(self) -> OrchestratorTurn {
        let handles = self
            .graphs
            .iter()
            .map(|graph| (graph.candidate.graph.id.clone(), graph.candidate.handle()))
            .collect::<BTreeMap<_, _>>();
        let scoped = self
            .graphs
            .iter()
            .map(|graph| (graph.candidate.handle(), scoped_graph(graph)))
            .collect::<BTreeMap<_, _>>();
        let targets = self
            .waiting
            .iter()
            .map(|waiting| waiting.target.clone())
            .collect::<Vec<_>>();
        let writers_waiting = self
            .graphs
            .iter()
            .flat_map(|graph| &graph.progress.nodes)
            .filter(|node| {
                node.blocked
                    .iter()
                    .any(|reason| matches!(reason, GraphBlockedReason::WriterCapacity { .. }))
            })
            .count();
        let event_ids = self.events.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let brief = OrchestratorBrief {
            agents: self
                .agents
                .into_iter()
                .map(|agent| OrchestratorBriefAgent {
                    description: agent.description,
                    id: agent.id,
                })
                .collect(),
            directive_kinds: if self.automatic_batch.is_some() {
                AUTOMATIC_DIRECTIVE_KINDS.to_vec()
            } else {
                APPLIED_DIRECTIVE_KINDS.to_vec()
            },
            graphs: self.graphs.into_iter().map(brief_graph).collect(),
            is_host_started: self.automatic_batch.is_some(),
            is_partial: self.is_partial,
            limits: OrchestratorBriefLimits {
                calls_allotted_by_chat: OrchestratorBriefCount {
                    limit: self.orchestration.provider_call_pool_limit,
                    used: self.orchestration.provider_call_allotted_count,
                },
                worktrees: OrchestratorBriefCount {
                    limit: as_count(TASK_WORKTREE_LIMIT),
                    used: as_count(self.worktrees),
                },
                writers: OrchestratorBriefCount {
                    limit: as_count(self.writers.limit),
                    used: as_count(self.writers.running),
                },
                writers_waiting: u32::try_from(writers_waiting).unwrap_or(u32::MAX),
            },
            notes: self
                .entries
                .into_iter()
                .filter(|entry| !entry.text.is_empty())
                .map(|entry| OrchestratorBriefNote {
                    author: note_author(&entry.author, &handles),
                    text: entry.text,
                })
                .collect(),
            events: self.events.into_iter().map(|(_, event)| event).collect(),
            // The bound leaves a count of zero out of the brief.
            omitted_events: Some(u32::try_from(self.omitted_events).unwrap_or(u32::MAX)),
            omitted_graphs: u32::try_from(self.omitted_graphs).unwrap_or(u32::MAX),
            outcomes: self.outcomes,
            waiting: self
                .waiting
                .into_iter()
                .map(|waiting| OrchestratorBriefWaitingItem {
                    graph: waiting
                        .graph_id
                        .and_then(|graph_id| handles.get(&graph_id).cloned()),
                    ..waiting.item
                })
                .chain(self.confirmations)
                .collect(),
            ..OrchestratorBrief::default()
        }
        .bounded();
        let mut scope = OrchestratorScope::of(&brief, scoped, &targets, self.reported);
        // The turn claims exactly the events the bounded brief lists.
        scope.events = event_ids.into_iter().take(brief.events.len()).collect();
        scope.automatic_batch = self.automatic_batch;

        OrchestratorTurn { brief, scope }
    }
}

#[async_trait]
impl OrchestratorBriefSource for AppServices {
    async fn orchestrator_turn(
        &self,
        session_id: &SessionId,
        folder: &Path,
    ) -> Option<OrchestratorTurn> {
        self.turn_of(session_id, folder, BriefEvents::Unclaimed)
            .await
    }

    async fn automatic_turn(
        &self,
        session_id: &SessionId,
        folder: &Path,
        batch_id: &str,
    ) -> Option<OrchestratorTurn> {
        self.turn_of(session_id, folder, BriefEvents::Held(batch_id))
            .await
    }

    async fn session_worktree_writers(&self, session_id: &SessionId) -> Vec<String> {
        let Ok(graphs) = self.db().graphs().list_graphs(session_id).await else {
            return Vec::new();
        };
        let worktree = EnvId::SessionWorktree(session_id.clone());
        let mut writers = Vec::new();
        for graph in &graphs {
            let Ok(Some(progress)) = self.db().graphs().progress(&graph.id).await else {
                continue;
            };
            writers.extend(
                progress
                    .nodes
                    .iter()
                    .filter(|node| {
                        matches!(
                            node.status,
                            GraphNodeStatus::Queued | GraphNodeStatus::Running
                        ) && graph.nodes.iter().any(|definition| {
                            definition.id == node.node_id
                                && definition.env_id == worktree
                                && definition.execution.workspace_access
                                    == GraphWorkspaceAccess::ExclusiveWrite
                        })
                    })
                    .map(|node| (graph.id.as_str(), node.node_id.clone())),
            );
        }
        if writers.is_empty() {
            return Vec::new();
        }
        let names = self.graph_names(session_id, &graphs).await.ok();

        writers
            .into_iter()
            .map(|(graph_id, node_id)| {
                let name = names
                    .as_ref()
                    .map_or_else(|| graph_id.to_string(), |names| names.name(graph_id));

                node_target(&node_id, &name)
            })
            .collect()
    }
}

impl AppServices {
    /// The brief and scope of an orchestrator turn of `session_id` that
    /// lists `events`.
    async fn turn_of(
        &self,
        session_id: &SessionId,
        folder: &Path,
        events: BriefEvents<'_>,
    ) -> Option<OrchestratorTurn> {
        // Whether the session orchestrates comes from its row alone, never
        // from a brief having been built: when the read-only orchestrator
        // turn arrives, a failed read here must not turn an orchestrated
        // session's turn back into a writing one.
        let orchestration = match self
            .db()
            .session_orchestration()
            .load_session_orchestration(session_id)
            .await
        {
            Ok(orchestration) => orchestration.filter(|orchestration| orchestration.is_enabled)?,
            Err(error) => {
                tracing::warn!(%error, "orchestration state could not be read");

                return None;
            }
        };
        match self
            .brief_sources(session_id, folder, orchestration, events)
            .await
        {
            Ok(sources) => Some(sources.into_turn()),
            Err(error) => {
                tracing::warn!(%error, "orchestrator status could not be read");

                None
            }
        }
    }
}

impl AppServices {
    /// Reads everything one brief of `session_id` shows.
    ///
    /// # Errors
    /// Returns a displayable error when a graph, reply, document, or
    /// worktree read fails.
    async fn brief_sources(
        &self,
        session_id: &SessionId,
        folder: &Path,
        orchestration: SessionOrchestration,
        listed: BriefEvents<'_>,
    ) -> Result<BriefSources, String> {
        // One projection of every graph serves the candidates and the
        // waiting items, so the two cannot disagree.
        let (snapshot, (candidates, omitted_graphs)) = async {
            let snapshot = self.session_graph_snapshot(session_id).await?;
            let candidates = self.proposal_candidates_in(session_id, &snapshot).await?;

            Ok::<_, SessionError>((snapshot, candidates))
        }
        .await
        .map_err(|error| error.to_string())?;
        let waiting = self
            .pending_graph_replies_in(session_id, &snapshot)
            .await?
            .iter()
            .map(PendingGraphReply::brief_item)
            .collect();
        // One conversion for every store read, which fail alike.
        let (graphs, entries, worktrees, directives, (events, unclaimed)) = async {
            let records = self
                .db()
                .node_pull_requests()
                .list_node_pull_requests(session_id)
                .await?;
            let mut graphs = Vec::new();
            for (candidate, progress) in candidates {
                let remaining = self
                    .db()
                    .graphs()
                    .budget_remaining(&candidate.graph.id)
                    .await?;
                graphs.push(BriefGraph {
                    budget_ids: remaining.keys().cloned().collect(),
                    calls_left: remaining.values().map(|calls| as_count(*calls)).sum(),
                    progress,
                    pull_requests: pull_request_texts(&records, &candidate.graph.id),
                    candidate,
                });
            }
            let directives = self.db().session_orchestration();
            let unreported = directives
                .unreported_orchestrator_directives(session_id)
                .await?;
            let awaiting = directives
                .orchestrator_directives(
                    session_id,
                    OrchestratorDirectiveState::AwaitingConfirmation,
                )
                .await?;
            let entries = self
                .db()
                .session_documents()
                .load_session_document_tail(session_id)
                .await?
                .entries;
            let worktrees = self
                .db()
                .task_worktrees()
                .list_task_worktrees(session_id)
                .await?
                .len();
            let events = self.listed_events(session_id, listed).await?;

            Ok::<_, DbError>((graphs, entries, worktrees, (unreported, awaiting), events))
        }
        .await
        .map_err(|error| error.to_string())?;
        let agents = self
            .agent_profile_catalog_client()
            .list_summaries(folder.to_path_buf())
            .await;

        let (unreported, awaiting) = directives;
        let events = self.brief_events(session_id, &snapshot, &events).await?;
        let omitted_events = unclaimed.saturating_sub(as_count(events.len()));
        // The newest outcomes are shown; every unreported one counts as
        // reported once the turn is recorded.
        let shown = unreported
            .len()
            .saturating_sub(OrchestratorBrief::MAX_OUTCOMES);

        Ok(BriefSources {
            agents,
            automatic_batch: match listed {
                BriefEvents::Unclaimed => None,
                BriefEvents::Held(batch_id) => Some(batch_id.to_string()),
            },
            confirmations: awaiting.iter().map(confirmation_item).collect(),
            entries,
            events,
            omitted_events,
            outcomes: unreported[shown..].iter().map(brief_outcome).collect(),
            reported: unreported
                .into_iter()
                .map(|record| ReportedOrchestratorDirective {
                    key: record.key,
                    state: record.state,
                })
                .collect(),
            graphs,
            is_partial: snapshot.is_partial(),
            omitted_graphs,
            orchestration,
            waiting,
            worktrees,
            writers: self.graph_resources.writer_use(),
        })
    }
}

impl AppServices {
    /// The events of `session_id` a brief lists, as `listed` says, oldest
    /// first, with how many it could list in all.
    async fn listed_events(
        &self,
        session_id: &SessionId,
        listed: BriefEvents<'_>,
    ) -> Result<(Vec<OrchestrationEventRecord>, u64), DbError> {
        let directives = self.db().session_orchestration();
        match listed {
            BriefEvents::Unclaimed => {
                directives
                    .unclaimed_orchestration_events(
                        session_id,
                        u32::try_from(OrchestratorBrief::MAX_EVENTS).unwrap_or(u32::MAX),
                    )
                    .await
            }
            BriefEvents::Held(batch_id) => {
                let held = directives
                    .automatic_turn_events(session_id, batch_id)
                    .await?;
                let count = as_count(held.len());

                Ok((held, count))
            }
        }
    }

    /// The brief events of `records`, each naming its graph by the handle
    /// its ordinal gives, or by its name when it has none.
    async fn brief_events(
        &self,
        session_id: &SessionId,
        snapshot: &SessionGraphSnapshot,
        records: &[OrchestrationEventRecord],
    ) -> Result<Vec<(i64, OrchestratorBriefEvent)>, String> {
        let names = self
            .graph_names(session_id, &snapshot.definitions())
            .await?;

        Ok(records
            .iter()
            .map(|record| {
                let handle = names.ordinal(&record.graph_id).map_or_else(
                    || names.name(&record.graph_id),
                    |ordinal| format!("graph-{ordinal}"),
                );

                (record.id, brief_event(record, handle))
            })
            .collect())
    }
}

/// What a directive may act on in `graph`, before the brief's bounds.
fn scoped_graph(graph: &BriefGraph) -> ScopedGraph {
    let progress = &graph.progress;

    ScopedGraph {
        budget_id: match graph.budget_ids.as_slice() {
            [budget_id] => Some(budget_id.clone()),
            _ => None,
        },
        graph_id: graph.candidate.graph.id.clone(),
        nodes: progress
            .nodes
            .iter()
            .map(|node| {
                let definition = graph
                    .candidate
                    .graph
                    .nodes
                    .iter()
                    .find(|definition| definition.id == node.node_id);
                // Only a worktree's top-level node owns it, as the
                // inspector's cancel prompt counts it.
                let in_own_worktree = definition.is_some_and(|definition| {
                    definition.parent_id.is_none()
                        && matches!(definition.env_id, EnvId::TaskWorktree(_))
                });

                (
                    node.node_id.clone(),
                    ScopedNode {
                        execution: node.executions.last().cloned(),
                        in_own_worktree,
                        is_top_level: definition
                            .is_some_and(|definition| definition.parent_id.is_none()),
                        output: definition.and_then(|definition| {
                            match definition.outputs.as_slice() {
                                [output] => Some(output.name.clone()),
                                _ => None,
                            }
                        }),
                        outputs: Vec::new(),
                        question: None,
                        status: node.status,
                    },
                )
            })
            .collect(),
        revision: progress.revision,
        status: progress.status,
    }
}

/// One graph as the brief shows it: its nodes in declaration order, with
/// the waits the inspector shows.
fn brief_graph(graph: BriefGraph) -> OrchestratorBriefGraph {
    let BriefGraph {
        budget_ids: _,
        calls_left,
        candidate,
        progress,
        pull_requests,
    } = graph;
    // Matched by identity: a node the definition does not hold, as after
    // an expansion the snapshot read late, shows without its definition.
    let nodes = progress
        .nodes
        .iter()
        .map(|node| {
            let definition = candidate
                .graph
                .nodes
                .iter()
                .find(|definition| definition.id == node.node_id);
            let waits = brief_wait_labels(node);

            OrchestratorBriefNode {
                agent: definition.map(|definition| definition.definition.id.clone()),
                environment: definition
                    .map(|definition| environment_word(&definition.env_id).to_string()),
                error: node.last_error.as_deref().map(redacted_error),
                id: node.node_id.clone(),
                parent: definition.and_then(|definition| definition.parent_id.clone()),
                pull_request: pull_requests.get(&node.node_id).cloned(),
                status: node_status_word(node.status).to_string(),
                waiting: (!waits.is_empty()).then(|| waits.join("; ")),
            }
        })
        .collect();

    OrchestratorBriefGraph {
        calls_left,
        handle: candidate.handle(),
        is_settled: matches!(
            progress.status,
            ExecutionGraphStatus::Completed | ExecutionGraphStatus::Cancelled
        ),
        name: candidate.name(),
        nodes,
        omitted_nodes: 0,
        revision: progress.revision.get(),
        status: graph_status_word(progress.status).to_string(),
    }
}

/// What the brief says of each node's pull request in `graph_id`, by node
/// id: the line's own words, with what a node error may not carry into a
/// prompt withheld from them. The forge's title is not part of it, and
/// neither is what a remote said when it rejected a push, which follows the
/// host's wording of the problem after a colon.
fn pull_request_texts(records: &[NodePullRequest], graph_id: &str) -> BTreeMap<String, String> {
    records
        .iter()
        .filter(|record| record.graph_id == graph_id)
        .map(|record| {
            let mut record = record.clone();
            record.problem = record.problem.map(|problem| {
                problem
                    .split_once(": ")
                    .map_or(problem.as_str(), |(wording, _)| wording)
                    .to_string()
            });

            (
                record.node_id.clone(),
                redacted_error(&NodePullRequestLine::of(&record, NodeStackPlace::Alone).text),
            )
        })
        .collect()
}

/// Why `node` waits, as the inspector words it, except that a worktree
/// conflict, whose host text names graphs by their internal identities, is
/// described without them.
fn brief_wait_labels(node: &GraphNodeProgress) -> Vec<String> {
    let mut node = node.clone();
    for reason in &mut node.blocked {
        if let GraphBlockedReason::WorktreeConflict(text) = reason {
            *text = WORKTREE_CONFLICT_WAIT.to_string();
        }
    }

    blocked_reason_labels(&node)
}

/// How the brief words a node's worktree conflict.
const WORKTREE_CONFLICT_WAIT: &str =
    "Its standalone worktree conflicts with another of the session's; the inspector names both";

/// Placeholder for text the brief withholds from a node error.
const REDACTED: &str = "[redacted]";

/// `error` without what a node error must not carry into a prompt: absolute
/// home-directory paths are shortened to `~`, and words that look like a
/// credential, or follow a key named like one, are withheld.
pub(crate) fn redacted_error(error: &str) -> String {
    let mut previous_names_secret = false;
    let mut redacted_error = String::with_capacity(error.len());
    for piece in error.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end();
        let space = &piece[word.len()..];
        let redacted = if previous_names_secret || looks_like_credential(word) {
            REDACTED.to_string()
        } else if let Some((key, _)) = word.split_once(['=', ':'])
            && names_secret(key)
            && word.len() > key.len() + 1
        {
            format!("{}{REDACTED}", &word[..=key.len()])
        } else {
            without_home_directory(word)
        };
        previous_names_secret = names_secret(word.trim_end_matches(':'))
            && (word.ends_with(':') || word.eq_ignore_ascii_case("bearer"));

        redacted_error.push_str(&redacted);
        redacted_error.push_str(space);
    }

    redacted_error
}

/// Whether `key` names a credential, such as `token` or `API_KEY`.
fn names_secret(key: &str) -> bool {
    let key = key.to_ascii_lowercase();

    [
        "token",
        "secret",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "bearer",
        "authorization",
    ]
    .iter()
    .any(|name| key.ends_with(name))
}

/// Whether `word` has the shape of a provider or forge credential.
fn looks_like_credential(word: &str) -> bool {
    let word = word.trim_matches(|character: char| !character.is_ascii_alphanumeric());
    let prefixed = [
        "sk-",
        "sk_",
        "ghp_",
        "gho_",
        "ghs_",
        "ghu_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "AIza",
    ]
    .iter()
    .any(|prefix| word.starts_with(prefix) && word.len() >= prefix.len() + 12);
    let opaque = word.len() >= 32
        && word.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
        && word.chars().any(|character| character.is_ascii_digit())
        && word
            .chars()
            .any(|character| character.is_ascii_alphabetic());

    prefixed || opaque
}

/// `word` with any absolute home-directory path shortened to `~`.
fn without_home_directory(word: &str) -> String {
    for root in ["/Users/", "/home/", "\\Users\\"] {
        if let Some(start) = word.find(root) {
            let after = &word[start + root.len()..];
            let rest = after.find(['/', '\\']).map_or("", |end| &after[end..]);

            return format!("{}~{rest}", &word[..start]);
        }
    }

    word.to_string()
}

/// Who wrote a document entry, naming a node by its graph's handle when
/// the brief lists that graph.
fn note_author(author: &SessionDocumentAuthor, handles: &BTreeMap<String, String>) -> String {
    match author {
        SessionDocumentAuthor::GraphNode {
            graph_id, node_id, ..
        } => match handles.get(graph_id) {
            Some(handle) => format!("node {node_id} of {handle}"),
            None => format!("node {node_id} of an unlisted graph"),
        },
        other => other.label(),
    }
}

/// Where a node works, in the brief's words.
fn environment_word(env_id: &EnvId) -> &'static str {
    match env_id {
        EnvId::SessionWorktree(_) => "session worktree",
        EnvId::TaskWorktree(_) => "own worktree",
    }
}

/// A graph's status, in the brief's words.
fn graph_status_word(status: ExecutionGraphStatus) -> &'static str {
    match status {
        ExecutionGraphStatus::Running => "running",
        ExecutionGraphStatus::Blocked => "blocked",
        ExecutionGraphStatus::Paused => "paused",
        ExecutionGraphStatus::Completed => "completed",
        ExecutionGraphStatus::Failed => "failed",
        ExecutionGraphStatus::Cancelled => "cancelled",
    }
}

/// A node's status, in the brief's words.
fn node_status_word(status: GraphNodeStatus) -> &'static str {
    match status {
        GraphNodeStatus::Pending => "pending",
        GraphNodeStatus::Queued => "queued",
        GraphNodeStatus::Running => "running",
        GraphNodeStatus::AwaitingAnswers => "awaiting_answers",
        GraphNodeStatus::Succeeded => "succeeded",
        GraphNodeStatus::Failed => "failed",
        GraphNodeStatus::Uncommitted => "uncommitted",
        GraphNodeStatus::Cancelled => "cancelled",
        GraphNodeStatus::Withdrawn => "withdrawn",
    }
}

/// `value` as a brief count.
fn as_count(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "orchestrator_brief_test.rs"]
pub(crate) mod tests;
