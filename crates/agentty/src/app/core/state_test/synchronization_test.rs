//! `App` project sync, merge queue, and merged-session reconciliation unit
//! tests.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_forge as forge;
use app::branch_publish::detected_forge_kind_from_git_push_error;
use app::review::ReviewCacheEntry;
use app::sync;
use session::{SyncMainOutcome, SyncSessionStartError};
use tempfile::tempdir;

use super::super::{App, SyncReviewRequestTaskResult};
use super::support::{
    apply_next_session_diff, assert_synchronous_fork_is_ready_with_history,
    insert_review_session_with_data_dir, insert_test_ready_review, install_mock_git_client,
    merged_review_request_status_update, new_test_app_with_database_pool,
    new_test_app_with_selected_session, persist_selected_session, session_creation_resources,
    successful_manual_sync, successful_manual_sync_completion, test_prompt_mode_snapshot,
    test_turn_applied_state,
};
use crate::app;
use crate::app::branch_publish::{BranchPublishActionUpdate, BranchPublishTaskSuccess};
use crate::app::core::event::{AppEvent, AppEventBatch};
use crate::app::test_support::diff_content_hash;
use crate::app::{AppError, session};
use crate::domain::agent::AgentModel;
use crate::domain::composer::PromptAttachment;
use crate::domain::question::QuestionItem;
use crate::domain::session::{
    ForgeKind, PublishedBranchSyncStatus, ReviewRequest, ReviewRequestState, ReviewRequestSummary,
    SessionFollowUpTask, SessionHandles, SessionId, Status,
};
use crate::domain::session_message::SessionMessageKind;
use crate::domain::transient_message::TransientMessageSlot;
use crate::infra::db::AppRepositories;
use crate::infra::tmux::MockTmuxClient;
use crate::presentation::app_mode::AppMode;

#[test]
fn sync_push_auth_error_detects_github_from_prompt_url() {
    // Arrange
    let detail =
        "Git push failed: fatal: could not read Password for 'https://github.com/team/project': \
         terminal prompts disabled\nConfigured remotes:\n  github.com";

    // Act
    let forge_kind = detected_forge_kind_from_git_push_error(detail);

    // Assert
    assert_eq!(forge_kind, Some(forge::ForgeKind::GitHub));
}

#[test]
fn sync_push_auth_error_prefers_github_when_fallback_markers_are_ambiguous() {
    // Arrange
    let detail = "Git push failed: authentication failed. Configure remotes:\n  github.com";

    // Act
    let forge_kind = detected_forge_kind_from_git_push_error(detail);

    // Assert
    assert_eq!(forge_kind, Some(forge::ForgeKind::GitHub));
}

#[tokio::test]
async fn merged_session_rejects_unlaunched_follow_up_task() {
    // Arrange
    let mut app = crate::test_support::new_test_app_with_tmux_client_without_retained_base_dir(
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    let mut source_session =
        crate::test_support::session_fixture_with_folder(PathBuf::from("/tmp/source-session"));
    source_session.status = Status::Merged;
    source_session.follow_up_tasks = vec![SessionFollowUpTask {
        id: 1,
        launched_session_id: None,
        position: 0,
        text: "Must wait for local merge integration.".to_string(),
    }];
    app.sessions.push_session(source_session);

    // Act
    let action = app.sessions.selected_follow_up_task_action("session-1");
    let reply_enqueued = app.reply("session-1", "must stay read-only").await;
    let result = app
        .launch_or_open_selected_follow_up_task("session-1")
        .await;

    // Assert
    assert_eq!(action, None);
    assert!(!reply_enqueued);
    assert!(matches!(
        result,
        Err(AppError::Workflow(message))
            if message == "Merged sessions cannot launch new follow-up tasks"
    ));
    assert_eq!(app.sessions.sessions().len(), 1);
}

#[tokio::test]
async fn superseded_project_sync_completions_do_not_reconcile_session_state() {
    // Arrange
    let (mut app, _pool, _base_dir) = new_test_app_with_database_pool().await;
    let project_id = app.active_project_id();
    let session_id = "superseded-sync-session";
    app.services
        .db()
        .sessions()
        .insert_session(
            session_id,
            AgentModel::Gemini38Flash.as_str(),
            "main",
            &Status::Review.to_string(),
            project_id,
        )
        .await
        .expect("failed to insert review session");
    let session_folder_name = session_id.chars().take(8).collect::<String>();
    fs::create_dir_all(app.services.base_path().join(session_folder_name))
        .expect("failed to create session dir");
    app.refresh_sessions_now().await;
    app.latest_project_sync_operation_ids.insert(project_id, 2);
    app.set_project_sync_status(sync::ProjectSyncStatus {
        context: sync::ProjectSyncContext {
            default_branch: "main".to_string(),
            operation_id: 2,
            project_id,
            project_name: "agentty".to_string(),
        },
        phase: sync::ProjectSyncPhase::Running,
    });
    let mut stale_completion = successful_manual_sync_completion(project_id, "main", 1);
    stale_completion.review_request_updates = vec![sync::SyncMainReviewUpdate {
        result: Ok(SyncReviewRequestTaskResult {
            attention: None,
            outcome: session::SyncReviewRequestOutcome::Closed {
                display_id: "#42".to_string(),
            },
            summary: None,
        }),
        session_id: session_id.into(),
    }];

    // Act
    app.apply_app_events(AppEvent::SyncMainCompleted {
        completion: stale_completion.clone(),
    })
    .await;
    app.pending_project_sync_completions
        .insert(project_id, stale_completion);
    app.apply_pending_project_sync_completion(project_id).await;

    // Assert
    let session = app
        .sessions
        .sessions()
        .iter()
        .find(|session| session.id == session_id)
        .expect("session should remain loaded");
    assert_eq!(session.status, Status::Review);
    assert!(matches!(
        app.active_project_sync_status(),
        Some(sync::ProjectSyncStatus {
            context,
            phase: sync::ProjectSyncPhase::Running,
        }) if context.operation_id == 2
    ));
}

#[tokio::test]
async fn externally_merged_helpers_ignore_missing_session_runtime_state() {
    // Arrange
    let mut app = crate::test_support::new_test_app_with_tmux_client_without_retained_base_dir(
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    app.sessions.push_session(
        crate::test_support::SessionFixtureBuilder::new()
            .id("snapshot-only")
            .status(Status::Merged)
            .build(),
    );

    // Act
    let record_result = app
        .record_externally_merged_session("snapshot-only", None)
        .await;
    app.complete_externally_merged_session("missing").await;
    app.complete_externally_merged_session("snapshot-only")
        .await;

    // Assert
    assert_eq!(record_result, None);
    assert_eq!(
        app.sessions
            .session_or_err("snapshot-only")
            .expect("expected snapshot-only session")
            .status,
        Status::Merged
    );
}

#[tokio::test]
async fn restore_queued_session_to_review_only_restores_queued_sessions_with_handles() {
    // Arrange
    let (mut app, _pool, _base_dir) = new_test_app_with_database_pool().await;
    insert_review_session_with_data_dir(&app, "queued-session").await;
    insert_review_session_with_data_dir(&app, "review-session").await;
    app.refresh_sessions_now().await;
    crate::test_support::set_session_status_for_test(&mut app, "queued-session", Status::Queued);
    app.sessions.push_session(
        crate::test_support::SessionFixtureBuilder::new()
            .id("snapshot-only")
            .status(Status::Queued)
            .build(),
    );
    let handle_status = |app: &App, session_id: &str| {
        *app.sessions
            .session_handles_or_err(session_id)
            .expect("expected session handles")
            .status
            .lock()
            .expect("status lock poisoned")
    };

    // Act
    app.restore_queued_session_to_review("review-session").await;
    app.restore_queued_session_to_review("snapshot-only").await;
    app.restore_queued_session_to_review("queued-session").await;

    // Assert
    assert_eq!(handle_status(&app, "review-session"), Status::Review);
    assert_eq!(handle_status(&app, "queued-session"), Status::Review);
    assert_eq!(
        app.sessions
            .session_for_id("snapshot-only")
            .expect("snapshot should remain loaded")
            .status,
        Status::Queued
    );
}

#[tokio::test]
async fn merge_queue_drain_skips_failed_entries_when_not_stopping_on_failure() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    app.sessions.push_session(
        crate::test_support::SessionFixtureBuilder::new()
            .id("unmergeable")
            .status(Status::Queued)
            .build(),
    );
    app.merge_queue.enqueue("unmergeable".into());

    // Act
    let result = app.start_next_merge_from_queue(false).await;

    // Assert
    assert!(result.is_ok());
    assert!(!app.merge_queue.has_active());
    assert!(!app.merge_queue.is_queued_or_active("unmergeable"));
}

/// Verifies the queue follows the active merge's live handle, which outlives
/// the session list when the terminal shows another project.
#[tokio::test]
async fn merge_queue_progress_reads_the_active_session_status_from_its_live_handle() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    app.sessions.session_handles_mut().insert(
        SessionId::from("active-merge"),
        SessionHandles::new(Status::Merging),
    );
    app.merge_queue.set_active("active-merge".into());
    let session_ids = HashSet::from([SessionId::from("active-merge")]);
    let unloaded_previous_session_states = HashMap::new();

    // Act
    app.handle_merge_queue_progress(&session_ids, &unloaded_previous_session_states)
        .await;
    let still_merging = app.merge_queue.is_queued_or_active("active-merge");
    crate::test_support::set_session_status_for_test(&mut app, "active-merge", Status::Review);
    app.handle_merge_queue_progress(&session_ids, &unloaded_previous_session_states)
        .await;

    // Assert
    assert!(still_merging);
    assert!(!app.merge_queue.has_active());
}

