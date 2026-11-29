//! Model-authored graph proposals, before host resolution and approval.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ProtocolRequestProfile, QuestionItem};

/// Direct structured response to an initial graph-generation request.
///
/// The object wrapper keeps the transport schema rooted at an object. A
/// proposal describes requirements only: it grants no execution authority.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphProposalResponse {
    /// Either missing information or one complete proposal, never both.
    pub outcome: GraphProposalOutcome,
}

/// Mutually exclusive outcomes of proposal generation.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GraphProposalOutcome {
    /// Ask only for information required to propose a complete graph.
    Clarification {
        /// Nonempty ordered questions; no partial graph accompanies them.
        #[schemars(length(min = 1, max = crate::model::MAX_QUESTIONS))]
        questions: Vec<QuestionItem>,
    },
    /// Supply the complete graph for host validation and inspection.
    Proposal {
        /// Declarative graph; resolution and approval remain host-owned.
        proposal: GraphProposal,
    },
}

/// Complete logical graph, without runtime identities or acceptance evidence.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[schemars(transform = require_every_key)]
pub struct GraphProposal {
    /// Nonempty nodes whose references are local to this proposal.
    #[schemars(length(min = 1))]
    pub nodes: Vec<GraphProposalNode>,
    /// Where the nodes go: a new graph, or one supplied existing graph they
    /// extend. The schema requires it; responses stored before targets
    /// existed omit it.
    #[schemars(
        with = "GraphProposalTarget",
        description = "Where the nodes go: `new_graph` with a short purpose label for a separate \
                       deliverable or a new round of work, or `expansion` naming the `graph_id` \
                       and `revision` of one supplied existing graph for more work toward that \
                       graph's deliverable."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<GraphProposalTarget>,
}

/// Where a proposal's nodes go, as one flat object whose keys are always
/// present: `kind` says which of the others apply, and those that do not
/// are null. The host checks the choice against the graphs it supplied and
/// never guesses another one.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[schemars(transform = require_every_key)]
pub struct GraphProposalTarget {
    /// The supplied graph's `graph_id`, exactly as given, for an expansion;
    /// null for a new graph.
    pub graph_id: Option<String>,
    /// Whether the nodes start a new graph or extend a supplied one.
    pub kind: GraphProposalTargetKind,
    /// Short purpose label shown beside a new graph, such as `research`;
    /// null for an expansion.
    pub label: Option<String>,
    /// The supplied graph's `revision`, exactly as given, for an expansion;
    /// null for a new graph.
    pub revision: Option<u64>,
}

/// Lists every property of `schema` as required, keeping nullable ones
/// nullable, so every transport demands a proposal's target and each key of
/// it, even under policies that list only minimum protocol keys.
fn require_every_key(schema: &mut schemars::Schema) {
    let keys = schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .map_or_default(|properties| {
            properties
                .keys()
                .cloned()
                .map(serde_json::Value::String)
                .collect::<Vec<_>>()
        });
    schema.insert("required".into(), serde_json::Value::Array(keys));
}

impl GraphProposalTarget {
    /// A new graph with the purpose `label`.
    #[must_use]
    pub fn new_graph(label: impl Into<String>) -> Self {
        Self {
            graph_id: None,
            kind: GraphProposalTargetKind::NewGraph,
            label: Some(label.into()),
            revision: None,
        }
    }

    /// More nodes for the supplied graph `graph_id` at `revision`.
    #[must_use]
    pub fn expansion(graph_id: impl Into<String>, revision: u64) -> Self {
        Self {
            graph_id: Some(graph_id.into()),
            kind: GraphProposalTargetKind::Expansion,
            label: None,
            revision: Some(revision),
        }
    }
}

/// Which kind of place a proposal's nodes go.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphProposalTargetKind {
    /// Start a new graph for a separate deliverable or a new round of work.
    NewGraph,
    /// Append the nodes to one supplied existing graph, for more work toward
    /// the same deliverable.
    Expansion,
}

