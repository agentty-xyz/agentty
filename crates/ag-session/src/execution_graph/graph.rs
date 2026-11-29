//! Static execution graph revisions, their structural validation, and exact
//! input binding.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::num::NonZeroU64;

use petgraph::algo;
use petgraph::graph::DiGraph;
use serde::{Deserialize, Serialize};
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_segmentation::UnicodeSegmentation;

use super::{
    GraphCompletionGate, GraphContext, GraphContractError, GraphExecutionRef, GraphNode,
    GraphPostProcessing, GraphResolvedInput, GraphResult, GraphResultState, GraphWithdrawalLink,
    GraphWithdrawalStep, GraphWorkspaceAccess,
};
use crate::{EnvId, SessionId, TaskWorktreeBase, TaskWorktreeId};

/// A revision of an arbitrary static execution graph owned by one session.
///
/// These contracts do not persist, schedule, or execute nodes. Hosts validate
/// before admission and enforce budgets, record ownership, permissions, Env
/// conflicts, and existing worker capacity. A revision is a stale-action fence,
/// not authorization to mutate started work or automatically replay after
/// restart.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ExecutionGraph {
    /// Stable graph-instance identity, separate from command delivery identity.
    pub id: String,
    /// Nodes in caller order; validation never reorders or dispatches them.
    pub nodes: Vec<GraphNode>,
    /// Nonzero immutable revision captured by every admitted execution/result.
    pub revision: NonZeroU64,
    /// Session owning this graph and its currently supported shared local Env.
    pub session_id: SessionId,
}

impl ExecutionGraph {
    /// Most characters a graph's purpose label keeps, including the ellipsis
    /// that marks a shortened one.
    pub const MAX_LABEL_CHARS: usize = 48;
    /// Most combining marks a label keeps on one base character.
    pub const MAX_LABEL_MARKS: usize = 3;

    /// Cleans an untrusted purpose label into the form a host stores beside
    /// the graph, outside its snapshot.
    ///
    /// Every character that is a control, format, surrogate, private-use, or
    /// unassigned character, every other default-ignorable code point,
    /// including variation selectors and the Hangul fillers, is removed, and
    /// whitespace runs become one space. Marks before the first base are
    /// removed, and each grapheme cluster keeps at most
    /// [`Self::MAX_LABEL_MARKS`] marks; marks that follow a base, such as
    /// Burmese vowel signs, stay with it. A label longer than
    /// [`Self::MAX_LABEL_CHARS`] is shortened with an ellipsis between
    /// grapheme clusters. Returns `None` unless a letter or digit remains.
    ///
    /// Cleaning is idempotent, so a host that stores only labels this
    /// returns never refuses one it cleaned.
    #[must_use]
    pub fn clean_label(raw: &str) -> Option<String> {
        let visible = raw
            .chars()
            .map(|character| {
                if character.is_whitespace() {
                    ' '
                } else {
                    character
                }
            })
            .filter(|character| !Self::is_hidden_label_character(*character))
            .collect::<String>();
        let words = Self::collapse_whitespace(&visible);
        let based = words
            .trim_start_matches(|character| character == ' ' || Self::is_label_mark(character));
        let graphemes = based
            .graphemes(true)
            .map(Self::capped_grapheme)
            .collect::<Vec<_>>();
        let mut label = graphemes.concat();
        if label.chars().count() > Self::MAX_LABEL_CHARS {
            let mut kept = String::new();
            for grapheme in &graphemes {
                if kept.chars().count() + grapheme.chars().count() > Self::MAX_LABEL_CHARS - 1 {
                    break;
                }
                kept.push_str(grapheme);
            }
            label = format!("{}…", kept.trim_end());
        }

        label.chars().any(char::is_alphanumeric).then_some(label)
    }

