//! Turn-result persistence and unfinished-operation recovery tests for the
//! session worker.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ag_contracts::test_support::token_usage;
use ag_contracts::{AgentRequestKind, MockAgentChannel, TurnResult, TurnUsage, UsageCheckpoint};
use ag_forge as forge;
use ag_git::{DiffStats, MockGitClient};
use ag_protocol::AgentResponse;
use ag_session::test_support as model_fixture;
use ag_worker::SessionRunClient;
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::super::super::turn::run_channel_turn;
use super::super::{
    ScheduledSessionCommand, SessionWorkerContext, SessionWorkerService, TurnMetadata,
};
use super::support::{
    apply_worker_turn_result, auto_commit_run_client, default_turn_metadata, empty_transcript,
    insert_in_progress_test_session, mock_git_client_detecting_main_repo, queue_test_context,
    resume_command, transcript_text,
};
use crate::app::AppEvent;
use crate::app::cargo_cache::CargoCacheWarmer;
use crate::app::graph_activity::GraphActivityRegistry;
use crate::app::service::HarnessModels;
use crate::app::service::test_support::accepting_session_commands;
use crate::app::session::SessionError;
use crate::domain::agent::{AgentKind, AgentModel, AgentSelection};
use crate::domain::session::{SessionId, Status};
use crate::domain::session_message::SessionMessageKind;
use crate::infra::db::AppRepositories;
use crate::infra::fs;
use crate::test_support::session_usage_by_purpose;

#[tokio::test]
/// Verifies failed turn-metadata persistence forces a refresh and skips
/// reducer projection emission.
async fn test_apply_turn_result_refreshes_when_turn_metadata_persistence_fails() {
    // Arrange
    let base_dir = tempdir().expect("failed to create temp dir");
    let db = AppRepositories::in_memory().await.expect("db should open");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to upsert project");
    db.sessions()
        .insert_session(
            "sess1",
            "gemini-3.8-flash",
            "main",
            "InProgress",
            project_id,
        )
        .await
        .expect("failed to insert session");
    db.sessions()
        .delete_session("sess1")
        .await
        .expect("failed to delete session");
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
    let context = SessionWorkerContext {
        sync_mcp: super::super::SessionSyncMcp::default(),
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        graph_activity: GraphActivityRegistry::default(),
        orchestration: crate::app::orchestrator_brief::TurnOrchestration::unorchestrated(),
        delegation: ag_contracts::Delegation::Off,
        harness_models: HarnessModels::default(),
        branch_operation_lock: Arc::new(tokio::sync::Mutex::new(())),
        cancel_token: Arc::new(Mutex::new(CancellationToken::new())),
        cargo_cache: CargoCacheWarmer::default(),
        session_commands: accepting_session_commands(),
        session_run: SessionRunClient::from_channel(
            "sess1".to_string(),
            Arc::new(MockAgentChannel::new()),
        ),
        child_pid: Arc::new(Mutex::new(None)),
        clock: Arc::new(crate::infra::clock::RealClock),
        db: db.clone(),
        agentty_root: base_dir.path().to_path_buf(),
        folder: base_dir.path().to_path_buf(),
        fs_client: Arc::new(fs::MockFsClient::new()),
        git_client: Arc::new(MockGitClient::new()),
        transcript: empty_transcript(),
        queued_messages: Arc::new(Mutex::new(VecDeque::new())),
        queued_message_save_lock: Arc::default(),
        review_request_client: Arc::new(forge::MockReviewRequestClient::new()),

        session_update_versions: Arc::default(),
        session_id: "sess1".into(),
        session_agent: AgentSelection::new(
            crate::domain::agent::AgentKind::Antigravity,
            AgentModel::Gemini38Flash,
        ),
        status: Arc::new(Mutex::new(Status::InProgress)),
    };
    let turn_result = Ok(TurnResult {
        assistant_message: AgentResponse {
            graph_directives: Vec::new(),
            notes: Vec::new(),
            answer: "Implemented the change.".to_string(),
            questions: Vec::new(),
            review_comment_outcomes: Vec::new(),
        },
        context_reset: false,
        harness_report: None,
        provider_conversation_id: None,
        usage: token_usage(AgentModel::Gemini38Flash.as_str(), 2, 3),
    });

    // Act
    let turn_metadata = default_turn_metadata();
    let error = apply_worker_turn_result(&context, turn_metadata, turn_result)
        .await
        .expect_err("turn result should fail when metadata persistence fails");
    let events = std::iter::from_fn(|| app_event_rx.try_recv().ok()).collect::<Vec<_>>();
    let output = transcript_text(&context.transcript);

    // Assert
    assert!(
        error
            .to_string()
            .contains("no rows returned by a query that expected to return at least one row")
    );
    assert!(output.contains("Implemented the change."));
    assert!(output.contains("[Turn Metadata Error] Failed to persist completed turn metadata:"));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, AppEvent::RefreshSessions))
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AppEvent::AgentResponseReceived { .. }))
    );
}

