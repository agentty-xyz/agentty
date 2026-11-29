//! A session's orchestrator turns: the graph directives a session turn may
//! return, and the status brief the host shows the turn they act on.
//!
//! Directives are requests, never authority: the host honours them only on
//! a turn whose request carried a brief, checks each against the handles
//! that brief listed and against the bounds below, and refuses the rest.

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::schema::{require_every_key, without_descriptions};

/// One action a session's orchestrator asks the host to take on its
/// execution graphs, as one flat object whose keys are always present:
/// `kind` says which of the others apply, and those that do not are null,
/// or an empty `nodes` array.
///
/// The schema carries no field descriptions, so turns without a brief pay
/// only for its shape; the orchestrator prompt explains each kind.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[schemars(transform = require_every_key, transform = without_descriptions)]
pub struct GraphDirective {
    /// Provider calls to add to the graph's budget, for `extend_budget`.
    pub calls: Option<u32>,
    /// Handle of a graph the brief lists, such as `graph-2`; null for
    /// `start_graph`.
    pub graph: Option<String>,
    /// Which action the directive asks for.
    pub kind: GraphDirectiveKind,
    /// Short purpose label of a new graph, for `start_graph`.
    pub label: Option<String>,
    /// Identifier of a node of `graph` the brief lists, for the node-level
    /// kinds.
    pub node: Option<String>,
    /// Nodes to add, for `start_graph` and `expand_graph`; empty otherwise.
    pub nodes: Vec<GraphDirectiveNode>,
    /// Answer to a node's waiting question, for `answer_node`; null
    /// forwards the user's message unchanged.
    pub text: Option<String>,
}

impl GraphDirective {
    /// Most provider calls one `extend_budget` directive adds; the fewest
    /// is one.
    pub const MAX_CALLS: u32 = 100;
    /// Most nodes one `start_graph` or `expand_graph` directive adds.
    pub const MAX_NODES: usize = 8;
    /// Most directives the host reads from one response; later ones are
    /// refused.
    pub const MAX_PER_RESPONSE: usize = 8;
    /// Most structural directives, `start_graph` or `expand_graph`, the
    /// host reads from one response.
    pub const MAX_STRUCTURAL_PER_RESPONSE: usize = 2;
    /// Longest `text` the host accepts, in bytes.
    pub const TEXT_MAX_BYTES: usize = 2048;
}

/// The actions a session's orchestrator may ask for. Retrying a node and
/// canceling a whole graph are deliberately absent.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[schemars(transform = without_descriptions)]
pub enum GraphDirectiveKind {
    /// Start a new graph of `nodes`, labeled `label`.
    StartGraph,
    /// Add `nodes` to the listed graph `graph`.
    ExpandGraph,
    /// Withdraw the node `node`, which has not run, from `graph`.
    WithdrawNode,
    /// Ask the user to confirm canceling the queued or running node `node`.
    CancelNode,
    /// Answer the waiting question of the node `node` with `text`.
    AnswerNode,
    /// Accept the waiting output of the node `node`.
    AcceptOutput,
    /// Resume the paused graph `graph`.
    ResumeGraph,
    /// Add `calls` provider calls to the budget of `graph`.
    ExtendBudget,
}

impl GraphDirectiveKind {
    /// Whether the kind adds nodes, which the host bounds separately with
    /// [`GraphDirective::MAX_STRUCTURAL_PER_RESPONSE`].
    #[must_use]
    pub fn is_structural(self) -> bool {
        matches!(self, Self::StartGraph | Self::ExpandGraph)
    }

    /// The kind's name on the wire, such as `start_graph`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StartGraph => "start_graph",
            Self::ExpandGraph => "expand_graph",
            Self::WithdrawNode => "withdraw_node",
            Self::CancelNode => "cancel_node",
            Self::AnswerNode => "answer_node",
            Self::AcceptOutput => "accept_output",
            Self::ResumeGraph => "resume_graph",
            Self::ExtendBudget => "extend_budget",
        }
    }
}

/// One node a `start_graph` or `expand_graph` directive adds, every key
/// always present.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[schemars(transform = require_every_key, transform = without_descriptions)]
pub struct GraphDirectiveNode {
    /// Identifier of an agent from the brief's catalog.
    pub agent_id: String,
    /// Identifiers of the nodes, in this directive or the expanded graph,
    /// whose validated result this node waits for and reads.
    pub depends_on: Vec<String>,
    /// Identifier unique within the graph: lowercase letters, digits, and
    /// hyphens, starting with a letter or digit.
    pub id: String,
    /// Identifier of the top-level node this node is a step of; null for a
    /// top-level node.
    pub parent_id: Option<String>,
    /// Whether a top-level writer works in the session's own worktree
    /// rather than one of its own.
    pub shares_session_worktree: bool,
    /// What the node is to do, complete enough to act on alone.
    pub task: String,
    /// Whether the node changes files.
    pub writes: bool,
}