    /// `text` with whitespace runs as single spaces and none at either end.
    fn collapse_whitespace(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// How the user knows a graph a proposal launched: its purpose `label`,
    /// with its `ordinal` beside it when another such graph of the session
    /// shares the label, or `graph N` without a label. The ordinal is the
    /// graph's position among the session's proposal-launched graphs in
    /// creation order, canceled ones included, from 1, so it never changes.
    #[must_use]
    pub fn display_name(label: Option<&str>, ordinal: usize, shares_label: bool) -> String {
        match label {
            Some(label) if shares_label => format!("{label} (graph {ordinal})"),
            Some(label) => label.to_string(),
            None => format!("graph {ordinal}"),
        }
    }

    /// Checks identities, execution profiles, local references, the two-level
    /// node hierarchy, and acyclicity.
    ///
    /// # Errors
    /// Rejects empty graphs, blank or duplicate identities, foreign Envs,
    /// incompatible schemas/profiles, missing nodes/outputs, ungated inputs,
    /// duplicate edges, and cycles, plus children whose parent is missing, is
    /// itself a child, or works in another Env. No storage or runtime is
    /// consulted.
    pub fn validate(&self) -> Result<(), GraphContractError> {
        GraphContractError::require(&self.id, "graph_id")?;
        GraphContractError::require(self.session_id.as_str(), "session_id")?;
        if self.nodes.is_empty() {
            return Err(GraphContractError::EmptyGraph);
        }

        let mut nodes = HashMap::new();
        let mut tasks = HashSet::new();
        for node in &self.nodes {
            Self::validate_node(node)?;
            if nodes.insert(node.id.as_str(), node).is_some() {
                return Err(Self::duplicate("node", &node.id));
            }
            if node.env_id.session_id() != &self.session_id {
                return Err(GraphContractError::ForeignEnv);
            }
            if let GraphContext::TaskConversation { task_id } = &node.execution.context
                && !tasks.insert(task_id)
            {
                return Err(Self::duplicate("task", task_id));
            }
        }
        for node in &self.nodes {
            Self::validate_parent(node, &nodes)?;
            if let EnvId::TaskWorktree(worktree) = &node.env_id
                && !worktree.is_valid()
            {
                return Err(GraphContractError::InvalidWorktreeId(node.id.clone()));
            }
            Self::validate_dependencies(node, &nodes)?;
        }
        self.validate_acyclic()?;
        let bases = self.task_worktree_bases(&nodes)?;

        self.validate_worktree_children(&nodes, &bases)
    }

    /// Returns the nodes of this graph, whose live state is `progress`,
    /// that are still to run and need task worktree `worktree`: those that
    /// will work in it, and top-level nodes of other worktrees that will
    /// start from its branch while their own worktree is not in `kept`, the
    /// session's ready worktrees, since one that exists no longer needs its
    /// base. A node is still to run while it is pending, including one
    /// with a retry recorded, or waits for answers. Nodes of a canceled or
    /// completed graph never run again, so they need nothing.
    pub fn worktree_dependents(
        &self,
        progress: &super::ExecutionGraphProgress,
        worktree: &TaskWorktreeId,
        kept: &[TaskWorktreeId],
    ) -> Vec<String> {
        if matches!(
            progress.status,
            super::ExecutionGraphStatus::Cancelled | super::ExecutionGraphStatus::Completed
        ) {
            return Vec::new();
        }
        let env = EnvId::TaskWorktree(worktree.clone());
        let base = Ok(TaskWorktreeBase::TaskWorktree(worktree.clone()));

        self.nodes
            .iter()
            .filter(|node| {
                let unstarted = progress.nodes.iter().any(|state| {
                    state.node_id == node.id
                        && matches!(
                            state.status,
                            super::GraphNodeStatus::Pending
                                | super::GraphNodeStatus::AwaitingAnswers
                        )
                });
                let starts_from_it = || match &node.env_id {
                    EnvId::TaskWorktree(own) if node.parent_id.is_none() && !kept.contains(own) => {
                        self.task_worktree_base(own) == base
                    }
                    _ => false,
                };

                unstarted && (node.env_id == env || starts_from_it())
            })
            .map(|node| node.id.clone())
            .collect()
    }

    /// Returns the branch the task worktree `worktree` starts from: the
    /// branch of the work its top-level node depends on directly.
    ///
    /// A dependency in another task worktree brings that worktree's branch,
    /// so the worktrees stack; a writer in the session worktree brings the
    /// session branch; a reader there brings nothing. A branch that another
    /// such branch already starts from adds nothing, and without any the
    /// worktree starts from the session's base branch.
    ///
    /// # Errors
    /// Fails for a graph that does not validate, and for a worktree no node
    /// of this graph works in.
    pub fn task_worktree_base(
        &self,
        worktree: &TaskWorktreeId,
    ) -> Result<TaskWorktreeBase, GraphContractError> {
        self.validate()?;
        let nodes = self
            .nodes
            .iter()
            .map(|node| (node.id.as_str(), node))
            .collect::<HashMap<_, _>>();

        self.task_worktree_bases(&nodes)?
            .remove(worktree)
            .ok_or(GraphContractError::ForeignEnv)
    }

    /// Returns the next revision: this one with `nodes` appended.
    ///
    /// Existing nodes stay exactly as they are, so their executions, results,
    /// and pinned inputs remain valid under the new revision. Appended nodes
    /// may depend on existing nodes, never the reverse, and may be children
    /// of existing top-level nodes.
    ///
    /// # Errors
    /// Rejects an empty expansion, an exhausted revision counter, and any
    /// expanded graph that fails [`Self::validate`], such as one reusing a
    /// node or task identity.
    pub fn expand(&self, nodes: Vec<GraphNode>) -> Result<Self, GraphContractError> {
        if nodes.is_empty() {
            return Err(GraphContractError::EmptyExpansion);
        }
        let revision = self
            .revision
            .checked_add(1)
            .ok_or(GraphContractError::RevisionExhausted)?;
        let mut graph = self.clone();
        graph.nodes.extend(nodes);
        graph.revision = revision;
        graph.validate()?;

        Ok(graph)
    }

    /// The nodes as proposal generation sees them when a request extends
    /// this graph: each node's identity, agent, parent, dependencies,
    /// outputs, and access, without captured instructions or host
    /// identities. Nodes in `withdrawn` stay listed, so a planner sees what
    /// was removed, and carry `"withdrawn": true`; no new node may use them.
    /// Nodes in a task worktree carry `"environment": "standalone"`, without
    /// naming the worktree, so a planner can keep a new node's dependencies
    /// on one branch.
    pub fn proposal_input(&self, withdrawn: &BTreeSet<String>) -> serde_json::Value {
        self.nodes
            .iter()
            .map(|node| {
                let mut input = serde_json::json!({
                    "agent_id": node.definition.id,
                    "dependencies": node.dependencies,
                    "id": node.id,
                    "objective": node.objective,
                    "outputs": node.outputs,
                    "parent_id": node.parent_id,
                    "response_profile": node.execution.response_profile,
                    "workspace_access": node.execution.workspace_access,
                });
                if withdrawn.contains(&node.id) {
                    input["withdrawn"] = serde_json::Value::Bool(true);
                }
                if matches!(node.env_id, EnvId::TaskWorktree(_)) {
                    input["environment"] = serde_json::json!("standalone");
                }

                input
            })
            .collect()
    }

    /// Refuses `appended` nodes that depend on, or are children of, a node
    /// in `withdrawn`: a withdrawn node never runs, so nothing can wait for
    /// it or join its deliverable. Hosts check an expansion with it before
    /// they show it and again when they record it.
    ///
    /// # Errors
    /// Names the first appended node that uses a withdrawn node.
    pub fn refuse_withdrawn_references(
        appended: &[GraphNode],
        withdrawn: &BTreeSet<String>,
    ) -> Result<(), GraphContractError> {
        for node in appended {
            if let Some(parent) = node.parent_id.as_ref().filter(|id| withdrawn.contains(*id)) {
                return Err(GraphContractError::WithdrawnParent {
                    node: node.id.clone(),
                    parent: parent.clone(),
                });
            }
            if let Some(dependency) = node
                .dependencies
                .iter()
                .find(|dependency| withdrawn.contains(&dependency.node_id))
            {
                return Err(GraphContractError::WithdrawnDependency {
                    dependency: dependency.node_id.clone(),
                    node: node.id.clone(),
                });
            }
        }

        Ok(())
    }

    /// The nodes withdrawing `node_id` takes, with how each joins: `node_id`
    /// first, then its children, then every other node that could never
    /// run, in declaration order. Hosts skip nodes already withdrawn.
    ///
    /// A withdrawn parent takes its children, since a parent and its
    /// children are one deliverable, and a withdrawn node takes every node
    /// that depends on it, directly or through other withdrawn nodes. A
    /// child takes its own dependents, which can include its parent, and
    /// through the parent its siblings.
    pub fn withdrawal_closure(&self, node_id: &str) -> Vec<GraphWithdrawalStep> {
        let mut links = HashMap::<&str, Option<GraphWithdrawalLink>>::from([(node_id, None)]);
        loop {
            let count = links.len();
            for node in &self.nodes {
                if links.contains_key(node.id.as_str()) {
                    continue;
                }
                let link = node
                    .parent_id
                    .as_deref()
                    .filter(|parent_id| links.contains_key(parent_id))
                    .map(|via| GraphWithdrawalLink {
                        is_child: true,
                        via: via.to_string(),
                    })
                    .or_else(|| {
                        node.dependencies
                            .iter()
                            .find(|dependency| links.contains_key(dependency.node_id.as_str()))
                            .map(|dependency| GraphWithdrawalLink {
                                is_child: false,
                                via: dependency.node_id.clone(),
                            })
                    });
                if link.is_some() {
                    links.insert(node.id.as_str(), link);
                }
            }
            if links.len() == count {
                break;
            }
        }
        let (children, others): (Vec<_>, Vec<_>) = self
            .nodes
            .iter()
            .filter(|node| node.id != node_id && links.contains_key(node.id.as_str()))
            .partition(|node| node.parent_id.as_deref() == Some(node_id));

        std::iter::once(node_id)
            .chain(
                children
                    .into_iter()
                    .chain(others)
                    .map(|node| node.id.as_str()),
            )
            .map(|id| GraphWithdrawalStep {
                link: links.remove(id).flatten(),
                node_id: id.to_string(),
            })
            .collect()
    }

    /// Pins one declared input to a host-loaded, validated or accepted version.
    ///
    /// The result may come from this revision or an earlier one; hosts admit
    /// an earlier one only when every later revision appended nodes. This
    /// checks shape and consistency only. Hosts must load result state
    /// from authoritative storage, validate all dependency gates atomically at
    /// dispatch, and persist every resolved input with the execution admission.
    ///
    /// # Errors
    /// Rejects invalid graphs, undeclared inputs, foreign or stale results,
    /// schema/execution mismatches, and unsatisfied result gates.
    pub fn bind_input(
        &self,
        node_id: &str,
        input_name: &str,
        result: &GraphResult,
    ) -> Result<GraphResolvedInput, GraphContractError> {
        self.validate()?;
        result.reference.validate()?;
        let consumer = self.node(node_id)?;
        let binding = consumer
            .inputs
            .iter()
            .find(|input| input.name == input_name)
            .ok_or(GraphContractError::ResultMismatch("declared input"))?;
        let reference = &result.reference;
        // A result from an earlier revision stays bindable once later
        // revisions only appended nodes; hosts check that lineage.
        if reference.graph_id != self.id || reference.graph_revision > self.revision {
            return Err(GraphContractError::ResultMismatch(
                "graph identity or revision",
            ));
        }
        if reference.node_id != binding.producer_node_id
            || reference.output_name != binding.output_name
        {
            return Err(GraphContractError::ResultMismatch("producer or output"));
        }
        let producer = self.node(&reference.node_id)?;
        if reference.schema != producer.execution.response_profile {
            return Err(GraphContractError::ResultMismatch("output schema"));
        }
        match (&producer.execution.context, &reference.execution) {
            (GraphContext::Fresh, GraphExecutionRef::UtilityRun { .. }) => {}
            (
                GraphContext::TaskConversation { task_id },
                GraphExecutionRef::TaskAttempt {
                    task_id: producing_task,
                    ..
                },
            ) if task_id == producing_task => {}
            _ => return Err(GraphContractError::ResultMismatch("execution authority")),
        }

        for dependency in &consumer.dependencies {
            if dependency.node_id == reference.node_id
                && dependency.gate.output_name() == Some(reference.output_name.as_str())
            {
                let satisfied = match dependency.gate {
                    GraphCompletionGate::ResultAccepted { .. } => {
                        result.state == GraphResultState::Accepted
                    }
                    _ => result.state != GraphResultState::Produced,
                };
                if !satisfied {
                    return Err(GraphContractError::UnsatisfiedGate);
                }
            }
        }

        Ok(GraphResolvedInput {
            name: input_name.to_string(),
            result: reference.clone(),
        })
    }

    /// Looks up a node using the same scoped error for consumers and producers.
    fn node(&self, id: &str) -> Result<&GraphNode, GraphContractError> {
        self.nodes
            .iter()
            .find(|node| node.id == id)
            .ok_or_else(|| GraphContractError::UnknownNode(id.to_string()))
    }

    /// Validates fields owned by a single node without following edges.
    fn validate_node(node: &GraphNode) -> Result<(), GraphContractError> {
        GraphContractError::require(&node.id, "node_id")?;
        GraphContractError::require(&node.definition.id, "definition.id")?;
        GraphContractError::require(&node.definition.prompt, "definition.prompt")?;
        GraphContractError::require(&node.objective, "objective")?;
        GraphContractError::require(&node.request.text, "request")?;
        node.execution.validate()?;
        if node.definition.read_only
            && node.execution.post_processing == GraphPostProcessing::SessionWorkflow
        {
            return Err(GraphContractError::InvalidProfile(
                "read-only definitions cannot perform host mutation effects",
            ));
        }
        let mut outputs = HashSet::new();
        for output in &node.outputs {
            GraphContractError::require(&output.name, "output_name")?;
            if !outputs.insert(&output.name) {
                return Err(Self::duplicate("output", &output.name));
            }
            if output.schema != node.execution.response_profile {
                return Err(GraphContractError::InvalidProfile(
                    "output schema must match the producing response profile",
                ));
            }
        }
        let mut inputs = HashSet::new();
        for input in &node.inputs {
            GraphContractError::require(&input.name, "input_name")?;
            GraphContractError::require(&input.producer_node_id, "producer_node_id")?;
            GraphContractError::require(&input.output_name, "output_name")?;
            if !inputs.insert(&input.name) {
                return Err(Self::duplicate("input", &input.name));
            }
        }

        Ok(())
    }

    /// Requires a child's parent to be a top-level node of this graph that
    /// shares the child's Env, so the hierarchy has two levels.
    fn validate_parent(
        node: &GraphNode,
        nodes: &HashMap<&str, &GraphNode>,
    ) -> Result<(), GraphContractError> {
        let Some(parent_id) = &node.parent_id else {
            return Ok(());
        };
        GraphContractError::require(parent_id, "parent_id")?;
        if *parent_id == node.id {
            return Err(GraphContractError::SelfParent(node.id.clone()));
        }
        let (child, named_parent) = (node.id.clone(), parent_id.clone());
        let Some(parent) = nodes.get(parent_id.as_str()) else {
            return Err(GraphContractError::UnknownParent {
                node: child,
                parent: named_parent,
            });
        };
        if parent.parent_id.is_some() {
            return Err(GraphContractError::NestedParent {
                node: child,
                parent: named_parent,
            });
        }
        if parent.env_id != node.env_id {
            return Err(GraphContractError::ParentEnvMismatch {
                node: child,
                parent: named_parent,
            });
        }

        Ok(())
    }

    /// Validates each gate and requires a matching gate for every result input.
    fn validate_dependencies(
        node: &GraphNode,
        nodes: &HashMap<&str, &GraphNode>,
    ) -> Result<(), GraphContractError> {
        let mut dependencies = HashSet::new();
        for dependency in &node.dependencies {
            let producer = nodes
                .get(dependency.node_id.as_str())
                .ok_or_else(|| GraphContractError::UnknownNode(dependency.node_id.clone()))?;
            if !dependencies.insert(dependency) {
                return Err(Self::duplicate("dependency", &dependency.node_id));
            }
            if let Some(output_name) = dependency.gate.output_name() {
                Self::require_output(producer, output_name)?;
            }
        }
        for input in &node.inputs {
            let producer = nodes
                .get(input.producer_node_id.as_str())
                .ok_or_else(|| GraphContractError::UnknownNode(input.producer_node_id.clone()))?;
            Self::require_output(producer, &input.output_name)?;
            if !node.dependencies.iter().any(|dependency| {
                dependency.node_id == input.producer_node_id
                    && dependency.gate.output_name() == Some(input.output_name.as_str())
            }) {
                return Err(GraphContractError::UngatedInput(input.name.clone()));
            }
        }

        Ok(())
    }

    /// Reports undeclared outputs consistently for both gates and bindings.
    fn require_output(node: &GraphNode, name: &str) -> Result<(), GraphContractError> {
        if !node.outputs.iter().any(|output| output.name == name) {
            return Err(GraphContractError::UnknownOutput {
                node: node.id.clone(),
                output: name.to_string(),
            });
        }

        Ok(())
    }

    /// Checks validated dependency references with an iterative traversal,
    /// preserving caller order and avoiding recursion for caller-supplied
    /// depth.
    fn validate_acyclic(&self) -> Result<(), GraphContractError> {
        let mut topology = DiGraph::<(), ()>::new();
        let indices: HashMap<_, _> = self
            .nodes
            .iter()
            .map(|node| (node.id.as_str(), topology.add_node(())))
            .collect();
        for node in &self.nodes {
            for dependency in &node.dependencies {
                topology.add_edge(
                    indices[dependency.node_id.as_str()],
                    indices[node.id.as_str()],
                    (),
                );
            }
        }

        algo::toposort(&topology, None)
            .map(|_| ())
            .map_err(|_| GraphContractError::Cycle)
    }

    /// Requires each task worktree to have one top-level node, a writer that
    /// owns it, and resolves the branch each worktree starts from, as
    /// [`Self::task_worktree_base`] describes. Worktrees are resolved after
    /// the worktrees they stack on, without recursion.
    ///
    /// Worktrees that wait for each other, such as two owners that each
    /// depend on a child of the other, could never be created and are a
    /// cycle.
    fn task_worktree_bases(
        &self,
        nodes: &HashMap<&str, &GraphNode>,
    ) -> Result<HashMap<TaskWorktreeId, TaskWorktreeBase>, GraphContractError> {
        let mut owners = Vec::<(&TaskWorktreeId, &GraphNode)>::new();
        for node in &self.nodes {
            let EnvId::TaskWorktree(worktree) = &node.env_id else {
                continue;
            };
            if node.parent_id.is_some() {
                continue;
            }
            if node.execution.workspace_access != GraphWorkspaceAccess::ExclusiveWrite {
                return Err(GraphContractError::ReadOnlyTaskWorktree(node.id.clone()));
            }
            // Only the commit makes the work reach the worktree's branch.
            if node.execution.post_processing != GraphPostProcessing::SessionWorkflow {
                return Err(GraphContractError::UncommittedTaskWorktree(node.id.clone()));
            }
            if let Some((_, first)) = owners.iter().find(|(owned, _)| *owned == worktree) {
                return Err(GraphContractError::SharedTaskWorktree {
                    first: first.id.clone(),
                    second: node.id.clone(),
                });
            }
            owners.push((worktree, node));
        }
        let mut topology = DiGraph::<(), ()>::new();
        let indices = owners
            .iter()
            .map(|(worktree, _)| (*worktree, topology.add_node(())))
            .collect::<HashMap<_, _>>();
        let mut sources = Vec::with_capacity(owners.len());
        for (worktree, owner) in &owners {
            let mut found = Vec::<(TaskWorktreeBase, &str)>::new();
            for dependency in &owner.dependencies {
                let producer = nodes[dependency.node_id.as_str()];
                let Some(branch) = Self::committed_branch_of(owner, producer, worktree)? else {
                    continue;
                };
                if let TaskWorktreeBase::TaskWorktree(source) = &branch {
                    if source == *worktree {
                        return Err(GraphContractError::WorktreeOwnerAwaitsChild {
                            child: producer.id.clone(),
                            node: owner.id.clone(),
                        });
                    }
                    // A child shares its parent's worktree, so the
                    // producer's worktree always has a top-level owner.
                    topology.add_edge(indices[source], indices[worktree], ());
                }
                if !found.iter().any(|(known, _)| *known == branch) {
                    found.push((branch, producer.id.as_str()));
                }
            }
            sources.push(found);
        }
        let order = algo::toposort(&topology, None).map_err(|_| GraphContractError::Cycle)?;
        let mut bases = HashMap::new();
        for index in order {
            let (worktree, owner) = owners[index.index()];
            let found = &sources[index.index()];
            let chains = found
                .iter()
                .map(|(branch, _)| Self::worktree_chain(branch, &bases))
                .collect::<Vec<_>>();
            let kept = found
                .iter()
                .enumerate()
                .filter(|(position, (branch, _))| {
                    !chains
                        .iter()
                        .enumerate()
                        .any(|(other, chain)| other != *position && chain.contains(branch))
                })
                .map(|(_, source)| source)
                .collect::<Vec<_>>();
            let base = match kept.as_slice() {
                [] => TaskWorktreeBase::BaseBranch,
                [(branch, _)] => branch.clone(),
                _ => {
                    return Err(GraphContractError::MultipleBases {
                        bases: kept.iter().map(|(_, id)| (*id).to_string()).collect(),
                        node: owner.id.clone(),
                    });
                }
            };
            bases.insert(worktree.clone(), base);
        }

        Ok(bases)
    }

    /// The branch whose history `node`'s work joins: its task worktree's
    /// branch, or the session branch for a writer in the session worktree.
    /// Readers in the session worktree leave no work on a branch.
    fn branch_of(node: &GraphNode) -> Option<TaskWorktreeBase> {
        match &node.env_id {
            EnvId::TaskWorktree(worktree) => Some(TaskWorktreeBase::TaskWorktree(worktree.clone())),
            EnvId::SessionWorktree(_) => (node.execution.workspace_access
                == GraphWorkspaceAccess::ExclusiveWrite)
                .then_some(TaskWorktreeBase::SessionBranch),
        }
    }

    /// The branch whose history `producer`'s work joins, for `dependent` in
    /// task worktree `worktree`.
    ///
    /// # Errors
    /// Refuses a writer in another checkout whose work is never committed:
    /// its edits would stay there, so `dependent` would start without them.
    /// A writer in `dependent`'s own worktree shares its checkout.
    fn committed_branch_of(
        dependent: &GraphNode,
        producer: &GraphNode,
        worktree: &TaskWorktreeId,
    ) -> Result<Option<TaskWorktreeBase>, GraphContractError> {
        let branch = Self::branch_of(producer);
        let shares_checkout = matches!(
            &branch,
            Some(TaskWorktreeBase::TaskWorktree(own)) if own == worktree
        );
        if branch.is_some()
            && !shares_checkout
            && producer.execution.workspace_access == GraphWorkspaceAccess::ExclusiveWrite
            && producer.execution.post_processing != GraphPostProcessing::SessionWorkflow
        {
            return Err(GraphContractError::UncommittedDependency {
                dependency: producer.id.clone(),
                node: dependent.id.clone(),
            });
        }

        Ok(branch)
    }

    /// `start` followed by every branch it starts from among the resolved
    /// `bases`, nearest first.
    fn worktree_chain(
        start: &TaskWorktreeBase,
        bases: &HashMap<TaskWorktreeId, TaskWorktreeBase>,
    ) -> Vec<TaskWorktreeBase> {
        let mut chain = vec![start.clone()];
        while let Some(TaskWorktreeBase::TaskWorktree(worktree)) = chain.last()
            && let Some(next) = bases.get(worktree)
        {
            chain.push(next.clone());
        }

        chain
    }

    /// Requires every dependency of a child in a task worktree to have left
    /// its work on a branch the worktree's branch contains, so the child
    /// sees the work it waited for.
    fn validate_worktree_children(
        &self,
        nodes: &HashMap<&str, &GraphNode>,
        bases: &HashMap<TaskWorktreeId, TaskWorktreeBase>,
    ) -> Result<(), GraphContractError> {
        for node in &self.nodes {
            let EnvId::TaskWorktree(worktree) = &node.env_id else {
                continue;
            };
            if node.parent_id.is_none() {
                continue;
            }
            let chain =
                Self::worktree_chain(&TaskWorktreeBase::TaskWorktree(worktree.clone()), bases);
            for dependency in &node.dependencies {
                let producer = nodes[dependency.node_id.as_str()];
                if Self::committed_branch_of(node, producer, worktree)?
                    .is_some_and(|branch| !chain.contains(&branch))
                {
                    return Err(GraphContractError::WorktreeChain {
                        dependency: producer.id.clone(),
                        node: node.id.clone(),
                    });
                }
            }
        }

        Ok(())
    }

    /// Constructs a scoped uniqueness error without losing the conflicting ID.
    fn duplicate(kind: &'static str, id: &str) -> GraphContractError {
        GraphContractError::Duplicate {
            kind,
            id: id.to_string(),
        }
    }

    /// Whether a label drops `character`: a control, format, surrogate,
    /// private-use, or unassigned character, or a default-ignorable code
    /// point of another category. Those are the `Other_Default_Ignorable`
    /// code points, among them the Hangul fillers, and the variation
    /// selectors.
    fn is_hidden_label_character(character: char) -> bool {
        matches!(
            get_general_category(character),
            GeneralCategory::Control
                | GeneralCategory::Format
                | GeneralCategory::Surrogate
                | GeneralCategory::PrivateUse
                | GeneralCategory::Unassigned
        ) || matches!(
            character,
            '\u{034F}'
                | '\u{115F}'..='\u{1160}'
                | '\u{17B4}'..='\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FFA0}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
    }

    /// Whether `character` is a combining mark: nonspacing, spacing, or
    /// enclosing.
    fn is_label_mark(character: char) -> bool {
        matches!(
            get_general_category(character),
            GeneralCategory::NonspacingMark
                | GeneralCategory::SpacingMark
                | GeneralCategory::EnclosingMark
        )
    }

    /// `grapheme` with at most [`Self::MAX_LABEL_MARKS`] combining marks.
    fn capped_grapheme(grapheme: &str) -> String {
        let mut marks = 0;

        grapheme
            .chars()
            .filter(|character| {
                if !Self::is_label_mark(*character) {
                    return true;
                }
                marks += 1;

                marks <= Self::MAX_LABEL_MARKS
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "graph_test.rs"]
mod tests;

#[cfg(test)]
#[path = "graph_worktree_test.rs"]
mod worktree_tests;
