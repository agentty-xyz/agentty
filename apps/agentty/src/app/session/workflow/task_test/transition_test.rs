//! Auto-commit flow tests covering commit errors, assist retries, hook
//! warnings, and commit-message generation fallbacks.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ag_contracts::{OneShotError, PermissionMode, UsagePurpose};
use ag_git::{GitError, MockCommitHookRunner, MockGitClient};
use ag_session::test_support as model_fixture;
use ag_worker::MockRunClient;
use tokio::sync::mpsc;

use super::super::{
    AUTO_COMMIT_ERROR_TRUNCATED_SECTION_MARKER, AutoCommitBase, AutoCommitOutcome,
    COMMIT_MESSAGE_MAX_PROVIDER_CALLS, CommitPromptEvidence,
    SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER, SessionCommitMode, SessionTaskService,
    append_agentty_coauthor_trailer, compact_commit_error_for_assist, cumulative_commit_message,
    is_clean_node_commit_message,
};
use super::support::{commit_fallback_transcript, insert_review_session, one_shot_submission};
use crate::app::AppEvent;
use crate::app::assist::AssistContext;
use crate::app::service::HarnessModels;
use crate::app::test_support::{persisting_run_worker, session_run_client};
use crate::db::AppRepositories;
use crate::domain::agent::{AgentKind, AgentModel, AgentSelection, ReasoningLevel, SpeedMode};
use crate::domain::session::COMMITTING_PROGRESS_LABEL;
use crate::domain::session_message::SessionTranscript;
use crate::test_support::session_usage_by_purpose;

/// Evolving session commit on an unpublished branch forked from `main`.
const UNPUBLISHED: SessionCommitMode<'static> = SessionCommitMode::Evolving {
    base_branch: "main",
};

#[tokio::test]
/// Verifies commit helper failure appends a commit error message without
/// invoking real git or agent subprocesses.
async fn test_handle_auto_commit_appends_commit_error_from_mock_git_client() {
    // Arrange
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_is_worktree_clean()
        .times(1)
        .returning(|_| Box::pin(async { Err(GitError::OutputParse("commit failed".to_string())) }));
    let database = AppRepositories::in_memory().await.expect("db should open");
    insert_review_session(&database, model_fixture::CODEX_MODEL.as_str()).await;
    let (app_event_tx, _app_event_rx) = mpsc::unbounded_channel();
    let transcript = Arc::new(Mutex::new(SessionTranscript::default()));
    let mut run_client = MockRunClient::new();
    run_client
        .expect_submit()
        .once()
        .returning(|_| Err(OneShotError::new("commit failed")));
    let context = AssistContext {
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        commit_hooks: Arc::new(MockCommitHookRunner::new()),
        harness_models: HarnessModels::default(),
        child_pid: Arc::new(Mutex::new(None)),
        db: database.clone(),
        folder: PathBuf::from("/tmp/project"),
        git_client: Arc::new(mock_git_client),
        id: "session-id".to_string(),
        node_commit: None,
        run_client: Arc::new(run_client),
        session_agent: model_fixture::codex_selection(),
        session_update_versions: Arc::default(),
        transcript: Arc::clone(&transcript),
    };

    // Act
    let outcome = SessionTaskService::handle_auto_commit(context, AutoCommitBase::Session).await;

    // Assert
    let output_text = transcript
        .lock()
        .ok()
        .and_then(|buffer| buffer.replay_text())
        .unwrap_or_default();
    assert!(output_text.contains("[Commit Error] commit failed"));
    assert!(matches!(outcome, AutoCommitOutcome::Failed { .. }));
}

#[tokio::test]
/// Verifies auto-commit stops with the latest commit error once every
/// assistance attempt is spent on distinct failures.
async fn test_handle_auto_commit_returns_last_error_after_assist_attempts_are_exhausted() {
    // Arrange
    let attempt_counter = Arc::new(AtomicUsize::new(0));
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_is_worktree_clean()
        .times(11)
        .returning({
            let attempt_counter = Arc::clone(&attempt_counter);
            move |_| {
                let attempt = attempt_counter.fetch_add(1, Ordering::SeqCst) + 1;

                Box::pin(
                    async move { Err(GitError::OutputParse(format!("commit failed {attempt}"))) },
                )
            }
        });
    let mut run_client = MockRunClient::new();
    run_client
        .expect_submit()
        .times(10)
        .returning(|_| Ok(one_shot_submission("Tried another fix", 0, 0)));
    let database = AppRepositories::in_memory().await.expect("db should open");
    insert_review_session(&database, model_fixture::CODEX_MODEL.as_str()).await;
    let (app_event_tx, _app_event_rx) = mpsc::unbounded_channel();
    let transcript = Arc::new(Mutex::new(SessionTranscript::default()));
    let context = AssistContext {
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        commit_hooks: Arc::new(MockCommitHookRunner::new()),
        harness_models: HarnessModels::default(),
        child_pid: Arc::new(Mutex::new(None)),
        db: database.clone(),
        folder: PathBuf::from("/tmp/project"),
        git_client: Arc::new(mock_git_client),
        id: "session-id".to_string(),
        node_commit: None,
        run_client: Arc::new(run_client),
        session_agent: model_fixture::codex_selection(),
        session_update_versions: Arc::default(),
        transcript: Arc::clone(&transcript),
    };

    // Act
    let outcome = SessionTaskService::handle_auto_commit(context, AutoCommitBase::Session).await;

    // Assert
    let output_text = transcript
        .lock()
        .ok()
        .and_then(|buffer| buffer.replay_text())
        .unwrap_or_default();
    assert!(matches!(outcome, AutoCommitOutcome::Failed { .. }));
    assert_eq!(attempt_counter.load(Ordering::SeqCst), 11);
    assert!(output_text.contains("[Commit Error] commit failed 11"));
}

