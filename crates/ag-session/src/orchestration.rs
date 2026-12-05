//! Pure conversion of an orchestrator's structural graph directives into
//! the graph proposals the host writes and approves in one step.
//!
//! A `start_graph` or `expand_graph` directive becomes an ordinary
//! [`GraphProposal`], so it launches through the same choice, resolution,
//! validation, and approval as a proposal the user approved. Nothing here
//! guesses or repairs: a node that does not fit is a refusal the model
//! reads in its next brief.

use std::collections::{BTreeMap, BTreeSet};

use ag_protocol::{
    GraphDirectiveNode, GraphProposal, GraphProposalContext, GraphProposalDependency,
    GraphProposalEnvironment, GraphProposalExecution, GraphProposalGate, GraphProposalInput,
    GraphProposalNode, GraphProposalOutcome, GraphProposalOutput, GraphProposalPostProcessing,
    GraphProposalResponse, GraphProposalTarget, GraphProposalWorkspaceAccess,
    ProtocolRequestProfile, TurnPrompt,
};

use crate::{
    AgentDefinition, AgentSelection, ExecutionGraph, GenerateGraphProposalRequest,
    GraphProposalCandidate, GraphProposalLimits, GraphProposalState, GraphProposalVersion,
    GraphProposalVersionOutcome, PermissionMode, SessionId, StartExecutionGraphRequest,
};

/// Whether every writer an orchestrator adds works in the session's own
/// worktree, whatever its directive asks.
///
/// With `false`, a top-level writer works in a standalone worktree, whose
/// branch the host publishes as a draft pull request once the user allowed
/// it, unless its directive sets `shares_session_worktree`.
pub const ORCHESTRATOR_WRITERS_SHARE_SESSION_WORKTREE: bool = false;

/// The one output every node an orchestrator adds produces.
pub const DIRECTIVE_NODE_OUTPUT: &str = "result";

/// Most nodes a session's graphs may hold that have not settled, counting
/// the ones a directive adds.
pub const MAX_UNSETTLED_SESSION_NODES: usize = 32;

/// One node of the graph an expansion adds to, as the brief listed it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectiveBaseNode {
    /// Whether it is a top-level node, which a new node may be a step of.
    pub is_top_level: bool,
    /// The one output a new node may read, if it has exactly one.
    pub output: Option<String>,
}

/// Where a structural directive puts its nodes.
#[derive(Clone, Copy, Debug)]
pub enum DirectiveTarget<'a> {
    /// A new graph with the directive's purpose label.
    NewGraph {
        /// The label as the model wrote it.
        label: Option<&'a str>,
    },
    /// The listed graph `handle`, at the revision the brief showed, whose
    /// listed nodes new nodes may depend on or be steps of.
    Expansion {
        /// The graph's brief handle.
        handle: &'a str,
        /// Its listed nodes, by identifier.
        nodes: &'a BTreeMap<String, DirectiveBaseNode>,
        /// The revision the brief showed.
        revision: u64,
    },
}

/// Why a structural directive's nodes are refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectiveNodeRefusal {
    /// A dependency names a node twice.
    DuplicateDependency,
    /// Two nodes share an identifier, or a new one reuses a listed node's.
    DuplicateId,
    /// An identifier does not match `[a-z0-9][a-z0-9-]{0,31}`.
    InvalidId,
    /// A new graph has no label with a letter or digit.
    InvalidLabel,
    /// A task is empty or too long.
    InvalidTask,
    /// The directive adds no nodes.
    NoNodes,
    /// A dependency names a listed node without exactly one output.
    NoResultToRead,
    /// A dependency names no node of the directive or of the listed graph.
    UnknownDependency,
    /// A parent names no top-level node of the directive or of the listed
    /// graph.
    UnknownParent,
    /// An agent is not in the catalog the brief listed.
    UnknownAgent,
}

impl DirectiveNodeRefusal {
    /// The reason the model reads.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::DuplicateDependency => "a node lists the same dependency twice",
            Self::DuplicateId => {
                "node ids must be unique within the graph, including the nodes it already has"
            }
            Self::InvalidId => {
                "node ids are 1 to 32 lowercase letters, digits, and hyphens, starting with a \
                 letter or digit"
            }
            Self::InvalidLabel => "a new graph needs a `label` with a letter or digit",
            Self::InvalidTask => "every node needs a `task` of 1 to 4096 bytes",
            Self::NoNodes => "it adds no nodes",
            Self::NoResultToRead => {
                "a dependency names a listed node that has no single result to read"
            }
            Self::UnknownDependency => {
                "`depends_on` may name only nodes of the same directive or, for `expand_graph`, \
                 nodes the status listed for that graph"
            }
            Self::UnknownParent => {
                "`parent_id` may name only a top-level node of the same directive or, for \
                 `expand_graph`, one the status listed for that graph"
            }
            Self::UnknownAgent => "it names an agent the status did not list",
        }
    }
}

