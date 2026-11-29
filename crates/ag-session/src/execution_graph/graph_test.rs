//! Execution graph structural validation and input-resolution unit tests.

use std::collections::BTreeSet;
use std::num::NonZeroU64;

use ag_protocol::ProtocolRequestProfile;

use crate::execution_graph::test_support::{graph, reader, result};
use crate::{
    EnvId, ExecutionGraph, GraphCompletionGate, GraphContext, GraphContractError, GraphDependency,
    GraphExecutionRef, GraphInputBinding, GraphNode, GraphPostProcessing, GraphResult,
    GraphResultState, GraphWorkspaceAccess, TaskWorktreeId,
};

type InvalidGraphCase = (fn(&mut ExecutionGraph), GraphContractError);

#[test]
fn graphs_reject_empty_and_conflicting_identities() {
    // Arrange
    type Mutation = fn(&mut ExecutionGraph);
    let cases: &[(Mutation, GraphContractError)] = &[
        (
            |graph| graph.id.clear(),
            GraphContractError::EmptyField("graph_id"),
        ),
        (
            |graph| graph.session_id = " ".into(),
            GraphContractError::EmptyField("session_id"),
        ),
        (|graph| graph.nodes.clear(), GraphContractError::EmptyGraph),
        (
            |graph| graph.nodes[0].id.clear(),
            GraphContractError::EmptyField("node_id"),
        ),
        (
            |graph| graph.nodes[0].definition.id.clear(),
            GraphContractError::EmptyField("definition.id"),
        ),
        (
            |graph| graph.nodes[0].definition.prompt.clear(),
            GraphContractError::EmptyField("definition.prompt"),
        ),
        (
            |graph| graph.nodes[0].objective.clear(),
            GraphContractError::EmptyField("objective"),
        ),
        (
            |graph| graph.nodes[0].request.text.clear(),
            GraphContractError::EmptyField("request"),
        ),
        (
            |graph| graph.nodes.push(graph.nodes[0].clone()),
            duplicate("node", "first"),
        ),
        (
            |graph| graph.nodes[0].env_id = EnvId::SessionWorktree("other".into()),
            GraphContractError::ForeignEnv,
        ),
        (
            |graph| {
                graph.nodes[0].env_id = EnvId::TaskWorktree(TaskWorktreeId {
                    session_id: "other".into(),
                    worktree_id: "writer".into(),
                });
            },
            GraphContractError::ForeignEnv,
        ),
        (
            |graph| {
                graph.nodes[0].env_id = EnvId::TaskWorktree(TaskWorktreeId {
                    session_id: graph.session_id.clone(),
                    worktree_id: "writer".into(),
                });
            },
            GraphContractError::ReadOnlyTaskWorktree("first".into()),
        ),
        (
            |graph| {
                task_node(&mut graph.nodes[0], "same-task");
                task_node(&mut graph.nodes[1], "same-task");
            },
            duplicate("task", "same-task"),
        ),
    ];

    // Act and Assert
    assert_invalid_graphs(cases);
}

#[test]
fn graphs_reject_invalid_output_and_input_declarations() {
    // Arrange
    type Mutation = fn(&mut ExecutionGraph);
    let cases: &[(Mutation, GraphContractError)] = &[
        (
            |graph| graph.nodes[0].outputs[0].name.clear(),
            GraphContractError::EmptyField("output_name"),
        ),
        (
            |graph| {
                let output = graph.nodes[0].outputs[0].clone();
                graph.nodes[0].outputs.push(output);
            },
            duplicate("output", "response"),
        ),
        (
            |graph| graph.nodes[0].outputs[0].schema = ProtocolRequestProfile::UtilityPrompt,
            GraphContractError::InvalidProfile(
                "output schema must match the producing response profile",
            ),
        ),
        (
            |graph| graph.nodes[1].inputs[0].name.clear(),
            GraphContractError::EmptyField("input_name"),
        ),
        (
            |graph| graph.nodes[1].inputs[0].producer_node_id.clear(),
            GraphContractError::EmptyField("producer_node_id"),
        ),
        (
            |graph| graph.nodes[1].inputs[0].output_name.clear(),
            GraphContractError::EmptyField("output_name"),
        ),
        (
            |graph| {
                let input = graph.nodes[1].inputs[0].clone();
                graph.nodes[1].inputs.push(input);
            },
            duplicate("input", "evidence"),
        ),
    ];

    // Act and Assert
    assert_invalid_graphs(cases);
}