#[tokio::test]
/// Verifies auto-commit reports a missing persisted base branch without
/// touching Git.
async fn test_handle_auto_commit_reports_missing_session_base_branch() {
    // Arrange
    let mut mock_git_client = MockGitClient::new();
    mock_git_client.expect_is_worktree_clean().never();
    let mut run_client = MockRunClient::new();
    run_client
        .expect_submit()
        .times(0..)
        .returning(|_| Ok(one_shot_submission("Nothing to repair", 0, 0)));
    let database = AppRepositories::in_memory().await.expect("db should open");
    let (app_event_tx, _app_event_rx) = mpsc::unbounded_channel();
    let transcript = Arc::new(Mutex::new(SessionTranscript::default()));
    let context = AssistContext {
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        commit_hooks: Arc::new(MockCommitHookRunner::new()),
        harness_models: HarnessModels::default(),
        child_pid: Arc::new(Mutex::new(None)),
        db: database,
        folder: PathBuf::from("/tmp/project"),
        git_client: Arc::new(mock_git_client),
        id: "missing-session".to_string(),
        node_commit: None,
        run_client: Arc::new(run_client),
        session_agent: model_fixture::codex_selection(),
        session_update_versions: Arc::default(),
        transcript: Arc::clone(&transcript),
    };

    // Act
    let outcome = SessionTaskService::handle_auto_commit(context, AutoCommitBase::Session).await;

    // Assert
    let output_text = transcript
        .lock()
        .ok()
        .and_then(|buffer| buffer.replay_text())
        .unwrap_or_default();
    assert!(matches!(outcome, AutoCommitOutcome::Failed { .. }));
    assert!(output_text.contains("Missing session base branch for auto-commit"));
}

#[tokio::test]
/// Verifies persistent index contention ends auto-commit with recovery
/// guidance and clears progress without asking an agent to repair it.
async fn test_handle_auto_commit_stops_on_index_lock() {
    // Arrange
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_is_worktree_clean()
        .times(1)
        .returning(|_| Box::pin(async { Ok(false) }));
    mock_git_client
        .expect_diff()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok("+pending change".to_string()) }));
    mock_git_client
        .expect_has_commits_since()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(false) }));
    mock_git_client
        .expect_commit_all_preserving_single_commit()
        .times(1)
        .returning(|_, _, _, _, _| {
            Box::pin(async {
                Err(GitError::CommandFailed {
                    command: "git add -A".to_string(),
                    stderr: "fatal: Unable to create '.git/worktrees/session/index.lock': File \
                             exists."
                        .to_string(),
                })
            })
        });
    let mut run_client = MockRunClient::new();
    run_client.expect_submit().times(1).returning(|request| {
        assert!(
            request
                .prompt
                .contains("Generate the canonical session commit message")
        );

        Ok(one_shot_submission("Preserve pending changes", 0, 0))
    });
    let database = AppRepositories::in_memory().await.expect("db should open");
    insert_review_session(&database, model_fixture::CODEX_MODEL.as_str()).await;
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
    let transcript = Arc::new(Mutex::new(SessionTranscript::default()));
    let context = AssistContext {
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        commit_hooks: Arc::new(MockCommitHookRunner::new()),
        harness_models: HarnessModels::default(),
        child_pid: Arc::new(Mutex::new(None)),
        db: database.clone(),
        folder: PathBuf::from("project"),
        git_client: Arc::new(mock_git_client),
        id: "session-id".to_string(),
        node_commit: None,
        run_client: Arc::new(run_client),
        session_agent: model_fixture::codex_selection(),
        session_update_versions: Arc::default(),
        transcript: Arc::clone(&transcript),
    };

    // Act
    let outcome = SessionTaskService::handle_auto_commit(context, AutoCommitBase::Session).await;

    // Assert
    assert!(matches!(outcome, AutoCommitOutcome::Failed { .. }));
    let messages = database
        .sessions()
        .load_session_messages("session-id")
        .await
        .expect("persisted messages should load");
    assert_eq!(messages.len(), 1);
    let message = &messages[0].content;
    assert!(message.contains("[Commit Error] Auto-commit blocked by a Git index lock"));
    assert!(message.contains("confirm it is stale before removing it"));
    assert!(message.contains("left the lock and your changes intact"));
    assert!(message.contains("git add -A: fatal: Unable to create"));
    let events = std::iter::from_fn(|| app_event_rx.try_recv().ok()).collect::<Vec<_>>();
    assert!(events.contains(&AppEvent::SessionProgressUpdated {
        progress_message: None,
        session_id: "session-id".into(),
    }));
}

#[tokio::test]
/// Verifies a published session gets one new commit per turn, described from
/// the changes pending on `HEAD`, and keeps its session-wide title.
async fn test_handle_auto_commit_adds_follow_up_commit_to_published_branch() {
    // Arrange
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_is_worktree_clean()
        .times(1)
        .returning(|_| Box::pin(async { Ok(false) }));
    mock_git_client
        .expect_diff()
        .times(1)
        .withf(|_, evidence_base| evidence_base == "HEAD")
        .returning(|_, _| Box::pin(async { Ok("+review fix".to_string()) }));
    mock_git_client.expect_has_commits_since().never();
    mock_git_client.expect_head_commit_message().never();
    mock_git_client
        .expect_commit_all_preserving_single_commit()
        .never();
    mock_git_client
        .expect_commit_all()
        .times(1)
        .withf(|_, commit_message, _| commit_message.starts_with("Address review feedback"))
        .returning(|_, _, _| Box::pin(async { Ok(()) }));
    mock_git_client
        .expect_head_short_hash()
        .times(1)
        .returning(|_| Box::pin(async { Ok("abc1234".to_string()) }));
    mock_git_client
        .expect_check_pre_commit_hook_ready()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));
    let mut run_client = MockRunClient::new();
    run_client.expect_submit().times(1).returning(|request| {
        assert!(request.prompt.contains("one follow-up commit"));

        Ok(one_shot_submission("Address review feedback", 0, 0))
    });
    let database = AppRepositories::in_memory().await.expect("db should open");
    insert_review_session(&database, model_fixture::CODEX_MODEL.as_str()).await;
    database
        .sessions()
        .update_session_title("session-id", "Add login flow")
        .await
        .expect("failed to set session title");
    database
        .sessions()
        .record_session_published_push(
            "session-id",
            "origin/wt/session",
            "1111111111111111111111111111111111111111",
        )
        .await
        .expect("failed to publish session branch");
    let (app_event_tx, _app_event_rx) = mpsc::unbounded_channel();
    let context = AssistContext {
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        commit_hooks: Arc::new(MockCommitHookRunner::new()),
        harness_models: HarnessModels::default(),
        child_pid: Arc::new(Mutex::new(None)),
        db: database.clone(),
        folder: PathBuf::from("project"),
        git_client: Arc::new(mock_git_client),
        id: "session-id".to_string(),
        node_commit: None,
        run_client: Arc::new(run_client),
        session_agent: model_fixture::codex_selection(),
        session_update_versions: Arc::default(),
        transcript: Arc::new(Mutex::new(SessionTranscript::default())),
    };

    // Act
    let outcome = SessionTaskService::handle_auto_commit(context, AutoCommitBase::Session).await;

    // Assert
    assert!(matches!(
        outcome,
        AutoCommitOutcome::Committed(ref commit) if commit.is_follow_up
    ));
    let session = database
        .sessions()
        .load_session("session-id")
        .await
        .expect("session should load")
        .expect("session should exist");
    assert_eq!(session.title.as_deref(), Some("Add login flow"));
}