#[tokio::test]
async fn merge_session_rejects_queueing_when_live_status_cannot_enter_the_queue() {
    // Arrange
    let (mut app, _pool, _base_dir) = new_test_app_with_database_pool().await;
    insert_review_session_with_data_dir(&app, "queued-session").await;
    app.refresh_sessions_now().await;
    *app.sessions
        .session_handles_or_err("queued-session")
        .expect("expected session handles")
        .status
        .lock()
        .expect("status lock poisoned") = Status::Draft;
    app.merge_queue.set_active("active-merge".into());

    // Act
    let result = app.merge_session("queued-session").await;

    // Assert
    assert_eq!(
        result.map_err(|error| error.to_string()),
        Err("Invalid status transition to Queued".to_string())
    );
    assert!(!app.merge_queue.is_queued_or_active("queued-session"));
}

#[tokio::test]
async fn pre_commit_hook_warning_reports_only_missing_hooks() {
    // Arrange
    crate::test_support::enable_tracing_log_fallback();
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    let mut mock_git_client = ag_git::MockGitClient::new();
    mock_git_client
        .expect_find_git_repo_root()
        .times(3)
        .returning(|path| Box::pin(async move { Some(path) }));
    let check_results = std::sync::Mutex::new(std::collections::VecDeque::from([
        Ok(()),
        Err(ag_git::GitError::PreCommitHookMissing {
            config_file: ".pre-commit-config.yaml".to_string(),
        }),
        Err(ag_git::GitError::OutputParse("unreadable hook".to_string())),
    ]));
    mock_git_client
        .expect_check_pre_commit_hook_ready()
        .times(3)
        .returning(move |_| {
            let result = check_results
                .lock()
                .expect("check results lock")
                .pop_front()
                .expect("one result per call");
            Box::pin(async move { result })
        });
    install_mock_git_client(&mut app, mock_git_client);

    // Act
    let ready_warning = app.pre_commit_hook_warning().await;
    let missing_warning = app.pre_commit_hook_warning().await;
    let failed_check_warning = app.pre_commit_hook_warning().await;

    // Assert
    assert_eq!(ready_warning, None);
    assert!(
        missing_warning
            .expect("missing hook should warn")
            .contains("`.pre-commit-config.yaml`")
    );
    assert_eq!(failed_check_warning, None);
}

#[tokio::test]
async fn project_sync_reports_undetected_default_branch() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app().await;
    let mut sync_main_runner = crate::app::test_support::MockSyncMainRunner::new();
    sync_main_runner
        .expect_start_sync_main()
        .times(1)
        .returning(|_, _, _, _| {});
    app.sync_main_runner = Arc::new(sync_main_runner);
    let mut sync_context = app.sync_handle.context_snapshot();
    sync_context.project_branch_name = None;
    app.sync_handle.publish_context(sync_context);

    // Act
    app.start_sync_main();

    // Assert
    assert_eq!(
        app.active_project_sync_status()
            .map(|status| status.context.default_branch.as_str()),
        Some("not detected")
    );
}

#[tokio::test]
async fn open_session_ignores_unknown_sessions_and_restores_question_mode() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    let questions = vec![QuestionItem::new("Which branch?")];
    app.sessions.push_session(
        crate::test_support::SessionFixtureBuilder::new()
            .id("question-session")
            .status(Status::Question)
            .questions(questions.clone())
            .build(),
    );
    app.mode = AppMode::List;

    // Act
    app.open_session("missing-session");
    let mode_is_list_after_missing = matches!(app.mode, AppMode::List);
    app.open_session("question-session");

    // Assert
    assert!(mode_is_list_after_missing);
    assert!(matches!(
        &app.mode,
        AppMode::Question { session_id, questions: mode_questions, .. }
            if session_id.as_str() == "question-session" && *mode_questions == questions
    ));
    assert_eq!(app.sessions.selected_session_index(), Some(0));
}

#[tokio::test]
async fn stale_project_sync_completion_does_not_replace_newer_deferred_completion() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    let inactive_project_id = app.active_project_id() + 1;
    app.latest_project_sync_operation_ids
        .insert(inactive_project_id, 2);
    let mut newer_completion = successful_manual_sync_completion(inactive_project_id, "main", 2);
    newer_completion.operation.operation_id = 2;
    app.pending_project_sync_completions
        .insert(inactive_project_id, newer_completion);

    // Act
    app.apply_app_events(successful_manual_sync(inactive_project_id, "main", 1))
        .await;

    // Assert
    assert!(matches!(
        app.pending_project_sync_completions
            .get(&inactive_project_id),
        Some(sync::SyncMainCompletion { operation, .. })
            if operation.operation_id == 2
    ));
}

#[tokio::test]
async fn project_sync_completion_preserves_the_active_navigation_mode() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    let project_id = app.active_project_id();
    app.set_project_sync_status(sync::ProjectSyncStatus {
        context: sync::ProjectSyncContext {
            default_branch: "main".to_string(),
            operation_id: 1,
            project_id,
            project_name: "agentty".to_string(),
        },
        phase: sync::ProjectSyncPhase::Running,
    });
    app.mode = AppMode::ProjectSwitcher {
        selected_option_index: 0,
    };

    // Act
    app.apply_app_events(successful_manual_sync(project_id, "main", 2))
        .await;

    // Assert
    assert!(matches!(
        app.mode,
        AppMode::ProjectSwitcher {
            selected_option_index: 0
        }
    ));
    assert!(matches!(
        app.active_project_sync_status().map(|status| &status.phase),
        Some(sync::ProjectSyncPhase::Complete {
            pulled_commits: Some(2),
            ..
        })
    ));
    assert!(
        app.project_sync_status_expirations
            .contains_key(&project_id)
    );
}

#[tokio::test]
async fn project_sync_terminal_status_expires_at_its_deadline() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    let project_id = app.active_project_id();
    app.set_project_sync_status(sync::ProjectSyncStatus {
        context: sync::ProjectSyncContext {
            default_branch: "main".to_string(),
            operation_id: 1,
            project_id,
            project_name: "agentty".to_string(),
        },
        phase: sync::ProjectSyncPhase::Running,
    });
    let before_completion = app.services.clock().now_instant();
    app.apply_app_events(successful_manual_sync(project_id, "main", 2))
        .await;
    let after_completion = app.services.clock().now_instant();
    let expires_at = *app
        .project_sync_status_expirations
        .get(&project_id)
        .expect("terminal sync status should have an expiry");

    // Assert
    assert!(
        (before_completion + Duration::from_secs(10)..=after_completion + Duration::from_secs(10))
            .contains(&expires_at)
    );

    // Act
    app.expire_project_sync_status(
        expires_at
            .checked_sub(Duration::from_millis(1))
            .expect("sync status expiry should be after the monotonic clock origin"),
    );

    // Assert
    assert!(app.active_project_sync_status().is_some());

    // Act
    app.clear_redraw();
    app.expire_project_sync_status(expires_at);

    // Assert
    assert!(app.project_sync_statuses.is_empty());
    assert!(app.project_sync_status_expirations.is_empty());
    assert!(app.needs_redraw());
}

#[tokio::test]
async fn project_sync_running_status_has_no_expiry() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app().await;
    let mut sync_main_runner = crate::app::test_support::MockSyncMainRunner::new();
    sync_main_runner
        .expect_start_sync_main()
        .times(1)
        .returning(|_, _, _, _| {});
    app.sync_main_runner = Arc::new(sync_main_runner);

    // Act
    app.start_sync_main();
    let future = app.services.clock().now_instant() + Duration::from_secs(60);
    app.expire_project_sync_status(future);

    // Assert
    assert!(matches!(
        app.active_project_sync_status().map(|status| &status.phase),
        Some(sync::ProjectSyncPhase::Running)
    ));
    assert!(app.project_sync_status_expirations.is_empty());
}

#[tokio::test]
async fn project_sync_completion_applies_captured_review_updates() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    let project_id = app.active_project_id();
    let operation = sync::ProjectSyncContext {
        default_branch: "main".to_string(),
        operation_id: 1,
        project_id,
        project_name: "agentty".to_string(),
    };
    app.set_project_sync_status(sync::ProjectSyncStatus {
        context: operation.clone(),
        phase: sync::ProjectSyncPhase::Running,
    });
    app.latest_project_sync_operation_ids.insert(project_id, 1);
    let mut completion = successful_manual_sync_completion(project_id, "main", 2);
    completion.review_request_updates = vec![sync::SyncMainReviewUpdate {
        result: Ok(SyncReviewRequestTaskResult {
            attention: None,
            outcome: session::SyncReviewRequestOutcome::NoReviewRequest,
            summary: None,
        }),
        session_id: "missing-session".into(),
    }];

    // Act
    app.apply_app_events(AppEvent::SyncMainCompleted { completion })
        .await;

    // Assert
    assert!(matches!(
        app.active_project_sync_status().map(|status| &status.phase),
        Some(sync::ProjectSyncPhase::Complete { .. })
    ));
}

