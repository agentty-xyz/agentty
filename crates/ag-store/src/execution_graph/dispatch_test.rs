//! Graph node admission and settlement tests covering gates, pinned inputs,
//! Env exclusion, and rollback.

use std::num::NonZeroU64;

use ag_session::{
    GraphCompletionGate, GraphContext, GraphDependency, GraphExecutionRef, GraphPostProcessing,
    GraphWorkspaceAccess,
};
use ag_worker::{GraphAdmission, GraphDispatch, GraphEnvLocation, GraphExecutionRecord, RunState};

use crate::execution_graph::support_test::{evidence, graph, reader, run, workspace};
use crate::{Database, GraphEvidence};

async fn database() -> Database {
    let database = crate::test_support::task_database_fixture().await;
    database
        .graphs()
        .save_graph(&graph(), None)
        .await
        .expect("graph");

    database
}

async fn claim(database: &Database, node: &str, id: &str) -> GraphAdmission {
    database
        .graph_dispatch()
        .claim("graph", NonZeroU64::MIN, node, id, &workspace())
        .await
        .expect("admission")
}

fn dispatched(admission: GraphAdmission) -> GraphDispatch {
    let dispatch = match admission {
        GraphAdmission::Claimed(dispatch) => Some(*dispatch),
        _ => None,
    };

    dispatch.expect("expected claim")
}

async fn finish(database: &Database, dispatch: &GraphDispatch, body: &str) {
    settle(database, dispatch).await;
    database
        .graph_dispatch()
        .finish(dispatch, body)
        .await
        .expect("response");
}

async fn settle(database: &Database, dispatch: &GraphDispatch) {
    match &dispatch.record.execution {
        GraphExecutionRef::UtilityRun { run_id } => {
            database
                .runs()
                .transition(run_id, RunState::Completed, None)
                .await
                .expect("complete");
        }
        GraphExecutionRef::TaskAttempt { operation_id, .. } => {
            database
                .operations()
                .mark_session_operation_running(operation_id)
                .await
                .expect("running");
            database
                .operations()
                .mark_session_operation_done(operation_id)
                .await
                .expect("done");
        }
    }
}