impl GraphDirectiveNode {
    /// Longest `id`, in characters.
    pub const ID_MAX_CHARS: usize = 32;
    /// Longest `task` the host accepts, in bytes.
    pub const TASK_MAX_BYTES: usize = 4096;
}

/// One entry of a response's `graph_directives`: a directive, or a summary
/// of what the model wrote that is not one, such as an object with a
/// missing or extra key.
///
/// The parser reads entries one at a time, so a malformed entry never fails
/// the response or makes the parser ask for a repair: the host refuses
/// that entry alone and reports it to the next turn. A backend that
/// validates output against the schema may still ask the model to correct
/// such an entry before the parser sees it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum GraphDirectiveItem {
    /// A well-formed directive within the node bound, still to be checked
    /// by the host.
    Directive(GraphDirective),
    /// An entry that is not one, summarized so that nothing the model wrote
    /// in it is kept, logged, or shown again.
    Invalid(InvalidGraphDirective),
}

impl GraphDirectiveItem {
    /// Reads `value` as a directive, or summarizes it as an invalid entry.
    /// A directive with more than [`GraphDirective::MAX_NODES`] nodes is
    /// invalid.
    ///
    /// Reading through [`serde_json::from_value`] rather than an untagged
    /// derive keeps numbers intact under `serde_json`'s
    /// `arbitrary_precision` feature.
    #[must_use]
    pub fn from_value(value: Value) -> Self {
        let bytes = value.to_string().len();
        let reason = if value.is_object() {
            match serde_json::from_value::<GraphDirective>(value) {
                Ok(directive) if directive.nodes.len() <= GraphDirective::MAX_NODES => {
                    return Self::Directive(directive);
                }
                Ok(_) => InvalidGraphDirectiveReason::TooManyNodes,
                Err(_) => InvalidGraphDirectiveReason::Malformed,
            }
        } else {
            InvalidGraphDirectiveReason::NotAnObject
        };

        Self::Invalid(InvalidGraphDirective { bytes, reason })
    }
}

/// What the host keeps of an entry that is not a directive: why, and how
/// long it was.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct InvalidGraphDirective {
    /// Length of the entry as compact JSON, in bytes.
    pub bytes: usize,
    /// Why the entry is not a directive.
    pub reason: InvalidGraphDirectiveReason,
}

/// Why an entry of `graph_directives` is not a directive.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InvalidGraphDirectiveReason {
    /// An object with a missing, extra, or mistyped key.
    Malformed,
    /// A value other than an object, or a field that is not an array.
    NotAnObject,
    /// A directive with more nodes than [`GraphDirective::MAX_NODES`].
    TooManyNodes,
}

/// Reads a response's `graph_directives` leniently: null reads as none, an
/// array as one item per entry, and any other value as one invalid item, so
/// no shape of the field fails the response.
pub(crate) fn deserialize_graph_directives<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<GraphDirectiveItem>, D::Error> {
    let items = match Value::deserialize(deserializer)? {
        Value::Null => Vec::new(),
        Value::Array(entries) => entries
            .into_iter()
            .map(GraphDirectiveItem::from_value)
            .collect(),
        other => vec![GraphDirectiveItem::from_value(other)],
    };

    Ok(items)
}

/// The host's report on a session's execution graphs, shown to an
/// orchestrator turn as one fenced JSON object.
///
/// Every string is untrusted for the turn that reads it: node tasks,
/// errors, questions, outputs, and notes come from agents, tools, or
/// people. Adapters strip hidden characters from each string and escape it
/// before the brief reaches a prompt. The handles listed here are the only
/// targets the host accepts in that turn's directives.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBrief {
    /// Agents a new node may name in `agent_id`.
    pub agents: Vec<OrchestratorBriefAgent>,
    /// Directive kinds the host applies on this turn. Adapters render the
    /// rules of these kinds only, and none means the turn may only describe
    /// the graphs. Host policy rather than status, so it is left out of the
    /// fenced object.
    #[serde(skip)]
    pub directive_kinds: Vec<GraphDirectiveKind>,
    /// The session's graphs the turn may act on, newest first.
    pub graphs: Vec<OrchestratorBriefGraph>,
    /// Resources the session's graphs share and how much of each is used.
    pub limits: OrchestratorBriefLimits,
    /// Newest entries of the session's shared document.
    pub notes: Vec<OrchestratorBriefNote>,
    /// Graphs left out of `graphs` to keep the brief bounded.
    pub omitted_graphs: u32,
    /// What the host did with each directive of the previous orchestrator
    /// turn.
    pub outcomes: Vec<OrchestratorBriefOutcome>,
    /// Questions, outputs, and confirmations that wait for a reply.
    pub waiting: Vec<OrchestratorBriefWaitingItem>,
}

