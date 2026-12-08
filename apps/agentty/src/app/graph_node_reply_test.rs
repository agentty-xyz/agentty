//! Chat reply routing unit tests for graph nodes awaiting answers.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use ag_protocol::{QuestionItem, TurnPrompt, TurnPromptAttachment};
use ag_session::{
    ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus, GraphContext, GraphExecutionRef,
    GraphNodeContinuation, GraphNodeStatus,
};
use ag_store::{DbError, GraphQuestionMessage, MockGraphRepository};
use tempfile::TempDir;

use crate::app::App;
use crate::app::execution_graph::tests::seed_session;
use crate::app::graph_reply::GraphReplyOutcome;
use crate::domain::session::SessionId;
use crate::presentation::execution_graph::tests::graph_view;
use crate::presentation::graph_chat::GraphReplyBinding;
use crate::test_support::new_test_app;

#[tokio::test]
async fn chat_reply_answers_the_awaiting_node_of_a_paused_graph() {
    // Arrange
    let (graph, progress) = awaiting_graph("graph", ExecutionGraphStatus::Blocked);
    let expected_execution = progress.nodes[0].executions[0].clone();
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(vec![graph.clone()]));
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    repository
        .expect_continue_node()
        .once()
        .withf(move |request| {
            request.graph_id == "graph"
                && request.node_id == "first"
                && request.execution == expected_execution
                && request.kind
                    == GraphNodeContinuation::Reply {
                        attachments: vec![screenshot()],
                        message: "Only small fixes [Image #1]".into(),
                    }
        })
        .returning(|_| Ok(true));
    let (mut app, _directory) = app_with(repository).await;
    let prompt = TurnPrompt {
        attachments: vec![screenshot()],
        ..TurnPrompt::from_text("Only small fixes [Image #1]".into())
    };

    // Act
    let outcome = app
        .submit_graph_reply(&SessionId::from("sess"), &prompt, GraphReplyBinding::Next)
        .await;

    // Assert
    assert_eq!(outcome, Some(GraphReplyOutcome::Accepted));
    assert_eq!(
        messages(&app).await,
        [
            (
                "user_prompt".to_string(),
                "Only small fixes [Image #1]".to_string()
            ),
            (
                "workflow_notice".to_string(),
                "Answer sent to `first`. The graph is paused; resume it from `w` to continue."
                    .to_string()
            ),
        ]
    );
}

#[tokio::test]
async fn remote_message_answers_the_awaiting_node_instead_of_starting_a_turn() {
    // Arrange
    let (graph, progress) = awaiting_graph("graph", ExecutionGraphStatus::Running);
    let expected_execution = progress.nodes[0].executions[0].clone();
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(vec![graph.clone()]));
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    repository
        .expect_continue_node()
        .once()
        .withf(move |request| {
            request.node_id == "first"
                && request.execution == expected_execution
                && request.kind
                    == GraphNodeContinuation::Reply {
                        attachments: Vec::new(),
                        message: "Docs only".into(),
                    }
        })
        .returning(|_| Ok(true));
    let (mut app, _directory) = app_with(repository).await;
    let remote = app.remote_session_service();

    // Act
    let result = app
        .drive_session_request(remote.send_message(&SessionId::from("sess"), "Docs only"))
        .await;

    // Assert
    assert_eq!(result, Ok(()));
    assert_eq!(
        messages(&app).await.first(),
        Some(&("user_prompt".to_string(), "Docs only".to_string()))
    );
}