#[test]
/// Verifies one branch message keeps the session commit unchanged until
/// follow-up commits exist, then lists their titles before the trailer.
fn test_cumulative_commit_message_lists_follow_up_titles() {
    // Arrange
    let session_message = format!(
        "Add login flow\n\n- Add the form\n\n{SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER}"
    );
    let prose_message = "Add login flow\n\nExplain the flow.".to_string();
    let follow_up_messages = [
        "Address review feedback\n\n- Rename the handler".to_string(),
        "Fix the lint failure".to_string(),
    ];
    let published_messages = [vec![session_message.clone()], follow_up_messages.to_vec()].concat();
    let prose_messages = [prose_message, follow_up_messages[1].clone()];

    // Act
    let no_message = cumulative_commit_message(&[]);
    let unpublished_message = cumulative_commit_message(std::slice::from_ref(&session_message));
    let published_message = cumulative_commit_message(&published_messages);
    let published_prose_message = cumulative_commit_message(&prose_messages);

    // Assert
    assert_eq!(no_message, None);
    assert_eq!(unpublished_message, Some(session_message));
    assert_eq!(
        published_message,
        Some(format!(
            "Add login flow\n\n- Add the form\n- Address review feedback\n- Fix the lint \
             failure\n\n{SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER}"
        ))
    );
    assert_eq!(
        published_prose_message.as_deref(),
        Some("Add login flow\n\nExplain the flow.\n\n- Fix the lint failure")
    );
}

/// Verifies a missing configured hook emits an advisory after a successful
/// normal commit instead of turning the commit into a failure, while other
/// hook-inspection failures stay out of the transcript.
#[tokio::test]
async fn test_handle_auto_commit_warns_when_pre_commit_hook_is_missing() {
    // Act & Assert
    for is_hook_missing in [true, false] {
        assert_auto_commit_pre_commit_hook_outcome(is_hook_missing).await;
    }
}

/// Commits once with a mocked hook-readiness result and asserts whether the
/// missing-hook advisory reached the transcript.
async fn assert_auto_commit_pre_commit_hook_outcome(is_hook_missing: bool) {
    // Arrange
    crate::test_support::enable_tracing_log_fallback();
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_is_worktree_clean()
        .times(1)
        .returning(|_| Box::pin(async { Ok::<_, GitError>(false) }));
    mock_git_client
        .expect_diff()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok("diff --git a/a.rs b/a.rs".to_string()) }));
    mock_git_client
        .expect_has_commits_since()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok::<_, GitError>(true) }));
    mock_git_client
        .expect_head_commit_message()
        .times(1)
        .returning(|_| Box::pin(async { Ok(Some("Update project".to_string())) }));
    mock_git_client
        .expect_commit_all_preserving_single_commit()
        .times(1)
        .returning(|_, _, _, _, _| Box::pin(async { Ok::<_, GitError>(()) }));
    mock_git_client
        .expect_head_short_hash()
        .times(1)
        .returning(|_| Box::pin(async { Ok("abc1234".to_string()) }));
    mock_git_client
        .expect_check_pre_commit_hook_ready()
        .times(1)
        .returning(move |_| {
            Box::pin(async move {
                if is_hook_missing {
                    return Err(GitError::PreCommitHookMissing {
                        config_file: ".pre-commit-config.yaml".to_string(),
                    });
                }

                Err(GitError::OutputParse("hook inspection failed".to_string()))
            })
        });
    let database = AppRepositories::in_memory().await.expect("db should open");
    insert_review_session(&database, model_fixture::CODEX_MODEL.as_str()).await;
    let (app_event_tx, _app_event_rx) = mpsc::unbounded_channel();
    let transcript = Arc::new(Mutex::new(SessionTranscript::default()));
    let mut run_client = MockRunClient::new();
    run_client
        .expect_submit()
        .times(1)
        .returning(|_| Ok(one_shot_submission("Update project", 0, 0)));
    let context = AssistContext {
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        commit_hooks: Arc::new(MockCommitHookRunner::new()),
        harness_models: HarnessModels::default(),
        child_pid: Arc::new(Mutex::new(None)),
        db: database.clone(),
        folder: PathBuf::from("/tmp/project"),
        git_client: Arc::new(mock_git_client),
        id: "session-id".to_string(),
        node_commit: None,
        run_client: Arc::new(run_client),
        session_agent: model_fixture::codex_selection(),
        session_update_versions: Arc::default(),
        transcript: Arc::clone(&transcript),
    };

    // Act
    let outcome = SessionTaskService::handle_auto_commit(context, AutoCommitBase::Session).await;

    // Assert
    assert!(matches!(outcome, AutoCommitOutcome::Committed(_)));
    let output_text = transcript
        .lock()
        .ok()
        .and_then(|buffer| buffer.replay_text())
        .unwrap_or_default();
    assert!(!output_text.contains("[Commit Error]"));
    if !is_hook_missing {
        assert!(!output_text.contains("[Commit Warning]"));

        return;
    }
    assert!(output_text.contains("[Commit Warning]"));
    assert!(output_text.contains("prek install"));
    assert!(output_text.contains("pre-commit install"));
    assert!(output_text.contains("will become an error in a future release"));
}

#[tokio::test]
/// Verifies auto-commit reports clean-worktree no-op commits as transient
/// workflow notices without appending to the transcript.
async fn test_handle_auto_commit_reports_when_no_changes_exist() {
    // Arrange
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_is_worktree_clean()
        .times(1)
        .returning(|_| Box::pin(async { Ok::<_, GitError>(true) }));
    let database = AppRepositories::in_memory().await.expect("db should open");
    insert_review_session(&database, model_fixture::CODEX_MODEL.as_str()).await;
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
    let transcript = Arc::new(Mutex::new(SessionTranscript::default()));
    let context = AssistContext {
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        commit_hooks: Arc::new(MockCommitHookRunner::new()),
        harness_models: HarnessModels::default(),
        child_pid: Arc::new(Mutex::new(None)),
        db: database.clone(),
        folder: PathBuf::from("/tmp/project"),
        git_client: Arc::new(mock_git_client),
        id: "session-id".to_string(),
        node_commit: None,
        run_client: Arc::new(MockRunClient::new()),
        session_agent: model_fixture::codex_selection(),
        session_update_versions: Arc::default(),
        transcript: Arc::clone(&transcript),
    };

    // Act
    let outcome = SessionTaskService::handle_auto_commit(context, AutoCommitBase::Session).await;

    // Assert
    let output_text = transcript
        .lock()
        .ok()
        .and_then(|buffer| buffer.replay_text())
        .unwrap_or_default();
    let events = std::iter::from_fn(|| app_event_rx.try_recv().ok()).collect::<Vec<_>>();
    assert!(!output_text.contains("[Commit] No changes to commit."));
    assert!(events.contains(&AppEvent::SessionProgressUpdated {
        progress_message: Some(COMMITTING_PROGRESS_LABEL.to_string()),
        session_id: "session-id".into(),
    }));
    assert!(events.iter().any(|event| matches!(
        event,
        AppEvent::SessionWorkflowNoticeUpdated {
            notice,
            session_id,
        } if session_id.as_str() == "session-id"
            && notice == "[Commit] No changes to commit."
    )));
    assert!(events.contains(&AppEvent::SessionProgressUpdated {
        progress_message: None,
        session_id: "session-id".into(),
    }));
    assert!(matches!(outcome, AutoCommitOutcome::NoChanges));
}