#[test]
fn graphs_reject_missing_duplicate_and_ungated_dependencies() {
    // Arrange
    type Mutation = fn(&mut ExecutionGraph);
    let cases: &[(Mutation, GraphContractError)] = &[
        (
            |graph| graph.nodes[1].dependencies[0].node_id = "missing".into(),
            GraphContractError::UnknownNode("missing".into()),
        ),
        (
            |graph| {
                let dependency = graph.nodes[1].dependencies[0].clone();
                graph.nodes[1].dependencies.push(dependency);
            },
            duplicate("dependency", "first"),
        ),
        (
            |graph| {
                graph.nodes[1].dependencies[0].gate = GraphCompletionGate::ResultAccepted {
                    output_name: "missing".into(),
                }
            },
            GraphContractError::UnknownOutput {
                node: "first".into(),
                output: "missing".into(),
            },
        ),
        (
            |graph| graph.nodes[1].inputs[0].producer_node_id = "missing".into(),
            GraphContractError::UnknownNode("missing".into()),
        ),
        (
            |graph| graph.nodes[1].inputs[0].output_name = "missing".into(),
            GraphContractError::UnknownOutput {
                node: "first".into(),
                output: "missing".into(),
            },
        ),
        (
            |graph| graph.nodes[1].dependencies.clear(),
            GraphContractError::UngatedInput("evidence".into()),
        ),
        (
            |graph| graph.nodes[1].dependencies[0].gate = GraphCompletionGate::ExecutionSucceeded,
            GraphContractError::UngatedInput("evidence".into()),
        ),
    ];

    // Act and Assert
    assert_invalid_graphs(cases);
}

#[test]
fn graphs_reject_invalid_execution_requirements() {
    // Arrange
    type Mutation = fn(&mut ExecutionGraph);
    let cases: &[(Mutation, GraphContractError)] = &[
        (
            |graph| {
                task_node(&mut graph.nodes[0], "task");
                graph.nodes[0].execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
                graph.nodes[0].execution.post_processing = GraphPostProcessing::SessionWorkflow;
            },
            GraphContractError::InvalidProfile(
                "read-only definitions cannot perform host mutation effects",
            ),
        ),
        (
            |graph| graph.nodes[0].execution.shared_budget_id = Some(String::new()),
            GraphContractError::EmptyField("shared_budget_id"),
        ),
    ];

    // Act and Assert
    assert_invalid_graphs(cases);
}

fn assert_invalid_graphs(cases: &[InvalidGraphCase]) {
    for (mutate, expected) in cases {
        let mut graph = graph();
        mutate(&mut graph);

        // Act
        let validation = graph.validate();

        // Assert
        assert_eq!(validation, Err(expected.clone()), "{graph:?}");
    }
}

#[test]
fn graphs_reject_children_outside_a_two_level_hierarchy_in_one_env() {
    // Arrange
    type Mutation = fn(&mut ExecutionGraph);
    let cases: &[(Mutation, GraphContractError)] = &[
        (
            |graph| graph.nodes[1].parent_id = Some(" ".into()),
            GraphContractError::EmptyField("parent_id"),
        ),
        (
            |graph| graph.nodes[1].parent_id = Some("missing".into()),
            GraphContractError::UnknownParent {
                node: "second".into(),
                parent: "missing".into(),
            },
        ),
        (
            |graph| graph.nodes[0].parent_id = Some("first".into()),
            GraphContractError::SelfParent("first".into()),
        ),
        (
            |graph| {
                graph.nodes[1].parent_id = Some("first".into());
                let mut grandchild = reader("third");
                grandchild.parent_id = Some("second".into());
                graph.nodes.push(grandchild);
            },
            GraphContractError::NestedParent {
                node: "third".into(),
                parent: "second".into(),
            },
        ),
        (
            |graph| {
                graph.nodes[1].parent_id = Some("first".into());
                graph.nodes[1].env_id = EnvId::TaskWorktree(TaskWorktreeId {
                    session_id: graph.session_id.clone(),
                    worktree_id: "writer".into(),
                });
            },
            GraphContractError::ParentEnvMismatch {
                node: "second".into(),
                parent: "first".into(),
            },
        ),
        (
            |graph| {
                graph.nodes[1].parent_id = Some("first".into());
                graph.nodes[0].dependencies.push(GraphDependency {
                    gate: GraphCompletionGate::ExecutionSucceeded,
                    node_id: "second".into(),
                });
            },
            GraphContractError::Cycle,
        ),
    ];

    // Act and Assert
    assert_invalid_graphs(cases);
}