#[tokio::test]
/// Verifies turn persistence appends only the protocol answer to assistant
/// transcript messages.
async fn test_apply_turn_result_persists_only_assistant_answer() {
    // Arrange
    let base_dir = tempdir().expect("failed to create temp dir");
    let db = AppRepositories::in_memory().await.expect("db should open");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to upsert project");
    db.sessions()
        .insert_session(
            "sess1",
            "gemini-3.8-flash",
            "main",
            "InProgress",
            project_id,
        )
        .await
        .expect("failed to insert session");

    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_is_worktree_clean()
        .times(1)
        .returning(|_| Box::pin(async { Ok(true) }));
    let transcript = Arc::new(Mutex::new(crate::test_support::assistant_transcript(
        "Hey! How can I help you today?",
    )));
    let context = SessionWorkerContext {
        sync_mcp: super::super::SessionSyncMcp::default(),
        app_event_tx: mpsc::unbounded_channel().0,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        graph_activity: GraphActivityRegistry::default(),
        orchestration: crate::app::orchestrator_brief::TurnOrchestration::unorchestrated(),
        delegation: ag_contracts::Delegation::Off,
        harness_models: HarnessModels::default(),
        branch_operation_lock: Arc::new(tokio::sync::Mutex::new(())),
        cancel_token: Arc::new(Mutex::new(CancellationToken::new())),
        cargo_cache: CargoCacheWarmer::default(),
        session_commands: accepting_session_commands(),
        session_run: SessionRunClient::from_channel(
            "sess1".to_string(),
            Arc::new(MockAgentChannel::new()),
        ),
        child_pid: Arc::new(Mutex::new(None)),
        clock: Arc::new(crate::infra::clock::RealClock),
        db: db.clone(),
        agentty_root: base_dir.path().to_path_buf(),
        folder: base_dir.path().to_path_buf(),
        fs_client: Arc::new(fs::MockFsClient::new()),
        git_client: Arc::new(mock_git_client),
        transcript: Arc::clone(&transcript),
        queued_messages: Arc::new(Mutex::new(VecDeque::new())),
        queued_message_save_lock: Arc::default(),
        review_request_client: Arc::new(forge::MockReviewRequestClient::new()),
        session_update_versions: Arc::default(),
        session_id: "sess1".into(),
        session_agent: AgentSelection::new(
            crate::domain::agent::AgentKind::Antigravity,
            AgentModel::Gemini38Flash,
        ),
        status: Arc::new(Mutex::new(Status::InProgress)),
    };
    let turn_result = Ok(TurnResult {
        assistant_message: AgentResponse {
            graph_directives: Vec::new(),
            notes: Vec::new(),
            answer: "Hey! How can I help you today?".to_string(),
            questions: Vec::new(),
            review_comment_outcomes: Vec::new(),
        },
        context_reset: false,
        harness_report: None,
        provider_conversation_id: None,
        usage: TurnUsage::default(),
    });

    // Act
    let turn_metadata = default_turn_metadata();
    let status = apply_worker_turn_result(&context, turn_metadata, turn_result)
        .await
        .expect("turn result should succeed");
    let output = transcript_text(&transcript);

    // Assert
    assert_eq!(status, Status::Review);
    assert!(
        output.starts_with("Hey! How can I help you today?\n\nHey! How can I help you today?\n\n")
    );
    assert!(!output.contains("[Commit] No changes to commit."));
    assert!(!output.contains("## Change Summary"));
}