#[tokio::test]
async fn commit_generation_bounds_oversized_diff_and_existing_message_without_summary_calls() {
    // Arrange
    let mut client = MockRunClient::new();
    client.expect_submit().once().returning(|request| {
        assert!(request.prompt.len() <= 60_000);
        assert_eq!(request.permission_mode, PermissionMode::ReadOnly);
        assert!(request.prompt.contains("original_bytes"));
        assert!(request.prompt.contains("previous message"));
        request
            .provider_call_budget
            .as_ref()
            .expect("shared budget")
            .consume()?;
        Ok(one_shot_submission("Handle large changes", 0, 0))
    });

    // Act
    let message = SessionTaskService::generate_session_commit_message_with_client(
        Path::new("."),
        (
            model_fixture::codex_selection(),
            ReasoningLevel::Medium,
            crate::domain::agent::SpeedMode::Normal,
        ),
        &"+change\n".repeat(160_000),
        (
            Some(&"previous message\n".repeat(10_000)),
            "{}",
            &ag_contracts::ProviderCallBudget::new(COMMIT_MESSAGE_MAX_PROVIDER_CALLS),
        ),
        &client,
        (true, None),
        CommitPromptEvidence {
            fallback: false,
            follow_up: false,
        },
    )
    .await
    .expect("operation should succeed");

    // Assert
    assert_eq!(
        message,
        format!("Handle large changes\n\n{SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER}")
    );
}

#[tokio::test]
/// Auto-commit assistance preserves the retained runtime PID on success
/// and failure, even when a one-shot client clears its cancellation slot,
/// and records a successful assist's usage as commit assistance although the
/// session's client carries the catch-all purpose.
async fn test_commit_assist_preserves_retained_runtime_accounting() {
    // Arrange
    for assist_fails in [false, true] {
        let (database, pool) = AppRepositories::in_memory_with_pool()
            .await
            .expect("db should open");
        insert_review_session(&database, model_fixture::CODEX_MODEL.as_str()).await;
        let transcript = Arc::new(Mutex::new(SessionTranscript::default()));
        let child_pid = Arc::new(Mutex::new(Some(4242)));
        let run_client = persisting_run_worker(database.runs(), move |request| {
            assert!(request.prompt.contains("commit failed"));
            assert!(
                request.child_pid.is_none(),
                "isolated runtime must not receive the session PID slot"
            );
            if assist_fails {
                Err(OneShotError::new("assist failed"))
            } else {
                Ok(one_shot_submission("Fixed the commit failure", 3, 2))
            }
        });
        let (app_event_tx, _app_event_rx) = mpsc::unbounded_channel();
        let context = AssistContext {
            app_event_tx,
            available_agent_kinds: Arc::from(AgentKind::ALL),
            commit_hooks: Arc::new(MockCommitHookRunner::new()),
            harness_models: HarnessModels::default(),
            child_pid: Arc::clone(&child_pid),
            db: database,
            folder: PathBuf::from("project"),
            git_client: Arc::new(MockGitClient::new()),
            id: "session-id".to_string(),
            node_commit: None,
            run_client: session_run_client(run_client.clone(), "session-id"),
            session_agent: model_fixture::codex_selection(),
            session_update_versions: Arc::default(),
            transcript: Arc::clone(&transcript),
        };

        // Act
        let result =
            SessionTaskService::run_commit_assist_for_error(&context, "commit failed").await;
        run_client.shutdown().await;

        // Assert
        assert_eq!(result.is_err(), assist_fails);
        assert_eq!(*child_pid.lock().expect("retained runtime PID"), Some(4242));
        let replay_text = transcript.lock().expect("transcript lock").replay_text();
        let usage = session_usage_by_purpose(&pool, "session-id").await;
        if assist_fails {
            assert_eq!(
                replay_text.as_deref(),
                Some("[Error] Agent assistance failed.")
            );
            assert_eq!(usage, []);
        } else {
            assert_eq!(replay_text.as_deref(), Some("Fixed the commit failure\n\n"));
            assert_eq!(
                usage,
                vec![(
                    "fixture-model".to_string(),
                    "commit_assist".to_string(),
                    3,
                    2
                )]
            );
        }
    }
}

#[tokio::test]
/// Verifies plain-text one-shot output is rejected for session commit
/// message generation after both the original parse and the
/// protocol-repair retry fail.
async fn test_generate_session_commit_message_with_client_rejects_submission_error() {
    // Arrange
    let temp_directory = tempfile::tempdir().expect("failed to create temp dir");
    let mut run_client = MockRunClient::new();
    run_client.expect_submit().returning(|_| {
        Err(OneShotError::new(
            "One-shot agent output did not match the required JSON schema\nresponse:\nRefactor \
             agent prompt and protocol handling",
        ))
    });

    // Act
    let error = SessionTaskService::generate_session_commit_message_with_client(
        temp_directory.path(),
        (
            AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeSonnet55),
            ReasoningLevel::Low,
            crate::domain::agent::SpeedMode::Normal,
        ),
        "diff --git a/a.rs b/a.rs",
        (
            None,
            "{}",
            &ag_contracts::ProviderCallBudget::new(COMMIT_MESSAGE_MAX_PROVIDER_CALLS),
        ),
        &run_client,
        (false, None),
        CommitPromptEvidence {
            fallback: false,
            follow_up: false,
        },
    )
    .await
    .expect_err("plain-text one-shot commit message should fail");

    // Assert
    assert!(
        error
            .to_string()
            .contains("did not match the required JSON schema")
    );
    assert!(
        error
            .to_string()
            .contains("response:\nRefactor agent prompt and protocol handling")
    );
}