#[test]
fn invalid_worktree_id_rejection_yields_to_errors_found_before_it() {
    // Arrange: an identifier that could escape the worktree base is checked
    // per node after the first pass over every node and after that node's
    // parent, so those errors win.
    type Mutation = fn(&mut ExecutionGraph);
    fn task_worktree(graph: &mut ExecutionGraph, index: usize) {
        graph.nodes[index].env_id = EnvId::TaskWorktree(TaskWorktreeId {
            session_id: graph.session_id.clone(),
            worktree_id: "../..".into(),
        });
    }
    let cases: &[(Mutation, GraphContractError)] = &[
        (
            |graph| task_worktree(graph, 0),
            GraphContractError::InvalidWorktreeId("first".into()),
        ),
        (
            |graph| {
                task_worktree(graph, 0);
                graph.nodes[1].objective.clear();
            },
            GraphContractError::EmptyField("objective"),
        ),
        (
            |graph| {
                task_worktree(graph, 0);
                graph.nodes[1].env_id = EnvId::SessionWorktree("other".into());
            },
            GraphContractError::ForeignEnv,
        ),
        (
            |graph| {
                task_worktree(graph, 1);
                graph.nodes[0].dependencies.push(GraphDependency {
                    gate: GraphCompletionGate::ExecutionSucceeded,
                    node_id: "missing".into(),
                });
            },
            GraphContractError::UnknownNode("missing".into()),
        ),
        (
            |graph| {
                task_worktree(graph, 1);
                graph.nodes[1].parent_id = Some("missing".into());
            },
            GraphContractError::UnknownParent {
                node: "second".into(),
                parent: "missing".into(),
            },
        ),
        (
            |graph| {
                task_worktree(graph, 1);
                graph.nodes[1].dependencies[0].node_id = "missing".into();
            },
            GraphContractError::InvalidWorktreeId("second".into()),
        ),
    ];

    // Act and Assert
    assert_invalid_graphs(cases);
}

#[test]
fn hierarchy_rejections_name_the_fix() {
    // Arrange
    let (node, parent) = (String::from("tests"), String::from("change"));

    // Act
    let messages = [
        GraphContractError::UnknownParent {
            node: node.clone(),
            parent: parent.clone(),
        },
        GraphContractError::SelfParent(node.clone()),
        GraphContractError::NestedParent {
            node: node.clone(),
            parent: parent.clone(),
        },
        GraphContractError::ParentEnvMismatch { node, parent },
    ]
    .map(|error| error.to_string());

    // Assert
    assert_eq!(
        messages,
        [
            "graph node `tests` names parent `change`, which is not a node of this graph; name a \
             top-level node of this graph as its parent, or give it no parent",
            "graph node `tests` names itself as its parent; name another top-level node of this \
             graph as its parent, or give it no parent",
            "graph node `tests` cannot be a child of `change`, which is itself a child; children \
             cannot have children, so name a top-level node as its parent",
            "child node `tests` is bound to another environment than its parent `change`; a host \
             must bind a child to its parent's environment",
        ]
    );
}

#[test]
fn children_are_ordinary_nodes_with_dependencies_in_either_direction() {
    // Arrange
    let mut graph = graph();
    let mut before = reader("before");
    before.parent_id = Some("second".into());
    let mut after = reader("after");
    after.parent_id = Some("second".into());
    after.dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "second".into(),
    });
    graph.nodes.insert(0, before);
    graph.nodes.push(after);
    graph.nodes[2].dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "before".into(),
    });

    // Act
    let validation = graph.validate();

    // Assert
    assert_eq!(validation, Ok(()));
}

#[test]
fn stored_snapshots_without_children_keep_their_bytes() {
    // Arrange: a snapshot as stored before nodes could name a parent.
    let stored = include_str!("fixture/stored_snapshot.json").trim_end();
    let mut expected = graph();
    task_node(&mut expected.nodes[1], "task");

    // Act
    let loaded: ExecutionGraph = serde_json::from_str(stored).expect("stored snapshot");
    let snapshot = serde_json::json!(loaded).to_string();
    let expansion_record = serde_json::json!(loaded.nodes).to_string();

    // Assert
    assert_eq!(loaded, expected);
    assert_eq!(snapshot, stored);
    assert!(stored.contains(&format!("\"nodes\":{expansion_record}")));
}