#[tokio::test]
/// Only a read-only orchestrator turn's completion tells the reducer that
/// the focused review of the unchanged diff stays valid.
async fn only_a_read_only_turn_completes_keeping_the_focused_review() {
    // Arrange
    let (context, _database, _queue, _directory) =
        queue_test_context(MockAgentChannel::new(), VecDeque::new(), Status::InProgress).await;
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
    let context = SessionWorkerContext {
        app_event_tx,
        ..context
    };
    let mut keeps_review = Vec::new();

    // Act
    for reads_only in [false, true] {
        let turn_metadata = TurnMetadata {
            reads_only,
            ..default_turn_metadata()
        };
        apply_worker_turn_result(
            &context,
            turn_metadata,
            Ok(TurnResult {
                assistant_message: AgentResponse::plain("Checked the graph."),
                context_reset: false,
                harness_report: None,
                provider_conversation_id: None,
                usage: TurnUsage::default(),
            }),
        )
        .await
        .expect("turn result should succeed");
        while let Ok(event) = app_event_rx.try_recv() {
            if let AppEvent::AgentResponseReceived {
                turn_applied_state, ..
            } = event
            {
                keeps_review.push(turn_applied_state.keeps_review);
            }
        }
    }

    // Assert
    assert_eq!(keeps_review, [false, true]);
}