#[tokio::test]
/// Verifies blank commit-message protocol output falls back to the
/// continuity title and keeps auto-commit progressing.
async fn test_generate_session_commit_message_with_client_falls_back_for_blank_answer() {
    let cases = [
        (
            Some("Keep session commit accurate\n\n- Preserve existing behavior"),
            "Keep session commit accurate",
        ),
        (None, "Apply session updates"),
    ];

    for (current_commit_message, expected_message) in cases {
        // Arrange
        let temp_directory = tempfile::tempdir().expect("failed to create temp dir");
        let mut run_client = MockRunClient::new();
        run_client.expect_submit().returning(|request| {
            assert_eq!(request.reasoning_level, ReasoningLevel::XHigh);
            assert_eq!(request.speed_mode, crate::domain::agent::SpeedMode::Fast);

            Ok(one_shot_submission("", 0, 0))
        });

        // Act
        let generated_message = SessionTaskService::generate_session_commit_message_with_client(
            temp_directory.path(),
            (
                AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeSonnet55),
                ReasoningLevel::XHigh,
                crate::domain::agent::SpeedMode::Fast,
            ),
            "diff --git a/a.rs b/a.rs",
            (
                current_commit_message,
                "{}",
                &ag_contracts::ProviderCallBudget::new(COMMIT_MESSAGE_MAX_PROVIDER_CALLS),
            ),
            &run_client,
            (false, None),
            CommitPromptEvidence {
                fallback: false,
                follow_up: false,
            },
        )
        .await
        .expect("blank answer should fall back to a commit title");

        // Assert
        assert_eq!(generated_message, expected_message);
    }
}

#[test]
/// Ensures commit error formatting normalizes output as bullet lines.
fn test_format_commit_error_for_display_returns_bulleted_lines() {
    // Arrange
    let commit_error = "line one\nline two";

    // Act
    let formatted = SessionTaskService::format_commit_error_for_display(commit_error);

    // Assert
    assert_eq!(formatted, "- line one\n- line two");
}

#[test]
/// Verifies long context-window overflow messages are compacted for
/// auto-commit assistance prompts.
fn test_compact_commit_error_for_assist_truncates_overflow_messages() {
    // Arrange
    let commit_error = "contextWindowExceeded\n".repeat(10_000);

    // Act
    let compacted = compact_commit_error_for_assist(&commit_error);

    // Assert
    assert!(compacted.len() < commit_error.len());
    assert!(compacted.contains(AUTO_COMMIT_ERROR_TRUNCATED_SECTION_MARKER));
}

#[test]
/// Verifies non-window-overflow messages and short overflow messages are
/// left unchanged.
fn test_compact_commit_error_for_assist_keeps_non_overflow_messages() {
    for commit_error in ["network timeout while pushing", "contextWindowExceeded"] {
        // Arrange and Act
        let compacted = compact_commit_error_for_assist(commit_error);

        // Assert
        assert_eq!(compacted, commit_error);
    }
}

/// Covers provider rejection and failed large-diff reduction, using only
/// filenames and the user/assistant conversation on the successful fallback
/// attempt.
#[tokio::test]
async fn test_commit_session_changes_falls_back_to_files_and_chat() {
    for oversized_diff in [false, true] {
        // Arrange
        let mut git_client = MockGitClient::new();
        git_client
            .expect_is_worktree_clean()
            .times(1)
            .returning(|_| Box::pin(async { Ok(false) }));
        git_client.expect_diff().times(1).returning(move |_, _| {
            Box::pin(async move {
                Ok("+DIFF_ONLY_SECRET\n".repeat(if oversized_diff { 10_000 } else { 1 }))
            })
        });
        git_client
            .expect_has_commits_since()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(false) }));
        git_client
            .expect_diff_changed_files()
            .times(1)
            .withf(|folder, base| folder == Path::new("project") && base == "main")
            .returning(|_, _| {
                Box::pin(async {
                    Ok(vec![
                        "src/old name.rs".into(),
                        "src/new.rs".into(),
                        "untracked.md".into(),
                    ])
                })
            });
        git_client
            .expect_commit_all_preserving_single_commit()
            .times(1)
            .withf(|_, _, message, strategy, _| {
                message == "Recover oversized commits"
                    && *strategy == ag_git::SingleCommitMessageStrategy::Replace
            })
            .returning(|_, _, _, _, _| Box::pin(async { Ok(()) }));
        git_client
            .expect_head_short_hash()
            .times(1)
            .returning(|_| Box::pin(async { Ok("abc123".into()) }));
        let mut client = MockRunClient::new();
        client
            .expect_submit()
            .once()
            .withf(|request| request.prompt.contains("DIFF_ONLY_SECRET"))
            .returning(move |request| {
                request
                    .provider_call_budget
                    .as_ref()
                    .expect("shared budget")
                    .consume()?;
                if oversized_diff {
                    assert!(request.prompt.contains("original_bytes"));
                }
                Err(OneShotError::new("Input exceeds the maximum length"))
            });
        client
            .expect_submit()
            .times(1)
            .withf(|request| request.prompt.contains("Use only the changed file list"))
            .returning(|request| {
                assert_eq!(request.permission_mode, PermissionMode::ReadOnly);
                assert_eq!(request.reasoning_level, ReasoningLevel::Low);
                assert!(
                    request
                        .prompt
                        .contains("Do not retrieve or inspect a Git diff")
                );
                for expected in [
                    "src/old name.rs",
                    "src/new.rs",
                    "untracked.md",
                    "Please recover oversized commits",
                    "Implemented commit fallback",
                ] {
                    assert!(request.prompt.contains(expected));
                }
                assert!(!request.prompt.contains("DIFF_ONLY_SECRET"));
                assert!(!request.prompt.contains("INTERNAL_NOTICE"));
                assert!(!request.prompt.contains("```diff"));
                Ok(one_shot_submission("Recover oversized commits", 0, 0))
            });

        // Act
        let outcome = SessionTaskService::commit_session_changes(
            (&git_client, Arc::new(MockCommitHookRunner::new())),
            Path::new("project"),
            UNPUBLISHED,
            (
                model_fixture::codex_selection(),
                ReasoningLevel::Low,
                SpeedMode::Normal,
            ),
            &client,
            false,
            &commit_fallback_transcript(),
        )
        .await
        .expect("files and chat should recover commit generation");

        // Assert
        assert_eq!(outcome.commit_message, "Recover oversized commits");
        assert_eq!(outcome.commit_hash, "abc123");
    }
}

