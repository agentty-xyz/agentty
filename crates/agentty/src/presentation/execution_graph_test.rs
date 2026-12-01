//! Graph inspector state unit tests for revision guidance, output acceptance,
//! result-schema display, action authority, draft reconciliation, and node
//! withdrawal wording.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use ag_protocol::{ProtocolRequestProfile, QuestionItem, TurnPrompt};
use ag_session::{
    AgentDefinition, AgentKind, AgentModel, AgentSelection, EnvId, ExecutionGraph,
    ExecutionGraphProgress, ExecutionGraphStatus, GraphBlockedReason, GraphCompletionGate,
    GraphContext, GraphDependency, GraphExecutionProfile, GraphExecutionRef, GraphNode,
    GraphNodeProgress, GraphNodeStatus, GraphNodeWithdrawal, GraphOutput, GraphPostProcessing,
    GraphResult, GraphResultRef, GraphResultState, GraphWorkspaceAccess,
};

use super::{
    GraphEditKind, GraphEditor, GraphView, GraphViewOutput, WithdrawalPreview,
    blocked_reason_label, code_node_name, outputs_awaiting_acceptance, outputs_needing_resume,
    outputs_take_replies, plain_node_name, takes_revision_guidance, waiting_replies,
    withdrawal_notice,
};
use crate::domain::input::InputState;
use crate::presentation::app_mode::ConfirmationViewMode;
use crate::presentation::graph_names::GraphNames;

#[test]
fn resource_waits_name_their_counts_for_the_user() {
    // Arrange
    let gib = 1_u64 << 30;
    let cases = [
        (
            GraphBlockedReason::WriterCapacity {
                limit: 2,
                running: 2,
            },
            "Waiting for build capacity (2 of 2 writers running)",
        ),
        (
            GraphBlockedReason::DiskSpace {
                free: 12 * gib,
                needed: 20 * gib,
                unmeasured: 0,
            },
            "Waiting for disk space (12 GiB free, 20 GiB needed)",
        ),
        (
            GraphBlockedReason::DiskSpace {
                free: gib / 2,
                needed: 40 * gib,
                unmeasured: 0,
            },
            "Waiting for disk space (0.5 GiB free, 40 GiB needed)",
        ),
        (
            GraphBlockedReason::DiskSpace {
                free: 12 * gib,
                needed: 40 * gib,
                unmeasured: 1,
            },
            "Waiting for disk space (12 GiB free, 40 GiB needed, counting 1 worktree not measured \
             yet)",
        ),
        (
            GraphBlockedReason::DiskSpace {
                free: 12 * gib,
                needed: 80 * gib,
                unmeasured: 3,
            },
            "Waiting for disk space (12 GiB free, 80 GiB needed, counting 3 worktrees not \
             measured yet)",
        ),
        (
            GraphBlockedReason::WorktreeLimit {
                limit: 10,
                used: 10,
            },
            "Waiting for a worktree (10 of 10 in use)",
        ),
        (
            GraphBlockedReason::AwaitingParentWorktree,
            "Waiting for its parent's worktree",
        ),
        (
            GraphBlockedReason::WorktreeConflict("Graph node `api` already belongs".into()),
            "Graph node `api` already belongs",
        ),
    ];

    for (reason, expected) in cases {
        // Act
        let label = blocked_reason_label("writer", &reason);

        // Assert
        assert_eq!(label, expected);
    }
}

#[test]
fn the_header_shows_worktree_use_once_a_worktree_is_kept_or_named() {
    // Arrange
    let shared = graph_view();
    let id = |worktree_id: &str| ag_session::TaskWorktreeId {
        session_id: "sess".into(),
        worktree_id: worktree_id.into(),
    };
    let measured = |bytes, is_lower_bound| {
        Some(crate::domain::graph_resource::MeasuredSize {
            bytes,
            is_lower_bound,
        })
    };
    let mut kept = graph_view();
    kept.task_worktrees.worktrees = vec![(id("api"), None), (id("ui"), None)];
    let mut sized = graph_view();
    sized.task_worktrees.worktrees = vec![
        (id("api"), measured(3 << 30, false)),
        (id("ui"), measured(512 << 20, false)),
    ];
    let mut partly = graph_view();
    partly.task_worktrees.worktrees = vec![(id("api"), measured(5 << 20, false)), (id("ui"), None)];
    let mut bounded = graph_view();
    bounded.task_worktrees.worktrees = vec![(id("api"), measured(12 << 30, true))];
    let mut named = graph_view();
    named.graphs[0].nodes[0].env_id = EnvId::TaskWorktree(ag_session::TaskWorktreeId {
        session_id: named.graphs[0].session_id.clone(),
        worktree_id: "writer".into(),
    });

    // Act
    let uses = [&shared, &kept, &sized, &partly, &bounded, &named].map(GraphView::worktree_use);
    let lookups = [id("api"), id("other")].map(|worktree| sized.task_worktrees.size_of(&worktree));

    // Assert
    assert_eq!(
        uses,
        [
            "",
            " | Worktrees 2/10",
            " | Worktrees 2/10, 3.5 GiB",
            " | Worktrees 2/10, at least 5 MiB",
            " | Worktrees 1/10, at least 12 GiB",
            " | Worktrees 0/10",
        ]
        .map(String::from)
    );
    assert_eq!(lookups, [measured(3 << 30, false), None]);
}