#[tokio::test]
async fn all_gates_are_checked_and_inputs_are_pinned_with_acceptance_separate() {
    // Arrange
    let database = database().await;
    assert_eq!(
        claim(&database, "second", "premature").await,
        GraphAdmission::Blocked
    );
    let first = dispatched(claim(&database, "first", "source").await);
    assert!(
        database
            .graph_dispatch()
            .finish(&first, r#"{"answer":"too soon"}"#)
            .await
            .is_err()
    );
    finish(&database, &first, r#"{"answer":"exact evidence"}"#).await;
    let result = database
        .graphs()
        .list_results("graph", "first", "response")
        .await
        .expect("results")
        .remove(0);

    // Act
    assert_eq!(
        claim(&database, "second", "unaccepted").await,
        GraphAdmission::Blocked
    );
    database
        .graphs()
        .accept_result(&result.result.reference, &evidence())
        .await
        .expect("accept");
    let second = dispatched(claim(&database, "second", "consumer").await);

    // Assert
    assert_eq!(second.inputs[0].body, r#"{"answer":"exact evidence"}"#);
    assert_eq!(second.record.inputs[0].result, result.result.reference);
    assert_eq!(
        claim(&database, "second", "duplicate").await,
        GraphAdmission::Existing(second.record.clone())
    );
    finish(&database, &second, r#"{"answer":"consumed"}"#).await;
    database
        .graph_dispatch()
        .finish(&second, r#"{"answer":"consumed"}"#)
        .await
        .expect("idempotent settlement");
    assert!(
        database
            .graph_dispatch()
            .finish(&second, r#"{"answer":"changed"}"#)
            .await
            .is_err()
    );
    let mut conflicting = second.clone();
    conflicting.record.node_id = "first".into();
    assert!(
        database
            .graph_dispatch()
            .finish(&conflicting, r#"{"answer":"changed"}"#)
            .await
            .is_err()
    );
    conflicting = second.clone();
    conflicting.node.objective = "not admitted".into();
    assert!(
        database
            .graph_dispatch()
            .finish(&conflicting, r#"{"answer":"changed"}"#)
            .await
            .is_err()
    );
    assert!(
        database
            .graphs()
            .list_results("graph", "second", "response")
            .await
            .expect("results")[0]
            .acceptance
            .is_none()
    );
}

#[tokio::test]
async fn execution_gate_requires_response_evidence_without_questions_even_without_outputs() {
    // Arrange
    for body in [
        r#"{"answer":"done"}"#,
        r#"{"answer":"Need input","questions":[{"text":"Which target?","options":[]}]}"#,
    ] {
        let database = crate::test_support::task_database_fixture().await;
        let mut graph = graph();
        graph.nodes[0].execution.context = GraphContext::TaskConversation {
            task_id: "task".into(),
        };
        graph.nodes[0].execution.response_profile =
            ag_protocol::ProtocolRequestProfile::SessionTurn;
        graph.nodes[0].outputs.clear();
        graph.nodes[1].inputs.clear();
        graph.nodes[1].dependencies = vec![GraphDependency {
            node_id: "first".into(),
            gate: GraphCompletionGate::ExecutionSucceeded,
        }];
        database
            .graphs()
            .save_graph(&graph, None)
            .await
            .expect("graph");
        let first = dispatched(claim(&database, "first", "source").await);
        settle(&database, &first).await;
        assert_eq!(
            claim(&database, "second", "no-response").await,
            GraphAdmission::Blocked
        );

        // Act
        database
            .graph_dispatch()
            .finish(&first, body)
            .await
            .expect("response");
        let admission = claim(&database, "second", "consumer").await;

        // Assert
        assert_eq!(
            matches!(admission, GraphAdmission::Claimed(_)),
            !body.contains("questions")
        );
    }
}

#[tokio::test]
async fn read_branches_share_env_but_writers_and_other_host_work_exclude_them() {
    // Arrange
    let database = crate::test_support::task_database_fixture().await;
    let mut graph = graph();
    graph.nodes = vec![reader("first"), reader("second"), reader("writer")];
    graph.nodes[2].execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    database
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("graph");
    run(&database, "host", Some("session"), RunState::Queued).await;
    assert_eq!(
        claim(&database, "first", "blocked").await,
        GraphAdmission::Blocked
    );
    database
        .runs()
        .transition("host", RunState::Completed, None)
        .await
        .expect("host settled");

    // Act
    let first = dispatched(claim(&database, "first", "source").await);
    let second = dispatched(claim(&database, "second", "peer").await);

    // Assert
    assert_eq!(
        claim(&database, "writer", "blocked").await,
        GraphAdmission::Blocked
    );
    finish(&database, &first, r#"{"answer":"done"}"#).await;
    finish(&database, &second, r#"{"answer":"done"}"#).await;
    let writer = dispatched(claim(&database, "writer", "writer-run").await);
    let mut other = graph.clone();
    other.id = "other".into();
    other.nodes = vec![reader("other")];
    database
        .graphs()
        .save_graph(&other, None)
        .await
        .expect("other graph");
    assert_eq!(
        database
            .graph_dispatch()
            .claim("other", graph.revision, "other", "blocked", &workspace())
            .await
            .expect("admission"),
        GraphAdmission::Blocked
    );
    database
        .graph_dispatch()
        .fail(&writer.record, "dispatch failed")
        .await
        .expect("failed");
    assert!(matches!(
        database
            .graph_dispatch()
            .claim("other", graph.revision, "other", "other-run", &workspace())
            .await
            .expect("admission"),
        GraphAdmission::Claimed(_)
    ));
    assert_eq!(
        claim(&database, "writer", "retry").await,
        GraphAdmission::Existing(writer.record)
    );
}

#[tokio::test]
async fn a_reader_claims_while_an_orchestrator_turn_runs_and_a_writer_waits() {
    // Arrange: an orchestrator turn runs in the session worktree.
    let database = crate::test_support::task_database_fixture().await;
    let mut graph = graph();
    graph.nodes = vec![reader("reader"), reader("writer")];
    graph.nodes[1].execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    database
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("graph");
    database
        .operations()
        .insert_session_operation(
            "orchestrating",
            "session",
            crate::ORCHESTRATOR_TURN_OPERATION_KIND,
        )
        .await
        .expect("orchestrator turn");

    // Act
    let reader_claim = claim(&database, "reader", "reader-run").await;
    database
        .graph_dispatch()
        .fail(&dispatched(reader_claim.clone()).record, "done reading")
        .await
        .expect("reader settled");
    let writer_claim = claim(&database, "writer", "writer-run").await;

    // Assert
    assert!(matches!(reader_claim, GraphAdmission::Claimed(_)));
    assert_eq!(writer_claim, GraphAdmission::Blocked);
}

#[tokio::test]
async fn background_readers_overlap_host_work_but_writers_exclude_them() {
    // Arrange
    let database = crate::test_support::task_database_fixture().await;
    let mut graph = graph();
    graph.nodes = vec![reader("background"), reader("writer")];
    graph.nodes[0].execution.workspace_access = GraphWorkspaceAccess::BackgroundRead;
    graph.nodes[1].execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    let mut writers = graph.clone();
    writers.id = "writers".into();
    writers.nodes = vec![graph.nodes[1].clone()];
    let mut late = graph.clone();
    late.id = "late".into();
    late.nodes = vec![graph.nodes[0].clone()];
    for graph in [&graph, &writers, &late] {
        database
            .graphs()
            .save_graph(graph, None)
            .await
            .expect("graph");
    }
    run(&database, "host", Some("session"), RunState::Running).await;
    let claim_in = |graph: &'static str, node: &'static str, id: &'static str| {
        let database = &database;
        async move {
            database
                .graph_dispatch()
                .claim(graph, NonZeroU64::MIN, node, id, &workspace())
                .await
                .expect("admission")
        }
    };

    // Act
    let background = dispatched(claim(&database, "background", "reader").await);

    // Assert
    assert_eq!(
        claim(&database, "writer", "blocked").await,
        GraphAdmission::Blocked
    );
    database
        .runs()
        .transition("host", RunState::Completed, None)
        .await
        .expect("host settled");
    assert_eq!(
        claim(&database, "writer", "still-blocked").await,
        GraphAdmission::Blocked
    );
    finish(&database, &background, r#"{"answer":"done"}"#).await;
    let writer = dispatched(claim_in("writers", "writer", "writer-run").await);
    assert_eq!(
        claim_in("late", "background", "blocked").await,
        GraphAdmission::Blocked
    );
    database
        .graph_dispatch()
        .fail(&writer.record, "dispatch failed")
        .await
        .expect("failed");
    assert!(matches!(
        claim_in("late", "background", "late-run").await,
        GraphAdmission::Claimed(_)
    ));
}

#[tokio::test]
async fn task_admission_is_atomic_and_failures_never_reopen_terminal_authorities() {
    // Arrange
    let database = crate::test_support::task_database_fixture().await;
    let mut graph = graph();
    graph.nodes.truncate(1);
    graph.nodes[0].execution.context = GraphContext::TaskConversation {
        task_id: "graph-task".into(),
    };
    graph.nodes[0].execution.response_profile = ag_protocol::ProtocolRequestProfile::SessionTurn;
    graph.nodes[0].execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    graph.nodes[0].execution.post_processing = GraphPostProcessing::SessionWorkflow;
    graph.nodes[0].definition.read_only = false;
    graph.nodes[0].outputs[0].schema = ag_protocol::ProtocolRequestProfile::SessionTurn;
    database
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("graph");

    // Act
    let first = dispatched(claim(&database, "first", "attempt").await);
    let task = database
        .tasks()
        .load_task("graph-task")
        .await
        .expect("task")
        .expect("exists");
    assert_eq!(task.attempts.len(), 1);
    finish(&database, &first, r#"{"answer":"done"}"#).await;
    database
        .graph_dispatch()
        .fail(&first.record, "late failure")
        .await
        .expect("ignore terminal failure");

    // Assert
    let task = database
        .tasks()
        .load_task("graph-task")
        .await
        .expect("task")
        .expect("exists");
    assert_eq!(
        task.attempts[0].status,
        ag_session::TaskAttemptStatus::Succeeded
    );
    assert!(task.completed_at.is_none());
    let bypass = ag_session::SubmitTaskRequest {
        attempt_id: "legacy-bypass".into(),
        message: "bypass graph".into(),
        objective: task.objective.clone(),
        task_id: task.id.clone(),
        visibility: ag_session::DurableMessageVisibility::Hidden,
    };
    assert!(
        database
            .tasks()
            .claim_attempt("session", &bypass, "chat")
            .await
            .is_err()
    );
    assert_eq!(
        claim(&database, "first", "retry").await,
        GraphAdmission::Existing(first.record)
    );
    let mut other = graph.clone();
    other.id = "other".into();
    database
        .graphs()
        .save_graph(&other, None)
        .await
        .expect("other");
    assert!(
        database
            .graph_dispatch()
            .claim("other", graph.revision, "first", "hijack", &workspace())
            .await
            .is_err()
    );
    assert_eq!(
        database
            .graphs()
            .list_executions("other", graph.revision)
            .await
            .expect("rollback"),
        Vec::<GraphExecutionRecord>::new()
    );
}

#[tokio::test]
async fn invalid_admission_and_settlement_roll_back_without_orphan_records() {
    // Arrange
    let database = database().await;
    let dispatch = database.graph_dispatch();

    // Act / Assert
    for (graph, revision, node, id, folder) in [
        ("missing", NonZeroU64::MIN, "first", "run", "workspace"),
        (
            "graph",
            NonZeroU64::MIN.saturating_add(1),
            "first",
            "run",
            "workspace",
        ),
        ("graph", NonZeroU64::MIN, "missing", "run", "workspace"),
        ("graph", NonZeroU64::MIN, "first", "", "workspace"),
        ("graph", NonZeroU64::MIN, "first", "run", ""),
    ] {
        assert!(
            dispatch
                .claim(
                    graph,
                    revision,
                    node,
                    id,
                    &GraphEnvLocation::Folder(folder.into())
                )
                .await
                .is_err()
        );
    }
    assert!(
        dispatch
            .graph("graph", NonZeroU64::MIN.saturating_add(1))
            .await
            .is_err()
    );
    database
        .runs()
        .close_session("session")
        .await
        .expect("close admission");
    assert!(
        dispatch
            .claim("graph", NonZeroU64::MIN, "first", "closed", &workspace())
            .await
            .is_err()
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_run")
        .fetch_one(database.pool())
        .await
        .expect("count");
    assert_eq!(count, 0);
    let missing = GraphExecutionRecord {
        execution: GraphExecutionRef::UtilityRun {
            run_id: "missing".into(),
        },
        graph_id: "graph".into(),
        graph_revision: NonZeroU64::MIN,
        inputs: Vec::new(),
        node_id: "first".into(),
    };
    assert!(dispatch.fail(&missing, "missing").await.is_err());
}

#[tokio::test]
async fn admission_rejects_a_corrupt_previous_execution_reference() {
    // Arrange
    let database = database().await;
    dispatched(claim(&database, "first", "original").await);
    sqlx::query("UPDATE execution_graph_execution SET reference = ?")
        .bind("{")
        .execute(database.pool())
        .await
        .expect("inject corrupt reference");

    // Act
    let admission = database
        .graph_dispatch()
        .claim("graph", NonZeroU64::MIN, "first", "repeat", &workspace())
        .await;

    // Assert
    assert!(
        admission
            .expect_err("corrupt execution reference")
            .to_string()
            .contains("EOF")
    );
}

#[tokio::test]
async fn validation_gate_needs_no_input_and_produced_or_failed_results_do_not_release_it() {
    // Arrange
    let database = crate::test_support::task_database_fixture().await;
    let mut graph = graph();
    graph.nodes[0].execution.context = GraphContext::TaskConversation {
        task_id: "task".into(),
    };
    graph.nodes[0].execution.response_profile = ag_protocol::ProtocolRequestProfile::SessionTurn;
    graph.nodes[0].outputs[0].schema = ag_protocol::ProtocolRequestProfile::SessionTurn;
    graph.nodes[1].inputs.clear();
    graph.nodes[1].dependencies[0].gate = GraphCompletionGate::ResultValidated {
        output_name: "response".into(),
    };
    database
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("graph");
    let first = dispatched(claim(&database, "first", "source").await);

    // Act
    finish(
        &database,
        &first,
        r#"{"answer":"Need input","questions":[{"text":"Which target?"}]}"#,
    )
    .await;

    // Assert
    assert_eq!(
        claim(&database, "second", "not-validated").await,
        GraphAdmission::Blocked
    );
    let results = database
        .graphs()
        .list_results("graph", "first", "response")
        .await
        .expect("results");
    assert!(
        database
            .graphs()
            .validate_result(
                &results[0].result.reference,
                &GraphEvidence {
                    actor: "host".into(),
                    reason: "cannot override questions".into()
                }
            )
            .await
            .is_err()
    );
    assert!(results[0].validation.is_none());
}

/// Two graphs of one session share its Env under the same durable rules as
/// nodes of one graph: their readers overlap, and their writers serialize.
#[tokio::test]
async fn graphs_of_one_session_overlap_readers_and_serialize_writers() {
    // Arrange
    let database = crate::test_support::task_database_fixture().await;
    let mut research = graph();
    research.nodes = vec![reader("survey"), reader("change")];
    research.nodes[1].execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    let mut build = research.clone();
    build.id = "other".into();
    for graph in [&research, &build] {
        database
            .graphs()
            .save_graph(graph, None)
            .await
            .expect("graph");
    }
    let claim_in = |graph_id: &'static str, node: &'static str, id: &'static str| {
        let database = &database;

        async move {
            database
                .graph_dispatch()
                .claim(graph_id, NonZeroU64::MIN, node, id, &workspace())
                .await
                .expect("admission")
        }
    };

    // Act
    let first_reader = dispatched(claim_in("graph", "survey", "first-reader").await);
    let second_reader = dispatched(claim_in("other", "survey", "second-reader").await);
    let writer_beside_readers = claim_in("graph", "change", "early-writer").await;
    finish(&database, &first_reader, r#"{"answer":"done"}"#).await;
    finish(&database, &second_reader, r#"{"answer":"done"}"#).await;
    let first_writer = dispatched(claim_in("graph", "change", "first-writer").await);
    let second_writer_waits = claim_in("other", "change", "waiting-writer").await;
    finish(&database, &first_writer, r#"{"answer":"done"}"#).await;
    let second_writer = claim_in("other", "change", "second-writer").await;

    // Assert
    assert_eq!(first_reader.record.graph_id, "graph");
    assert_eq!(second_reader.record.graph_id, "other");
    assert_eq!(writer_beside_readers, GraphAdmission::Blocked);
    assert_eq!(second_writer_waits, GraphAdmission::Blocked);
    assert!(matches!(second_writer, GraphAdmission::Claimed(_)));
}