#[tokio::test]
async fn project_sync_blocks_only_base_checkout_operations_for_its_project() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app().await;
    let session_id = app
        .create_session()
        .await
        .expect("session should be created before sync");
    let project_id = app.active_project_id();
    app.set_project_sync_status(sync::ProjectSyncStatus {
        context: sync::ProjectSyncContext {
            default_branch: "main".to_string(),
            operation_id: 1,
            project_id,
            project_name: "agentty".to_string(),
        },
        phase: sync::ProjectSyncPhase::Running,
    });
    let session = app
        .sessions
        .state_mut()
        .session_mut_for_id(&session_id)
        .expect("session should remain loaded");
    session.is_draft = true;
    session.status = Status::Draft;
    insert_test_ready_review(&mut app, &session_id);

    // Act
    let create_result = app.create_session().await;
    let draft_result = app.create_draft_session().await;
    let start_result = app.start_session(&session_id, "continue").await;
    let staged_start_result = app.start_staged_session(&session_id).await;
    let merge_result = app.merge_session(&session_id).await;
    let rebase_result = app.rebase_session(&session_id).await;
    let unrelated_project_result = app.ensure_project_checkout_available(project_id + 1);

    // Assert
    for result in [
        create_result.map(|_| ()),
        draft_result.map(|_| ()),
        start_result,
        staged_start_result,
        merge_result,
        rebase_result,
    ] {
        assert!(matches!(
            result,
            Err(AppError::Workflow(message))
                if message.contains("is synchronizing `main`")
        ));
    }
    assert!(unrelated_project_result.is_ok());
    assert!(app.review_cache.contains_key(session_id.as_str()));
}

#[tokio::test]
async fn project_sync_completion_reconciles_after_switching_back_to_its_project() {
    // Arrange
    let first_project_dir = tempdir().expect("failed to create first project dir");
    let second_project_dir = tempdir().expect("failed to create second project dir");
    fs::create_dir_all(first_project_dir.path().join(".git")).expect("first repository marker");
    fs::create_dir_all(second_project_dir.path().join(".git")).expect("second repository marker");
    let first_project_path = first_project_dir.path().to_path_buf();
    let database = AppRepositories::in_memory().await.expect("db should open");
    let first_project_id = database
        .projects()
        .upsert_project(&first_project_path.to_string_lossy(), None)
        .await
        .expect("failed to insert first project");
    let second_project_id = database
        .projects()
        .upsert_project(&second_project_dir.path().to_string_lossy(), None)
        .await
        .expect("failed to insert second project");
    database
        .settings()
        .set_active_project_id(first_project_id)
        .await
        .expect("failed to persist initial active project");
    let mut app = App::new_with_clients(
        first_project_path.clone(),
        first_project_path,
        None,
        database,
        crate::test_support::test_app_clients(),
    )
    .await
    .expect("failed to build app");
    app.set_project_sync_status(sync::ProjectSyncStatus {
        context: sync::ProjectSyncContext {
            default_branch: "main".to_string(),
            operation_id: 1,
            project_id: first_project_id,
            project_name: "first".to_string(),
        },
        phase: sync::ProjectSyncPhase::Running,
    });
    app.switch_project(second_project_id)
        .await
        .expect("failed to switch away from syncing project");

    // Act
    app.apply_app_events(successful_manual_sync(first_project_id, "main", 3))
        .await;
    let was_deferred = app
        .pending_project_sync_completions
        .contains_key(&first_project_id);
    let is_shown_in_other_project = app.active_project_sync_status().is_some();
    app.switch_project(first_project_id)
        .await
        .expect("failed to switch back to synced project");

    // Assert
    assert!(was_deferred);
    assert!(!is_shown_in_other_project);
    assert!(
        !app.pending_project_sync_completions
            .contains_key(&first_project_id)
    );
    assert!(matches!(
        app.active_project_sync_status().map(|status| &status.phase),
        Some(sync::ProjectSyncPhase::Complete {
            pulled_commits: Some(3),
            ..
        })
    ));
}

#[tokio::test]
async fn project_syncs_run_concurrently_across_projects_and_coalesce_duplicates() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app().await;
    let first_project_id = app.active_project_id();
    let second_project_id = first_project_id + 1;
    let started_project_ids = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured_project_ids = Arc::clone(&started_project_ids);
    let mut sync_main_runner = crate::app::test_support::MockSyncMainRunner::new();
    sync_main_runner
        .expect_start_sync_main()
        .times(2)
        .returning(move |_, operation, _, _| {
            captured_project_ids
                .lock()
                .expect("started project ids lock should remain available")
                .push(operation.project_id);
        });
    app.sync_main_runner = Arc::new(sync_main_runner);

    app.start_sync_main();
    let mut second_project_context = app.sync_handle.context_snapshot();
    second_project_context.project_id = second_project_id;
    second_project_context.project_name = "second-project".to_string();
    app.sync_handle.publish_context(second_project_context);

    // Act
    app.start_sync_main();
    app.start_sync_main();
    let second_checkout_result = app.ensure_project_checkout_available(second_project_id);
    app.apply_app_events(successful_manual_sync(first_project_id, "main", 1))
        .await;

    // Assert
    assert_eq!(
        *started_project_ids
            .lock()
            .expect("started project ids lock should remain available"),
        vec![first_project_id, second_project_id]
    );
    assert!(second_checkout_result.is_err());
    assert!(matches!(
        app.active_project_sync_status(),
        Some(sync::ProjectSyncStatus {
            context,
            phase: sync::ProjectSyncPhase::Complete { .. },
        }) if context.project_id == first_project_id
    ));
    assert!(matches!(
        app.project_sync_statuses.get(&second_project_id),
        Some(sync::ProjectSyncStatus {
            phase: sync::ProjectSyncPhase::Running,
            ..
        })
    ));
}

#[tokio::test]
async fn project_sync_is_blocked_while_merge_work_is_pending() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app().await;
    let project_id = app.active_project_id();
    let mut sync_main_runner = crate::app::test_support::MockSyncMainRunner::new();
    sync_main_runner.expect_start_sync_main().times(0);
    app.sync_main_runner = Arc::new(sync_main_runner);
    app.merge_queue.enqueue("pending-merge".into());

    // Act
    app.start_sync_main();

    // Assert
    assert!(app.merge_queue.is_queued_or_active("pending-merge"));
    assert!(matches!(
        app.active_project_sync_status().map(|status| &status.phase),
        Some(sync::ProjectSyncPhase::Blocked { message })
            if message.contains("merge is active or queued")
    ));
    assert!(
        app.project_sync_status_expirations
            .contains_key(&project_id)
    );
}

#[tokio::test]
async fn terminal_project_sync_steps_advance_the_remote_revision() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app().await;
    let mut sync_main_runner = crate::app::test_support::MockSyncMainRunner::new();
    sync_main_runner
        .expect_start_sync_main()
        .times(2)
        .returning(|_, _, _, _| {});
    app.sync_main_runner = Arc::new(sync_main_runner);
    let mut revisions = crate::app::test_support::start_fake_remote_control(&mut app).await;
    // Each step ends with the check the foreground cycle makes.
    let mut revision = move |app: &mut App| {
        app.publish_reported_state_changes();

        *revisions.borrow_and_update()
    };
    let initial_revision = revision(&mut app);
    let first_project_context = app.sync_handle.context_snapshot();
    let second_project_id = app.active_project_id() + 1;

    // Act: a started sync, a duplicate, and a sync of another project that
    // devices do not see.
    app.start_sync_main();
    let after_start = revision(&mut app);
    app.start_sync_main();
    let after_duplicate = revision(&mut app);
    let mut second_project_context = first_project_context.clone();
    second_project_context.project_id = second_project_id;
    second_project_context.project_name = "second-project".to_string();
    app.sync_handle.publish_context(second_project_context);
    app.start_sync_main();
    let after_other_start = revision(&mut app);
    // A merge now blocks a new sync of the second project, which devices do
    // not see, and then one of the active project, which they do.
    app.project_sync_statuses.remove(&second_project_id);
    app.merge_queue.enqueue("pending-merge".into());
    app.start_sync_main();
    let after_other_blocked = revision(&mut app);
    app.sync_handle.publish_context(first_project_context);
    app.project_sync_statuses.clear();
    app.start_sync_main();
    let after_active_blocked = revision(&mut app);

    // Assert
    assert_eq!(after_start, initial_revision + 1);
    assert_eq!(after_duplicate, after_start);
    assert_eq!(after_other_start, after_start);
    assert_eq!(after_other_blocked, after_start);
    assert_eq!(after_active_blocked, after_start + 1);
}