#[test]
fn the_header_shows_call_pool_use_while_the_orchestrator_is_on_and_says_when_it_is_off() {
    // Arrange
    let plain = graph_view();
    let mut orchestrated = graph_view();
    orchestrated.is_orchestrating = Some(true);
    orchestrated.orchestrator_calls = Some((48, 200));
    let mut off = graph_view();
    off.is_orchestrating = Some(false);

    // Act
    let uses = [&plain, &orchestrated, &off].map(GraphView::orchestrator_header);

    // Assert
    assert_eq!(
        uses,
        ["", " | Calls 48/200", " | Orchestrator off"].map(String::from)
    );
}

pub(crate) fn graph_view() -> GraphView {
    let mut view = GraphView::new(ConfirmationViewMode {
        session_id: "sess".into(),
        scroll_offset: Some(3),
    });
    let node = |id: &str| GraphNode {
        agent: AgentSelection::new(AgentKind::Codex, AgentModel::Gpt61Sol),
        definition: AgentDefinition::bundled("planner").expect("planner"),
        dependencies: Vec::new(),
        env_id: EnvId::SessionWorktree("sess".into()),
        execution: GraphExecutionProfile {
            context: GraphContext::TaskConversation {
                task_id: format!("task-{id}"),
            },
            post_processing: GraphPostProcessing::None,
            response_profile: ProtocolRequestProfile::SessionTurn,
            shared_budget_id: Some("calls".into()),
            workspace_access: GraphWorkspaceAccess::SharedRead,
        },
        id: id.into(),
        inputs: Vec::new(),
        objective: format!("Inspect {id}"),
        outputs: vec![GraphOutput {
            name: "response".into(),
            schema: ProtocolRequestProfile::SessionTurn,
        }],
        parent_id: None,
        request: TurnPrompt::from_agent_data("Inspect repository".into()),
    };
    let graph = ExecutionGraph {
        id: "graph".into(),
        nodes: vec![node("first"), node("second")],
        revision: NonZeroU64::MIN,
        session_id: "sess".into(),
    };
    let reference = GraphResultRef {
        execution: GraphExecutionRef::TaskAttempt {
            attempt_id: "attempt".into(),
            operation_id: "operation".into(),
            task_id: "task-first".into(),
        },
        graph_id: graph.id.clone(),
        graph_revision: graph.revision,
        id: "result".into(),
        node_id: "first".into(),
        output_name: "response".into(),
        schema: ProtocolRequestProfile::SessionTurn,
        version: NonZeroU64::MIN,
    };
    let result = GraphResult {
        reference,
        state: GraphResultState::Validated,
    };
    let progress = ExecutionGraphProgress {
        graph_id: graph.id.clone(),
        revision: graph.revision,
        session_id: graph.session_id.clone(),
        status: ExecutionGraphStatus::Paused,
        nodes: graph
            .nodes
            .iter()
            .enumerate()
            .map(|(index, node)| GraphNodeProgress {
                blocked: Vec::new(),
                executions: if index == 0 {
                    vec![result.reference.execution.clone()]
                } else {
                    Vec::new()
                },
                last_error: None,
                node_id: node.id.clone(),
                questions: Vec::new(),
                results: if index == 0 {
                    vec![result.clone()]
                } else {
                    Vec::new()
                },
                status: if index == 0 {
                    GraphNodeStatus::Succeeded
                } else {
                    GraphNodeStatus::Pending
                },
            })
            .collect(),
    };
    view.graphs = vec![graph];
    view.progress = Some(progress);
    view.outputs = vec![GraphViewOutput::new(result, "Exact output body".into())];

    view
}

/// [`graph_view`] whose `first` node, which succeeded, owns a standalone
/// worktree the session keeps, whose branch holds commits as given.
pub(crate) fn parked_owner_view(holds_commits: bool) -> GraphView {
    let mut view = graph_view();
    let worktree = ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", "first");
    view.graphs[0].nodes[0].env_id = EnvId::TaskWorktree(worktree.clone());
    view.kept_worktree = Some(super::KeptWorktree {
        holds_commits,
        holds_uncommitted: false,
        id: worktree,
        session_ended: false,
    });

    view
}

/// [`graph_view`] whose `second` node waits for acceptance of `first`'s
/// validated `response` output while a live driver dispatches.
pub(crate) fn acceptance_gated_view() -> GraphView {
    let mut view = graph_view();
    let gate = GraphCompletionGate::ResultAccepted {
        output_name: "response".into(),
    };
    view.graphs[0].nodes[1].dependencies = vec![GraphDependency {
        gate: gate.clone(),
        node_id: "first".into(),
    }];
    let progress = view.progress.as_mut().expect("progress");
    progress.status = ExecutionGraphStatus::Blocked;
    progress.nodes[1].blocked = vec![GraphBlockedReason::Dependency {
        gate,
        node_id: "first".into(),
    }];

    view
}