/// One proposed invocation of an available agent definition.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphProposalNode {
    /// Exact identifier from the host-supplied available agent catalog.
    pub agent_id: String,
    /// All prerequisites required before this node may run.
    pub dependencies: Vec<GraphProposalDependency>,
    /// Workspace a top-level node asks for; absent or null means the shared
    /// session workspace. A child always works in its parent's workspace,
    /// so the host ignores this on a child. Omitted from JSON when absent,
    /// so proposals of shared nodes keep their bytes.
    #[schemars(
        description = "Workspace of a top-level node: null or \"shared\" for the session's shared \
                       workspace, or \"standalone\" for a separate worktree whose work stays on \
                       its own branch, only for work the request asks to keep on separate \
                       branches or in separate pull requests. A child always works in its \
                       parent's workspace."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<GraphProposalEnvironment>,
    /// Declarative requirements, subject to host support and permissions.
    pub execution: GraphProposalExecution,
    /// Logical identifier unique within this proposal, not a runtime ID.
    pub id: String,
    /// Named handoffs from declared outputs on prerequisite nodes.
    pub inputs: Vec<GraphProposalInput>,
    /// Desired outcome, separate from the referenced agent's instructions.
    pub objective: String,
    /// Named outputs containing the complete response under its schema.
    pub outputs: Vec<GraphProposalOutput>,
    /// Logical identifier of the top-level node, in this proposal or the
    /// graph it extends, that this node is a child of; null for a top-level
    /// node. A child shares its parent's workspace as part of the same
    /// deliverable and cannot have children of its own. The parent adds no
    /// ordering: each dependency waits only for the node it names.
    #[schemars(
        description = "ID of the top-level node, in this proposal or the extended graph, that \
                       this node is a child of: a step of the same deliverable that shares its \
                       parent's workspace. Null for a top-level node. Children cannot have \
                       children. A parent adds no ordering: a child that runs after its parent \
                       depends on it, a parent does not wait for its children, and depending on a \
                       parent does not wait for them, so a node that needs a child's work depends \
                       on that child."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

/// Execution requirements that contain no model, Env, task, or budget IDs.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphProposalExecution {
    /// Fresh utility or isolated task conversation; the host allocates context.
    pub context: GraphProposalContext,
    /// Requested host effects; this does not authorize those effects.
    pub post_processing: GraphProposalPostProcessing,
    /// Protocol schema to enforce for this node's response.
    pub response_profile: ProtocolRequestProfile,
    /// Requested Env access, intersected with host and agent restrictions.
    pub workspace_access: GraphProposalWorkspaceAccess,
}

/// Workspace a proposed top-level node asks to work in, without naming it:
/// the host derives the worktree, its branch, and its directory.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphProposalEnvironment {
    /// The session's shared worktree.
    Shared,
    /// A separate worktree of the session, on its own branch.
    Standalone,
}

/// Context lifetime requested without a host-owned task identity.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphProposalContext {
    /// Isolated utility with a fresh context for each execution.
    Fresh,
    /// Isolated, resumable task context allocated by the host.
    TaskConversation,
}

/// Requested host post-processing, independent of model tools.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphProposalPostProcessing {
    /// No mutating host effects.
    None,
    /// Ordered session effects, if authorized by the host.
    SessionWorkflow,
}

/// Resource requirements within the session Env, never a permission grant.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphProposalWorkspaceAccess {
    /// Share read-only access with other graph readers.
    SharedRead,
    /// Fresh read-only utility that tolerates concurrent ordinary host work.
    BackgroundRead,
    /// Serialize against all other Env work; writes still require permission.
    ExclusiveWrite,
}

/// Logical prerequisite; evidence satisfying it must come from the host.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphProposalDependency {
    /// Required condition, distinct from approval of the graph itself.
    pub gate: GraphProposalGate,
    /// Producing node's logical identifier in this proposal.
    pub node_id: String,
}

/// Host-established condition needed before a dependent node runs.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GraphProposalGate {
    /// Successful execution including ordered host effects and no questions.
    ExecutionSucceeded {},
    /// Successful, question-free execution with a validated named output.
    ResultValidated {
        /// Declared output on the prerequisite node.
        output_name: String,
    },
    /// Explicit host-recorded acceptance of an exact validated output version.
    ResultAccepted {
        /// Declared output on the prerequisite node.
        output_name: String,
    },
}

/// Named input referencing a producer's output, without an execution identity.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphProposalInput {
    /// Slot name unique on the consumer.
    pub name: String,
    /// Declared output name on the producer.
    pub output_name: String,
    /// Logical producer node, protected by a matching result dependency gate.
    pub producer_node_id: String,
}

/// Named complete response; it does not assert validation or acceptance.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphProposalOutput {
    /// Output name unique on the producer.
    pub name: String,
    /// Must match the producing node's response profile.
    pub schema: ProtocolRequestProfile,
}
