//! Automatic commits of graph nodes keep their steps off the session chat.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ag_git::{GitError, MockCommitHookRunner, MockGitClient, PRE_COMMIT_HOOK_LABEL};
use ag_session::test_support as model_fixture;
use ag_worker::MockRunClient;
use tokio::sync::mpsc;

use super::super::{AutoCommitBase, AutoCommitOutcome, SessionTaskService};
use super::support::{insert_review_session, one_shot_submission};
use crate::app::AppEvent;
use crate::app::assist::AssistContext;
use crate::app::node_commit::{NodeCommitRegistry, NodeCommitSteps};
use crate::app::service::HarnessModels;
use crate::db::AppRepositories;
use crate::domain::agent::AgentKind;
use crate::domain::node_commit::NodeCommitStep;
use crate::domain::session_message::SessionTranscript;

/// Hook output whose first line the node's outcome quotes.
const HOOK_OUTPUT: &str = "ruff....Failed\n- hook id: ruff\nE501 line too long";

/// What one node commit left behind for the assertions.
struct NodeCommitRun {
    chat: Arc<Mutex<SessionTranscript>>,
    events: Vec<AppEvent>,
    node_transcript: Arc<Mutex<SessionTranscript>>,
    outcome: AutoCommitOutcome,
    registry: NodeCommitRegistry,
}

impl NodeCommitRun {
    /// The workflow notices the commit wrote to the session chat.
    fn written_notices(&self) -> Vec<String> {
        self.chat
            .lock()
            .expect("chat lock")
            .messages()
            .iter()
            .map(|message| message.content.clone())
            .collect()
    }

    /// How many messages the commit wrote to the node's own transcript.
    fn node_messages(&self) -> usize {
        self.node_transcript
            .lock()
            .expect("transcript lock")
            .messages()
            .len()
    }

    /// The transient notices the commit showed in the chat.
    fn transient_notices(&self) -> Vec<String> {
        self.events
            .iter()
            .filter_map(|event| match event {
                AppEvent::SessionWorkflowNoticeUpdated { notice, .. } => Some(notice.clone()),
                _ => None,
            })
            .collect()
    }

    /// Whether the commit touched the session's status line.
    fn touched_status_line(&self) -> bool {
        self.events
            .iter()
            .any(|event| matches!(event, AppEvent::SessionProgressUpdated { .. }))
    }
}

/// Runs the automatic commit of node `build` of graph `graph-id` on the
/// session branch.
async fn commit_node(
    git_client: MockGitClient,
    run_client: MockRunClient,
    registry: &NodeCommitRegistry,
) -> NodeCommitRun {
    let database = AppRepositories::in_memory().await.expect("db should open");
    insert_review_session(&database, model_fixture::CODEX_MODEL.as_str()).await;
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
    // The node's commit runs on a transcript of its own, apart from the chat.
    let node_transcript = Arc::new(Mutex::new(SessionTranscript::ephemeral(Vec::new())));
    let chat = Arc::new(Mutex::new(SessionTranscript::default()));
    let node_commit = NodeCommitSteps::new(
        registry.clone(),
        ("session-id", "graph-id", "build"),
        (app_event_tx.clone(), Arc::default()),
        (database.clone(), Arc::clone(&chat)),
    );
    let context = AssistContext {
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        commit_hooks: Arc::new(MockCommitHookRunner::new()),
        harness_models: HarnessModels::default(),
        child_pid: Arc::new(Mutex::new(None)),
        db: database.clone(),
        folder: PathBuf::from("/tmp/project"),
        git_client: Arc::new(git_client),
        id: "session-id".to_string(),
        node_commit: Some(node_commit),
        run_client: Arc::new(run_client),
        session_agent: model_fixture::codex_selection(),
        session_update_versions: Arc::default(),
        transcript: Arc::clone(&node_transcript),
    };

    let outcome = SessionTaskService::handle_auto_commit(context, AutoCommitBase::Session).await;

    NodeCommitRun {
        chat,
        events: std::iter::from_fn(|| app_event_rx.try_recv().ok()).collect(),
        node_transcript,
        outcome,
        registry: registry.clone(),
    }
}

fn hook_failure() -> GitError {
    GitError::CommandFailed {
        command: PRE_COMMIT_HOOK_LABEL.to_string(),
        stderr: HOOK_OUTPUT.to_string(),
    }
}

#[tokio::test]
/// Verifies a node whose hook keeps failing leaves the chat one outcome line
/// naming the hook and its first error line, and nothing of the attempts.
async fn failing_hook_leaves_one_outcome_line_in_the_chat() {
    // Arrange
    let mut git_client = MockGitClient::new();
    git_client
        .expect_is_worktree_clean()
        .times(4)
        .returning(|_| Box::pin(async { Err(hook_failure()) }));
    let mut run_client = MockRunClient::new();
    run_client
        .expect_submit()
        .times(3)
        .returning(|_| Ok(one_shot_submission("Tried a fix", 0, 0)));
    let registry = NodeCommitRegistry::default();

    // Act
    let run = commit_node(git_client, run_client, &registry).await;

    // Assert
    let summary = match &run.outcome {
        AutoCommitOutcome::Failed { summary } => summary.clone(),
        _ => String::new(),
    };
    assert_eq!(summary, "the `pre-commit` hook failed: ruff....Failed");
    assert_eq!(
        run.written_notices(),
        vec![format!(
            "\n[Commit Error] Node `build` could not be committed: {summary}\n"
        )]
    );
    assert!(!run.touched_status_line());
    assert_eq!(run.transient_notices(), Vec::<String>::new());
    assert_eq!(run.node_messages(), 0);
    assert!(run.registry.of_graph("session-id", "graph-id").is_empty());
}