/// [`acceptance_gated_view`] with a `third` node that already started from
/// `first`'s execution, so `first`'s output is final while `second` still
/// waits for its acceptance.
pub(crate) fn consumed_gated_view() -> GraphView {
    let mut view = acceptance_gated_view();
    let mut third = view.graphs[0].nodes[1].clone();
    third.id = "third".into();
    third.dependencies = vec![GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "first".into(),
    }];
    view.graphs[0].nodes.push(third);
    let progress = view.progress.as_mut().expect("progress");
    let mut started = progress.nodes[1].clone();
    started.blocked = Vec::new();
    started.executions = vec![GraphExecutionRef::TaskAttempt {
        attempt_id: "attempt-third".into(),
        operation_id: "operation-third".into(),
        task_id: "task-third".into(),
    }];
    started.node_id = "third".into();
    started.status = GraphNodeStatus::Running;
    progress.nodes.push(started);

    view
}

#[test]
fn revision_guidance_requires_an_unaccepted_unconsumed_task_conversation() {
    // Arrange
    let gated = acceptance_gated_view();
    let consumed = consumed_gated_view();
    let mut accepted = gated.clone();
    accepted.progress.as_mut().expect("progress").nodes[0].results[0].state =
        GraphResultState::Accepted;
    let mut fresh = gated.clone();
    fresh.graphs[0].nodes[0].execution.context = GraphContext::Fresh;

    // Act
    let takes = [&gated, &consumed, &accepted, &fresh].map(|view| {
        takes_revision_guidance(
            &view.graphs[0].nodes,
            view.progress.as_ref().expect("progress"),
            "first",
        )
    });
    let consumed_awaiting =
        outputs_awaiting_acceptance(consumed.progress.as_ref().expect("progress")).len();

    // Assert
    assert_eq!(takes, [true, false, false, false]);
    assert_eq!(consumed_awaiting, 1);
}

#[test]
fn outputs_awaiting_acceptance_require_a_pending_accepted_output_gate() {
    // Arrange
    let gated = acceptance_gated_view().progress.expect("gated progress");
    let mut accepted = gated.clone();
    accepted.nodes[0].results[0].state = GraphResultState::Accepted;
    let mut other_output = gated.clone();
    other_output.nodes[1].blocked = vec![GraphBlockedReason::Dependency {
        gate: GraphCompletionGate::ResultAccepted {
            output_name: "other".into(),
        },
        node_id: "first".into(),
    }];
    let mut validated_gate = gated.clone();
    validated_gate.nodes[1].blocked = vec![GraphBlockedReason::Dependency {
        gate: GraphCompletionGate::ResultValidated {
            output_name: "response".into(),
        },
        node_id: "first".into(),
    }];
    let mut running = gated.clone();
    running.nodes[0].status = GraphNodeStatus::Running;
    let mut ungated = graph_view().progress.expect("ungated progress");
    ungated.status = ExecutionGraphStatus::Blocked;
    let mut paused = gated.clone();
    paused.status = ExecutionGraphStatus::Paused;
    let mut cancelled = gated.clone();
    cancelled.status = ExecutionGraphStatus::Cancelled;
    let mut failed = gated.clone();
    failed.status = ExecutionGraphStatus::Failed;
    let mut parallel = gated.clone();
    parallel.status = ExecutionGraphStatus::Running;

    // Act
    let awaiting = [&gated, &parallel, &paused].map(outputs_awaiting_acceptance);
    let others = [
        accepted,
        other_output,
        validated_gate,
        running,
        ungated,
        cancelled,
        failed,
    ]
    .map(|progress| outputs_awaiting_acceptance(&progress).len());

    // Assert
    for awaiting in awaiting {
        assert_eq!(awaiting.len(), 1);
        assert_eq!(awaiting[0].0.node_id, "first");
        assert_eq!(awaiting[0].1.reference.id, "result");
    }
    assert_eq!(others, [0; 7]);
}

#[test]
fn output_display_decodes_by_result_schema_without_changing_the_original() {
    // Arrange
    let result = graph_view().outputs.remove(0).result;
    let metadata =
        r#"{"title":"Title","description":"Details","is_title_change_significant":false}"#;
    let review = r#"{"project_impact":["Readable impact"],"suggestions":[]}"#;
    let cases = [
        (
            ProtocolRequestProfile::SessionTurn,
            r###"{"answer":"## Plan\n\n**Ready**\n\n```rust\nlet ready = true;\n```"}"###,
            "## Plan\n\n**Ready**\n\n```rust\nlet ready = true;\n```".into(),
        ),
        (
            ProtocolRequestProfile::SessionTurn,
            r#"{"answer":"Plan","questions":[{"text":"Which target?","options":["Local"]}]}"#,
            "Plan\n\nWhich target?".into(),
        ),
        (
            ProtocolRequestProfile::SessionTurn,
            r#"{"questions":[{"text":"Question only?"}]}"#,
            "Question only?".into(),
        ),
        (
            ProtocolRequestProfile::UtilityPrompt,
            r#"{"answer":"First\nSecond"}"#,
            "First\nSecond".into(),
        ),
        (
            ProtocolRequestProfile::SessionTurn,
            "Legacy raw output",
            "Legacy raw output".into(),
        ),
        (
            ProtocolRequestProfile::SessionTurn,
            "{broken",
            "{broken".into(),
        ),
        (ProtocolRequestProfile::UtilityPrompt, "", String::new()),
        (
            ProtocolRequestProfile::ReviewMetadata,
            "Unparseable metadata",
            "Unparseable metadata".into(),
        ),
    ];

    for (schema, body, expected) in cases {
        let mut result = result.clone();
        result.reference.schema = schema;

        // Act
        let output = GraphViewOutput::new(result.clone(), body.into());

        // Assert
        assert_eq!(output.display(), expected, "{schema:?}: {body}");
        assert_eq!(output.body, body);
        assert_eq!(output.result, result);
    }

    for (schema, body) in [
        (ProtocolRequestProfile::ReviewMetadata, metadata),
        (ProtocolRequestProfile::FocusedReview, review),
    ] {
        // Arrange
        let mut result = result.clone();
        result.reference.schema = schema;

        // Act
        let output = GraphViewOutput::new(result.clone(), body.into());

        // Assert
        let json = output
            .display()
            .strip_prefix("```json\n")
            .and_then(|text| text.strip_suffix("\n```"))
            .expect("structured content is fenced as JSON");
        assert!(json.contains("\n  \""), "structured content is indented");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(json).expect("display JSON"),
            serde_json::from_str::<serde_json::Value>(body).expect("original JSON"),
        );
        assert_eq!(output.body, body);
        assert_eq!(output.result, result);
    }
}