#[test]
fn proposal_input_names_each_parent_without_captured_instructions() {
    // Arrange
    let mut graph = graph();
    graph.nodes[1].parent_id = Some("first".into());

    // Act
    let input = graph.proposal_input(&BTreeSet::new());
    let marked = graph.proposal_input(&BTreeSet::from(["first".to_string()]));

    // Assert
    assert_eq!(input[0]["parent_id"], serde_json::Value::Null);
    assert_eq!(input[1]["parent_id"], "first");
    assert_eq!(input[1]["agent_id"], "reviewer");
    assert!(!input.to_string().contains("Review the supplied diff"));
    assert!(!input.to_string().contains("withdrawn"));
    assert_eq!(marked[0]["withdrawn"], true);
    assert_eq!(marked[1].get("withdrawn"), None);
}

#[test]
fn appended_nodes_cannot_use_withdrawn_nodes() {
    // Arrange
    let graph = graph();
    let withdrawn = BTreeSet::from(["first".to_string()]);
    let mut child = graph.nodes[1].clone();
    child.dependencies.clear();
    child.inputs.clear();
    child.parent_id = Some("first".into());
    let mut dependent = graph.nodes[1].clone();
    dependent.parent_id = None;

    // Act / Assert
    assert_eq!(
        ExecutionGraph::refuse_withdrawn_references(std::slice::from_ref(&child), &withdrawn),
        Err(GraphContractError::WithdrawnParent {
            node: "second".into(),
            parent: "first".into(),
        })
    );
    assert!(
        ExecutionGraph::refuse_withdrawn_references(&[dependent.clone()], &withdrawn)
            .expect_err("dependency")
            .to_string()
            .contains("depends on withdrawn node `first`")
    );
    assert_eq!(
        ExecutionGraph::refuse_withdrawn_references(&[dependent], &BTreeSet::new()),
        Ok(())
    );
}

#[test]
fn snapshots_with_children_round_trip_their_parent() {
    // Arrange
    let mut graph = graph();
    graph.nodes[1].parent_id = Some("first".into());

    // Act
    let snapshot = serde_json::json!(graph).to_string();
    let loaded: ExecutionGraph = serde_json::from_str(&snapshot).expect("snapshot");

    // Assert
    assert_eq!(loaded, graph);
    assert_eq!(snapshot.matches("\"parent_id\":\"first\"").count(), 1);
    assert_eq!(snapshot.matches("parent_id").count(), 1);
}

#[test]
fn graphs_reject_self_dependencies_and_cycles_even_in_disconnected_components() {
    // Arrange
    for predecessor in ["second", "first"] {
        let mut graph = graph();
        graph.nodes.push(reader("disconnected-root"));
        graph.nodes[0].dependencies.push(GraphDependency {
            gate: GraphCompletionGate::ExecutionSucceeded,
            node_id: predecessor.into(),
        });

        // Act
        let validation = graph.validate();

        // Assert
        assert_eq!(validation, Err(GraphContractError::Cycle));
    }
}

#[test]
fn graphs_allow_multiple_gates_and_join_producers_in_any_declaration_order() {
    // Arrange
    let mut graph = graph();
    graph.nodes[1].dependencies.extend([
        GraphDependency {
            gate: GraphCompletionGate::ExecutionSucceeded,
            node_id: "first".into(),
        },
        GraphDependency {
            gate: GraphCompletionGate::ResultAccepted {
                output_name: "response".into(),
            },
            node_id: "first".into(),
        },
        GraphDependency {
            gate: GraphCompletionGate::ExecutionSucceeded,
            node_id: "third".into(),
        },
    ]);
    graph.nodes.push(reader("third"));
    graph.nodes.reverse();
    let original = graph.clone();

    // Act
    let validation = graph.validate();

    // Assert
    assert_eq!(validation, Ok(()));
    assert_eq!(graph, original);
}