/// Converts the `nodes` of a structural directive aimed at `target` into
/// the proposal the host publishes, each node's `task` as its objective.
///
/// A node runs as a task conversation answering with a session turn, and
/// produces [`DIRECTIVE_NODE_OUTPUT`]. A writer changes files under the
/// session workflow, and a reader only reads; a top-level writer works in
/// a standalone worktree unless its directive sets `shares_session_worktree`
/// or [`ORCHESTRATOR_WRITERS_SHARE_SESSION_WORKTREE`] is on. Each dependency
/// waits for the validated result of the node it names and reads it as an
/// input named after that node.
///
/// # Errors
/// Returns why the nodes are refused; see [`DirectiveNodeRefusal`].
pub fn directive_proposal(
    nodes: &[GraphDirectiveNode],
    agent_ids: &BTreeSet<String>,
    target: DirectiveTarget<'_>,
) -> Result<GraphProposal, DirectiveNodeRefusal> {
    convert(
        nodes,
        agent_ids,
        target,
        ORCHESTRATOR_WRITERS_SHARE_SESSION_WORKTREE,
    )
}

/// [`directive_proposal`], with writers sharing the session worktree when
/// `writers_share`, so tests reach both sides of the switch.
fn convert(
    nodes: &[GraphDirectiveNode],
    agent_ids: &BTreeSet<String>,
    target: DirectiveTarget<'_>,
    writers_share: bool,
) -> Result<GraphProposal, DirectiveNodeRefusal> {
    if nodes.is_empty() {
        return Err(DirectiveNodeRefusal::NoNodes);
    }
    let (target, base) = match target {
        DirectiveTarget::NewGraph { label } => {
            let label = label
                .and_then(ExecutionGraph::clean_label)
                .ok_or(DirectiveNodeRefusal::InvalidLabel)?;

            (GraphProposalTarget::new_graph(label), None)
        }
        DirectiveTarget::Expansion {
            handle,
            nodes,
            revision,
        } => (
            GraphProposalTarget::expansion(handle, revision),
            Some(nodes),
        ),
    };
    let mut ids = BTreeSet::new();
    for node in nodes {
        if !is_valid_id(&node.id) {
            return Err(DirectiveNodeRefusal::InvalidId);
        }
        if base.is_some_and(|base| base.contains_key(&node.id)) || !ids.insert(node.id.as_str()) {
            return Err(DirectiveNodeRefusal::DuplicateId);
        }
    }
    let top_level = nodes
        .iter()
        .filter(|node| parent_of(node).is_none())
        .map(|node| node.id.as_str())
        .collect::<BTreeSet<_>>();
    let nodes = nodes
        .iter()
        .map(|node| proposal_node(node, agent_ids, &ids, &top_level, base, writers_share))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(GraphProposal {
        nodes,
        target: Some(target),
    })
}

/// Whether `id` matches `[a-z0-9][a-z0-9-]{0,31}`.
fn is_valid_id(id: &str) -> bool {
    let is_allowed = |character: char| character.is_ascii_lowercase() || character.is_ascii_digit();

    id.len() <= GraphDirectiveNode::ID_MAX_CHARS
        && id.chars().next().is_some_and(is_allowed)
        && id
            .chars()
            .all(|character| is_allowed(character) || character == '-')
}

/// The parent `node` names, treating a blank one as none, as a transport
/// that must send every key may.
fn parent_of(node: &GraphDirectiveNode) -> Option<&str> {
    node.parent_id
        .as_deref()
        .filter(|parent_id| !parent_id.trim().is_empty())
}