#[tokio::test]
async fn programmatic_project_sync_is_refused_while_merge_work_is_pending() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app_with_confirmed_origin().await;
    let mut sync_main_runner = crate::app::test_support::MockSyncMainRunner::new();
    sync_main_runner.expect_start_sync_main().times(0);
    app.sync_main_runner = Arc::new(sync_main_runner);
    app.merge_queue.enqueue("pending-merge".into());
    let blocked_message = "a merge is active or queued; try again after it finishes";
    let service = app.session_service();
    let mut revisions = app.remote_control.subscribe_revisions();
    let initial_revision = *revisions.borrow_and_update();

    // Act
    let synced = app
        .drive_session_request({
            let service = service.clone();
            async move { service.sync_project().await }
        })
        .await;
    let blocked = app
        .drive_session_request(async move { service.project_status().await })
        .await
        .map(|project| project.sync.map(|sync| sync.phase));

    // Assert
    assert_eq!(
        synced,
        Err(ag_session::SessionError::Operation(format!(
            "Sync is blocked: {blocked_message}"
        )))
    );
    assert_eq!(
        blocked,
        Ok(Some(ag_session::HostProjectSyncPhase::Blocked {
            message: blocked_message.to_string(),
        }))
    );
    assert!(*revisions.borrow_and_update() > initial_revision);
}

#[tokio::test]
async fn merge_queue_drain_ignores_syncs_of_other_projects() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app().await;
    app.set_project_sync_status(sync::ProjectSyncStatus {
        context: sync::ProjectSyncContext {
            default_branch: "main".to_string(),
            operation_id: 1,
            project_id: app.active_project_id() + 1,
            project_name: "second-project".to_string(),
        },
        phase: sync::ProjectSyncPhase::Running,
    });
    app.merge_queue.enqueue("missing-merge".into());

    // Act
    app.resume_base_checkout_work().await;

    // Assert
    assert!(!app.merge_queue.is_queued_or_active("missing-merge"));
}

#[tokio::test]
async fn failed_synchronous_fork_rolls_back_snapshot_and_workspace() {
    // Arrange
    let (mut app, directory, pool) = crate::test_support::new_git_test_app_with_pool().await;
    let source_id = app.create_session().await.expect("source");
    crate::test_support::set_session_status_for_test(&mut app, &source_id, Status::Review);
    for (kind, text) in [
        (SessionMessageKind::UserPrompt, "Source question"),
        (SessionMessageKind::AssistantAnswer, "Source answer"),
    ] {
        app.services
            .db()
            .sessions()
            .append_session_message(&source_id, kind, text)
            .await
            .expect("source history");
    }
    let original_messages = app
        .services
        .db()
        .sessions()
        .load_session_messages(&source_id)
        .await
        .expect("source messages");
    let original_resources = session_creation_resources(directory.path()).await;
    sqlx::query(
        "CREATE TRIGGER reject_ready BEFORE UPDATE OF state ON session_preparation WHEN NEW.state \
         = 'ready' BEGIN SELECT RAISE(ABORT, 'preparation rejected'); END",
    )
    .execute(&pool)
    .await
    .expect("reject after checkout");

    for _attempt in 0..2 {
        // Act
        let result = app.sessions.fork_session(&app.services, &source_id).await;

        // Assert
        assert!(
            result
                .expect_err("fork preparation failure")
                .to_string()
                .contains("preparation rejected")
        );
        let sessions = app
            .services
            .db()
            .sessions()
            .load_sessions()
            .await
            .expect("sessions");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, source_id);
        let (preparations, messages): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM session_preparation), (SELECT COUNT(*) FROM \
             session_message)",
        )
        .fetch_one(&pool)
        .await
        .expect("remaining metadata");
        assert_eq!(preparations, 1);
        assert_eq!(messages, 2);
        assert_eq!(
            app.services
                .db()
                .sessions()
                .load_session_messages(&source_id)
                .await
                .expect("source retained"),
            original_messages
        );
        assert_eq!(
            session_creation_resources(directory.path()).await,
            original_resources
        );
    }

    // Act: a subsequent successful synchronous fork returns a ready snapshot.
    sqlx::query("DROP TRIGGER reject_ready")
        .execute(&pool)
        .await
        .expect("restore setup");
    assert_synchronous_fork_is_ready_with_history(&mut app, &source_id).await;
}

#[tokio::test]
async fn failed_or_unrelated_manual_sync_keeps_session_merged() {
    // Arrange
    let mut app = crate::test_support::new_test_app_with_tmux_client_without_retained_base_dir(
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    let session_id = "session-waiting";
    insert_review_session_with_data_dir(&app, session_id).await;
    app.refresh_sessions_now().await;
    let update = merged_review_request_status_update(session_id, "#11", "def5678", "main");
    app.apply_review_request_status_update(update).await;
    app.process_pending_app_events().await;

    // Act
    app.apply_app_events(successful_manual_sync(
        app.active_project_id(),
        "develop",
        0,
    ))
    .await;
    app.apply_app_events(AppEvent::SyncMainCompleted {
        completion: sync::SyncMainCompletion {
            operation: sync::ProjectSyncContext {
                default_branch: "main".to_string(),
                operation_id: 2,
                project_id: app.active_project_id(),
                project_name: "agentty".to_string(),
            },
            result: Err(SyncSessionStartError::Other("sync failed".to_string())),
            review_request_updates: Vec::new(),
        },
    })
    .await;
    app.process_pending_app_events().await;

    // Assert
    let session = app
        .sessions
        .session_or_err(session_id)
        .expect("expected merged session to remain loaded");
    assert_eq!(session.status, Status::Merged);
}

#[tokio::test]
async fn merged_review_waits_for_successful_manual_sync_before_cleanup() {
    // Arrange
    let mut app = crate::test_support::new_test_app_with_tmux_client_without_retained_base_dir(
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    let session_id = "session-merged";
    insert_review_session_with_data_dir(&app, session_id).await;
    app.refresh_sessions_now().await;
    let (cleanup_started_tx, mut cleanup_started_rx) = tokio::sync::mpsc::unbounded_channel();
    let cleanup_release = Arc::new(tokio::sync::Notify::new());
    let mut mock_git_client = ag_git::MockGitClient::new();
    mock_git_client.expect_main_repo_root().times(1).returning({
        let cleanup_release = Arc::clone(&cleanup_release);

        move |_| {
            let cleanup_release = Arc::clone(&cleanup_release);
            let cleanup_started_tx = cleanup_started_tx.clone();

            Box::pin(async move {
                let _ = cleanup_started_tx.send(());
                cleanup_release.notified().await;

                Ok(PathBuf::from("/tmp/repo"))
            })
        }
    });
    mock_git_client
        .expect_remove_worktree()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));
    mock_git_client
        .expect_delete_branch()
        .times(1)
        .returning(|_, _| Box::pin(async { Ok(()) }));
    install_mock_git_client(&mut app, mock_git_client);

    let merged_update = merged_review_request_status_update(session_id, "#9", "abc1234", "main");

    // Act
    tokio::time::timeout(
        Duration::from_millis(250),
        app.apply_review_request_status_update(merged_update),
    )
    .await
    .expect("foreground status update should not start worktree cleanup");
    app.process_pending_app_events().await;
    let status_before_sync = app
        .sessions
        .session_or_err(session_id)
        .expect("expected session to remain loaded")
        .status;
    let cleanup_started_before_sync =
        tokio::time::timeout(Duration::from_millis(50), cleanup_started_rx.recv()).await;
    app.apply_app_events(successful_manual_sync(app.active_project_id(), "main", 1))
        .await;
    app.process_pending_app_events().await;
    tokio::time::timeout(Duration::from_secs(1), cleanup_started_rx.recv())
        .await
        .expect("cleanup task should start after manual sync")
        .expect("cleanup task should report startup");

    // Assert
    assert_eq!(status_before_sync, Status::Merged);
    assert!(
        cleanup_started_before_sync.is_err(),
        "remote merge detection must not start cleanup"
    );
    let session = app
        .sessions
        .session_or_err(session_id)
        .expect("expected session to remain loaded");
    assert_eq!(session.status, Status::Done);
    let merged_commit_hash = app
        .services
        .db()
        .sessions()
        .load_session_merged_commit_hash(session_id)
        .await
        .expect("failed to load merged commit hash")
        .expect("expected persisted merged commit hash");
    assert_eq!(merged_commit_hash, "abc1234");

    // Cleanup
    cleanup_release.notify_one();
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn complete_externally_merged_session_ignores_invalid_done_transition() {
    // Arrange
    let (mut app, _pool, _base_dir) = new_test_app_with_database_pool().await;
    let session_id = "session-done-failure";
    insert_review_session_with_data_dir(&app, session_id).await;
    app.refresh_sessions_now().await;
    let handles = app
        .sessions
        .session_handles_or_err(session_id)
        .expect("expected session handles");
    *handles.status.lock().expect("status lock poisoned") = Status::Draft;

    // Act
    app.complete_externally_merged_session(session_id).await;

    // Assert
    assert_eq!(
        *app.sessions
            .session_handles_or_err(session_id)
            .expect("expected session handles")
            .status
            .lock()
            .expect("status lock poisoned"),
        Status::Draft
    );
}

#[tokio::test]
async fn merge_queue_drain_waits_for_active_project_sync() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app().await;
    app.set_project_sync_status(sync::ProjectSyncStatus {
        context: sync::ProjectSyncContext {
            default_branch: "main".to_string(),
            operation_id: 1,
            project_id: app.active_project_id(),
            project_name: "test-project".to_string(),
        },
        phase: sync::ProjectSyncPhase::Running,
    });
    app.merge_queue.enqueue("pending-merge".into());

    // Act
    let result = app.start_next_merge_from_queue(false).await;

    // Assert
    assert!(result.is_ok());
    assert!(app.merge_queue.is_queued_or_active("pending-merge"));
    assert!(!app.merge_queue.has_active());
}