#[test]
fn graph_actions_respect_execution_authority_and_final_outputs() {
    // Arrange
    let view = graph_view();

    // Act / Assert
    assert!(view.can_accept() && view.can_continue() && view.can_resume() && view.can_cancel());
    assert!(!view.can_retry());
    for scenario in [
        "empty",
        "missing-node",
        "missing-progress",
        "missing-state-node",
        "focused-review",
        "fresh",
        "accepted",
        "consumed",
        "running",
        "queued",
        "cancelled-graph",
        "completed",
        "no-execution",
        "failed",
        "cancelled-node",
        "produced",
        "no-output",
    ] {
        let mut changed = view.clone();
        change_view(&mut changed, scenario);
        assert_eq!(
            changed.can_continue(),
            matches!(
                scenario,
                "completed" | "failed" | "cancelled-node" | "produced" | "no-output"
            ),
            "{scenario}"
        );
        assert_eq!(
            changed.can_retry(),
            matches!(scenario, "failed" | "cancelled-node"),
            "{scenario}"
        );
        assert_eq!(
            changed.can_resume(),
            !matches!(
                scenario,
                "focused-review" | "cancelled-graph" | "completed" | "missing-progress"
            ),
            "{scenario}"
        );
        assert_eq!(
            changed.can_cancel(),
            !matches!(
                scenario,
                "cancelled-graph" | "completed" | "missing-progress"
            ),
            "{scenario}"
        );
        let _ = changed.can_accept();
    }
}

fn change_view(changed: &mut GraphView, scenario: &str) {
    match scenario {
        "empty" => changed.graphs.clear(),
        "missing-node" => changed.selected_node = 9,
        "missing-progress" => changed.progress = None,
        "missing-state-node" => changed.progress.as_mut().expect("progress").nodes.clear(),
        "focused-review" => {
            changed.graphs[0].nodes[0].execution.response_profile =
                ProtocolRequestProfile::FocusedReview;
            changed.graphs[0].nodes[0].execution.workspace_access =
                GraphWorkspaceAccess::BackgroundRead;
        }
        "fresh" => changed.graphs[0].nodes[0].execution.context = GraphContext::Fresh,
        "accepted" => {
            changed.progress.as_mut().expect("progress").nodes[0].results[0].state =
                GraphResultState::Accepted;
        }
        "consumed" => {
            changed.graphs[0].nodes[1]
                .dependencies
                .push(GraphDependency {
                    node_id: "first".into(),
                    gate: GraphCompletionGate::ExecutionSucceeded,
                });
            let execution = changed.node().expect("node").executions[0].clone();
            changed.progress.as_mut().expect("progress").nodes[1]
                .executions
                .push(execution);
        }
        "running" => {
            changed.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Running;
        }
        "queued" => {
            changed.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Queued;
        }
        "cancelled-graph" => {
            changed.progress.as_mut().expect("progress").status = ExecutionGraphStatus::Cancelled;
        }
        "completed" => {
            changed.progress.as_mut().expect("progress").status = ExecutionGraphStatus::Completed;
        }
        "no-execution" => changed.progress.as_mut().expect("progress").nodes[0]
            .executions
            .clear(),
        "failed" => {
            changed.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Failed;
        }
        "cancelled-node" => {
            changed.progress.as_mut().expect("progress").nodes[0].status =
                GraphNodeStatus::Cancelled;
        }
        "produced" => changed.outputs[0].result.state = GraphResultState::Produced,
        _ => changed.outputs.clear(),
    }
}

#[test]
fn ordinary_static_review_nodes_keep_generic_lifecycle_controls() {
    // Arrange
    let mut view = graph_view();
    let node = &mut view.graphs[0].nodes[0];
    node.execution.context = GraphContext::Fresh;
    node.execution.response_profile = ProtocolRequestProfile::FocusedReview;
    view.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Failed;

    // Act / Assert
    assert!(!view.is_focused_review());
    assert!(view.can_resume());
    assert!(view.can_retry());
}