#[tokio::test]
/// Stores a native harness turn's report and usage with the completed turn
/// so its per-request telemetry can be analyzed later.
async fn test_apply_turn_result_persists_harness_turn_report_and_usage() {
    // Arrange
    let base_dir = tempdir().expect("failed to create temp dir");
    let (db, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    insert_in_progress_test_session(&db).await;
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_is_worktree_clean()
        .times(1)
        .returning(|_| Box::pin(async { Ok(true) }));
    let session_agent = AgentSelection::new(AgentKind::Harness, AgentModel::MuseSpark13);
    let context = SessionWorkerContext {
        sync_mcp: super::super::SessionSyncMcp::default(),
        app_event_tx: mpsc::unbounded_channel().0,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        graph_activity: GraphActivityRegistry::default(),
        orchestration: crate::app::orchestrator_brief::TurnOrchestration::unorchestrated(),
        delegation: ag_contracts::Delegation::Off,
        harness_models: HarnessModels::default(),
        branch_operation_lock: Arc::new(tokio::sync::Mutex::new(())),
        cancel_token: Arc::new(Mutex::new(CancellationToken::new())),
        cargo_cache: CargoCacheWarmer::default(),
        session_commands: accepting_session_commands(),
        session_run: SessionRunClient::from_channel(
            "sess1".to_string(),
            Arc::new(MockAgentChannel::new()),
        ),
        child_pid: Arc::new(Mutex::new(None)),
        clock: Arc::new(crate::infra::clock::RealClock),
        db: db.clone(),
        agentty_root: base_dir.path().to_path_buf(),
        folder: base_dir.path().to_path_buf(),
        fs_client: Arc::new(fs::MockFsClient::new()),
        git_client: Arc::new(mock_git_client),
        transcript: empty_transcript(),
        queued_messages: Arc::new(Mutex::new(VecDeque::new())),
        queued_message_save_lock: Arc::default(),
        review_request_client: Arc::new(forge::MockReviewRequestClient::new()),
        session_update_versions: Arc::default(),
        session_id: "sess1".into(),
        session_agent,
        status: Arc::new(Mutex::new(Status::InProgress)),
    };
    let report = r#"{"model_requests":[]}"#;
    let turn_result = Ok(TurnResult {
        assistant_message: AgentResponse {
            graph_directives: Vec::new(),
            notes: Vec::new(),
            answer: "Done.".to_string(),
            questions: Vec::new(),
            review_comment_outcomes: Vec::new(),
        },
        context_reset: false,
        harness_report: Some(report.to_string()),
        provider_conversation_id: None,
        usage: TurnUsage {
            checkpoint: Some(UsageCheckpoint::new("/worktree", "cumulative-totals")),
            ..token_usage(AgentModel::MuseSpark13.as_str(), 30, 7)
        },
    });
    let turn_metadata = TurnMetadata {
        session_agent,
        ..default_turn_metadata()
    };

    // Act
    apply_worker_turn_result(&context, turn_metadata, turn_result)
        .await
        .expect("turn result should succeed");
    let stored: Vec<(String, String)> =
        sqlx::query_as("SELECT model, report FROM harness_turn_report WHERE session_id = 'sess1'")
            .fetch_all(&pool)
            .await
            .expect("reports should load");
    let usage = session_usage_by_purpose(&pool, "sess1").await;
    let usage_checkpoint = db
        .sessions()
        .get_session_usage_checkpoint("sess1")
        .await
        .expect("checkpoint should load");

    // Assert
    assert_eq!(usage_checkpoint.as_deref(), Some("cumulative-totals"));
    assert_eq!(
        stored,
        [(
            AgentModel::MuseSpark13.as_str().to_string(),
            report.to_string()
        )]
    );
    assert_eq!(
        usage,
        [(
            AgentModel::MuseSpark13.as_str().to_string(),
            "turn".to_string(),
            30,
            7
        )]
    );
}

#[tokio::test]
/// A Harness turn answered from its record returns no report: its answer
/// joins the transcript only when the earlier execution did not add it, and
/// no report is stored a second time. An equal answer to an earlier prompt,
/// and the reportless answer of any other backend, never count as added.
async fn test_apply_turn_result_adds_a_recorded_harness_answer_only_once() {
    let harness = AgentSelection::new(AgentKind::Harness, AgentModel::MuseSpark13);
    let other_backend = AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash);
    for (session_agent, later_prompt, answer, expected_answers) in [
        (harness, None, "Done.", 1),
        (harness, None, "Done again.", 2),
        (harness, Some(SessionMessageKind::UserPrompt), "Done.", 2),
        (harness, Some(SessionMessageKind::AgentPrompt), "Done.", 2),
        (other_backend, None, "Done.", 2),
    ] {
        // Arrange
        let base_dir = tempdir().expect("failed to create temp dir");
        let (db, pool) = AppRepositories::in_memory_with_pool()
            .await
            .expect("db should open");
        insert_in_progress_test_session(&db).await;
        let mut mock_git_client = MockGitClient::new();
        mock_git_client
            .expect_is_worktree_clean()
            .times(1)
            .returning(|_| Box::pin(async { Ok(true) }));
        let transcript = empty_transcript();
        transcript
            .lock()
            .expect("transcript")
            .append_message(SessionMessageKind::AssistantAnswer, "Done.");
        if let Some(kind) = later_prompt {
            transcript
                .lock()
                .expect("transcript")
                .append_message(kind, "Next task");
        }
        let context = SessionWorkerContext {
            sync_mcp: super::super::SessionSyncMcp::default(),
            app_event_tx: mpsc::unbounded_channel().0,
            available_agent_kinds: Arc::from(AgentKind::ALL),
            graph_activity: GraphActivityRegistry::default(),
            orchestration: crate::app::orchestrator_brief::TurnOrchestration::unorchestrated(),
            delegation: ag_contracts::Delegation::Off,
            harness_models: HarnessModels::default(),
            branch_operation_lock: Arc::new(tokio::sync::Mutex::new(())),
            cancel_token: Arc::new(Mutex::new(CancellationToken::new())),
            cargo_cache: CargoCacheWarmer::default(),
            session_commands: accepting_session_commands(),
            session_run: SessionRunClient::from_channel(
                "sess1".to_string(),
                Arc::new(MockAgentChannel::new()),
            ),
            child_pid: Arc::new(Mutex::new(None)),
            clock: Arc::new(crate::infra::clock::RealClock),
            db: db.clone(),
            agentty_root: base_dir.path().to_path_buf(),
            folder: base_dir.path().to_path_buf(),
            fs_client: Arc::new(fs::MockFsClient::new()),
            git_client: Arc::new(mock_git_client),
            transcript: Arc::clone(&transcript),
            queued_messages: Arc::new(Mutex::new(VecDeque::new())),
            queued_message_save_lock: Arc::default(),
            review_request_client: Arc::new(forge::MockReviewRequestClient::new()),
            session_update_versions: Arc::default(),
            session_id: "sess1".into(),
            session_agent,
            status: Arc::new(Mutex::new(Status::InProgress)),
        };
        let turn_result = Ok(TurnResult {
            assistant_message: AgentResponse {
                graph_directives: Vec::new(),
                notes: Vec::new(),
                answer: answer.to_string(),
                questions: Vec::new(),
                review_comment_outcomes: Vec::new(),
            },
            context_reset: false,
            harness_report: None,
            provider_conversation_id: None,
            usage: TurnUsage::default(),
        });
        let turn_metadata = TurnMetadata {
            session_agent,
            ..default_turn_metadata()
        };

        // Act
        apply_worker_turn_result(&context, turn_metadata, turn_result)
            .await
            .expect("turn result should succeed");
        let reports: Vec<(String,)> =
            sqlx::query_as("SELECT report FROM harness_turn_report WHERE session_id = 'sess1'")
                .fetch_all(&pool)
                .await
                .expect("reports should load");

        // Assert
        let answers = transcript
            .lock()
            .expect("transcript")
            .messages()
            .iter()
            .filter(|message| message.kind == SessionMessageKind::AssistantAnswer)
            .count();
        assert_eq!(answers, expected_answers, "{answer}");
        assert_eq!(reports, []);
    }
}