/// Converts one directive node, checking what it names against the
/// directive's `ids` and `top_level` nodes and the listed `base` nodes; a
/// top-level writer is standalone unless `writers_share` or it asks to
/// share.
fn proposal_node(
    node: &GraphDirectiveNode,
    agent_ids: &BTreeSet<String>,
    ids: &BTreeSet<&str>,
    top_level: &BTreeSet<&str>,
    base: Option<&BTreeMap<String, DirectiveBaseNode>>,
    writers_share: bool,
) -> Result<GraphProposalNode, DirectiveNodeRefusal> {
    if !agent_ids.contains(&node.agent_id) {
        return Err(DirectiveNodeRefusal::UnknownAgent);
    }
    let task = node
        .task
        .chars()
        .filter(|character| !ag_protocol::is_hidden_character(*character))
        .collect::<String>()
        .trim()
        .to_string();
    if task.is_empty() || task.len() > GraphDirectiveNode::TASK_MAX_BYTES {
        return Err(DirectiveNodeRefusal::InvalidTask);
    }
    let parent_id = parent_of(node);
    if let Some(parent_id) = parent_id {
        let is_listed_top_level = base
            .and_then(|base| base.get(parent_id))
            .is_some_and(|parent| parent.is_top_level);
        if parent_id == node.id || !(top_level.contains(parent_id) || is_listed_top_level) {
            return Err(DirectiveNodeRefusal::UnknownParent);
        }
    }
    let mut named = BTreeSet::new();
    let mut dependencies = Vec::with_capacity(node.depends_on.len());
    let mut inputs = Vec::with_capacity(node.depends_on.len());
    for dependency in &node.depends_on {
        if !named.insert(dependency.as_str()) {
            return Err(DirectiveNodeRefusal::DuplicateDependency);
        }
        let output_name = if *dependency != node.id && ids.contains(dependency.as_str()) {
            DIRECTIVE_NODE_OUTPUT.to_string()
        } else {
            base.and_then(|base| base.get(dependency))
                .ok_or(DirectiveNodeRefusal::UnknownDependency)?
                .output
                .clone()
                .ok_or(DirectiveNodeRefusal::NoResultToRead)?
        };
        dependencies.push(GraphProposalDependency {
            gate: GraphProposalGate::ResultValidated {
                output_name: output_name.clone(),
            },
            node_id: dependency.clone(),
        });
        inputs.push(GraphProposalInput {
            name: dependency.clone(),
            output_name,
            producer_node_id: dependency.clone(),
        });
    }
    let is_standalone =
        node.writes && parent_id.is_none() && !writers_share && !node.shares_session_worktree;

    Ok(GraphProposalNode {
        agent_id: node.agent_id.clone(),
        dependencies,
        environment: is_standalone.then_some(GraphProposalEnvironment::Standalone),
        execution: GraphProposalExecution {
            context: GraphProposalContext::TaskConversation,
            post_processing: if node.writes {
                GraphProposalPostProcessing::SessionWorkflow
            } else {
                GraphProposalPostProcessing::None
            },
            response_profile: ProtocolRequestProfile::SessionTurn,
            workspace_access: if node.writes {
                GraphProposalWorkspaceAccess::ExclusiveWrite
            } else {
                GraphProposalWorkspaceAccess::SharedRead
            },
        },
        id: node.id.clone(),
        inputs,
        objective: task,
        outputs: vec![GraphProposalOutput {
            name: DIRECTIVE_NODE_OUTPUT.to_string(),
            schema: ProtocolRequestProfile::SessionTurn,
        }],
        parent_id: parent_id.map(str::to_string),
    })
}

/// What the host captures to publish a structural directive's proposal.
#[derive(Clone, Debug)]
pub struct DirectivePublication {
    /// The session's provider and model, which every node runs with.
    pub agent: AgentSelection,
    /// The graph an expansion adds to, as it is stored now; `None` for a
    /// new graph.
    pub candidate: Option<GraphProposalCandidate>,
    /// The enabled agent definitions of the session's catalog.
    pub definitions: Vec<AgentDefinition>,
    /// The proposal identity, derived from the directive's batch and
    /// position.
    pub id: String,
    /// The proposal the directive converted to.
    pub proposal: GraphProposal,
    /// The provider calls a new graph's budget is allotted from the
    /// session's pool; an expansion spends from its graph's budget.
    pub provider_calls: usize,
    /// The shared request every node reads: the user's message.
    pub request: String,
    /// The session.
    pub session_id: SessionId,
}

impl DirectivePublication {
    /// The proposal state the host publishes and approves in one step, with
    /// the launch that starts it: one resolved version whose launch is
    /// computed by the same choice and resolution as a generated proposal's,
    /// so the store's approval checks it exactly as it checks one.
    ///
    /// # Errors
    /// Returns why the proposal does not resolve against what was captured,
    /// such as an agent no longer enabled, a stale expansion target, or a
    /// graph that does not validate.
    pub fn state(self) -> Result<(GraphProposalState, StartExecutionGraphRequest), String> {
        let mut state = GraphProposalState {
            agent: self.agent,
            candidates: self.candidate.into_iter().collect(),
            definitions: self.definitions,
            input: GenerateGraphProposalRequest {
                id: self.id.clone(),
                request: TurnPrompt::from_text(self.request),
                session_id: self.session_id,
            },
            limits: GraphProposalLimits {
                provider_calls: self.provider_calls,
                ..GraphProposalLimits::default()
            },
            omitted_candidates: 0,
            permission: PermissionMode::AutoEdit,
            version: GraphProposalVersion {
                answers: Vec::new(),
                approval: None,
                attachments: Vec::new(),
                is_cancelled: false,
                number: 1,
                outcome: GraphProposalVersionOutcome::Generating,
                parent_id: format!("graph-proposal:{}:1", self.id),
                utility_run_id: None,
            },
        };
        let choice = state.choice(&self.proposal)?;
        let launch = state.launch(&choice, &self.proposal)?;
        state.version.outcome = GraphProposalVersionOutcome::Generated {
            launch: Some(Box::new(launch.clone())),
            response: GraphProposalResponse {
                outcome: GraphProposalOutcome::Proposal {
                    proposal: self.proposal,
                },
            },
        };

        Ok((state, launch))
    }
}

#[cfg(test)]
#[path = "orchestration_test.rs"]
mod tests;