#[tokio::test]
async fn chat_reply_answers_the_question_asked_first_when_several_nodes_wait() {
    // Arrange
    let view = graph_view();
    let graph = view.graphs[0].clone();
    let mut progress = view.progress.expect("progress");
    progress.status = ExecutionGraphStatus::Running;
    let mut second_execution = progress.nodes[0].executions[0].clone();
    if let GraphExecutionRef::TaskAttempt { attempt_id, .. } = &mut second_execution {
        *attempt_id = "attempt-second".into();
    }
    progress.nodes[1].executions = vec![second_execution.clone()];
    for node in &mut progress.nodes {
        node.status = GraphNodeStatus::AwaitingAnswers;
        node.questions = vec![QuestionItem::new("Which update?")];
    }
    let (older, older_progress) = awaiting_graph("older", ExecutionGraphStatus::Running);
    let mut older_execution = older_progress.nodes[0].executions[0].clone();
    if let GraphExecutionRef::TaskAttempt { attempt_id, .. } = &mut older_execution {
        *attempt_id = "attempt-older".into();
    }
    let mut older_progress = older_progress;
    older_progress.nodes[0].executions = vec![older_execution.clone()];
    let expected_execution = second_execution.clone();
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(vec![graph.clone(), older.clone()]));
    repository
        .expect_progress()
        .returning(move |graph_id| match graph_id {
            "older" => Ok(Some(older_progress.clone())),
            _ => Ok(Some(progress.clone())),
        });
    // `second` asked first, then `first`, then the older graph's node.
    repository
        .expect_task_question_message()
        .times(3)
        .returning(move |execution| {
            let created_at = if *execution == second_execution {
                3
            } else if *execution == older_execution {
                9
            } else {
                5
            };

            Ok(Some(GraphQuestionMessage { created_at, id: 1 }))
        });
    repository
        .expect_continue_node()
        .once()
        .withf(move |request| {
            request.graph_id == "graph"
                && request.node_id == "second"
                && request.execution == expected_execution
        })
        .returning(|_| Ok(true));
    let (mut app, _directory) = app_with(repository).await;

    // Act
    let outcome = app
        .submit_graph_reply(
            &SessionId::from("sess"),
            &TurnPrompt::from_text("Docs only".into()),
            GraphReplyBinding::Next,
        )
        .await;

    // Assert
    assert_eq!(outcome, Some(GraphReplyOutcome::Accepted));
    assert_eq!(
        messages(&app).await,
        [
            ("user_prompt".to_string(), "Docs only".to_string()),
            (
                "workflow_notice".to_string(),
                "Answer sent to `second`. The graph is paused; resume it from `w` to continue."
                    .to_string()
            ),
        ]
    );
}

#[tokio::test]
async fn chat_reply_without_loaded_session_handles_is_admitted_without_chat_echo() {
    // Arrange
    let (graph, progress) = awaiting_graph("graph", ExecutionGraphStatus::Running);
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(vec![graph.clone()]));
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    repository
        .expect_continue_node()
        .once()
        .withf(|request| request.graph_id == "graph" && request.node_id == "first")
        .returning(|_| Ok(true));
    let (mut app, _directory) = app_with(repository).await;
    let unloaded = SessionId::from("unloaded");
    assert!(app.sessions.session_handles_or_err(&unloaded).is_err());

    // Act
    let outcome = app
        .submit_graph_reply(
            &unloaded,
            &TurnPrompt::from_text("Docs only".into()),
            GraphReplyBinding::Next,
        )
        .await;

    // Assert
    assert_eq!(outcome, Some(GraphReplyOutcome::Accepted));
    assert_eq!(messages(&app).await, Vec::<(String, String)>::new());
}

#[tokio::test]
async fn sessions_without_an_answerable_node_keep_ordinary_routing() {
    // Arrange
    let (mut fresh, fresh_progress) = awaiting_graph("fresh", ExecutionGraphStatus::Blocked);
    fresh.nodes[0].execution.context = GraphContext::Fresh;
    let (missing, _) = awaiting_graph("missing", ExecutionGraphStatus::Blocked);
    let (cancelled, cancelled_progress) =
        awaiting_graph("cancelled", ExecutionGraphStatus::Cancelled);
    let (settled, mut settled_progress) = awaiting_graph("settled", ExecutionGraphStatus::Blocked);
    settled_progress.nodes[0].status = GraphNodeStatus::Succeeded;
    let graphs = vec![fresh, missing, cancelled, settled];
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(graphs.clone()));
    repository
        .expect_progress()
        .returning(move |graph_id| match graph_id {
            "fresh" => Ok(Some(fresh_progress.clone())),
            "cancelled" => Ok(Some(cancelled_progress.clone())),
            "settled" => Ok(Some(settled_progress.clone())),
            _ => Ok(None),
        });
    repository.expect_continue_node().never();
    let (mut app, _directory) = app_with(repository).await;

    // Act
    let outcome = app
        .submit_graph_reply(
            &SessionId::from("sess"),
            &TurnPrompt::from_text("An ordinary message".into()),
            GraphReplyBinding::Next,
        )
        .await;

    // Assert
    assert_eq!(outcome, None);
    assert_eq!(messages(&app).await, Vec::<(String, String)>::new());
}