#[tokio::test]
/// Verifies the attempts of a node's commit show on the node while an
/// assistance run repairs them, and the transcript holds none of them.
async fn attempts_show_on_the_node_while_assistance_repairs_them() {
    // Arrange
    let calls = Arc::new(AtomicUsize::new(0));
    let mut git_client = MockGitClient::new();
    git_client.expect_is_worktree_clean().times(2).returning({
        let calls = Arc::clone(&calls);
        move |_| {
            let call = calls.fetch_add(1, Ordering::SeqCst);

            Box::pin(async move {
                if call == 0 {
                    Err(hook_failure())
                } else {
                    Ok(true)
                }
            })
        }
    });
    let registry = NodeCommitRegistry::default();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut run_client = MockRunClient::new();
    run_client.expect_submit().once().returning({
        let registry = registry.clone();
        let seen = Arc::clone(&seen);
        move |_| {
            seen.lock()
                .expect("seen lock")
                .push(registry.of_graph("session-id", "graph-id"));

            Ok(one_shot_submission("Reformatted the files", 0, 0))
        }
    });

    // Act
    let run = commit_node(git_client, run_client, &registry).await;

    // Assert
    let during_assistance = seen.lock().expect("seen lock")[0]["build"].clone();
    assert_eq!(
        during_assistance.step,
        NodeCommitStep::Resolving {
            attempt: 1,
            max_attempts: 10
        }
    );
    assert_eq!(during_assistance.attempts.len(), 1);
    assert!(
        during_assistance.attempts[0]
            .error
            .starts_with("git hook run pre-commit: ruff....Failed")
    );
    assert!(matches!(run.outcome, AutoCommitOutcome::NoChanges));
    assert_eq!(run.written_notices(), Vec::<String>::new());
    assert_eq!(run.node_messages(), 0);
    assert!(!run.touched_status_line());
    assert_eq!(
        run.transient_notices(),
        vec!["[Commit] No changes to commit for node `build`.".to_string()]
    );
    assert!(run.registry.of_graph("session-id", "graph-id").is_empty());
}

/// Git of a worktree whose commit succeeds, and whose repository declares
/// pre-commit validation without a hook when `hook_missing`.
fn git_that_commits(hook_missing: bool) -> MockGitClient {
    let mut git_client = MockGitClient::new();
    git_client
        .expect_check_pre_commit_hook_ready()
        .once()
        .returning(move |_| {
            Box::pin(async move {
                if hook_missing {
                    Err(GitError::PreCommitHookMissing {
                        config_file: ".pre-commit-config.yaml".to_string(),
                    })
                } else {
                    Ok(())
                }
            })
        });
    git_client
        .expect_is_worktree_clean()
        .once()
        .returning(|_| Box::pin(async { Ok(false) }));
    git_client
        .expect_diff()
        .once()
        .returning(|_, _| Box::pin(async { Ok("diff --git a/a.rs b/a.rs".to_string()) }));
    git_client
        .expect_has_commits_since()
        .once()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    git_client
        .expect_head_commit_message()
        .once()
        .returning(|_| Box::pin(async { Ok(Some("Refine the build".to_string())) }));
    git_client
        .expect_commit_all_preserving_single_commit()
        .once()
        .returning(|_, _, _, _, _| Box::pin(async { Ok(()) }));
    git_client
        .expect_head_short_hash()
        .once()
        .returning(|_| Box::pin(async { Ok("abc1234".to_string()) }));

    git_client
}

#[tokio::test]
/// Verifies a committed node says so in one line that names it.
async fn committed_node_is_named_in_the_outcome_line() {
    // Arrange
    let git_client = git_that_commits(false);
    let mut run_client = MockRunClient::new();
    run_client
        .expect_submit()
        .once()
        .returning(|_| Ok(one_shot_submission("Refine the build", 0, 0)));
    let registry = NodeCommitRegistry::default();

    // Act
    let run = commit_node(git_client, run_client, &registry).await;

    // Assert
    assert!(matches!(run.outcome, AutoCommitOutcome::Committed(_)));
    assert_eq!(
        run.transient_notices(),
        vec!["[Commit] committed node `build` with hash `abc1234`".to_string()]
    );
    assert_eq!(run.written_notices(), Vec::<String>::new());
    assert_eq!(run.node_messages(), 0);
    assert!(!run.touched_status_line());
    assert!(run.registry.of_graph("session-id", "graph-id").is_empty());
}

#[tokio::test]
/// Verifies the missing-hook warning of a node's commit is recorded once, in
/// the session chat that stores it, not in the node's own transcript.
async fn missing_hook_warning_goes_to_the_session_chat_once() {
    // Arrange
    let mut run_client = MockRunClient::new();
    run_client
        .expect_submit()
        .once()
        .returning(|_| Ok(one_shot_submission("Refine the build", 0, 0)));
    let registry = NodeCommitRegistry::default();

    // Act
    let run = commit_node(git_that_commits(true), run_client, &registry).await;

    // Assert
    let warnings = run
        .written_notices()
        .into_iter()
        .filter(|notice| notice.contains("[Commit Warning]"))
        .count();
    assert_eq!(warnings, 1);
    assert_eq!(run.node_messages(), 0);
}