#[test]
fn graphs_validate_deep_dependency_chains_without_recursion() {
    // Arrange
    let mut graph = graph();
    graph.nodes = (0..4096)
        .map(|index| {
            let mut node = reader(&format!("node-{index}"));
            if index > 0 {
                node.dependencies.push(GraphDependency {
                    gate: GraphCompletionGate::ExecutionSucceeded,
                    node_id: format!("node-{}", index - 1),
                });
            }

            node
        })
        .collect();

    // Act
    let validation = graph.validate();

    // Assert
    assert_eq!(validation, Ok(()));
}

#[test]
fn input_gates_require_the_state_of_the_exact_version() {
    // Arrange
    for acceptance_required in [false, true] {
        for state in [
            GraphResultState::Produced,
            GraphResultState::Validated,
            GraphResultState::Accepted,
        ] {
            let mut graph = graph();
            if acceptance_required {
                graph.nodes[1].dependencies.push(GraphDependency {
                    gate: GraphCompletionGate::ResultAccepted {
                        output_name: "response".into(),
                    },
                    node_id: "first".into(),
                });
            }
            let result = GraphResult { state, ..result() };

            // Act
            let binding = graph.bind_input("second", "evidence", &result);

            // Assert
            if state == GraphResultState::Produced
                || (acceptance_required && state != GraphResultState::Accepted)
            {
                assert_eq!(binding, Err(GraphContractError::UnsatisfiedGate));
            } else {
                let binding = binding.expect("gate satisfied");
                assert_eq!(binding.name, "evidence");
                assert_eq!(binding.result, result.reference);
            }
        }
    }
}

#[test]
fn input_resolution_rejects_foreign_stale_or_mistyped_result_provenance() {
    // Arrange
    type Mutation = fn(&mut GraphResult);
    let cases: &[(Mutation, GraphContractError)] = &[
        (
            |result| result.reference.graph_id = "other".into(),
            GraphContractError::ResultMismatch("graph identity or revision"),
        ),
        (
            |result| result.reference.graph_revision = NonZeroU64::new(2).expect("nonzero"),
            GraphContractError::ResultMismatch("graph identity or revision"),
        ),
        (
            |result| result.reference.node_id = "second".into(),
            GraphContractError::ResultMismatch("producer or output"),
        ),
        (
            |result| result.reference.output_name = "other".into(),
            GraphContractError::ResultMismatch("producer or output"),
        ),
        (
            |result| result.reference.schema = ProtocolRequestProfile::UtilityPrompt,
            GraphContractError::ResultMismatch("output schema"),
        ),
        (
            |result| {
                result.reference.execution = GraphExecutionRef::TaskAttempt {
                    attempt_id: "attempt".into(),
                    operation_id: "operation".into(),
                    task_id: "task".into(),
                }
            },
            GraphContractError::ResultMismatch("execution authority"),
        ),
        (
            |result| result.reference.id.clear(),
            GraphContractError::EmptyField("result_id"),
        ),
    ];

    for (mutate, expected) in cases {
        let graph = graph();
        let mut result = result();
        mutate(&mut result);

        // Act
        let binding = graph.bind_input("second", "evidence", &result);

        // Assert
        assert_eq!(binding, Err(expected.clone()));
    }
}

#[test]
fn input_resolution_requires_a_valid_graph_and_declared_consumer_slot() {
    // Arrange
    let mut invalid = graph();
    invalid.nodes.clear();

    // Act
    let invalid_graph = invalid.bind_input("second", "evidence", &result());
    let unknown_consumer = graph().bind_input("missing", "evidence", &result());
    let unknown_slot = graph().bind_input("second", "missing", &result());

    // Assert
    assert_eq!(invalid_graph, Err(GraphContractError::EmptyGraph));
    assert_eq!(
        unknown_consumer,
        Err(GraphContractError::UnknownNode("missing".into()))
    );
    assert_eq!(
        unknown_slot,
        Err(GraphContractError::ResultMismatch("declared input"))
    );
}