#[test]
fn draft_reconciliation_preserves_the_original_graph_and_execution() {
    // Arrange
    let mut original = graph_view();
    original.editor = Some(GraphEditor {
        input: InputState::with_text("Keep this guidance".into()),
        kind: GraphEditKind::Reply,
        needs_reconciliation: true,
    });

    // Act / Assert
    for scenario in [
        "same",
        "other-branch",
        "revision",
        "execution",
        "awaiting-answers",
        "accepted",
        "missing-graph",
        "no-editor",
        "cancel",
        "cancelled",
    ] {
        let mut source = original.clone();
        let mut current = original.clone();
        match scenario {
            "other-branch" => {
                current.progress.as_mut().expect("progress").nodes[1].last_error =
                    Some("Branch progressed".into());
            }
            "revision" => current.graphs[0].revision = NonZeroU64::MIN.saturating_add(1),
            "execution" => current.progress.as_mut().expect("progress").nodes[0]
                .executions
                .push(GraphExecutionRef::TaskAttempt {
                    attempt_id: "new-attempt".into(),
                    operation_id: "new-operation".into(),
                    task_id: "task-first".into(),
                }),
            "awaiting-answers" => {
                // Chat replies answer questions; the draft never retargets.
                let node = &mut current.progress.as_mut().expect("progress").nodes[0];
                node.status = GraphNodeStatus::AwaitingAnswers;
                node.questions.push(QuestionItem::new("A new question?"));
            }
            "accepted" => {
                current.progress.as_mut().expect("progress").nodes[0].results[0].state =
                    GraphResultState::Accepted;
            }
            "missing-graph" => current.graphs.clear(),
            "no-editor" => source.editor = None,
            "cancel" | "cancelled" => {
                source.editor.as_mut().expect("editor").kind = GraphEditKind::Cancel;
                if scenario == "cancelled" {
                    current.progress.as_mut().expect("progress").status =
                        ExecutionGraphStatus::Cancelled;
                }
            }
            _ => {}
        }
        assert_eq!(
            source.can_reconcile_editor(&current),
            matches!(scenario, "same" | "other-branch" | "cancel"),
            "{scenario}"
        );
    }
}

/// [`graph_view`] with a live driver whose pending `second` node waits for
/// provider calls from the spent `calls` budget.
pub(crate) fn budget_exhausted_view() -> GraphView {
    let mut view = graph_view();
    let progress = view.progress.as_mut().expect("progress");
    progress.status = ExecutionGraphStatus::Blocked;
    progress.nodes[1].blocked = vec![GraphBlockedReason::BudgetExhausted("calls".into())];

    view
}

#[test]
fn budget_extension_targets_the_spent_budget_of_a_graph_that_can_still_run() {
    // Arrange
    let view = budget_exhausted_view();
    let mut selected = view.clone();
    selected.selected_node = 1;
    selected.progress.as_mut().expect("progress").nodes[1]
        .blocked
        .insert(0, GraphBlockedReason::BudgetExhausted("selected".into()));

    // Act / Assert
    assert_eq!(view.exhausted_budget(), Some("calls"));
    assert_eq!(selected.exhausted_budget(), Some("selected"));
    assert!(view.can_extend_budget());
    assert!(!graph_view().can_extend_budget());
    assert_eq!(graph_view().exhausted_budget(), None);
    for scenario in [
        "focused-review",
        "cancelled-graph",
        "completed",
        "missing-progress",
    ] {
        let mut changed = view.clone();
        change_view(&mut changed, scenario);
        assert!(!changed.can_extend_budget(), "{scenario}");
    }
}

#[test]
fn budget_extension_drafts_reconcile_only_while_the_same_budget_is_spent() {
    // Arrange
    let mut original = budget_exhausted_view();
    original.editor = Some(GraphEditor {
        input: InputState::with_text("4".into()),
        kind: GraphEditKind::ExtendBudget,
        needs_reconciliation: true,
    });

    // Act / Assert
    for scenario in ["same", "credited", "other-budget", "cancelled"] {
        let mut current = original.clone();
        let blocked = &mut current.progress.as_mut().expect("progress").nodes[1].blocked;
        match scenario {
            "credited" => blocked.clear(),
            "other-budget" => *blocked = vec![GraphBlockedReason::BudgetExhausted("other".into())],
            "cancelled" => {
                current.progress.as_mut().expect("progress").status =
                    ExecutionGraphStatus::Cancelled;
            }
            _ => {}
        }
        assert_eq!(
            original.can_reconcile_editor(&current),
            scenario == "same",
            "{scenario}"
        );
    }
}