#[tokio::test]
/// Verifies repeated successful commits persist one copy of an unchanged
/// missing-hook warning in the session transcript.
async fn test_append_pre_commit_hook_warning_ignores_duplicate_advisory() {
    // Arrange
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_check_pre_commit_hook_ready()
        .times(2)
        .returning(|_| {
            Box::pin(async {
                Err(GitError::PreCommitHookMissing {
                    config_file: ".pre-commit-config.yaml".to_string(),
                })
            })
        });
    let database = AppRepositories::in_memory().await.expect("db should open");
    insert_review_session(&database, model_fixture::CODEX_MODEL.as_str()).await;
    let (app_event_tx, _app_event_rx) = mpsc::unbounded_channel();
    let transcript = Arc::new(Mutex::new(SessionTranscript::default()));
    let context = AssistContext {
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        commit_hooks: Arc::new(MockCommitHookRunner::new()),
        harness_models: HarnessModels::default(),
        child_pid: Arc::new(Mutex::new(None)),
        db: database.clone(),
        folder: PathBuf::from("/tmp/project"),
        git_client: Arc::new(mock_git_client),
        id: "session-id".to_string(),
        node_commit: None,
        run_client: Arc::new(MockRunClient::new()),
        session_agent: model_fixture::codex_selection(),
        session_update_versions: Arc::default(),
        transcript: Arc::clone(&transcript),
    };

    // Act
    SessionTaskService::append_pre_commit_hook_warning(&context).await;
    SessionTaskService::append_pre_commit_hook_warning(&context).await;

    // Assert
    {
        let transcript = transcript
            .lock()
            .expect("transcript lock should not be poisoned");
        assert_eq!(transcript.messages().len(), 1);
        assert!(
            transcript.messages()[0]
                .content
                .contains("[Commit Warning]")
        );
    }

    let messages = database
        .sessions()
        .load_session_messages("session-id")
        .await
        .expect("failed to load persisted session messages");
    assert_eq!(messages.len(), 1);
    assert!(messages[0].content.contains("[Commit Warning]"));
}

/// Keeps earlier commit details available when the chat no longer describes
/// them.
#[tokio::test]
async fn test_commit_fallback_preserves_existing_message_continuity() {
    // Arrange
    let previous_message = "Preserve earlier work\n\n- Keep the earlier API behavior";
    let revised_message = format!("{previous_message}\n- Recover oversized commits");
    let expected_message = append_agentty_coauthor_trailer(&revised_message, true);
    let mut git_client = MockGitClient::new();
    git_client
        .expect_is_worktree_clean()
        .times(1)
        .returning(|_| Box::pin(async { Ok(false) }));
    git_client
        .expect_diff()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok("+DIFF_ONLY_SECRET".into()) }));
    git_client
        .expect_has_commits_since()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(true) }));
    git_client
        .expect_head_commit_message()
        .times(1)
        .returning(move |_| {
            Box::pin(async move {
                Ok(Some(append_agentty_coauthor_trailer(
                    previous_message,
                    true,
                )))
            })
        });
    git_client
        .expect_diff_changed_files()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(vec!["src/new.rs".into()]) }));
    let committed_message = expected_message.clone();
    git_client
        .expect_commit_all_preserving_single_commit()
        .times(1)
        .withf(move |_, _, message, strategy, _| {
            message == &committed_message
                && *strategy == ag_git::SingleCommitMessageStrategy::Replace
        })
        .returning(|_, _, _, _, _| Box::pin(async { Ok(()) }));
    git_client
        .expect_head_short_hash()
        .times(1)
        .returning(|_| Box::pin(async { Ok("abc123".into()) }));
    let mut client = MockRunClient::new();
    let mut sequence = mockall::Sequence::new();
    client
        .expect_submit()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| Err(OneShotError::new("Input exceeds the maximum length")));
    client
        .expect_submit()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(move |request| {
            assert!(
                request
                    .prompt
                    .contains(&serde_json::json!(previous_message).to_string())
            );
            assert!(request.prompt.contains("Preserve previously documented"));
            assert!(request.prompt.contains("src/new.rs"));
            assert!(request.prompt.contains("Implemented commit fallback"));
            assert!(!request.prompt.contains("DIFF_ONLY_SECRET"));
            assert!(
                !request
                    .prompt
                    .contains(SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER)
            );
            assert_eq!(request.permission_mode, PermissionMode::ReadOnly);
            Ok(one_shot_submission(&revised_message, 0, 0))
        });

    // Act
    let outcome = SessionTaskService::commit_session_changes(
        (&git_client, Arc::new(MockCommitHookRunner::new())),
        Path::new("project"),
        UNPUBLISHED,
        (
            model_fixture::codex_selection(),
            ReasoningLevel::Low,
            SpeedMode::Normal,
        ),
        &client,
        true,
        &commit_fallback_transcript(),
    )
    .await
    .expect("fallback should retain the previous commit details");

    // Assert
    assert_eq!(outcome.commit_message, expected_message);
}

#[tokio::test]
/// Commit-message generation records its usage as commit work for every
/// backend, although the session's client and the session command scope both
/// carry the catch-all purpose.
async fn commit_message_generation_records_its_utility_purpose() {
    // Arrange
    for session_agent in [
        AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeSonnet55),
        model_fixture::codex_selection(),
        AgentSelection::new(AgentKind::Harness, AgentModel::MuseSpark13),
    ] {
        let mut git_client = MockGitClient::new();
        git_client
            .expect_is_worktree_clean()
            .once()
            .returning(|_| Box::pin(async { Ok(false) }));
        git_client
            .expect_diff()
            .once()
            .returning(|_, _| Box::pin(async { Ok("+change".into()) }));
        git_client
            .expect_has_commits_since()
            .once()
            .returning(|_, _| Box::pin(async { Ok(false) }));
        git_client
            .expect_commit_all_preserving_single_commit()
            .once()
            .returning(|_, _, _, _, _| Box::pin(async { Ok(()) }));
        git_client
            .expect_head_short_hash()
            .once()
            .returning(|_| Box::pin(async { Ok("abc123".into()) }));
        let (database, pool) = AppRepositories::in_memory_with_pool()
            .await
            .expect("db should open");
        insert_review_session(&database, model_fixture::CODEX_MODEL.as_str()).await;
        let harness = session_agent.kind().to_string();
        let run_worker = persisting_run_worker(database.runs(), move |request| {
            assert_eq!(request.harness, harness);

            Ok(one_shot_submission("Add change", 5, 3))
        });
        let run_client = session_run_client(run_worker.clone(), "session-id");

        // Act: the session command scope owns the session and a fallback
        // purpose.
        let outcome = ag_worker::in_scope(
            ag_worker::RunScope {
                session_id: Some("session-id".to_string()),
                usage_purpose: Some(UsagePurpose::Other),
                ..ag_worker::RunScope::default()
            },
            SessionTaskService::commit_session_changes(
                (&git_client, Arc::new(MockCommitHookRunner::new())),
                Path::new("project"),
                UNPUBLISHED,
                (session_agent, ReasoningLevel::Low, SpeedMode::Normal),
                run_client.as_ref(),
                false,
                &Mutex::new(SessionTranscript::default()),
            ),
        )
        .await
        .expect("commit should succeed");
        run_worker.shutdown().await;

        // Assert
        let purposes: Vec<String> = sqlx::query_scalar("SELECT purpose FROM agent_run")
            .fetch_all(&pool)
            .await
            .expect("recorded runs");
        assert_eq!(outcome.commit_message, "Add change");
        assert_eq!(purposes, ["commit message"]);
        assert_eq!(
            session_usage_by_purpose(&pool, "session-id").await,
            [(
                "fixture-model".to_string(),
                "commit_assist".to_string(),
                5,
                3
            )]
        );
    }
}

