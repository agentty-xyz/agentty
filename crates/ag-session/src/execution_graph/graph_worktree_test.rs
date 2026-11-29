//! Task worktree identities, ownership, and the branch each worktree
//! starts from.

use std::collections::BTreeSet;
use std::num::NonZeroU64;

use ag_protocol::ProtocolRequestProfile;

use crate::execution_graph::test_support::reader;
use crate::{
    EnvId, ExecutionGraph, GraphCompletionGate, GraphContext, GraphContractError, GraphDependency,
    GraphNode, GraphPostProcessing, GraphWorkspaceAccess, SessionId, TaskWorktreeBase,
    TaskWorktreeId,
};

#[test]
fn node_worktree_ids_are_stable_hex_hashes_of_graph_and_node() {
    // Arrange
    let session = SessionId::from("session");

    // Act
    let id = TaskWorktreeId::for_node(&session, "proposal:p:1", "api");
    let again = TaskWorktreeId::for_node(&session, "proposal:p:1", "api");
    let other_node = TaskWorktreeId::for_node(&session, "proposal:p:1", "ui");
    let other_graph = TaskWorktreeId::for_node(&session, "proposal:p:2", "api");
    // The separator keeps the graph and node identities apart.
    let shifted = TaskWorktreeId::for_node(&session, "ab", "c");
    let unshifted = TaskWorktreeId::for_node(&session, "a", "bc");

    // Assert
    assert_eq!(id, again);
    assert_eq!(id.session_id, session);
    assert_eq!(id.worktree_id.len(), 16);
    assert!(
        id.worktree_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    assert!(id.is_valid());
    assert_ne!(id, other_node);
    assert_ne!(id, other_graph);
    assert_ne!(shifted, unshifted);
    // FNV-1a 64 of the empty graph, NUL, and empty node identities.
    assert_eq!(
        TaskWorktreeId::for_node(&session, "", "").worktree_id,
        "af63bd4c8601b7df"
    );
}

#[test]
fn node_worktree_ids_never_carry_the_text_they_hash() {
    // Arrange
    let session = SessionId::from("12345678-session");

    // Act
    let id = TaskWorktreeId::for_node(&session, "../../etc", "; rm -rf /");

    // Assert
    assert!(id.is_valid());
    assert!(!id.branch().contains(".."));
    assert!(id.branch().starts_with("wt/12345678-"));
    assert_eq!(id.directory_name().len(), "12345678-".len() + 8);
}

#[test]
fn worktree_ids_accept_only_short_ascii_names() {
    // Arrange
    let id = |worktree_id: &str| TaskWorktreeId {
        session_id: "session".into(),
        worktree_id: worktree_id.into(),
    };

    // Act and Assert
    for (index, valid) in ["a", "writer-1", "ABC123", &"x".repeat(64)]
        .into_iter()
        .enumerate()
    {
        assert!(id(valid).is_valid(), "valid case {index}");
    }
    for (index, invalid) in [
        "",
        "../..",
        "a/b",
        "a b",
        "a.b",
        "é",
        "wt\n",
        &"x".repeat(65),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(!id(invalid).is_valid(), "invalid case {index}");
    }
}

#[test]
fn graphs_reject_unsafe_worktree_ids_from_any_host() {
    // Arrange: a graph started through the session API names its own ids.
    let mut graph = graph_of(vec![standalone("escape", "../..")]);

    // Act
    let validation = graph.validate();
    graph.nodes[0].env_id = env("ok");

    // Assert
    assert_eq!(
        validation,
        Err(GraphContractError::InvalidWorktreeId("escape".into()))
    );
    assert_eq!(graph.validate(), Ok(()));
}

#[test]
fn each_worktree_has_one_top_level_writer() {
    // Arrange
    let shared = graph_of(vec![standalone("api", "w"), standalone("ui", "w")]);
    let mut reading = standalone("audit", "w");
    reading.execution.workspace_access = GraphWorkspaceAccess::SharedRead;
    reading.execution.post_processing = GraphPostProcessing::None;
    let read_only = graph_of(vec![reading]);
    let mut child = standalone("tests", "w");
    child.parent_id = Some("api".into());
    let family = graph_of(vec![standalone("api", "w"), child]);

    // Act and Assert
    assert_eq!(
        shared.validate(),
        Err(GraphContractError::SharedTaskWorktree {
            first: "api".into(),
            second: "ui".into(),
        })
    );
    assert_eq!(
        read_only.validate(),
        Err(GraphContractError::ReadOnlyTaskWorktree("audit".into()))
    );
    assert_eq!(family.validate(), Ok(()));
}

#[test]
fn worktrees_start_from_the_branch_of_the_work_their_owner_depends_on() {
    // Arrange
    let base = graph_of(vec![
        reader("survey"),
        depends(standalone("api", "a"), "survey"),
    ]);
    let session = graph_of(vec![
        writer("plan"),
        depends(standalone("api", "a"), "plan"),
    ]);
    let stacked = graph_of(vec![
        standalone("api", "a"),
        depends(standalone("ui", "b"), "api"),
    ]);

    // Act and Assert
    assert_eq!(
        base.task_worktree_base(&id("a")),
        Ok(TaskWorktreeBase::BaseBranch)
    );
    assert_eq!(
        session.task_worktree_base(&id("a")),
        Ok(TaskWorktreeBase::SessionBranch)
    );
    assert_eq!(
        stacked.task_worktree_base(&id("a")),
        Ok(TaskWorktreeBase::BaseBranch)
    );
    assert_eq!(
        stacked.task_worktree_base(&id("b")),
        Ok(TaskWorktreeBase::TaskWorktree(id("a")))
    );
    assert_eq!(
        stacked.task_worktree_base(&id("missing")),
        Err(GraphContractError::ForeignEnv)
    );
}

#[test]
fn only_committed_work_can_be_a_worktree_base() {
    // Arrange
    let uncommitted = |mut node: GraphNode| {
        node.execution.post_processing = GraphPostProcessing::None;
        node
    };
    let child_of = |mut node: GraphNode, parent: &str| {
        node.parent_id = Some(parent.into());
        node
    };
    let owner = graph_of(vec![uncommitted(standalone("api", "a"))]);
    let shared = graph_of(vec![
        uncommitted(writer("plan")),
        depends(standalone("api", "a"), "plan"),
    ]);
    let other_worktree = graph_of(vec![
        standalone("api", "a"),
        child_of(uncommitted(standalone("tests", "a")), "api"),
        depends(standalone("ui", "b"), "tests"),
    ]);
    let child_needs_shared = graph_of(vec![
        uncommitted(writer("plan")),
        standalone("api", "a"),
        child_of(depends(standalone("docs", "a"), "plan"), "api"),
    ]);
    let same_worktree = graph_of(vec![
        standalone("api", "a"),
        child_of(uncommitted(standalone("tests", "a")), "api"),
        child_of(depends(standalone("docs", "a"), "tests"), "api"),
    ]);
    let uncommitted_dependency = |dependency: &str, node: &str| {
        Err(GraphContractError::UncommittedDependency {
            dependency: dependency.into(),
            node: node.into(),
        })
    };

    // Act and Assert
    assert_eq!(
        owner.validate(),
        Err(GraphContractError::UncommittedTaskWorktree("api".into()))
    );
    assert_eq!(shared.validate(), uncommitted_dependency("plan", "api"));
    assert_eq!(
        other_worktree.validate(),
        uncommitted_dependency("tests", "ui")
    );
    assert_eq!(
        child_needs_shared.validate(),
        uncommitted_dependency("plan", "docs")
    );
    // A writer in the same worktree shares its checkout.
    assert_eq!(same_worktree.validate(), Ok(()));
    assert!(
        GraphContractError::UncommittedDependency {
            dependency: "plan".into(),
            node: "api".into(),
        }
        .to_string()
        .ends_with("give `plan` `session_workflow` post-processing")
    );
}

#[test]
fn a_dependency_on_a_child_brings_its_parents_branch() {
    // Arrange: depending on a parent and its child brings one branch.
    let mut tests = depends(standalone("tests", "a"), "api");
    tests.parent_id = Some("api".into());
    let graph = graph_of(vec![
        standalone("api", "a"),
        tests,
        depends(depends(standalone("ui", "b"), "tests"), "api"),
    ]);

    // Act
    let base = graph.task_worktree_base(&id("b"));

    // Assert
    assert_eq!(base, Ok(TaskWorktreeBase::TaskWorktree(id("a"))));
}

#[test]
fn branches_another_dependency_already_starts_from_collapse() {
    // Arrange: `ui` stacks on `api`, which starts from the session branch,
    // so depending on all three needs only `ui`'s branch.
    let mut top = standalone("docs", "c");
    for dependency in ["plan", "api", "ui"] {
        top = depends(top, dependency);
    }
    let graph = graph_of(vec![
        writer("plan"),
        depends(standalone("api", "a"), "plan"),
        depends(standalone("ui", "b"), "api"),
        top,
    ]);

    // Act
    let base = graph.task_worktree_base(&id("c"));

    // Assert
    assert_eq!(base, Ok(TaskWorktreeBase::TaskWorktree(id("b"))));
}

#[test]
fn work_on_separate_branches_is_refused_with_the_fix() {
    // Arrange
    let two_worktrees = graph_of(vec![
        standalone("api", "a"),
        standalone("ui", "b"),
        depends(depends(standalone("docs", "c"), "api"), "ui"),
    ]);
    let session_and_worktree = graph_of(vec![
        writer("plan"),
        standalone("api", "a"),
        depends(depends(standalone("docs", "c"), "plan"), "api"),
    ]);

    // Act
    let refused = two_worktrees.validate();

    // Assert
    let expected = GraphContractError::MultipleBases {
        bases: vec!["api".into(), "ui".into()],
        node: "docs".into(),
    };
    assert_eq!(refused, Err(expected.clone()));
    assert_eq!(
        expected.to_string(),
        "standalone graph node `docs` depends on work on separate branches, from `api` and `ui`; \
         make one of them depend on the other"
    );
    assert_eq!(
        session_and_worktree.validate(),
        Err(GraphContractError::MultipleBases {
            bases: vec!["plan".into(), "api".into()],
            node: "docs".into(),
        })
    );
}

#[test]
fn children_depend_only_on_work_their_worktrees_branch_contains() {
    // Arrange
    let child = |dependency: &str| {
        let mut node = depends(standalone("tests", "b"), dependency);
        node.parent_id = Some("ui".into());
        node
    };
    let nodes = |child: GraphNode| {
        vec![
            writer("plan"),
            standalone("api", "a"),
            depends(standalone("ui", "b"), "api"),
            standalone("other", "c"),
            child,
        ]
    };

    // Act and Assert
    for allowed in ["ui", "api"] {
        assert_eq!(graph_of(nodes(child(allowed))).validate(), Ok(()));
    }
    for refused in ["plan", "other"] {
        assert_eq!(
            graph_of(nodes(child(refused))).validate(),
            Err(GraphContractError::WorktreeChain {
                dependency: refused.into(),
                node: "tests".into(),
            })
        );
    }
}

#[test]
fn worktrees_that_wait_for_each_other_are_refused() {
    // Arrange
    let mut own_child = standalone("tests", "a");
    own_child.parent_id = Some("api".into());
    let awaits_child = graph_of(vec![depends(standalone("api", "a"), "tests"), own_child]);
    let child_of = |id: &str, parent: &str, worktree: &str| {
        let mut node = standalone(id, worktree);
        node.parent_id = Some(parent.into());
        node
    };
    let crossed = graph_of(vec![
        depends(standalone("api", "a"), "ui-tests"),
        depends(standalone("ui", "b"), "api-tests"),
        child_of("api-tests", "api", "a"),
        child_of("ui-tests", "ui", "b"),
    ]);

    // Act and Assert
    assert_eq!(
        awaits_child.validate(),
        Err(GraphContractError::WorktreeOwnerAwaitsChild {
            child: "tests".into(),
            node: "api".into(),
        })
    );
    assert_eq!(crossed.validate(), Err(GraphContractError::Cycle));
}

#[test]
fn base_resolution_validates_the_graph_first() {
    // Arrange
    let graph = graph_of(vec![standalone("api", "a"), standalone("ui", "a")]);

    // Act
    let base = graph.task_worktree_base(&id("a"));

    // Assert
    assert!(matches!(
        base,
        Err(GraphContractError::SharedTaskWorktree { .. })
    ));
}

#[test]
fn proposal_input_marks_standalone_nodes_without_naming_their_worktree() {
    // Arrange
    let graph = graph_of(vec![writer("plan"), standalone("api", "secret")]);

    // Act
    let input = graph.proposal_input(&BTreeSet::new());

    // Assert
    assert_eq!(input[0].get("environment"), None);
    assert_eq!(input[1]["environment"], "standalone");
    assert!(!input.to_string().contains("secret"));
}

#[test]
fn unstarted_nodes_need_the_worktree_they_work_in_or_start_from() {
    // Arrange: `tests` works in `api`'s worktree and `ui` starts from its
    // branch; only nodes of graphs that can still run count.
    let mut tests = depends(standalone("tests", "api"), "api");
    tests.parent_id = Some("api".into());
    let graph = graph_of(vec![
        standalone("api", "api"),
        depends(standalone("ui", "ui"), "api"),
        tests,
    ]);
    let progress = |status| crate::ExecutionGraphProgress {
        graph_id: graph.id.clone(),
        nodes: ["api", "ui", "tests"]
            .into_iter()
            .map(|node_id| crate::GraphNodeProgress {
                blocked: Vec::new(),
                executions: if node_id == "api" {
                    vec![crate::GraphExecutionRef::UtilityRun {
                        run_id: "run".into(),
                    }]
                } else {
                    Vec::new()
                },
                last_error: None,
                node_id: node_id.into(),
                questions: Vec::new(),
                results: Vec::new(),
                status: if node_id == "api" {
                    crate::GraphNodeStatus::Succeeded
                } else {
                    crate::GraphNodeStatus::Pending
                },
            })
            .collect(),
        revision: graph.revision,
        session_id: "session".into(),
        status,
    };

    // Act
    let live = graph.worktree_dependents(
        &progress(crate::ExecutionGraphStatus::Blocked),
        &id("api"),
        &[],
    );
    let canceled = graph.worktree_dependents(
        &progress(crate::ExecutionGraphStatus::Cancelled),
        &id("api"),
        &[],
    );
    let completed = graph.worktree_dependents(
        &progress(crate::ExecutionGraphStatus::Completed),
        &id("api"),
        &[],
    );
    let own = graph.worktree_dependents(
        &progress(crate::ExecutionGraphStatus::Blocked),
        &id("ui"),
        &[],
    );
    // `ui`, pending a retry or waiting for answers in a worktree of its
    // own that the session keeps, no longer needs `api`'s.
    let created = graph.worktree_dependents(
        &progress(crate::ExecutionGraphStatus::Blocked),
        &id("api"),
        &[id("ui")],
    );
    // A child that asked questions, or whose retry is pending, still needs
    // the worktree it ran in.
    let mut waiting = progress(crate::ExecutionGraphStatus::Blocked);
    waiting.nodes[1].status = crate::GraphNodeStatus::Succeeded;
    waiting.nodes[2].status = crate::GraphNodeStatus::AwaitingAnswers;
    waiting.nodes[2].executions = waiting.nodes[0].executions.clone();
    let answering = graph.worktree_dependents(&waiting, &id("api"), &[]);
    waiting.nodes[2].status = crate::GraphNodeStatus::Pending;
    let retrying = graph.worktree_dependents(&waiting, &id("api"), &[id("ui")]);

    // Assert
    assert_eq!(live, ["ui", "tests"]);
    assert_eq!(canceled, Vec::<String>::new());
    assert_eq!(completed, Vec::<String>::new());
    assert_eq!(own, ["ui"]);
    assert_eq!(created, ["tests"]);
    assert_eq!(answering, ["tests"]);
    assert_eq!(retrying, ["tests"]);
}

fn id(worktree_id: &str) -> TaskWorktreeId {
    TaskWorktreeId {
        session_id: "session".into(),
        worktree_id: worktree_id.into(),
    }
}

fn env(worktree_id: &str) -> EnvId {
    EnvId::TaskWorktree(id(worktree_id))
}

/// A writer task conversation in the session worktree.
fn writer(node_id: &str) -> GraphNode {
    let mut node = reader(node_id);
    node.definition.read_only = false;
    node.execution.context = GraphContext::TaskConversation {
        task_id: format!("task-{node_id}"),
    };
    node.execution.post_processing = GraphPostProcessing::SessionWorkflow;
    node.execution.response_profile = ProtocolRequestProfile::SessionTurn;
    node.execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    node.outputs[0].schema = ProtocolRequestProfile::SessionTurn;

    node
}

/// A writer in task worktree `worktree_id`.
fn standalone(node_id: &str, worktree_id: &str) -> GraphNode {
    let mut node = writer(node_id);
    node.env_id = env(worktree_id);

    node
}

fn depends(mut node: GraphNode, on: &str) -> GraphNode {
    node.dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: on.into(),
    });

    node
}

fn graph_of(nodes: Vec<GraphNode>) -> ExecutionGraph {
    ExecutionGraph {
        id: "graph".into(),
        nodes,
        revision: NonZeroU64::MIN,
        session_id: "session".into(),
    }
}