#[test]
fn inspector_navigation_follows_children_under_their_parent() {
    // Arrange: `first` is a child of `second`, declared before it, and
    // `third` is another top-level node.
    let mut view = graph_view();
    let mut third = view.graphs[0].nodes[1].clone();
    third.id = "third".into();
    view.graphs[0].nodes.push(third);
    view.graphs[0].nodes[0].parent_id = Some("second".into());
    let progress = view.progress.as_mut().expect("progress");
    let mut third_progress = progress.nodes[1].clone();
    third_progress.node_id = "third".into();
    progress.nodes.push(third_progress);
    view.selected_node = 1;

    // Act
    let mut forward = Vec::new();
    for _ in 0..3 {
        let next = view.adjacent_node(true).expect("next node");
        forward.push(next);
        view.selected_node = next;
    }
    let backward = view.adjacent_node(false);
    view.progress = None;
    let unloaded = view.adjacent_node(true);

    // Assert
    assert_eq!(forward, [0, 2, 1]);
    assert_eq!(backward, Some(2));
    assert_eq!(unloaded, None);
    assert_eq!(view.node_order(), Vec::new());
}

#[test]
fn only_unstarted_nodes_withdraw_and_only_running_tasks_cancel_alone() {
    // Arrange: `first` succeeded and `second` never started.
    let view = graph_view();
    let mut pending = view.clone();
    pending.selected_node = 1;

    // Act / Assert
    assert!(pending.can_withdraw());
    assert!(!view.can_withdraw());
    for scenario in [
        "focused-review",
        "cancelled-graph",
        "completed",
        "missing-progress",
    ] {
        let mut changed = pending.clone();
        change_view(&mut changed, scenario);
        assert!(!changed.can_withdraw(), "{scenario}");
    }
    for (scenario, can_cancel_node) in [
        ("running", true),
        ("queued", true),
        ("failed", false),
        ("utility-run", false),
        ("cancelled-graph", false),
    ] {
        let mut changed = view.clone();
        if scenario == "utility-run" {
            change_view(&mut changed, "running");
            changed.progress.as_mut().expect("progress").nodes[0].executions =
                vec![GraphExecutionRef::UtilityRun {
                    run_id: "run".into(),
                }];
        } else {
            if scenario == "cancelled-graph" {
                change_view(&mut changed, "running");
            }
            change_view(&mut changed, scenario);
        }
        assert_eq!(changed.can_cancel_node(), can_cancel_node, "{scenario}");
    }
}

#[test]
fn node_cancellation_drafts_reconcile_only_for_the_same_running_execution() {
    // Arrange
    let mut original = graph_view();
    change_view(&mut original, "running");
    original.editor = Some(GraphEditor {
        input: InputState::with_text("cancel".into()),
        kind: GraphEditKind::CancelNode,
        needs_reconciliation: true,
    });

    // Act / Assert
    for scenario in ["same", "settled", "retried"] {
        let mut current = original.clone();
        let node = &mut current.progress.as_mut().expect("progress").nodes[0];
        match scenario {
            "settled" => node.status = GraphNodeStatus::Succeeded,
            "retried" => node.executions.push(GraphExecutionRef::TaskAttempt {
                attempt_id: "retry".into(),
                operation_id: "retry-operation".into(),
                task_id: "task-first".into(),
            }),
            _ => {}
        }
        assert_eq!(
            original.can_reconcile_editor(&current),
            scenario == "same",
            "{scenario}"
        );
    }
}

#[test]
fn withdrawals_name_who_withdrew_each_node_and_what_went_with_it() {
    // Arrange
    let withdrawal = |requested: &str| {
        GraphBlockedReason::Withdrawn(GraphNodeWithdrawal {
            actor: "user".into(),
            requested_node_id: requested.into(),
        })
    };
    // `second` depends on `first`, whose children `child-a` and `child-b`
    // went with it.
    let mut view = graph_view();
    for id in ["child-a", "child-b"] {
        let mut child = view.graphs[0].nodes[1].clone();
        child.id = id.into();
        child.parent_id = Some("first".into());
        view.graphs[0].nodes.push(child);
        let progress = view.progress.as_mut().expect("progress");
        let mut state = progress.nodes[1].clone();
        state.node_id = id.into();
        progress.nodes.push(state);
    }
    for node in &mut view.progress.as_mut().expect("progress").nodes[1..] {
        node.status = GraphNodeStatus::Withdrawn;
        node.blocked = vec![withdrawal("first")];
    }
    let mut children_only = view.progress.clone().expect("progress");
    children_only.nodes[1].blocked = vec![withdrawal("second")];
    let mut dependents_only = children_only.clone();
    for node in &mut dependents_only.nodes[2..] {
        node.blocked = vec![withdrawal("other")];
    }
    dependents_only.nodes[1].blocked = vec![withdrawal("first")];
    let mut alone = dependents_only.clone();
    alone.nodes[1].blocked = vec![withdrawal("second")];
    let graph = view.graph();

    // Act / Assert
    assert_eq!(
        blocked_reason_label("first", &withdrawal("first")),
        "Withdrawn by user"
    );
    assert_eq!(
        blocked_reason_label("second", &withdrawal("first")),
        "Withdrawn by user along with first"
    );
    for (progress, notice) in [
        (
            view.progress.as_ref(),
            "Withdrew first; its children child-a, child-b; the nodes that could no longer run: \
             second.",
        ),
        (
            Some(&children_only),
            "Withdrew first; its children child-a, child-b.",
        ),
        (
            Some(&dependents_only),
            "Withdrew first; the nodes that could no longer run: second.",
        ),
        (Some(&alone), "Withdrew first; it will not run."),
    ] {
        assert_eq!(
            withdrawal_notice(graph, progress, "first", plain_node_name),
            notice
        );
    }
    assert_eq!(
        withdrawal_notice(graph, view.progress.as_ref(), "first", code_node_name),
        "Withdrew `first`; its children `child-a`, `child-b`; the nodes that could no longer run: \
         `second`."
    );
}

