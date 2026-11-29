//! Execution graph contract violations.

/// A structural graph or exact-result binding violation.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum GraphContractError {
    /// A required identity or name is blank.
    #[error("graph field `{0}` must not be blank")]
    EmptyField(&'static str),
    /// A graph must contain at least one node.
    #[error("graph must contain at least one node")]
    EmptyGraph,
    /// An expansion must append at least one node.
    #[error("graph expansion must append at least one node")]
    EmptyExpansion,
    /// The graph has no revision number left for another revision.
    #[error("graph revision counter is exhausted")]
    RevisionExhausted,
    /// A scoped identity, dependency, or name occurs more than once.
    #[error("duplicate graph {kind}: {id}")]
    Duplicate {
        /// Identity scope that requires uniqueness.
        kind: &'static str,
        /// Conflicting value.
        id: String,
    },
    /// An edge or input references a missing node.
    #[error("unknown graph node: {0}")]
    UnknownNode(String),
    /// A gate or binding references an undeclared output.
    #[error("unknown output `{output}` of graph node `{node}`")]
    UnknownOutput {
        /// Producing node.
        node: String,
        /// Missing output name.
        output: String,
    },
    /// A child names a parent that is not a node of the graph.
    #[error(
        "graph node `{node}` names parent `{parent}`, which is not a node of this graph; name a \
         top-level node of this graph as its parent, or give it no parent"
    )]
    UnknownParent {
        /// Child naming the parent.
        node: String,
        /// Missing parent identity.
        parent: String,
    },
    /// A node names itself as its parent.
    #[error(
        "graph node `{0}` names itself as its parent; name another top-level node of this graph \
         as its parent, or give it no parent"
    )]
    SelfParent(String),
    /// A child names a parent that is itself a child; graphs have two levels.
    #[error(
        "graph node `{node}` cannot be a child of `{parent}`, which is itself a child; children \
         cannot have children, so name a top-level node as its parent"
    )]
    NestedParent {
        /// Child naming the parent.
        node: String,
        /// Parent that is itself a child.
        parent: String,
    },
    /// A child is bound to another Env than its parent. Proposal resolution
    /// binds children to their parent's Env, so only a host that builds a
    /// graph itself can cause this.
    #[error(
        "child node `{node}` is bound to another environment than its parent `{parent}`; a host \
         must bind a child to its parent's environment"
    )]
    ParentEnvMismatch {
        /// Child in another environment.
        node: String,
        /// Parent whose environment it must share.
        parent: String,
    },
    /// An appended node depends on a node that was withdrawn and never runs.
    #[error(
        "graph node `{node}` depends on withdrawn node `{dependency}`, which never runs; depend \
         on a node that was not withdrawn, or on none"
    )]
    WithdrawnDependency {
        /// Withdrawn node it waits for.
        dependency: String,
        /// Appended node.
        node: String,
    },
    /// An appended node names a withdrawn node as its parent.
    #[error(
        "graph node `{node}` names withdrawn node `{parent}` as its parent; name a top-level node \
         that was not withdrawn as its parent, or give it no parent"
    )]
    WithdrawnParent {
        /// Appended node.
        node: String,
        /// Withdrawn parent it names.
        parent: String,
    },
    /// A dependency cycle, including a self-dependency, exists.
    #[error("graph dependencies contain a cycle")]
    Cycle,
    /// An input lacks a validation or acceptance gate for its exact output.
    #[error("input `{0}` requires a dependency gate for its producing output")]
    UngatedInput(String),
    /// The execution contract combines incompatible requirements.
    #[error("invalid graph execution profile: {0}")]
    InvalidProfile(&'static str),
    /// An execution environment is not owned by the graph's session.
    #[error("graph node environment belongs to a different session")]
    ForeignEnv,
    /// A node names a task worktree whose identifier could not safely name a
    /// branch or directory. Proposal resolution derives safe identifiers, so
    /// only a host that builds a graph itself can cause this.
    #[error(
        "graph node `{0}` names an invalid task worktree identifier; use 1 to 64 ASCII letters, \
         digits, or `-`"
    )]
    InvalidWorktreeId(String),
    /// Two top-level nodes start the same task worktree.
    #[error(
        "graph nodes `{first}` and `{second}` both work in one standalone worktree as top-level \
         nodes; give each standalone node its own worktree, or make one a child of the other"
    )]
    SharedTaskWorktree {
        /// First top-level node in the worktree.
        first: String,
        /// Second top-level node in the worktree.
        second: String,
    },
    /// The top-level node of a task worktree does not write.
    #[error(
        "standalone graph node `{0}` must have exclusive write access; a node that only reads \
         works in the shared workspace"
    )]
    ReadOnlyTaskWorktree(String),
    /// The top-level node of a task worktree never commits, so its work
    /// would stay uncommitted where no other node can use it.
    #[error(
        "standalone graph node `{0}` must use `session_workflow` post-processing, which commits \
         its work on its worktree's branch; without it the work stays uncommitted where no other \
         node can use it"
    )]
    UncommittedTaskWorktree(String),
    /// A node in a task worktree depends on a writer in another checkout
    /// that never commits, so its worktree would start without that work.
    #[error(
        "graph node `{node}` works in a standalone worktree and depends on writer `{dependency}`, \
         which never commits its work, so the worktree would not contain it; give `{dependency}` \
         `session_workflow` post-processing"
    )]
    UncommittedDependency {
        /// Writer whose work is never committed.
        dependency: String,
        /// Node in the task worktree.
        node: String,
    },
    /// A standalone node depends on one of its own children, which can only
    /// start once the node's worktree exists.
    #[error(
        "standalone graph node `{node}` depends on its own child `{child}`, which runs in the \
         worktree that `{node}` starts; make the child depend on `{node}` instead"
    )]
    WorktreeOwnerAwaitsChild {
        /// Child the node depends on.
        child: String,
        /// Standalone node.
        node: String,
    },
    /// A standalone node depends on work on more than one branch, so its
    /// worktree has no single branch to start from.
    #[error(
        "standalone graph node `{node}` depends on work on separate branches, from {}; make one \
         of them depend on the other",
        .bases.iter().map(|base| format!("`{base}`")).collect::<Vec<_>>().join(" and ")
    )]
    MultipleBases {
        /// Dependencies that each bring another branch, one per branch.
        bases: Vec<String>,
        /// Standalone node.
        node: String,
    },
    /// A child of a standalone node depends on work its parent's branch does
    /// not contain.
    #[error(
        "graph node `{node}` works in its standalone parent's worktree but depends on \
         `{dependency}`, whose work is not on that worktree's branch; depend only on work the \
         parent's branch contains, or make the parent depend on `{dependency}`"
    )]
    WorktreeChain {
        /// Dependency outside the worktree's chain.
        dependency: String,
        /// Child in the worktree.
        node: String,
    },
    /// A runtime result does not match the declared input and producer.
    #[error("graph result does not match {0}")]
    ResultMismatch(&'static str),
    /// A result has not reached the binding's declared gate.
    #[error("graph result has not satisfied the input gate")]
    UnsatisfiedGate,
}

impl GraphContractError {
    /// Checks a required string without normalizing its durable identity.
    pub(super) fn require(value: &str, field: &'static str) -> Result<(), Self> {
        if value.trim().is_empty() {
            return Err(Self::EmptyField(field));
        }

        Ok(())
    }
}