#[tokio::test]
/// Persists the current app-server instruction bootstrap marker after a
/// successful turn so later follow-ups can reuse the compact reminder.
async fn test_apply_turn_result_persists_instruction_conversation_id_for_app_server_turns() {
    // Arrange
    let base_dir = tempdir().expect("failed to create temp dir");
    let db = AppRepositories::in_memory().await.expect("db should open");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to upsert project");
    db.sessions()
        .insert_session(
            "sess1",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "InProgress",
            project_id,
        )
        .await
        .expect("failed to insert session");

    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_is_worktree_clean()
        .times(1)
        .returning(|_| Box::pin(async { Ok(true) }));
    let context = SessionWorkerContext {
        sync_mcp: super::super::SessionSyncMcp::default(),
        app_event_tx: mpsc::unbounded_channel().0,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        graph_activity: GraphActivityRegistry::default(),
        orchestration: crate::app::orchestrator_brief::TurnOrchestration::unorchestrated(),
        delegation: ag_contracts::Delegation::Off,
        harness_models: HarnessModels::default(),
        branch_operation_lock: Arc::new(tokio::sync::Mutex::new(())),
        cancel_token: Arc::new(Mutex::new(CancellationToken::new())),
        cargo_cache: CargoCacheWarmer::default(),
        session_commands: accepting_session_commands(),
        session_run: SessionRunClient::from_channel(
            "sess1".to_string(),
            Arc::new(MockAgentChannel::new()),
        ),
        child_pid: Arc::new(Mutex::new(None)),
        clock: Arc::new(crate::infra::clock::RealClock),
        db: db.clone(),
        agentty_root: base_dir.path().to_path_buf(),
        folder: base_dir.path().to_path_buf(),
        fs_client: Arc::new(fs::MockFsClient::new()),
        git_client: Arc::new(mock_git_client),
        transcript: empty_transcript(),
        queued_messages: Arc::new(Mutex::new(VecDeque::new())),
        queued_message_save_lock: Arc::default(),
        review_request_client: Arc::new(forge::MockReviewRequestClient::new()),

        session_update_versions: Arc::default(),
        session_id: "sess1".into(),
        session_agent: AgentSelection::new(
            crate::domain::agent::AgentKind::Antigravity,
            AgentModel::Gemini38Flash,
        ),
        status: Arc::new(Mutex::new(Status::InProgress)),
    };
    let turn_result = Ok(TurnResult {
        assistant_message: AgentResponse {
            graph_directives: Vec::new(),
            notes: Vec::new(),
            answer: "Implemented the change.".to_string(),
            questions: Vec::new(),
            review_comment_outcomes: Vec::new(),
        },
        context_reset: true,
        harness_report: None,
        provider_conversation_id: Some("thread-123".to_string()),
        usage: TurnUsage::default(),
    });

    // Act
    let turn_metadata = TurnMetadata {
        published_upstream_ref: None,
        reads_only: false,
        generated_turn: None,
        is_user_message: false,
        forwards_prompt: false,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent: model_fixture::codex_selection(),
    };
    let status = apply_worker_turn_result(&context, turn_metadata, turn_result)
        .await
        .expect("turn result should succeed");
    let instruction_conversation_id = db
        .sessions()
        .get_session_instruction_conversation_id("sess1")
        .await
        .expect("failed to load instruction conversation id");

    // Assert
    assert_eq!(status, Status::Review);
    assert_eq!(
        instruction_conversation_id,
        ag_contracts::normalize_instruction_conversation_id(Some("thread-123"))
    );
}