#[test]
fn withdrawals_ask_first_when_they_take_more_or_complete_the_graph() {
    // Arrange: `first` succeeded; `second` and `third` never started, and
    // `third` is a child of `second`.
    let mut view = graph_view();
    let mut third = view.graphs[0].nodes[1].clone();
    third.id = "third".into();
    third.parent_id = Some("second".into());
    view.graphs[0].nodes.push(third);
    let progress = view.progress.as_mut().expect("progress");
    let mut state = progress.nodes[1].clone();
    state.node_id = "third".into();
    progress.nodes.push(state);
    let mut parent = view.clone();
    parent.selected_node = 1;
    let mut lone = view.clone();
    lone.selected_node = 2;
    let mut last = parent.clone();
    last.graphs[0].nodes.truncate(2);
    last.progress.as_mut().expect("progress").nodes.truncate(2);

    // Act
    let parent_preview = parent.withdrawal_preview().expect("parent preview");
    let lone_preview = lone.withdrawal_preview().expect("child preview");
    let last_preview = last.withdrawal_preview().expect("last preview");

    // Assert: a child alone leaves its parent pending, so it goes at once.
    assert_eq!(parent_preview.children, ["third"]);
    assert!(parent_preview.needs_confirmation() && parent_preview.completes);
    assert_eq!(
        parent_preview.prompt(),
        "Withdraw second; its children third. Nothing else is left to run, so the graph then \
         completes. Enter withdraws for good; Esc keeps them."
    );
    assert!(!lone_preview.needs_confirmation());
    assert!(last_preview.needs_confirmation() && last_preview.others.is_empty());
    assert_eq!(
        last_preview.prompt(),
        "Withdraw second. Nothing else is left to run, so the graph then completes. Enter \
         withdraws for good; Esc keeps them."
    );
    // Taking more while other work stays pending asks without the warning.
    let taking_more = WithdrawalPreview {
        children: vec!["third".into()],
        completes: false,
        node_id: "second".into(),
        others: Vec::new(),
    };
    assert!(taking_more.needs_confirmation());
    assert_eq!(
        taking_more.prompt(),
        "Withdraw second; its children third. Enter withdraws for good; Esc keeps them."
    );
    view.progress = None;
    assert_eq!(view.withdrawal_preview(), None);
}

#[test]
fn running_utility_nodes_say_why_they_cancel_only_with_their_graph() {
    // Arrange
    let mut view = graph_view();
    change_view(&mut view, "running");
    let mut utility = view.clone();
    utility.progress.as_mut().expect("progress").nodes[0].executions =
        vec![GraphExecutionRef::UtilityRun {
            run_id: "run".into(),
        }];

    // Act / Assert
    assert!(!view.is_running_utility());
    assert!(utility.is_running_utility() && !utility.can_cancel_node());
}

#[test]
fn withdrawal_drafts_reconcile_only_while_the_same_node_can_go() {
    // Arrange
    let mut original = graph_view();
    original.selected_node = 1;
    original.editor = Some(GraphEditor {
        input: InputState::default(),
        kind: GraphEditKind::Withdraw,
        needs_reconciliation: true,
    });
    let mut started = original.clone();
    started.progress.as_mut().expect("progress").nodes[1].status = GraphNodeStatus::Queued;

    // Act / Assert
    assert!(original.can_reconcile_editor(&original.clone()));
    assert!(!original.can_reconcile_editor(&started));
}

#[test]
fn waiting_replies_count_awaited_outputs_and_chat_questions_of_live_graphs() {
    // Arrange
    let mut view = acceptance_gated_view();
    let graph = view.graphs[0].clone();
    let awaiting_output = view.progress.clone().expect("progress");
    let mut questions = awaiting_output.clone();
    questions.nodes[1].status = GraphNodeStatus::AwaitingAnswers;
    let mut fresh = graph.clone();
    fresh.nodes[1].execution.context = GraphContext::Fresh;
    let mut cancelled = awaiting_output.clone();
    cancelled.status = ExecutionGraphStatus::Cancelled;
    view.names = GraphNames::new(
        &view.graphs,
        &BTreeSet::from(["graph".to_string()]),
        &BTreeMap::from([("graph".into(), "research".into())]),
    );

    // Act / Assert
    assert_eq!(waiting_replies(&graph, &awaiting_output, true), 1);
    assert_eq!(waiting_replies(&graph, &awaiting_output, false), 0);
    assert_eq!(waiting_replies(&graph, &questions, true), 2);
    assert_eq!(waiting_replies(&fresh, &questions, true), 1);
    assert_eq!(waiting_replies(&graph, &cancelled, true), 0);
    assert_eq!(outputs_needing_resume(&awaiting_output, false), 1);
    assert_eq!(outputs_needing_resume(&awaiting_output, true), 0);
    assert_eq!(outputs_needing_resume(&cancelled, false), 0);
    assert_eq!(view.name().as_deref(), Some("research"));
    assert_eq!(view.waiting_count(), 1);
    assert_eq!(view.outputs_needing_resume(), 0);
    view.is_proposal_selected = true;
    view.proposal = Some(ag_session::test_support::graph_proposal_state(
        "preview", "sess",
    ));
    assert_eq!(view.name(), None);
    assert_eq!(view.waiting_count(), 0);
    assert_eq!(view.outputs_needing_resume(), 0);
}