#[tokio::test]
/// Verifies auto-commit keeps a configured model without Fast support and
/// runs it at `Normal` speed instead of switching to a Fast-capable model.
async fn commit_message_generation_keeps_model_without_fast_support() {
    // Arrange
    let mut git_client = MockGitClient::new();
    git_client
        .expect_is_worktree_clean()
        .once()
        .returning(|_| Box::pin(async { Ok(false) }));
    git_client
        .expect_diff()
        .once()
        .returning(|_, _| Box::pin(async { Ok("+change".into()) }));
    git_client
        .expect_has_commits_since()
        .once()
        .returning(|_, _| Box::pin(async { Ok(false) }));
    git_client
        .expect_commit_all_preserving_single_commit()
        .once()
        .returning(|_, _, _, _, _| Box::pin(async { Ok(()) }));
    git_client
        .expect_head_short_hash()
        .once()
        .returning(|_| Box::pin(async { Ok("abc123".into()) }));
    let mut run_client = MockRunClient::new();
    run_client.expect_submit().once().returning(|request| {
        assert_eq!(request.model, AgentModel::Gpt53CodexSpark.as_str());
        assert_eq!(request.speed_mode, SpeedMode::Normal);

        Ok(one_shot_submission("Add change", 0, 0))
    });

    // Act
    let outcome = SessionTaskService::commit_session_changes(
        (&git_client, Arc::new(MockCommitHookRunner::new())),
        Path::new("project"),
        UNPUBLISHED,
        (
            AgentSelection::new(AgentKind::Codex, AgentModel::Gpt53CodexSpark),
            ReasoningLevel::Low,
            SpeedMode::Fast,
        ),
        &run_client,
        false,
        &Mutex::new(SessionTranscript::default()),
    )
    .await
    .expect("commit should succeed");

    // Assert
    assert_eq!(outcome.commit_message, "Add change");
}

#[tokio::test]
async fn commit_fallback_cannot_reset_an_exhausted_provider_budget() {
    // Arrange
    let mut git_client = MockGitClient::new();
    git_client
        .expect_is_worktree_clean()
        .once()
        .returning(|_| Box::pin(async { Ok(false) }));
    git_client
        .expect_diff()
        .once()
        .returning(|_, _| Box::pin(async { Ok("+change".into()) }));
    git_client
        .expect_has_commits_since()
        .once()
        .returning(|_, _| Box::pin(async { Ok(false) }));
    git_client.expect_diff_changed_files().never();
    let mut client = MockRunClient::new();
    client.expect_submit().once().returning(|request| {
        let budget = request.provider_call_budget.expect("shared budget");
        for _ in 0..COMMIT_MESSAGE_MAX_PROVIDER_CALLS {
            budget.consume()?;
        }
        Err(OneShotError::new("Input exceeds the maximum length"))
    });
    // Act
    let result = SessionTaskService::commit_session_changes(
        (&git_client, Arc::new(MockCommitHookRunner::new())),
        Path::new("project"),
        UNPUBLISHED,
        (
            model_fixture::codex_selection(),
            ReasoningLevel::Low,
            SpeedMode::Normal,
        ),
        &client,
        false,
        &Mutex::new(SessionTranscript::default()),
    )
    .await;
    // Assert
    assert!(
        result
            .err()
            .expect("budget exhausted")
            .to_string()
            .contains("provider call limit")
    );
}

#[tokio::test]
async fn oversized_rendered_commit_prompt_is_rejected_before_provider_submission() {
    // Arrange
    let client = MockRunClient::new();
    // Act
    let result = SessionTaskService::generate_session_commit_message_with_client(
        Path::new("."),
        (
            model_fixture::codex_selection(),
            ReasoningLevel::Low,
            SpeedMode::Normal,
        ),
        "+change",
        (
            None,
            &"user request".repeat(10_000),
            &ag_contracts::ProviderCallBudget::new(8),
        ),
        &client,
        (false, None),
        CommitPromptEvidence {
            fallback: false,
            follow_up: false,
        },
    )
    .await;
    // Assert
    assert!(
        result
            .expect_err("prompt budget")
            .to_string()
            .contains("commit prompt budget")
    );
}

/// Generates a commit message from the model answer `answer`, for a node's
/// task worktree when `node_worktree` names one.
async fn generated_message(answer: &'static str, node_worktree: Option<&str>) -> String {
    let mut client = MockRunClient::new();
    client
        .expect_submit()
        .once()
        .returning(move |_| Ok(one_shot_submission(answer, 0, 0)));

    SessionTaskService::generate_session_commit_message_with_client(
        Path::new("."),
        (
            model_fixture::codex_selection(),
            ReasoningLevel::Low,
            SpeedMode::Normal,
        ),
        "+change",
        (
            None,
            "{}",
            &ag_contracts::ProviderCallBudget::new(COMMIT_MESSAGE_MAX_PROVIDER_CALLS),
        ),
        &client,
        (true, node_worktree),
        CommitPromptEvidence {
            fallback: false,
            follow_up: false,
        },
    )
    .await
    .expect("message")
}