#[tokio::test]
async fn test_run_channel_turn_persists_failure_when_main_checkout_snapshot_fails() {
    // Arrange
    let (mut context, _db, _queue, base_dir) =
        queue_test_context(MockAgentChannel::new(), VecDeque::new(), Status::InProgress).await;
    let main_repo_root = base_dir.path().join("main");
    let mut mock_git_client = mock_git_client_detecting_main_repo(main_repo_root);
    mock_git_client
        .expect_diff_stats()
        .returning(|_, _| Box::pin(async { Ok(DiffStats::default()) }));
    mock_git_client
        .expect_is_worktree_clean()
        .returning(|_| Box::pin(async { Ok(true) }));
    mock_git_client
        .expect_tracked_worktree_status()
        .once()
        .returning(|_| {
            Box::pin(async {
                Err(ag_git::GitError::CommandFailed {
                    command: "git status".to_string(),
                    stderr: "status failed".to_string(),
                })
            })
        });
    context.git_client = Arc::new(mock_git_client);

    // Act
    let result = run_channel_turn(
        &context,
        auto_commit_run_client(),
        default_turn_metadata(),
        AgentRequestKind::SessionStart,
        None,
        "test prompt".into(),
    )
    .await;

    // Assert
    assert!(matches!(result, Err(SessionError::Workflow(_))));
    assert!(transcript_text(&context.transcript).contains("status failed"));
}

#[tokio::test]
/// Verifies recovery stops immediately when unfinished operations cannot
/// be loaded from storage.
async fn test_fail_unfinished_operations_from_previous_run_returns_load_error() {
    // Arrange
    let base_dir = tempdir().expect("failed to create temp dir");
    let (db, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    pool.close().await;
    let mut mock_git_client = MockGitClient::new();
    mock_git_client.expect_is_rebase_in_progress().times(0);
    mock_git_client.expect_abort_rebase().times(0);

    // Act
    let result = SessionWorkerService::fail_unfinished_operations_from_previous_run_at(
        &db,
        base_dir.path(),
        Arc::new(mock_git_client),
        300,
    )
    .await;

    // Assert
    assert!(matches!(result, Err(SessionError::Db(_))));
}

#[tokio::test]
async fn test_send_persisted_command_marks_failed_when_worker_receiver_is_closed() {
    // Arrange
    let database = AppRepositories::in_memory().await.expect("db should open");
    insert_in_progress_test_session(&database).await;
    database
        .operations()
        .insert_session_operation("rollup-failed", "sess1", "reply")
        .await
        .expect("failed to insert operation");
    let (sender, receiver) = mpsc::unbounded_channel();
    drop(receiver);
    let mut worker_service = SessionWorkerService::new();

    // Act
    let result = worker_service
        .send_persisted_command(
            database.operations(),
            &SessionId::from("sess1"),
            ag_worker::test_session_worker_handle(Arc::default(), sender, Arc::default()),
            ScheduledSessionCommand::immediate(resume_command("rollup-failed")),
        )
        .await;
    let unfinished = database
        .operations()
        .is_session_operation_unfinished("rollup-failed")
        .await
        .expect("failed to inspect operation");

    // Assert
    assert!(matches!(
        result,
        Err(SessionError::Workflow(error))
            if error == "Session worker is not available"
    ));
    assert!(!unfinished);
}