#[test]
fn task_result_resolution_requires_the_assigned_task_authority() {
    // Arrange
    let mut graph = graph();
    task_node(&mut graph.nodes[0], "task");
    let mut result = result();
    result.reference.schema = ProtocolRequestProfile::SessionTurn;

    for execution in [
        GraphExecutionRef::UtilityRun {
            run_id: "run".into(),
        },
        GraphExecutionRef::TaskAttempt {
            attempt_id: "attempt".into(),
            operation_id: "operation".into(),
            task_id: "other".into(),
        },
        GraphExecutionRef::TaskAttempt {
            attempt_id: "attempt".into(),
            operation_id: "operation".into(),
            task_id: "task".into(),
        },
    ] {
        result.reference.execution = execution.clone();
        let expected_valid = matches!(&execution, GraphExecutionRef::TaskAttempt { task_id, .. } if task_id == "task");

        // Act
        let binding = graph.bind_input("second", "evidence", &result);

        // Assert
        if expected_valid {
            assert_eq!(binding.expect("assigned task").result.execution, execution);
        } else {
            assert_eq!(
                binding,
                Err(GraphContractError::ResultMismatch("execution authority"))
            );
        }
    }
}

fn duplicate(kind: &'static str, id: &str) -> GraphContractError {
    GraphContractError::Duplicate {
        kind,
        id: id.into(),
    }
}

fn task_node(node: &mut GraphNode, task_id: &str) {
    node.execution.context = GraphContext::TaskConversation {
        task_id: task_id.into(),
    };
    node.execution.response_profile = ProtocolRequestProfile::SessionTurn;
    node.outputs[0].schema = ProtocolRequestProfile::SessionTurn;
}

#[test]
fn expansion_appends_nodes_as_the_next_revision_and_keeps_existing_nodes() {
    // Arrange
    let graph = graph();
    let mut third = reader("third");
    third.dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "second".into(),
    });

    // Act
    let expanded = graph.expand(vec![third.clone()]).expect("expanded");

    // Assert
    assert_eq!(expanded.revision.get(), 2);
    assert_eq!(expanded.nodes[..2], graph.nodes[..]);
    assert_eq!(expanded.nodes[2], third);
    assert_eq!(
        (expanded.id, expanded.session_id),
        (graph.id, graph.session_id)
    );
}

#[test]
fn expansion_rejects_empty_exhausted_reused_and_invalid_nodes() {
    // Arrange
    let graph = graph();
    let mut exhausted = graph.clone();
    exhausted.revision = NonZeroU64::MAX;
    let mut missing = reader("third");
    missing.dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "absent".into(),
    });

    // Act
    let results = [
        graph.expand(Vec::new()),
        exhausted.expand(vec![reader("third")]),
        graph.expand(vec![reader("first")]),
        graph.expand(vec![missing]),
    ];

    // Assert
    assert_eq!(
        results.map(Result::err),
        [
            Some(GraphContractError::EmptyExpansion),
            Some(GraphContractError::RevisionExhausted),
            Some(duplicate("node", "first")),
            Some(GraphContractError::UnknownNode("absent".into())),
        ]
    );
}

#[test]
fn expansion_adds_children_to_existing_top_level_nodes_only() {
    // Arrange
    let mut graph = graph();
    graph.nodes[1].parent_id = Some("first".into());
    let mut sibling = reader("third");
    sibling.parent_id = Some("first".into());
    let mut nested = reader("third");
    nested.parent_id = Some("second".into());

    // Act
    let expanded = graph.expand(vec![sibling.clone()]);
    let rejected = graph.expand(vec![nested]);

    // Assert
    assert_eq!(
        expanded.expect("child of an existing node").nodes[2],
        sibling
    );
    assert_eq!(
        rejected,
        Err(GraphContractError::NestedParent {
            node: "third".into(),
            parent: "second".into(),
        })
    );
}

#[test]
fn expanded_revisions_bind_results_produced_under_earlier_revisions() {
    // Arrange
    let mut third = reader("third");
    third.dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ResultValidated {
            output_name: "response".into(),
        },
        node_id: "first".into(),
    });
    third.inputs.push(GraphInputBinding {
        name: "evidence".into(),
        output_name: "response".into(),
        producer_node_id: "first".into(),
    });
    let expanded = graph().expand(vec![third]).expect("expanded");
    let result = result();

    // Act
    let binding = expanded.bind_input("third", "evidence", &result);

    // Assert
    assert_eq!(binding.expect("earlier result").result, result.reference);
}