#[tokio::test]
async fn a_node_commit_message_is_cleaned_before_the_host_trailer_and_a_session_one_is_not() {
    // Arrange
    let answer = "Fix #12 for @alice\n\nSee GH-3";

    // Act
    let node = generated_message(answer, Some("a1b2c3d4e5f6")).await;
    let again = generated_message("Fix # 12 for @ alice\n\nSee GH- 3", Some("a1b2c3d4e5f6")).await;
    let session = generated_message(answer, None).await;
    let emptied = generated_message("\u{200b}", Some("a1b2c3d4e5f6")).await;
    let spelled = generated_message("\u{200b}", Some("GH-12345")).await;

    // Assert
    assert_eq!(
        node,
        format!(
            "Fix # 12 for @ alice\n\nSee GH- 3\n\n{SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER}"
        )
    );
    assert_eq!(again, node, "a later turn does not break it twice");
    assert_eq!(
        session,
        format!("{answer}\n\n{SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER}")
    );
    assert_eq!(
        emptied,
        format!("Update node a1b2c3d4\n\n{SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER}")
    );
    assert_eq!(
        spelled,
        format!("Update node GH- 12345\n\n{SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER}")
    );
}

#[tokio::test]
async fn a_node_commit_amends_its_one_commit_against_the_base_commit() {
    // Arrange
    let base_commit = "0123456789abcdef0123456789abcdef01234567";
    let mut git_client = MockGitClient::new();
    git_client
        .expect_is_worktree_clean()
        .once()
        .returning(|_| Box::pin(async { Ok(false) }));
    git_client
        .expect_diff()
        .once()
        .withf(move |_, base| base == base_commit)
        .returning(|_, _| Box::pin(async { Ok("+change".into()) }));
    git_client
        .expect_has_commits_since()
        .once()
        .returning(|_, _| Box::pin(async { Ok(true) }));
    git_client
        .expect_head_commit_message()
        .once()
        .returning(|_| {
            Box::pin(async {
                Ok(Some(format!(
                    "Fix # 12\n\n{SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER}"
                )))
            })
        });
    git_client
        .expect_commit_all_preserving_single_commit()
        .once()
        .withf(move |_, base, message, _, _| base == base_commit && message == "Fix # 12")
        .returning(|_, _, _, _, _| Box::pin(async { Ok(()) }));
    git_client
        .expect_head_short_hash()
        .once()
        .returning(|_| Box::pin(async { Ok("abc123".into()) }));
    let mut client = MockRunClient::new();
    client
        .expect_submit()
        .once()
        .returning(|_| Ok(one_shot_submission("Fix #12", 0, 0)));

    // Act
    let outcome = SessionTaskService::commit_session_changes(
        (&git_client, Arc::new(MockCommitHookRunner::new())),
        Path::new("project"),
        SessionCommitMode::Node {
            base_commit,
            worktree_id: "a1b2c3d4e5f6",
            identity: None,
        },
        (
            model_fixture::codex_selection(),
            ReasoningLevel::Low,
            SpeedMode::Normal,
        ),
        &client,
        false,
        &Mutex::new(SessionTranscript::default()),
    )
    .await
    .expect("commit should succeed");

    // Assert
    assert_eq!(outcome.commit_message, "Fix # 12");
    assert!(!outcome.is_follow_up);
}

#[test]
fn a_node_commit_message_is_clean_only_in_the_form_the_host_commits() {
    // Arrange: at the cleaner's bound, only the trailer's removal keeps the
    // message whole.
    let trailer = SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER;
    let at_bound = format!("Add api\n\n{}", "x".repeat(4_000 - "Add api\n\n".len()));
    let cases = [
        ("Add api".to_string(), true),
        (format!("Add api\n\n{trailer}"), true),
        (format!("{at_bound}\n\n{trailer}"), true),
        (format!("Add api\n\n{trailer}\n\nSee the notes"), true),
        (format!("Fix #12\n\n{trailer}"), false),
        (format!("Add api\n{trailer}"), false),
        (format!("{at_bound}y"), false),
        (String::new(), false),
        // The trailer alone is harmless text in its own cleaned form.
        (trailer.to_string(), true),
    ];

    for (message, clean) in cases {
        // Act
        let judged = is_clean_node_commit_message(&message);

        // Assert
        assert_eq!(judged, clean, "{:?}", &message[..message.len().min(40)]);
    }
}

#[tokio::test]
/// Verifies a hook that cannot run for want of a tool ends auto-commit at
/// once as an environment problem, without spending an assistance attempt.
async fn test_handle_auto_commit_reports_a_missing_hook_tool_at_once() {
    // Arrange
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_is_worktree_clean()
        .times(1)
        .returning(|_| Box::pin(async { Ok(false) }));
    mock_git_client
        .expect_diff()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok("+pending change".to_string()) }));
    mock_git_client
        .expect_has_commits_since()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(false) }));
    mock_git_client
        .expect_commit_all_preserving_single_commit()
        .times(1)
        .returning(|_, _, _, _, _| {
            Box::pin(async {
                Err(GitError::CommandFailed {
                    command: ag_git::PRE_COMMIT_HOOK_LABEL.to_string(),
                    stderr: "sh: 1: prek: not found\nsecond line".to_string(),
                })
            })
        });
    let mut run_client = MockRunClient::new();
    // Only the commit message is generated: no assistance run follows.
    run_client.expect_submit().times(1).returning(|request| {
        assert!(
            request
                .prompt
                .contains("Generate the canonical session commit message")
        );

        Ok(one_shot_submission("Preserve pending changes", 0, 0))
    });
    let database = AppRepositories::in_memory().await.expect("db should open");
    insert_review_session(&database, model_fixture::CODEX_MODEL.as_str()).await;
    let (app_event_tx, _app_event_rx) = mpsc::unbounded_channel();
    let context = AssistContext {
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        commit_hooks: Arc::new(MockCommitHookRunner::new()),
        harness_models: HarnessModels::default(),
        child_pid: Arc::new(Mutex::new(None)),
        db: database.clone(),
        folder: PathBuf::from("project"),
        git_client: Arc::new(mock_git_client),
        id: "session-id".to_string(),
        node_commit: None,
        run_client: Arc::new(run_client),
        session_agent: model_fixture::codex_selection(),
        session_update_versions: Arc::default(),
        transcript: Arc::new(Mutex::new(SessionTranscript::default())),
    };

    // Act
    let outcome = SessionTaskService::handle_auto_commit(context, AutoCommitBase::Session).await;

    // Assert
    assert!(matches!(
        outcome,
        AutoCommitOutcome::Failed { summary }
            if summary == "the `pre-commit` hook cannot run here, which is an environment \
                problem: sh: 1: prek: not found"
    ));
    let messages = database
        .sessions()
        .load_session_messages("session-id")
        .await
        .expect("persisted messages should load");
    assert_eq!(messages.len(), 1);
    assert!(messages[0].content.contains(
        "[Commit Error] Auto-commit blocked: the `pre-commit` hook cannot run here, which is an \
         environment problem. Install the tool the hook runs"
    ));
}
