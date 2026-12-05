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
    /// rather than one of its own, whose branch can be published as a draft
    /// pull request.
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
    /// Whether the host started this turn without the user, as an automatic
    /// orchestrator turn. Adapters then tell the model that the host's
    /// message, not the user's, asks it to act on the block's settlements,
    /// and that the turn can only direct graphs. Host policy rather than
    /// status, so it is left out of the fenced object.
    #[serde(skip)]
    pub is_host_started: bool,
    /// What settled in the session's graphs since an orchestrator turn
    /// last saw them, oldest first. Excerpts come from nodes and are
    /// untrusted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<OrchestratorBriefEvent>,
    /// The session's graphs the turn may act on, in creation order.
    pub graphs: Vec<OrchestratorBriefGraph>,
    /// Whether a graph changed while the host read it, so the brief's parts
    /// may disagree about it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_partial: bool,
    /// Resources the session's graphs share and how much of each is used.
    pub limits: OrchestratorBriefLimits,
    /// Newest entries of the session's shared document, oldest first.
    pub notes: Vec<OrchestratorBriefNote>,
    /// Settlements left out of `events` to keep the brief bounded; a later
    /// brief shows them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted_events: Option<u32>,
    /// Graphs left out of `graphs` to keep the brief bounded.
    pub omitted_graphs: u32,
    /// Waiting items left out of `waiting` to keep the brief bounded.
    pub omitted_waiting: u32,
    /// What the host did with each directive of the previous orchestrator
    /// turn.
    pub outcomes: Vec<OrchestratorBriefOutcome>,
    /// Questions, outputs, proposals, and confirmations that wait for a
    /// reply, in the order they arose.
    pub waiting: Vec<OrchestratorBriefWaitingItem>,
}

impl OrchestratorBrief {
    /// Longest agent description, in characters.
    pub const AGENT_DESCRIPTION_MAX_CHARS: usize = 200;
    /// Most bytes of event excerpts the brief carries in all.
    pub const EVENT_EXCERPTS_MAX_BYTES: usize = 4 * 1024;
    /// Longest event excerpt, in bytes as the brief's escaped object holds
    /// it.
    pub const EVENT_EXCERPT_MAX_BYTES: usize = 1024;
    /// Shortest an event excerpt is cut to for the brief's size, in escaped
    /// bytes, so every event the brief lists keeps the start of what it
    /// says.
    const EVENT_EXCERPT_MIN_BYTES: usize = 64;
    /// Longest agent, node, or author identifier and note author, in
    /// characters.
    pub const IDENTIFIER_MAX_CHARS: usize = 64;
    /// Most agents the catalog lists.
    pub const MAX_AGENTS: usize = 16;
    /// Most bytes the brief takes as the escaped JSON object its prompt
    /// block holds, unless what it never drops is longer.
    pub const MAX_BYTES: usize = 12 * 1024;
    /// Most events the brief lists.
    pub const MAX_EVENTS: usize = 16;
    /// Most graphs the brief lists.
    pub const MAX_GRAPHS: usize = 8;
    /// Most nodes a graph lists.
    pub const MAX_NODES_PER_GRAPH: usize = 16;
    /// Most outcomes the brief lists.
    pub const MAX_OUTCOMES: usize = 8;
    /// Most waiting items the brief lists.
    pub const MAX_WAITING: usize = 8;
    /// Longest node error, in characters.
    pub const NODE_ERROR_MAX_CHARS: usize = 200;
    /// Longest account of a node's pull request, in characters.
    pub const NODE_PULL_REQUEST_MAX_CHARS: usize = 120;
    /// Longest account of why a node waits, in characters.
    pub const NODE_WAITING_MAX_CHARS: usize = 300;
    /// Most bytes of note text the brief carries.
    pub const NOTES_MAX_BYTES: usize = 3 * 1024;
    /// Longest waiting item text, in characters.
    pub const WAITING_TEXT_MAX_CHARS: usize = 500;
    /// Shortest waiting item text the size bound cuts it to, in characters.
    const WAITING_TEXT_MIN_CHARS: usize = 64;