#[test]
fn purpose_labels_drop_hidden_characters_and_stay_short() {
    // Arrange
    let long = "x".repeat(ExecutionGraph::MAX_LABEL_CHARS + 5);
    let cases = [
        (
            "  research   round\t2\n",
            Some("research round 2".to_string()),
        ),
        (
            "re\u{200B}search\u{202E}\u{2066} \u{0007}notes\u{FEFF}",
            Some("research notes".to_string()),
        ),
        (" \u{200B}\u{2060}\t ", None),
        ("", None),
        (
            long.as_str(),
            Some(format!(
                "{}…",
                "x".repeat(ExecutionGraph::MAX_LABEL_CHARS - 1)
            )),
        ),
        (
            &format!("{} tail", "y".repeat(ExecutionGraph::MAX_LABEL_CHARS - 2)),
            Some(format!(
                "{}…",
                "y".repeat(ExecutionGraph::MAX_LABEL_CHARS - 2)
            )),
        ),
    ];

    for (raw, expected) in cases {
        // Act
        let label = ExecutionGraph::clean_label(raw);

        // Assert
        assert_eq!(label, expected, "label of {raw:?}");
        assert!(
            label
                .as_ref()
                .is_none_or(|label| label.chars().count() <= ExecutionGraph::MAX_LABEL_CHARS)
        );
    }
}

#[test]
fn clean_labels_drop_every_hidden_character_and_need_a_letter_or_digit() {
    // Arrange: one character of each hidden kind, named by its first and
    // last code point where it is a range.
    let hidden = [
        ("bell", '\u{0007}'),
        ("escape", '\u{001B}'),
        ("delete", '\u{007F}'),
        ("C1 control", '\u{009B}'),
        ("soft hyphen", '\u{00AD}'),
        ("combining grapheme joiner", '\u{034F}'),
        ("Arabic letter mark", '\u{061C}'),
        ("Hangul choseong filler", '\u{115F}'),
        ("Hangul jungseong filler", '\u{1160}'),
        ("Khmer inherent aq", '\u{17B4}'),
        ("Khmer inherent aa", '\u{17B5}'),
        ("Mongolian selector one", '\u{180B}'),
        ("Mongolian selector three", '\u{180D}'),
        ("Mongolian vowel separator", '\u{180E}'),
        ("Mongolian selector four", '\u{180F}'),
        ("zero-width space", '\u{200B}'),
        ("right-to-left mark", '\u{200F}'),
        ("left-to-right embedding", '\u{202A}'),
        ("right-to-left override", '\u{202E}'),
        ("word joiner", '\u{2060}'),
        ("invisible plus", '\u{2064}'),
        ("unassigned", '\u{2065}'),
        ("left-to-right isolate", '\u{2066}'),
        ("nominal digit shapes", '\u{206F}'),
        ("Hangul filler", '\u{3164}'),
        ("private use", '\u{E000}'),
        ("variation selector one", '\u{FE00}'),
        ("variation selector sixteen", '\u{FE0F}'),
        ("byte-order mark", '\u{FEFF}'),
        ("halfwidth Hangul filler", '\u{FFA0}'),
        ("interlinear annotation anchor", '\u{FFF9}'),
        ("interlinear annotation terminator", '\u{FFFB}'),
        ("shorthand format letter overlap", '\u{1BCA0}'),
        ("shorthand format up step", '\u{1BCA3}'),
        ("musical symbol begin beam", '\u{1D173}'),
        ("musical symbol end phrase", '\u{1D17A}'),
        ("plane-15 private use", '\u{F0000}'),
        ("language tag", '\u{E0001}'),
        ("tag space", '\u{E0020}'),
        ("tag Latin capital A", '\u{E0041}'),
        ("cancel tag", '\u{E007F}'),
        ("supplementary variation selector", '\u{E0100}'),
        ("last supplementary variation selector", '\u{E01EF}'),
        ("unassigned tag-block code point", '\u{E0FFF}'),
        ("unassigned", '\u{0378}'),
    ];

    for (kind, character) in hidden {
        // Act
        let inside = ExecutionGraph::clean_label(&format!("re{character}search"));
        let alone = ExecutionGraph::clean_label(&character.to_string());

        // Assert
        assert_eq!(inside.as_deref(), Some("research"), "{kind}");
        assert_eq!(alone, None, "{kind}");
    }
}