#[tokio::test]
async fn failed_lookup_or_admission_keeps_the_draft_and_reports_why() {
    for fault in ["list", "progress", "question", "admission"] {
        // Arrange
        let (graph, progress) = awaiting_graph("graph", ExecutionGraphStatus::Running);
        let (other, _) = awaiting_graph("other", ExecutionGraphStatus::Running);
        let mut repository = MockGraphRepository::new();
        repository.expect_list_graphs().returning(move |_| {
            if fault == "list" {
                Err(unavailable())
            } else {
                Ok(vec![graph.clone(), other.clone()])
            }
        });
        repository.expect_progress().returning(move |_| {
            if fault == "progress" {
                Err(unavailable())
            } else {
                Ok(Some(progress.clone()))
            }
        });
        repository
            .expect_task_question_message()
            .returning(move |_| {
                if fault == "question" {
                    Err(unavailable())
                } else {
                    Ok(None)
                }
            });
        repository
            .expect_continue_node()
            .returning(|_| Err(unavailable()));
        let (mut app, _directory) = app_with(repository).await;

        // Act
        let outcome = app
            .submit_graph_reply(
                &SessionId::from("sess"),
                &TurnPrompt::from_text("Local only".into()),
                GraphReplyBinding::Next,
            )
            .await;

        // Assert
        assert!(
            matches!(outcome, Some(GraphReplyOutcome::Rejected(_))),
            "{fault}"
        );
        let messages = messages(&app).await;
        assert_eq!(messages.len(), 1, "{fault}: {messages:?}");
        let (kind, content) = &messages[0];
        assert_ne!(kind, "user_prompt", "{fault}: {messages:?}");
        let prefix = if fault == "admission" {
            "Graph answer:"
        } else {
            "Graph reply:"
        };
        assert!(
            content.contains(prefix) && content.contains("Read failed"),
            "{fault}: {messages:?}"
        );
    }
}

/// One-node graph whose node asked a question, with the given aggregate
/// status before driver overlays.
pub(in crate::app) fn awaiting_graph(
    id: &str,
    status: ExecutionGraphStatus,
) -> (ExecutionGraph, ExecutionGraphProgress) {
    let view = graph_view();
    let mut graph = view.graphs[0].clone();
    graph.id = id.into();
    graph.nodes.truncate(1);
    let mut progress = view.progress.expect("progress");
    progress.graph_id = id.into();
    progress.status = status;
    progress.nodes.truncate(1);
    progress.nodes[0].status = GraphNodeStatus::AwaitingAnswers;
    progress.nodes[0].questions = vec![QuestionItem::new("Which update?")];

    (graph, progress)
}

/// An app whose graph reads come from `repository`, with
/// [`with_graph_defaults`].
pub(in crate::app) async fn app_with(repository: MockGraphRepository) -> (App, TempDir) {
    let (mut app, directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    app.services
        .set_graph_repository(Arc::new(with_graph_defaults(repository)));

    (app, directory)
}

/// `repository` that also answers the reads every graph lookup makes, after
/// the expectations a test set: every graph is unlabeled, and no node
/// question has a chat message.
pub(crate) fn with_graph_defaults(mut repository: MockGraphRepository) -> MockGraphRepository {
    repository
        .expect_graph_labels()
        .returning(|_| Ok(BTreeMap::new()));
    repository
        .expect_task_question_message()
        .returning(|_| Ok(None));

    repository
}

pub(crate) fn screenshot() -> TurnPromptAttachment {
    TurnPromptAttachment {
        local_image_path: PathBuf::from("screenshot.png"),
        placeholder: "[Image #1]".into(),
    }
}

fn unavailable() -> DbError {
    DbError::InvalidData {
        entity: "graph",
        reason: "Read failed".into(),
    }
}

pub(in crate::app) async fn messages(app: &App) -> Vec<(String, String)> {
    app.services
        .db()
        .sessions()
        .load_session_messages("sess")
        .await
        .expect("messages")
        .into_iter()
        .map(|message| (message.kind, message.content))
        .collect()
}