#[test]
fn outputs_of_an_older_paused_graph_need_a_resume_before_a_reply_reaches_them() {
    // Arrange: the selected graph waits for acceptance of an output and is
    // paused, while a newer working graph and a newer focused review exist.
    let mut view = acceptance_gated_view();
    view.progress.as_mut().expect("progress").status = ExecutionGraphStatus::Paused;
    let mut newer = view.graphs[0].clone();
    newer.id = "newer".into();
    let mut review = view.graphs[0].clone();
    review.id = "review".into();
    review.nodes[0].execution.response_profile = ProtocolRequestProfile::FocusedReview;
    review.nodes[0].execution.workspace_access = GraphWorkspaceAccess::BackgroundRead;
    let progress = view.progress.clone().expect("progress");
    let mut running = progress.clone();
    running.status = ExecutionGraphStatus::Running;

    // Act / Assert: the newest working graph's output still takes replies,
    // and a focused review is never a working graph.
    view.graphs.push(review.clone());
    assert!(outputs_take_replies(&view.graphs, 0, &progress));
    assert_eq!(view.waiting_count(), 1);
    view.graphs.insert(1, newer);
    assert!(!outputs_take_replies(&view.graphs, 0, &progress));
    assert!(outputs_take_replies(&view.graphs, 0, &running));
    assert!(outputs_take_replies(&[], 0, &progress));
    assert_eq!(view.waiting_count(), 0);
    assert_eq!(view.outputs_needing_resume(), 1);
}

#[test]
fn only_a_parked_standalone_owner_discards_the_worktree_it_keeps() {
    // Arrange
    let parked = parked_owner_view(false);
    let mut unkept = parked.clone();
    unkept.kept_worktree = None;
    let mut other = parked.clone();
    other.kept_worktree.as_mut().expect("kept").id.worktree_id = "other".into();
    let mut running = parked.clone();
    running.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Running;
    let mut child = parked.clone();
    child.graphs[0].nodes[0].parent_id = Some("second".into());
    let mut shared = parked.clone();
    shared.selected_node = 1;
    let mut editing = parked.clone();
    editing.editor = Some(GraphEditor {
        input: InputState::default(),
        kind: GraphEditKind::DiscardWorktree,
        needs_reconciliation: true,
    });

    // Act
    let discards =
        [&parked, &unkept, &other, &running, &child, &shared].map(GraphView::can_discard_worktree);
    let owners = [&parked, &child, &shared].map(|view| view.action_target().owns_worktree());
    let reconciles = [
        editing.can_reconcile_editor(&parked),
        editing.can_reconcile_editor(&unkept),
    ];

    // Assert
    assert_eq!(discards, [true, false, false, false, false, false]);
    assert_eq!(owners, [true, false, false]);
    assert_eq!(reconciles, [true, false]);
}

#[test]
fn an_ended_session_discards_what_its_owners_keep_whatever_they_were_doing() {
    // Arrange: `first` waits for answers in a session that has ended.
    let mut ended = parked_owner_view(false);
    ended.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::AwaitingAnswers;
    let running = ended.clone();
    ended.kept_worktree.as_mut().expect("kept").session_ended = true;
    let mut child = ended.clone();
    child.graphs[0].nodes[0].parent_id = Some("second".into());

    // Act
    let discards = [&ended, &running, &child].map(GraphView::can_discard_worktree);

    // Assert
    assert_eq!(discards, [true, false, false]);
}

#[test]
fn freeing_space_targets_the_largest_wait_and_stays_open_while_a_worktree_is_kept() {
    // Arrange
    let mut waiting = parked_owner_view(false);
    waiting.task_worktrees.worktrees = vec![(
        waiting.kept_worktree.as_ref().expect("kept").id.clone(),
        None,
    )];
    for (node, needed) in waiting
        .progress
        .as_mut()
        .expect("progress")
        .nodes
        .iter_mut()
        .zip([5, 9])
    {
        node.blocked
            .push(ag_session::GraphBlockedReason::DiskSpace {
                free: 1,
                needed,
                unmeasured: 0,
            });
    }
    waiting.progress.as_mut().expect("progress").nodes[0]
        .blocked
        .push(ag_session::GraphBlockedReason::EnvironmentBusy);
    let mut editing = waiting.clone();
    editing.editor = Some(GraphEditor {
        input: InputState::default(),
        kind: GraphEditKind::ReclaimSpace,
        needs_reconciliation: true,
    });
    let mut gone = waiting.clone();
    gone.task_worktrees.worktrees.clear();

    // Act
    let needed = [waiting.disk_needed(), graph_view().disk_needed()];
    let reconciles = [
        editing.can_reconcile_editor(&waiting),
        editing.can_reconcile_editor(&gone),
    ];

    // Assert
    assert_eq!(needed, [Some(9), None]);
    assert_eq!(reconciles, [true, false]);
}