#[test]
fn clean_labels_keep_visible_text_with_bounded_marks_and_whole_graphemes() {
    // Arrange
    let accented = format!("e{}", "\u{0301}".repeat(10));
    let flags = "\u{1F1FA}\u{1F1F8}".repeat(30);
    let cases = [
        // Whitespace of every kind becomes one space.
        (
            "deep\u{3000}\u{00A0}dive\u{2028}one",
            Some("deep dive one".to_string()),
        ),
        ("研究 ラウンド", Some("研究 ラウンド".to_string())),
        ("Ünïcode", Some("Ünïcode".to_string())),
        // Without a letter or digit there is no label.
        ("🔬🔭", None),
        ("— · —", None),
        ("🔬 2", Some("🔬 2".to_string())),
        // Marks with no base are dropped, and a base keeps three.
        ("\u{0301}\u{0301}x", Some("x".to_string())),
        (
            accented.as_str(),
            Some("e\u{0301}\u{0301}\u{0301}".to_string()),
        ),
    ];

    for (raw, expected) in cases {
        // Act
        let label = ExecutionGraph::clean_label(raw);

        // Assert
        assert_eq!(label, expected, "label of {raw:?}");
    }
    // A flag pair is never split, and the label stays within its limit.
    let label = ExecutionGraph::clean_label(&format!("x{flags}")).expect("label");
    assert!(label.chars().count() <= ExecutionGraph::MAX_LABEL_CHARS);
    assert!(label.ends_with("\u{1F1F8}…"), "{label:?}");
    // Cleaning is idempotent, so the store never refuses a cleaned label.
    for raw in [
        "x\u{0301}\u{0301}\u{0301}\u{0301}",
        flags.as_str(),
        "a\u{3164} b",
    ] {
        let once = ExecutionGraph::clean_label(&format!("a{raw}"));
        assert_eq!(
            once.as_deref().and_then(ExecutionGraph::clean_label),
            once,
            "{raw:?}"
        );
    }
}

#[test]
fn clean_labels_are_idempotent_and_keep_marks_that_follow_a_base() {
    // Arrange: every case of the label tables, the reviewer's two cases (a
    // letter only past the limit, and marks that lead again once a space
    // goes), and Burmese vowel signs, which are spacing marks.
    let long_dashes = format!("{}x", "—".repeat(ExecutionGraph::MAX_LABEL_CHARS + 2));
    let flags = format!("x{}", "\u{1F1FA}\u{1F1F8}".repeat(30));
    let accented = format!("e{}", "\u{0301}".repeat(10));
    let burmese = "\u{1000}\u{102B}\u{1038} \u{1019}\u{102C}";
    let raws = [
        "  research   round\t2\n",
        "re\u{200B}search\u{202E}\u{2066} \u{0007}notes\u{FEFF}",
        " \u{200B}\u{2060}\t ",
        "",
        "deep\u{3000}\u{00A0}dive\u{2028}one",
        "研究 ラウンド",
        "Ünïcode",
        "🔬🔭",
        "— · —",
        "🔬 2",
        "\u{0301}\u{0301}x",
        "\u{0301} \u{0301}x",
        " \u{1038}x",
        "a \u{0301}b",
        "a\u{3164} b",
        accented.as_str(),
        flags.as_str(),
        long_dashes.as_str(),
        burmese,
    ];

    for raw in raws {
        // Act
        let once = ExecutionGraph::clean_label(raw);
        let twice = once.as_deref().and_then(ExecutionGraph::clean_label);

        // Assert
        assert_eq!(twice, once, "clean is idempotent for {raw:?}");
        assert!(
            once.as_deref().is_none_or(|label| {
                label.chars().count() <= ExecutionGraph::MAX_LABEL_CHARS
                    && label.chars().any(char::is_alphanumeric)
                    && !label.starts_with(char::is_whitespace)
            }),
            "{raw:?} gave {once:?}"
        );
    }
    // A letter past the limit is cut off, so nothing alphanumeric is left.
    assert_eq!(ExecutionGraph::clean_label(&long_dashes), None);
    // Marks that lead again once a space goes are dropped too.
    assert_eq!(
        ExecutionGraph::clean_label("\u{0301} \u{0301}x").as_deref(),
        Some("x")
    );
    assert_eq!(
        ExecutionGraph::clean_label(burmese).as_deref(),
        Some(burmese)
    );
}

#[test]
fn display_names_show_the_ordinal_beside_a_shared_label_or_alone() {
    // Act / Assert
    assert_eq!(
        ExecutionGraph::display_name(Some("research"), 2, false),
        "research"
    );
    assert_eq!(
        ExecutionGraph::display_name(Some("research"), 2, true),
        "research (graph 2)"
    );
    assert_eq!(ExecutionGraph::display_name(None, 3, false), "graph 3");
}