/// Verifies merge and rebase admission waits for the sync of the session's
/// own project, not the sync of the project the terminal shows.
#[tokio::test]
async fn base_checkout_work_waits_for_the_session_project_sync() {
    for is_session_project_syncing in [true, false] {
        // Arrange
        let (mut app, _pool, _base_dir) = new_test_app_with_database_pool().await;
        let session_project_id = app
            .services
            .db()
            .projects()
            .upsert_project("/tmp/session-project", None)
            .await
            .expect("failed to insert session project");
        app.services
            .db()
            .sessions()
            .insert_session(
                "other-project-session",
                "gemini-3.8-flash",
                "main",
                &Status::Queued.to_string(),
                session_project_id,
            )
            .await
            .expect("failed to insert session");
        let syncing_project_id = if is_session_project_syncing {
            session_project_id
        } else {
            app.active_project_id()
        };
        app.set_project_sync_status(sync::ProjectSyncStatus {
            context: sync::ProjectSyncContext {
                default_branch: "main".to_string(),
                operation_id: 1,
                project_id: syncing_project_id,
                project_name: "syncing-project".to_string(),
            },
            phase: sync::ProjectSyncPhase::Running,
        });
        app.merge_queue.enqueue("other-project-session".into());

        // Act
        let drain_result = app.start_next_merge_from_queue(false).await;
        let is_still_queued = app.merge_queue.is_queued_or_active("other-project-session");
        let merge_result = app.merge_session("other-project-session").await;
        let rebase_result = app.rebase_session("other-project-session").await;

        // Assert
        assert!(drain_result.is_ok());
        assert_eq!(is_still_queued, is_session_project_syncing);
        for result in [merge_result, rebase_result] {
            assert_eq!(
                matches!(
                    result,
                    Err(AppError::Workflow(message)) if message.contains("is synchronizing `main`")
                ),
                is_session_project_syncing,
            );
        }
    }
}

/// Verifies a merge request behind a queue head that waits for its project's
/// sync is marked `Queued` instead of waiting while it still shows `Review`.
#[tokio::test]
async fn merge_request_behind_a_waiting_queue_head_is_marked_queued() {
    // Arrange
    let (mut app, _pool, _base_dir) = new_test_app_with_database_pool().await;
    let waiting_project_id = app
        .services
        .db()
        .projects()
        .upsert_project("/tmp/waiting-project", None)
        .await
        .expect("failed to insert waiting project");
    app.services
        .db()
        .sessions()
        .insert_session(
            "waiting-session",
            "gemini-3.8-flash",
            "main",
            &Status::Queued.to_string(),
            waiting_project_id,
        )
        .await
        .expect("failed to insert waiting session");
    insert_review_session_with_data_dir(&app, "review-session").await;
    app.refresh_sessions_now().await;
    app.set_project_sync_status(sync::ProjectSyncStatus {
        context: sync::ProjectSyncContext {
            default_branch: "main".to_string(),
            operation_id: 1,
            project_id: waiting_project_id,
            project_name: "waiting-project".to_string(),
        },
        phase: sync::ProjectSyncPhase::Running,
    });
    app.merge_queue.enqueue("waiting-session".into());

    // Act
    let result = app.merge_session("review-session").await;

    // Assert
    assert!(result.is_ok());
    assert!(!app.merge_queue.has_active());
    assert!(app.merge_queue.is_queued_or_active("review-session"));
    assert_eq!(
        *app.sessions
            .session_handles_or_err("review-session")
            .expect("expected session handles")
            .status
            .lock()
            .expect("status lock poisoned"),
        Status::Queued
    );
}

#[tokio::test]
async fn merge_queue_drain_waits_for_the_active_merge() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app().await;
    app.merge_queue.set_active("active-merge".into());
    app.merge_queue.enqueue("pending-merge".into());

    // Act
    let result = app.start_next_merge_from_queue(false).await;

    // Assert
    assert!(result.is_ok());
    assert!(app.merge_queue.is_queued_or_active("active-merge"));
    assert!(app.merge_queue.is_queued_or_active("pending-merge"));
}