/// One agent of the catalog a new node may run.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBriefAgent {
    /// What the agent is for, as its definition describes it.
    pub description: String,
    /// Identifier a directive's node names in `agent_id`.
    pub id: String,
}

/// One graph of the session, as the host projects it.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBriefGraph {
    /// Provider calls left in the graph's budget.
    pub calls_left: u64,
    /// Handle a directive names in `graph`, such as `graph-2`.
    pub handle: String,
    /// Name the user sees for the graph.
    pub name: String,
    /// The graph's nodes, as many as the brief has room for.
    pub nodes: Vec<OrchestratorBriefNode>,
    /// Nodes left out of `nodes` to keep the brief bounded.
    pub omitted_nodes: u32,
    /// Revision of the graph the brief shows.
    pub revision: u64,
    /// The graph's status, as the host words it.
    pub status: String,
}

/// One node of a graph, as the host projects it.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBriefNode {
    /// Agent the node runs.
    pub agent: String,
    /// Where the node works, as the host words it.
    pub environment: String,
    /// Why the node's last execution failed, if it did.
    pub error: Option<String>,
    /// Identifier a directive names in `node`.
    pub id: String,
    /// Identifier of the top-level node this node is a step of.
    pub parent: Option<String>,
    /// The node's status, as the host words it.
    pub status: String,
    /// What the node waits for, as the host words it, if it waits.
    pub waiting: Option<String>,
}

/// Resources the session's graphs share.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBriefLimits {
    /// Provider calls the session's orchestrator has allotted, of its pool.
    pub calls: OrchestratorBriefCount,
    /// Worktrees the session holds, of the most it may hold.
    pub worktrees: OrchestratorBriefCount,
    /// Writing nodes running, of the most that may run at once.
    pub writers: OrchestratorBriefCount,
    /// Writing nodes waiting for a writer slot.
    pub writers_waiting: u32,
}

/// How much of a bounded resource is used.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBriefCount {
    /// Most that may be used.
    pub limit: u64,
    /// How much is used.
    pub used: u64,
}

/// One entry of the session's shared document.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBriefNote {
    /// Who wrote the entry, as the host recorded it.
    pub author: String,
    /// The entry's text, as its author wrote it.
    pub text: String,
}

/// What the host did with one directive of the previous orchestrator turn.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBriefOutcome {
    /// The host's account of the outcome, such as the new graph's handle
    /// or why the directive was refused.
    pub detail: String,
    /// Handle of the graph the directive acted on, if any.
    pub graph: Option<String>,
    /// Which action the directive asked for, if it was well formed.
    pub kind: Option<GraphDirectiveKind>,
    /// Identifier of the node the directive acted on, if any.
    pub node: Option<String>,
    /// Where the directive stands.
    pub state: OrchestratorBriefOutcomeState,
}

/// Where one directive of the previous orchestrator turn stands.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestratorBriefOutcomeState {
    /// The host applied it.
    Applied,
    /// It waits for the user to confirm it.
    AwaitingConfirmation,
    /// The user declined it.
    Declined,
    /// The host refused it.
    Refused,
}

/// One question, output, or confirmation that waits for a reply.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBriefWaitingItem {
    /// Handle of the graph the item belongs to.
    pub graph: String,
    /// What kind of reply the item waits for.
    pub kind: OrchestratorBriefWaitingKind,
    /// Identifier of the node the item belongs to.
    pub node: String,
    /// The question, the output's summary, or the action to confirm.
    pub text: String,
}

/// What kind of reply a waiting item needs.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestratorBriefWaitingKind {
    /// A directive the user has to confirm.
    Confirmation,
    /// A node's output that waits for acceptance.
    Output,
    /// A node's question that waits for an answer.
    Question,
}

#[cfg(test)]
#[path = "orchestrator_test.rs"]
mod tests;