    /// Returns the brief within its bounds.
    ///
    /// Each field is cut to its own bound first: identifiers, note authors,
    /// node errors, pull requests, and waits, and agent descriptions. Each list
    /// is then cut to its bound, counting what it leaves out where the brief
    /// has a field for it: the oldest graphs and notes go first, waiting items
    /// past the bound are counted, and texts are shortened. Events past
    /// their bound are counted, and each excerpt is cut, as escaped bytes,
    /// to an equal share of [`Self::EVENT_EXCERPTS_MAX_BYTES`], at most
    /// [`Self::EVENT_EXCERPT_MAX_BYTES`]. A settled graph lists only its
    /// nodes' identifiers, statuses, and pull requests. When the escaped object
    /// is still longer than [`Self::MAX_BYTES`], the brief halves its event
    /// excerpts down to a short start of each; then drops, in order, its notes,
    /// oldest first; agent descriptions; the nodes of settled graphs; and its
    /// oldest graphs; then it shortens waiting texts. Limits, waiting items,
    /// events, and outcomes are never dropped, and every event listed keeps
    /// the start of its excerpt.
    #[must_use]
    pub fn bounded(mut self) -> Self {
        self.agents.truncate(Self::MAX_AGENTS);
        for agent in &mut self.agents {
            agent.id = first_chars(&agent.id, Self::IDENTIFIER_MAX_CHARS);
            agent.description = first_chars(&agent.description, Self::AGENT_DESCRIPTION_MAX_CHARS);
        }
        for note in &mut self.notes {
            note.author = first_chars(&note.author, Self::IDENTIFIER_MAX_CHARS);
        }
        let excess = self.graphs.len().saturating_sub(Self::MAX_GRAPHS);
        self.graphs.drain(..excess);
        self.omitted_graphs += count(excess);
        for graph in &mut self.graphs {
            let excess = graph.nodes.len().saturating_sub(Self::MAX_NODES_PER_GRAPH);
            graph.nodes.truncate(Self::MAX_NODES_PER_GRAPH);
            graph.omitted_nodes += count(excess);
            for node in &mut graph.nodes {
                if graph.is_settled {
                    *node = OrchestratorBriefNode {
                        id: std::mem::take(&mut node.id),
                        pull_request: node.pull_request.take(),
                        status: std::mem::take(&mut node.status),
                        ..OrchestratorBriefNode::default()
                    };
                }
                node.id = first_chars(&node.id, Self::IDENTIFIER_MAX_CHARS);
                node.agent = node
                    .agent
                    .as_deref()
                    .map(|agent| first_chars(agent, Self::IDENTIFIER_MAX_CHARS));
                node.parent = node
                    .parent
                    .as_deref()
                    .map(|parent| first_chars(parent, Self::IDENTIFIER_MAX_CHARS));
                node.error = node
                    .error
                    .as_deref()
                    .map(|error| first_chars(error, Self::NODE_ERROR_MAX_CHARS));
                node.pull_request = node.pull_request.as_deref().map(|pull_request| {
                    first_chars(pull_request, Self::NODE_PULL_REQUEST_MAX_CHARS)
                });
                node.waiting = node
                    .waiting
                    .as_deref()
                    .map(|waiting| first_chars(waiting, Self::NODE_WAITING_MAX_CHARS));
            }
        }
        let excess = self.waiting.len().saturating_sub(Self::MAX_WAITING);
        self.waiting.truncate(Self::MAX_WAITING);
        self.omitted_waiting += count(excess);
        self.shorten_waiting(Self::WAITING_TEXT_MAX_CHARS);
        self.outcomes.truncate(Self::MAX_OUTCOMES);
        let excess = self.events.len().saturating_sub(Self::MAX_EVENTS);
        self.events.truncate(Self::MAX_EVENTS);
        let omitted = self.omitted_events.unwrap_or_default() + count(excess);
        self.omitted_events = (omitted > 0).then_some(omitted);
        for event in &mut self.events {
            event.graph = first_chars(&event.graph, Self::IDENTIFIER_MAX_CHARS);
            event.node = event
                .node
                .as_deref()
                .map(|node| first_chars(node, Self::IDENTIFIER_MAX_CHARS));
        }
        let share = Self::EVENT_EXCERPTS_MAX_BYTES / self.events.len().max(1);
        self.shorten_excerpts(share.min(Self::EVENT_EXCERPT_MAX_BYTES));
        while self.notes.iter().map(|note| note.text.len()).sum::<usize>() > Self::NOTES_MAX_BYTES {
            self.notes.remove(0);
        }

        self.fit()
    }

    /// Length of the brief as the escaped JSON object its prompt block
    /// holds, before hidden characters are removed.
    #[must_use]
    pub fn encoded_len(&self) -> usize {
        serde_json::to_value(self).map_or(0, |value| crate::escaped_json(&value).len())
    }