#[tokio::test]
async fn apply_branch_publish_action_update_persists_gitlab_merge_request_notice() {
    // Arrange
    let session_folder = tempdir().expect("failed to create temp dir");
    let mut app = new_test_app_with_selected_session(
        session_folder.path().to_path_buf(),
        "",
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    persist_selected_session(&app).await;
    app.sessions
        .start_branch_publish("session-1", "Publishing review request...".to_string());
    app.mode = AppMode::List;
    let review_request = crate::domain::session::ReviewRequest {
        last_refreshed_at: 77,
        summary: crate::domain::session::ReviewRequestSummary {
            display_id: "!24".to_string(),
            forge_kind: ForgeKind::GitLab,
            source_branch: "wt/session-1".to_string(),
            state: ReviewRequestState::Open,
            status_summary: Some("Draft".to_string()),
            target_branch: "main".to_string(),
            title: "Add GitLab support".to_string(),
            web_url: "https://gitlab.com/agentty-xyz/agentty/-/merge_requests/24".to_string(),
        },
    };

    // Act
    app.apply_branch_publish_action_update(BranchPublishActionUpdate {
        operation_id: None,
        result: Ok(BranchPublishTaskSuccess::PullRequestPublished {
            branch_name: "wt/session-1".to_string(),
            review_request,
            upstream_reference: "origin/wt/session-1".to_string(),
        }),
        session_id: "session-1".into(),
    })
    .await;

    // Assert
    assert!(matches!(app.mode, AppMode::List));
    assert!(
        app.sessions.state().sessions()[0]
            .transient_messages
            .get(crate::domain::transient_message::TransientMessageSlot::BranchPublish)
            .is_none()
    );
    let transcript_notice = app.sessions.state().sessions()[0]
        .transcript
        .as_ref()
        .and_then(|transcript| transcript.messages().last())
        .expect("merge request notice should be appended to transcript");
    assert_eq!(transcript_notice.kind, SessionMessageKind::WorkflowNotice);
    assert_eq!(
        transcript_notice.content,
        "\n[Review Request] Created MR \
         https://gitlab.com/agentty-xyz/agentty/-/merge_requests/24\n"
    );
    let persisted_messages = app
        .services
        .db()
        .sessions()
        .load_session_messages("session-1")
        .await
        .expect("failed to load persisted session messages");
    assert_eq!(persisted_messages.len(), 1);
    assert_eq!(
        persisted_messages[0].kind,
        SessionMessageKind::WorkflowNotice.as_str()
    );
    assert_eq!(persisted_messages[0].content, transcript_notice.content);
}

#[tokio::test]
async fn apply_queued_sync_resolved_retracts_waiting_row() {
    // Arrange
    let session_folder = tempdir().expect("failed to create temp dir");
    let mut app = new_test_app_with_selected_session(
        session_folder.path().to_path_buf(),
        "",
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    app.sessions.queue_session_sync("session-1", 0);

    // Act
    app.apply_app_events(AppEvent::SessionQueuedSyncResolved {
        session_id: "session-1".into(),
    })
    .await;

    // Assert
    assert!(
        app.sessions.state().sessions()[0]
            .transient_messages
            .get(TransientMessageSlot::SyncQueue)
            .is_none()
    );
}

#[test]
/// Verifies repeated `AgentResponseReceived` events keep the newest
/// reducer projection for the session.
fn app_event_batch_collect_event_keeps_latest_agent_response() {
    // Arrange
    let mut event_batch = AppEventBatch::default();
    let latest_turn = test_turn_applied_state(
        vec![
            QuestionItem::new("Need branch?"),
            QuestionItem::new("Need tests?"),
        ],
        vec!["Document the batched reducer path."],
    );

    // Act
    event_batch.collect_event(AppEvent::AgentResponseReceived {
        session_id: "session-1".into(),
        turn_applied_state: test_turn_applied_state(
            vec![QuestionItem::new("Old question")],
            vec!["Old follow-up task"],
        ),
    });
    event_batch.collect_event(AppEvent::AgentResponseReceived {
        session_id: "session-1".into(),
        turn_applied_state: latest_turn.clone(),
    });

    // Assert
    let merged_turn = event_batch.applied_turns.get("session-1");
    assert_eq!(
        merged_turn.map(|turn| turn.questions.clone()),
        Some(latest_turn.questions)
    );
    assert_eq!(
        merged_turn.map(|turn| {
            turn.follow_up_tasks
                .iter()
                .map(|task| task.text.clone())
                .collect::<Vec<_>>()
        }),
        Some(vec!["Document the batched reducer path.".to_string()])
    );
}

#[test]
/// Verifies successful sync completion requests an immediate git-status
/// refresh in the reducer batch.
fn app_event_batch_collect_event_marks_successful_sync_for_git_status_refresh() {
    // Arrange
    let mut event_batch = AppEventBatch::default();

    // Act
    event_batch.collect_event(AppEvent::SyncMainCompleted {
        completion: sync::SyncMainCompletion {
            operation: sync::ProjectSyncContext {
                default_branch: "main".to_string(),
                operation_id: 1,
                project_id: 1,
                project_name: "agentty".to_string(),
            },
            result: Ok(SyncMainOutcome {
                default_branch: "main".to_string(),
                pulled_commit_titles: vec!["Upstream fix".to_string()],
                pulled_commits: Some(1),
                pushed_commit_titles: vec!["Local tweak".to_string()],
                pushed_commits: Some(2),
                resolved_conflict_files: Vec::new(),
            }),
            review_request_updates: Vec::new(),
        },
    });

    // Assert
    assert!(event_batch.should_refresh_git_status);
    assert!(matches!(
        event_batch.sync_main_completions.as_slice(),
        [sync::SyncMainCompletion {
            result: Ok(SyncMainOutcome {
                default_branch,
                pulled_commits: Some(1),
                pushed_commits: Some(2),
                ..
            }),
            ..
        }] if default_branch == "main"
    ));
}

#[tokio::test]
async fn restore_prompt_progress_cleans_attachments_for_merged_session() {
    // Arrange
    let session_id = SessionId::from("merged-session");
    let removed_files = Arc::new(Mutex::new(Vec::new()));
    let removed_directories = Arc::new(Mutex::new(Vec::new()));
    let mut fs_client = crate::infra::fs::MockFsClient::new();
    fs_client
        .expect_cleanup_agent_artifacts()
        .once()
        .returning(|_| Box::pin(async { Ok(()) }));
    fs_client.expect_is_dir().times(0..).return_const(true);
    fs_client.expect_exists().times(0..).return_const(true);
    let recorded_files = Arc::clone(&removed_files);
    fs_client
        .expect_remove_file()
        .once()
        .returning(move |path| {
            recorded_files.lock().expect("removed files").push(path);

            Box::pin(async { Ok(()) })
        });
    let recorded_directories = Arc::clone(&removed_directories);
    fs_client.expect_remove_dir().once().returning(move |path| {
        recorded_directories
            .lock()
            .expect("removed directories")
            .push(path);

        Box::pin(async { Ok(()) })
    });
    let mut clients = crate::test_support::test_app_clients();
    clients.fs_client = Arc::new(fs_client);
    let (mut app, _base_dir) = crate::test_support::new_test_app_with_clients(clients).await;
    let attachment_directory = app
        .services
        .agentty_root()
        .join("tmp")
        .join(session_id.as_str())
        .join("images");
    let attachment_path = attachment_directory.join("image-1.png");
    app.sessions.push_session(
        crate::test_support::SessionFixtureBuilder::new()
            .id(session_id.clone())
            .status(Status::Merged)
            .build(),
    );
    let mut snapshot = test_prompt_mode_snapshot(session_id.clone());
    snapshot.attachment_state.attachments = vec![PromptAttachment::new(1, attachment_path.clone())];
    app.save_prompt_progress(snapshot);

    // Act
    let restored = app.restore_prompt_progress(&session_id).await;

    // Assert
    assert!(!restored);
    assert!(app.prompt_progress.is_empty());
    assert_eq!(
        *removed_files.lock().expect("removed files"),
        [attachment_path]
    );
    assert_eq!(
        *removed_directories.lock().expect("removed directories"),
        [attachment_directory]
    );
}

#[tokio::test]
async fn merge_session_rejects_linked_review_request_before_queueing() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    let review_request = ReviewRequest {
        last_refreshed_at: 0,
        summary: ReviewRequestSummary {
            display_id: "#42".to_string(),
            forge_kind: ForgeKind::GitHub,
            source_branch: "wt/session-id".to_string(),
            state: ReviewRequestState::Open,
            status_summary: None,
            target_branch: "main".to_string(),
            title: "Linked review request".to_string(),
            web_url: "https://github.com/agentty-xyz/agentty/pull/42".to_string(),
        },
    };
    app.sessions.push_session(
        crate::test_support::SessionFixtureBuilder::new()
            .review_request(Some(review_request))
            .build(),
    );

    // Act
    let result = app.merge_session("session-id").await;

    // Assert
    let error = result.expect_err("linked review request should block merge queueing");
    assert_eq!(
        error.to_string(),
        "Merge cannot run for linked review requests"
    );
}

#[tokio::test]
async fn apply_app_events_sync_conflicts_updates_non_modal_status() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    let operation = sync::ProjectSyncContext {
        default_branch: "develop".to_string(),
        operation_id: 7,
        project_id: app.active_project_id(),
        project_name: "agentty".to_string(),
    };
    app.set_project_sync_status(sync::ProjectSyncStatus {
        context: operation.clone(),
        phase: sync::ProjectSyncPhase::Running,
    });
    app.mode = AppMode::List;

    // Act
    app.apply_app_events(AppEvent::SyncMainConflictResolutionStarted {
        conflicted_files: vec!["src/lib.rs".to_string(), "README.md".to_string()],
        operation,
    })
    .await;

    // Assert
    assert!(matches!(app.mode, AppMode::List));
    assert!(matches!(
        app.active_project_sync_status(),
        Some(sync::ProjectSyncStatus {
            phase: sync::ProjectSyncPhase::ResolvingConflicts {
                conflicted_file_count: 2
            },
            ..
        })
    ));
}

#[tokio::test]
async fn apply_app_events_applies_every_project_sync_event_in_one_batch() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    let first_project_id = app.active_project_id();
    let second_project_id = first_project_id + 1;
    let third_project_id = first_project_id + 2;
    for project_id in [first_project_id, second_project_id, third_project_id] {
        app.set_project_sync_status(sync::ProjectSyncStatus {
            context: successful_manual_sync_completion(project_id, "main", 0).operation,
            phase: sync::ProjectSyncPhase::Running,
        });
    }
    let event_sender = app.services.event_sender();
    for project_id in [third_project_id, second_project_id] {
        event_sender
            .send(AppEvent::SyncMainConflictResolutionStarted {
                conflicted_files: vec!["src/lib.rs".to_string()],
                operation: successful_manual_sync_completion(project_id, "main", 0).operation,
            })
            .expect("sync conflict should queue");
    }
    event_sender
        .send(successful_manual_sync(second_project_id, "main", 2))
        .expect("sync completion should queue");

    // Act
    app.apply_app_events(successful_manual_sync(first_project_id, "main", 1))
        .await;

    // Assert
    assert!(matches!(
        app.project_sync_statuses.get(&first_project_id),
        Some(sync::ProjectSyncStatus {
            phase: sync::ProjectSyncPhase::Complete {
                pulled_commits: Some(1),
                ..
            },
            ..
        })
    ));
    assert!(matches!(
        app.project_sync_statuses.get(&second_project_id),
        Some(sync::ProjectSyncStatus {
            phase: sync::ProjectSyncPhase::Complete {
                pulled_commits: Some(2),
                ..
            },
            ..
        })
    ));
    assert!(matches!(
        app.project_sync_statuses.get(&third_project_id),
        Some(sync::ProjectSyncStatus {
            phase: sync::ProjectSyncPhase::ResolvingConflicts {
                conflicted_file_count: 1
            },
            ..
        })
    ));
}

#[tokio::test]
async fn apply_app_events_stale_sync_conflict_does_not_replace_live_status() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    let live_operation = sync::ProjectSyncContext {
        default_branch: "main".to_string(),
        operation_id: 8,
        project_id: app.active_project_id(),
        project_name: "agentty".to_string(),
    };
    app.set_project_sync_status(sync::ProjectSyncStatus {
        context: live_operation.clone(),
        phase: sync::ProjectSyncPhase::Running,
    });
    let mut stale_operation = live_operation;
    stale_operation.operation_id = 7;

    // Act
    app.apply_app_events(AppEvent::SyncMainConflictResolutionStarted {
        conflicted_files: vec!["src/lib.rs".to_string()],
        operation: stale_operation,
    })
    .await;

    // Assert
    assert!(matches!(
        app.active_project_sync_status(),
        Some(sync::ProjectSyncStatus {
            phase: sync::ProjectSyncPhase::Running,
            ..
        })
    ));
}

#[tokio::test]
async fn apply_app_events_sync_conflict_without_running_status_is_ignored() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    let operation = sync::ProjectSyncContext {
        default_branch: "main".to_string(),
        operation_id: 7,
        project_id: app.active_project_id(),
        project_name: "agentty".to_string(),
    };

    // Act
    app.apply_app_events(AppEvent::SyncMainConflictResolutionStarted {
        conflicted_files: vec!["src/lib.rs".to_string()],
        operation,
    })
    .await;

    // Assert
    assert!(app.project_sync_statuses.is_empty());
}

