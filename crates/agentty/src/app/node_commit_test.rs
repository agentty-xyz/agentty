//! Node commit registry, step reporting, and failure summary tests.

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use super::{NodeCommitRegistry, NodeCommitSteps, commit_failure_summary};
use crate::app::AppEvent;
use crate::db::AppRepositories;
use crate::domain::node_commit::NodeCommitStep;
use crate::domain::session_message::SessionTranscript;

/// What the steps of node `node_id` of graph `graph-id` report into.
struct Reported {
    chat: Arc<Mutex<SessionTranscript>>,
    db: AppRepositories,
    events: mpsc::UnboundedReceiver<AppEvent>,
    steps: NodeCommitSteps,
}

async fn steps_of(registry: &NodeCommitRegistry, graph_id: &str, node_id: &str) -> Reported {
    let db = AppRepositories::in_memory().await.expect("db should open");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("project");
    db.sessions()
        .insert_session("session-id", "gpt-6.1-sol", "main", "Review", project_id)
        .await
        .expect("session");
    let (app_event_tx, events) = mpsc::unbounded_channel();
    let chat = Arc::new(Mutex::new(SessionTranscript::default()));
    let steps = NodeCommitSteps::new(
        registry.clone(),
        ("session-id", graph_id, node_id),
        (app_event_tx, Arc::default()),
        (db.clone(), Arc::clone(&chat)),
    );

    Reported {
        chat,
        db,
        events,
        steps,
    }
}

#[test]
fn a_hook_failure_names_the_hook_and_its_first_output_line() {
    // Arrange
    let error = "git hook run pre-commit: \n\nruff....Failed\n- hook id: ruff\nE501 line too long";

    // Act
    let summary = commit_failure_summary(error);

    // Assert
    assert_eq!(summary, "the `pre-commit` hook failed: ruff....Failed");
}

#[test]
fn a_hook_failure_is_found_inside_a_longer_error() {
    // Arrange
    let error = "Auto-commit assistance made no progress: repeated identical commit failure. Last \
                 error: git hook run pre-commit: clippy failed\nmore";

    // Act
    let summary = commit_failure_summary(error);

    // Assert
    assert_eq!(summary, "the `pre-commit` hook failed: clippy failed");
}

#[test]
fn another_failure_reports_its_first_line() {
    // Arrange
    let error = "\n  Auto-commit blocked by a Git index lock after retries.\nWait for it.";

    // Act
    let summary = commit_failure_summary(error);

    // Assert
    assert_eq!(
        summary,
        "Auto-commit blocked by a Git index lock after retries."
    );
}

#[test]
fn a_summary_is_redacted_like_any_node_excerpt() {
    // Arrange
    let error = "git hook run pre-commit: leaked token=abcdef0123456789abcdef0123456789\nrest";

    // Act
    let summary = commit_failure_summary(error);

    // Assert
    assert!(!summary.contains("abcdef0123456789abcdef0123456789"));
}

#[test]
fn the_first_line_is_found_after_cleaning_line_breaks_and_hidden_characters() {
    // Arrange
    let progress = "git hook run pre-commit: 10%\r50%\rDone\nlater";
    let hidden = "git hook run pre-commit: \u{200b}\nreal line\nmore";
    let silent = "git hook run pre-commit: ";

    // Act
    let (progress, hidden, silent) = (
        commit_failure_summary(progress),
        commit_failure_summary(hidden),
        commit_failure_summary(silent),
    );

    // Assert
    assert_eq!(progress, "the `pre-commit` hook failed: 10%");
    assert_eq!(hidden, "the `pre-commit` hook failed: real line");
    assert_eq!(silent, "the `pre-commit` hook failed: no output");
}

#[tokio::test]
async fn steps_walk_a_node_commit_through_its_attempts_and_announce_each() {
    // Arrange
    let registry = NodeCommitRegistry::default();
    let mut reported = steps_of(&registry, "graph-id", "build").await;
    let steps = &reported.steps;

    // Act
    steps.committing();
    let started = registry.of_graph("session-id", "graph-id");
    steps.attempt_failed((1, 3), "hook failed\nsecond line");
    let resolving = registry.of_graph("session-id", "graph-id");
    steps.committing();
    let retrying = registry.of_graph("session-id", "graph-id");
    drop(steps.settle_on_drop());
    let finished = registry.of_graph("session-id", "graph-id");

    // Assert
    assert_eq!(steps.node_id(), "build");
    assert_eq!(started["build"].step, NodeCommitStep::Committing);
    assert_eq!(started["build"].attempts.len(), 0);
    assert_eq!(
        resolving["build"].step,
        NodeCommitStep::Resolving {
            attempt: 1,
            max_attempts: 3
        }
    );
    assert_eq!(resolving["build"].attempts.len(), 1);
    assert_eq!(resolving["build"].attempts[0].error, "hook failed");
    assert_eq!(retrying["build"].step, NodeCommitStep::Committing);
    assert_eq!(retrying["build"].attempts.len(), 1);
    assert!(finished.is_empty());
    let mut announced = 0;
    while let Ok(event) = reported.events.try_recv() {
        assert!(matches!(event, AppEvent::SessionUpdated { .. }));
        announced += 1;
    }
    assert_eq!(announced, 4);
}

#[tokio::test]
async fn a_dropped_guard_ends_the_commit_in_the_registry() {
    // Arrange
    let registry = NodeCommitRegistry::default();
    let reported = steps_of(&registry, "graph-id", "build").await;
    reported.steps.committing();

    // Act
    let guard = reported.steps.settle_on_drop();
    let while_held = registry.of_graph("session-id", "graph-id").len();
    drop(guard);

    // Assert
    assert_eq!(while_held, 1);
    assert_eq!(registry.of_graph("session-id", "graph-id").len(), 0);
}

#[tokio::test]
async fn a_graph_reads_only_its_own_nodes_commits() {
    // Arrange
    let registry = NodeCommitRegistry::default();
    let first = steps_of(&registry, "graph-id", "build").await;
    let second = steps_of(&registry, "graph-id", "test").await;
    let other_graph = steps_of(&registry, "other-graph", "build").await;

    // Act
    first.steps.committing();
    second.steps.committing();
    other_graph.steps.committing();
    let nodes = registry.of_graph("session-id", "graph-id");
    let elsewhere = registry.of_graph("other-session", "graph-id");

    // Assert
    assert_eq!(
        nodes.keys().map(String::as_str).collect::<Vec<_>>(),
        ["build", "test"]
    );
    assert!(elsewhere.is_empty());
}

#[tokio::test]
async fn a_failure_is_one_line_in_the_session_chat_and_its_history() {
    // Arrange
    let registry = NodeCommitRegistry::default();
    let reported = steps_of(&registry, "graph-id", "build").await;
    let summary = "the `pre-commit` hook failed: ruff....Failed";

    // Act
    reported.steps.report_failure(summary).await;

    // Assert
    let expected = format!(
        "\n[Commit Error] {}\n",
        reported.steps.failure_message(summary)
    );
    let live = reported
        .chat
        .lock()
        .expect("chat lock")
        .messages()
        .iter()
        .map(|message| message.content.clone())
        .collect::<Vec<_>>();
    let stored = reported
        .db
        .sessions()
        .load_session_messages("session-id")
        .await
        .expect("messages")
        .into_iter()
        .map(|message| message.content)
        .collect::<Vec<_>>();
    assert_eq!(
        reported.steps.failure_message(summary),
        "Node `build` could not be committed: the `pre-commit` hook failed: ruff....Failed"
    );
    assert_eq!(live, std::slice::from_ref(&expected));
    assert_eq!(stored, [expected]);
}