    /// Drops and shortens parts, as [`Self::bounded`] orders them, until
    /// the brief fits [`Self::MAX_BYTES`] or only what it never drops is
    /// left.
    fn fit(mut self) -> Self {
        let mut excerpt_bytes = Self::EVENT_EXCERPT_MAX_BYTES;
        while self.encoded_len() > Self::MAX_BYTES && excerpt_bytes > Self::EVENT_EXCERPT_MIN_BYTES
        {
            excerpt_bytes /= 2;
            self.shorten_excerpts(excerpt_bytes);
        }
        while self.encoded_len() > Self::MAX_BYTES && !self.notes.is_empty() {
            self.notes.remove(0);
        }
        if self.encoded_len() > Self::MAX_BYTES {
            for agent in &mut self.agents {
                agent.description.clear();
            }
        }
        for index in 0..self.graphs.len() {
            if self.encoded_len() <= Self::MAX_BYTES {
                break;
            }
            let graph = &mut self.graphs[index];
            if graph.is_settled {
                graph.omitted_nodes += count(graph.nodes.len());
                graph.nodes.clear();
            }
        }
        while self.encoded_len() > Self::MAX_BYTES && !self.graphs.is_empty() {
            self.graphs.remove(0);
            self.omitted_graphs += 1;
        }
        let mut waiting_chars = Self::WAITING_TEXT_MAX_CHARS;
        while self.encoded_len() > Self::MAX_BYTES && waiting_chars > Self::WAITING_TEXT_MIN_CHARS {
            waiting_chars /= 2;
            self.shorten_waiting(waiting_chars);
        }

        self
    }

    /// Cuts every event's excerpt to `max_bytes` bytes as the escaped
    /// object holds it.
    fn shorten_excerpts(&mut self, max_bytes: usize) {
        for event in &mut self.events {
            event.excerpt = escaped_prefix(&event.excerpt, max_bytes);
        }
    }

    /// Cuts every waiting item's text to `max_chars` characters.
    fn shorten_waiting(&mut self, max_chars: usize) {
        for item in &mut self.waiting {
            item.text = first_chars(&item.text, max_chars);
        }
    }
}

/// Returns at most the first `max_chars` characters of `text`.
fn first_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// Returns the longest start of `text` whose escaped form takes at most
/// `max_bytes` bytes.
fn escaped_prefix(text: &str, max_bytes: usize) -> String {
    let mut used = 0;
    text.chars()
        .take_while(|character| {
            // Without the two quotes every encoded string carries.
            used += crate::escaped_json_string(&character.to_string()).len() - 2;

            used <= max_bytes
        })
        .collect()
}

/// Returns `value` as a count field, saturating.
fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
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
    /// Whether every node of the graph settled, so its nodes show only
    /// their identifiers, statuses, and pull requests. Host policy, left out of
    /// the fenced object.
    #[serde(skip)]
    pub is_settled: bool,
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

/// One node of a graph, as the host projects it. Absent details are left
/// out of the fenced object.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBriefNode {
    /// Agent the node runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Where the node works, as the host words it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// Why the node's last execution failed, if it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Identifier a directive names in `node`.
    pub id: String,
    /// Identifier of the top-level node this node is a step of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Where the pull request of the node's branch stood when the host last
    /// read it, in the host's words, such as `PR #12 draft`, cut to its
    /// bound; absent while the node's branch has none. It is host text,
    /// never the forge's own title or a remote's own words, and the model
    /// can neither merge, close, nor publish a pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<String>,
    /// The node's status, as the host words it.
    pub status: String,
    /// What the node waits for, as the host words it, if it waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
}

/// Resources the session's graphs share.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBriefLimits {
    /// Provider calls the session's chat has allotted to graphs it started
    /// or extended, of its pool. Calls that graphs spend from budgets the
    /// user approved are not counted, so none used does not mean that
    /// nothing ran.
    pub calls_allotted_by_chat: OrchestratorBriefCount,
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

/// One settlement in the session's graphs since an orchestrator turn last
/// saw them.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBriefEvent {
    /// What the node answered, why it failed, or what it asks, cut to its
    /// bound; empty for a graph that completed, or once the brief dropped
    /// excerpts for its size. Untrusted: it comes from the node.
    pub excerpt: String,
    /// Handle of the graph it settled in.
    pub graph: String,
    /// What settled.
    pub kind: OrchestratorBriefEventKind,
    /// Identifier of the node that settled; none for a completed graph.
    pub node: Option<String>,
}

/// What settled in one brief event.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestratorBriefEventKind {
    /// Every node of the graph settled and the graph completed.
    GraphSettled,
    /// A node asked a question and waits for an answer.
    NodeAsked,
    /// A node failed.
    NodeFailed,
    /// A node succeeded.
    NodeSucceeded,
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

/// One question, output, proposal, or confirmation that waits for a reply.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrchestratorBriefWaitingItem {
    /// Handle of the graph the item belongs to; none for a proposal.
    pub graph: Option<String>,
    /// What kind of reply the item waits for.
    pub kind: OrchestratorBriefWaitingKind,
    /// Identifier of the node the item belongs to; none for a proposal.
    pub node: Option<String>,
    /// The question, the output's summary, the proposal's request, or the
    /// action to confirm.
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
    /// A graph proposal that waits for the user's approval.
    Proposal,
    /// A node's question that waits for an answer.
    Question,
}

#[cfg(test)]
#[path = "orchestrator_test.rs"]
mod tests;