#[tokio::test]
/// Verifies review-request status updates emitted before a sync
/// completion in the same reducer batch are applied before the
/// post-sync refresh bumps the status generation.
async fn apply_app_events_review_request_status_survives_same_batch_sync_refresh() {
    // Arrange
    let mut app = crate::test_support::new_test_app_with_tmux_client_without_retained_base_dir(
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    let project_id = app.active_project_id();
    let session_id = "session-sync-batch";
    app.services
        .db()
        .sessions()
        .insert_session(
            session_id,
            "gemini-3.8-flash",
            "main",
            &Status::Review.to_string(),
            project_id,
        )
        .await
        .expect("failed to insert session");
    let session_folder_name = session_id.chars().take(8).collect::<String>();
    let session_data_dir = app.services.base_path().join(session_folder_name);
    fs::create_dir_all(session_data_dir).expect("failed to create session dir");
    app.refresh_sessions_now().await;
    let generation = app.sync_handle.current_generation();
    app.services
        .event_sender()
        .send(AppEvent::SyncMainCompleted {
            completion: sync::SyncMainCompletion {
                operation: sync::ProjectSyncContext {
                    default_branch: "main".to_string(),
                    operation_id: 1,
                    project_id,
                    project_name: "agentty".to_string(),
                },
                result: Ok(SyncMainOutcome {
                    default_branch: "main".to_string(),
                    pulled_commit_titles: Vec::new(),
                    pulled_commits: Some(0),
                    pushed_commit_titles: Vec::new(),
                    pushed_commits: Some(0),
                    resolved_conflict_files: Vec::new(),
                }),
                review_request_updates: Vec::new(),
            },
        })
        .expect("sync completion should queue");

    // Act
    app.apply_app_events(AppEvent::ReviewRequestStatusUpdated {
        generation,
        result: Ok(SyncReviewRequestTaskResult {
            attention: None,
            outcome: session::SyncReviewRequestOutcome::Closed {
                display_id: "#42".to_string(),
            },
            summary: None,
        }),
        session_id: session_id.into(),
    })
    .await;
    app.process_pending_app_events().await;

    // Assert
    let session = app
        .sessions
        .sessions()
        .iter()
        .find(|session| session.id == session_id)
        .expect("session should remain loaded");
    assert_eq!(session.status, Status::Canceled);
}

#[tokio::test]
/// Verifies stale published-branch sync completions do not overwrite the
/// latest in-progress auto-push state.
async fn apply_app_events_ignores_stale_published_branch_sync_updates() {
    // Arrange
    let mut app = crate::test_support::new_test_app_with_tmux_client_without_retained_base_dir(
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    app.sessions
        .push_session(crate::test_support::session_fixture_with_folder(
            PathBuf::from("/tmp/session-branch-sync-view"),
        ));

    // Act
    app.apply_app_events(AppEvent::PublishedBranchSyncUpdated {
        persistent_notice: None,
        session_id: "session-1".into(),
        sync_operation_id: "sync-1".to_string(),
        sync_status: PublishedBranchSyncStatus::InProgress,
    })
    .await;
    app.apply_app_events(AppEvent::PublishedBranchSyncUpdated {
        persistent_notice: None,
        session_id: "session-1".into(),
        sync_operation_id: "sync-2".to_string(),
        sync_status: PublishedBranchSyncStatus::InProgress,
    })
    .await;
    app.apply_app_events(AppEvent::PublishedBranchSyncUpdated {
        persistent_notice: Some("[Branch Push Error] stale failure".to_string()),
        session_id: "session-1".into(),
        sync_operation_id: "sync-1".to_string(),
        sync_status: PublishedBranchSyncStatus::Failed,
    })
    .await;

    // Assert
    assert_eq!(
        app.sessions.sessions()[0]
            .transient_messages
            .get(crate::domain::transient_message::TransientMessageSlot::PublishedBranchSync)
            .map(|message| message.body.text()),
        Some("Auto-pushing published branch after completed turn...")
    );
    assert!(
        app.sessions.sessions()[0]
            .transcript
            .as_ref()
            .is_none_or(|transcript| transcript.messages().is_empty())
    );
}

#[tokio::test]
/// Verifies one reducer tick preserves a completed auto-push message even
/// when start and success updates are drained together.
async fn apply_app_events_preserves_completed_published_branch_sync_updates() {
    // Arrange
    let mut app = crate::test_support::new_test_app_with_tmux_client_without_retained_base_dir(
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    let event_sender = app.services.event_sender();
    app.sessions
        .push_session(crate::test_support::session_fixture_with_folder(
            PathBuf::from("/tmp/session-branch-sync-success"),
        ));

    event_sender
        .send(AppEvent::PublishedBranchSyncUpdated {
            persistent_notice: Some(
                "[Branch Push] Auto-pushed published branch after completed turn.".to_string(),
            ),
            session_id: "session-1".into(),
            sync_operation_id: "sync-1".to_string(),
            sync_status: PublishedBranchSyncStatus::Succeeded,
        })
        .expect("queued event should send");

    // Act
    app.apply_app_events(AppEvent::PublishedBranchSyncUpdated {
        persistent_notice: None,
        session_id: "session-1".into(),
        sync_operation_id: "sync-1".to_string(),
        sync_status: PublishedBranchSyncStatus::InProgress,
    })
    .await;

    // Assert
    let session = &app.sessions.sessions()[0];
    assert!(
        session
            .transient_messages
            .get(crate::domain::transient_message::TransientMessageSlot::PublishedBranchSync)
            .is_none()
    );
    assert_eq!(
        session
            .transcript
            .as_ref()
            .expect("promoted notice should update transcript")
            .messages()
            .iter()
            .filter(|message| {
                message.kind == crate::domain::session_message::SessionMessageKind::WorkflowNotice
            })
            .count(),
        1
    );
}

#[tokio::test]
/// Verifies agent-response events still trigger auto review when the
/// handle has already advanced to `Review` but the paired
/// `SessionUpdated` event has not been reduced yet.
async fn apply_app_events_agent_response_starts_auto_review_from_synced_handle_status() {
    // Arrange
    let mut app = crate::test_support::new_test_app_with_tmux_client_without_retained_base_dir(
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    let session_id = "session-1";
    let diff_text = "diff --git a/file.rs b/file.rs\n+new line";
    let expected_hash = diff_content_hash(diff_text);

    app.sessions
        .push_session(crate::test_support::session_fixture_with_folder(
            PathBuf::from("/tmp/session-auto-review-sync"),
        ));
    app.sessions.sessions_mut()[0].status = Status::InProgress;
    app.sessions.session_handles_mut().insert(
        session_id.to_string().into(),
        SessionHandles::new(Status::InProgress),
    );
    *app.sessions
        .session_handles()
        .get(session_id)
        .expect("expected session handles")
        .status
        .lock()
        .expect("expected handle status lock") = Status::Review;

    let mut mock_git_client = ag_git::MockGitClient::new();
    mock_git_client
        .expect_diff()
        .returning(move |_, _| Box::pin(async move { Ok(diff_text.to_string()) }));
    install_mock_git_client(&mut app, mock_git_client);

    // Act
    app.apply_app_events(AppEvent::AgentResponseReceived {
        session_id: session_id.into(),
        turn_applied_state: test_turn_applied_state(Vec::new(), Vec::new()),
    })
    .await;
    apply_next_session_diff(&mut app).await;

    // Assert
    assert!(matches!(
        app.review_cache.get(session_id),
        Some(ReviewCacheEntry::Loading { diff_hash, .. }) if *diff_hash == expected_hash
    ));
    assert_eq!(app.sessions.sessions()[0].status, Status::AgentReview);
    assert_eq!(
        *app.sessions
            .session_handles()
            .get(session_id)
            .expect("expected session handles")
            .status
            .lock()
            .expect("expected handle status lock"),
        Status::AgentReview
    );
}

#[tokio::test]
async fn record_externally_merged_session_reports_persistence_failures() {
    // Arrange
    let (mut app, pool, _base_dir) = new_test_app_with_database_pool().await;
    let session_id = "session-persist-failure";
    insert_review_session_with_data_dir(&app, session_id).await;
    app.refresh_sessions_now().await;
    sqlx::query!(
        "CREATE TRIGGER fail_merged_hash BEFORE UPDATE OF merged_commit_hash ON session BEGIN \
         SELECT RAISE(FAIL, 'merged hash failed'); END"
    )
    .execute(&pool)
    .await
    .expect("failed to install merged hash trigger");
    let handles = app
        .sessions
        .session_handles_or_err(session_id)
        .expect("expected session handles");
    *handles.status.lock().expect("status lock poisoned") = Status::Done;

    // Act
    let warning = app
        .record_externally_merged_session(session_id, Some("abc1234".to_string()))
        .await
        .expect("persistence failures should produce a warning");

    // Assert
    assert!(warning.contains("Merged commit hash persistence failed"));
    assert!(warning.contains("Could not mark the merged session read-only"));
    assert_eq!(
        app.sessions
            .session_or_err(session_id)
            .expect("expected session")
            .status,
        Status::Review
    );
}

#[tokio::test]
/// Verifies a background run's lasting notice is stored, and shown in the
/// session's transcript only once that transcript holds the stored history,
/// which a later load reads it from.
async fn a_written_workflow_notice_is_stored_and_shown_in_a_loaded_transcript_only() {
    for (handles, shown) in [
        (SessionHandles::new(Status::Review), true),
        (SessionHandles::new_unloaded(Status::Review), false),
    ] {
        // Arrange
        let session_folder = tempdir().expect("failed to create temp dir");
        let mut app = new_test_app_with_selected_session(
            session_folder.path().to_path_buf(),
            "",
            Arc::new(MockTmuxClient::new()),
        )
        .await;
        persist_selected_session(&app).await;
        app.sessions
            .session_handles_mut()
            .insert("session-1".into(), handles);
        let notice = "\n[Pull Request] Opened draft #1 for node \"api\" into main: url\n";

        // Act
        app.apply_app_events(AppEvent::SessionWorkflowNoticeWritten {
            notice: notice.to_string(),
            session_id: "session-1".into(),
        })
        .await;

        // Assert
        let stored = app
            .services
            .db()
            .sessions()
            .load_session_messages("session-1")
            .await
            .expect("failed to load persisted session messages");
        let live = app
            .sessions
            .session_handles()
            .values()
            .next()
            .expect("the session's handles")
            .transcript
            .lock()
            .expect("transcript")
            .messages()
            .len();
        assert_eq!(
            stored
                .iter()
                .map(|message| (message.kind.as_str(), message.content.trim()))
                .collect::<Vec<_>>(),
            [(SessionMessageKind::WorkflowNotice.as_str(), notice.trim())]
        );
        assert_eq!(live, usize::from(shown));
    }
}

/// The poll of node `api`'s open draft `#1` in `session-1`, under sync
/// generation `generation`, read in `state` with `summary`; like a forge,
/// it reads a merged or closed pull request as no draft.
fn node_pull_request_polled(
    generation: u64,
    state: ag_session::NodePullRequestState,
    summary: Option<&str>,
) -> AppEvent {
    AppEvent::NodePullRequestPolled {
        generation,
        poll: Box::new(crate::app::node_pull_request_sync::NodePullRequestPoll {
            display_id: "#1".to_string(),
            forge_kind: forge::ForgeKind::GitHub,
            generation: 1,
            is_draft: true,
            node_id: "api".to_string(),
            pushed_commit: Some("1".repeat(40)),
            reading: crate::app::node_pull_request_sync::NodePullRequestReading {
                checks: None,
                has_pending_checks: false,
                is_draft: !state.is_final(),
                state,
                status_summary: summary.map(str::to_string),
            },
            refreshed_at: 4_102_444_800,
            worktree: node_worktree(),
        }),
    }
}

/// Node `api`'s worktree in `session-1`.
fn node_worktree() -> ag_session::TaskWorktreeId {
    ag_session::TaskWorktreeId {
        session_id: "session-1".into(),
        worktree_id: "api".to_string(),
    }
}

#[tokio::test]
/// Verifies the sync context polls the node pull requests of every session
/// of the active page, done ones included, in a sorted order a page that
/// only reorders keeps.
async fn node_pull_requests_are_polled_for_the_page_sessions_in_sorted_order() {
    // Arrange
    let (mut app, _pool, _base_dir) = new_test_app_with_database_pool().await;
    let project_id = app.active_project_id();
    for (session_id, status) in [
        ("session-c", Status::Review),
        ("session-a", Status::Done),
        ("session-b", Status::Review),
    ] {
        app.services
            .db()
            .sessions()
            .insert_session(
                session_id,
                AgentModel::Gemini38Flash.as_str(),
                "main",
                &status.to_string(),
                project_id,
            )
            .await
            .expect("failed to insert session");
        fs::create_dir_all(
            app.services
                .base_path()
                .join(session_id.chars().take(8).collect::<String>()),
        )
        .expect("failed to create session dir");
    }
    app.refresh_sessions_now().await;

    // Act
    let context = App::sync_context_for(&app.projects, &app.services, &app.sessions);

    // Assert
    let session_ids = context
        .node_pull_requests
        .expect("node pull request sources")
        .session_ids
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    assert_eq!(session_ids, ["session-a", "session-b", "session-c"]);
}

#[tokio::test]
/// Verifies the reducer stores what a node pull request poll of the current
/// sync generation read, drops one polled under an earlier generation, and
/// records a merge with one lasting notice.
async fn node_pull_request_polls_are_stored_for_the_current_generation_only() {
    // Arrange
    let session_folder = tempdir().expect("failed to create temp dir");
    let mut app = new_test_app_with_selected_session(
        session_folder.path().to_path_buf(),
        "",
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    persist_selected_session(&app).await;
    crate::app::node_pull_request_sync::test_support::seed_open_node_pull_request(
        app.services.db(),
        &node_worktree(),
        1,
        &"1".repeat(40),
    )
    .await;
    let generation = app.sync_handle.current_generation();
    let load = |app: &App| {
        let db = app.services.db().clone();

        async move {
            db.node_pull_requests()
                .load_node_pull_request(&node_worktree())
                .await
                .expect("load")
                .expect("a record")
        }
    };

    // Act
    app.apply_app_events(node_pull_request_polled(
        generation,
        ag_session::NodePullRequestState::Open,
        Some("checks running"),
    ))
    .await;
    let running = load(&app).await;
    app.apply_app_events(node_pull_request_polled(
        generation + 1,
        ag_session::NodePullRequestState::Merged,
        None,
    ))
    .await;
    let after_stale = load(&app).await;
    app.apply_app_events(node_pull_request_polled(
        generation,
        ag_session::NodePullRequestState::Merged,
        None,
    ))
    .await;
    // The merge started the session's reconcile, which has no worktree to
    // free here, and a publishing run of the session.
    app.services.wait_for_cleanup_tasks(None).await;
    let merged = load(&app).await;

    // Assert
    assert!(
        app.services
            .node_publish_statuses
            .found("session-1")
            .is_some()
    );
    assert_eq!(running.status_summary.as_deref(), Some("checks running"));
    assert_eq!(after_stale.state, ag_session::NodePullRequestState::Open);
    assert_eq!(merged.state, ag_session::NodePullRequestState::Merged);
    let stored = app
        .services
        .db()
        .sessions()
        .load_session_messages("session-1")
        .await
        .expect("failed to load persisted session messages");
    assert_eq!(
        stored
            .iter()
            .map(|message| (message.kind.as_str(), message.content.trim()))
            .collect::<Vec<_>>(),
        [(
            SessionMessageKind::WorkflowNotice.as_str(),
            "[Pull Request] Draft #1 for node \"api\" was merged"
        )]
    );
}

#[tokio::test]
/// Verifies terminal auto-push notices are persisted while their project
/// snapshot is unloaded, so both outcomes survive a later reload.
async fn apply_published_branch_sync_persists_notices_for_unloaded_project() {
    // Arrange
    let session_folder = tempdir().expect("failed to create temp dir");
    let mut app = new_test_app_with_selected_session(
        session_folder.path().to_path_buf(),
        "",
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    persist_selected_session(&app).await;
    app.sessions
        .session_handles_mut()
        .insert("session-1".into(), SessionHandles::new(Status::Review));
    app.apply_app_events(AppEvent::PublishedBranchSyncUpdated {
        persistent_notice: None,
        session_id: "session-1".into(),
        sync_operation_id: "sync-success".to_string(),
        sync_status: PublishedBranchSyncStatus::InProgress,
    })
    .await;
    app.sessions.state_mut().replace_sessions(Vec::new());

    // Act
    app.apply_app_events(AppEvent::PublishedBranchSyncUpdated {
        persistent_notice: Some(
            "[Branch Push] Auto-pushed published branch after completed turn.".to_string(),
        ),
        session_id: "session-1".into(),
        sync_operation_id: "sync-success".to_string(),
        sync_status: PublishedBranchSyncStatus::Succeeded,
    })
    .await;
    app.apply_app_events(AppEvent::PublishedBranchSyncUpdated {
        persistent_notice: None,
        session_id: "session-1".into(),
        sync_operation_id: "sync-failure".to_string(),
        sync_status: PublishedBranchSyncStatus::InProgress,
    })
    .await;
    app.apply_app_events(AppEvent::PublishedBranchSyncUpdated {
        persistent_notice: Some("[Branch Push Error] Remote rejected the push.".to_string()),
        session_id: "session-1".into(),
        sync_operation_id: "sync-failure".to_string(),
        sync_status: PublishedBranchSyncStatus::Failed,
    })
    .await;

    // Assert
    let persisted_messages = app
        .services
        .db()
        .sessions()
        .load_session_messages("session-1")
        .await
        .expect("failed to load persisted session messages");
    assert_eq!(persisted_messages.len(), 2);
    assert_eq!(
        persisted_messages
            .iter()
            .map(|message| (message.kind.as_str(), message.content.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (
                SessionMessageKind::WorkflowNotice.as_str(),
                "[Branch Push] Auto-pushed published branch after completed turn.",
            ),
            (
                SessionMessageKind::WorkflowNotice.as_str(),
                "[Branch Push Error] Remote rejected the push.",
            ),
        ]
    );
}
