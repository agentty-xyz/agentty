//! `App` session lifecycle unit tests for deletion, client replacement, and
//! terminal continuation.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ag_contracts::{AgentRequestKind, OneShotRequest, PermissionMode, ReasoningLevel, SpeedMode};
use ag_forge::MockReviewRequestClient;
use ag_git::MockGitClient;
use ag_session::test_support as model_fixture;
use ag_telemetry::KeyValue;
use ag_worker::test_support::{AppServerError, MockAppServerClient};
use app::sync;
use opentelemetry::trace::SpanId;
use tempfile::tempdir;
use tokio::sync::oneshot;
use tokio::time;

use super::super::App;
use super::support::{install_mock_git_client, install_mock_review_request_client};
use crate::app;
use crate::domain::session::Status;
use crate::infra::db::AppRepositories;
use crate::infra::tmux::MockTmuxClient;
use crate::presentation::app_mode::AppMode;
use crate::test_support::telemetry::{assert_span_attributes, capture_spans, finished_span};

#[tokio::test]
async fn deferred_delete_without_selected_session_keeps_loaded_sessions() {
    // Arrange
    let (_provider_guard, exporter) = capture_spans().await;
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    app.sessions.push_session(
        crate::test_support::SessionFixtureBuilder::new()
            .id("unselected-session")
            .status(Status::Review)
            .build(),
    );
    app.sessions.select_session_index(None);

    // Act
    app.delete_selected_session_deferred_cleanup().await;

    // Assert
    assert_eq!(app.sessions.sessions().len(), 1);
    assert_eq!(app.sessions.sessions()[0].id, "unselected-session");
    let root = finished_span(&exporter, "session.delete", SpanId::INVALID);
    assert_span_attributes(&root, "canceled", &[]);
}

#[tokio::test]
async fn deferred_delete_traces_removal_and_background_cleanup_as_one_root() {
    // Arrange
    let (_provider_guard, exporter) = capture_spans().await;
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    app.sessions.push_session(
        crate::test_support::SessionFixtureBuilder::new()
            .id("deleted-session")
            .status(Status::Review)
            .build(),
    );
    app.sessions.select_session_index(Some(0));

    // Act
    app.delete_selected_session_deferred_cleanup().await;
    app.wait_for_background_cleanup_tasks().await;

    // Assert
    assert!(app.sessions.sessions().is_empty());
    let root = finished_span(&exporter, "session.delete", SpanId::INVALID);
    assert_span_attributes(
        &root,
        "completed",
        &[KeyValue::new("agentty.session.id", "deleted-session")],
    );
}

#[tokio::test]
async fn replacing_fixture_clients_preserves_utility_cancellation_and_deletion_cleanup() {
    for deleting_session in [false, true] {
        // Arrange
        let (started_tx, started_rx) = oneshot::channel();
        let (stopping_tx, stopping_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let (turn_stopped_tx, turn_stopped_rx) = oneshot::channel();
        let mut provider = MockAppServerClient::new();
        provider
            .expect_run_isolated_turn()
            .once()
            .return_once(move |_, _| {
                Box::pin(async move {
                    started_tx.send(()).expect("utility observer");
                    turn_stopped_rx.await.expect("provider stopped its turn");

                    Err(AppServerError::InterruptedByUser(
                        "provider stopped".to_string(),
                    ))
                })
            });
        provider
            .expect_shutdown_session()
            .once()
            .return_once(move |_| {
                Box::pin(async move {
                    stopping_tx.send(()).expect("cleanup observer");
                    release_rx.await.expect("cleanup release");
                    turn_stopped_tx.send(()).expect("release provider turn");
                })
            });
        // Closing the worker also releases its retained pool slot.
        provider
            .expect_shutdown_session()
            .once()
            .returning(|_| Box::pin(async {}));
        let clients = crate::test_support::test_app_clients()
            .with_app_server_client_override(Arc::new(provider));
        let (mut app, directory) = crate::test_support::new_test_app_with_clients(clients).await;
        app.services
            .db()
            .sessions()
            .insert_session(
                "owned-session",
                "model",
                "main",
                "InProgress",
                app.active_project_id(),
            )
            .await
            .expect("persist utility owner");
        let client = app.services.session_run_client("owned-session");
        let request = OneShotRequest {
            activity_tx: None,
            attachments: Vec::new(),
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            child_pid: None,
            folder: directory.path().into(),
            harness: "codex".into(),
            model: "model".into(),
            permission_mode: PermissionMode::AutoEdit,
            prompt: "utility".into(),
            provider_call_budget: None,
            reasoning_level: ReasoningLevel::default(),
            request_kind: AgentRequestKind::UtilityPrompt,
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
            speed_mode: SpeedMode::default(),
        };
        let caller = tokio::spawn(async move { client.submit(request).await });
        time::timeout(Duration::from_secs(5), started_rx)
            .await
            .expect("utility started")
            .expect("start notification");

        // Act
        install_mock_git_client(&mut app, MockGitClient::new());
        install_mock_review_request_client(&mut app, MockReviewRequestClient::new());
        let cleanup = tokio::spawn(async move {
            if deleting_session {
                app.services
                    .finish_session_agent_runs("owned-session")
                    .await;
            } else {
                app.services.cancel_agent_runs("owned-session");
                app.services.wait_for_cleanup_tasks(None).await;
            }
        });
        time::timeout(Duration::from_secs(5), stopping_rx)
            .await
            .expect("original worker canceled its run")
            .expect("cleanup notification");

        // Assert
        assert!(
            !cleanup.is_finished(),
            "cleanup must await the active utility"
        );
        assert!(!caller.is_finished());
        release_tx.send(()).expect("release provider cleanup");
        time::timeout(Duration::from_secs(5), cleanup)
            .await
            .expect("cleanup completed")
            .expect("cleanup task");
        assert!(caller.await.expect("utility caller").is_err());
    }
}

#[tokio::test]
async fn session_git_status_targets_skip_unmaterialized_drafts() {
    // Arrange
    let mut app = crate::test_support::new_test_app_with_tmux_client_without_retained_base_dir(
        Arc::new(MockTmuxClient::new()),
    )
    .await;
    let mut draft_session =
        crate::test_support::session_fixture_with_folder(PathBuf::from("/tmp/session-draft"));
    draft_session.id = "draft-1".into();
    draft_session.is_draft = true;
    draft_session.status = Status::Draft;
    app.sessions.push_session(draft_session);

    // Act
    let targets_before_materialization = App::session_git_status_targets(&app.sessions);
    app.sessions.set_session_worktree_available("draft-1", true);
    let targets_after_materialization = App::session_git_status_targets(&app.sessions);

    // Assert
    assert_eq!(
        targets_before_materialization,
        [] as [crate::app::sync::SessionGitStatusTarget; 0]
    );
    assert_eq!(
        targets_after_materialization,
        vec![sync::SessionGitStatusTarget {
            base_branch: "main".to_string(),
            branch_name: "wt/draft-1".to_string(),
            session_id: "draft-1".into(),
        }]
    );
}

#[tokio::test]
async fn test_continue_terminal_session_opens_draft_prompt_for_done_session_with_hash() {
    // Arrange
    let base_dir = tempdir().expect("failed to create temp dir");
    let base_path = base_dir.path().to_path_buf();
    let database = AppRepositories::in_memory().await.expect("db should open");
    let clients = crate::test_support::test_app_clients()
        .with_app_server_client_override(crate::test_support::mock_app_server())
        .with_tmux_client(Arc::new(MockTmuxClient::new()));
    let mut app = App::new_with_clients(
        base_path.clone(),
        base_path.clone(),
        Some("main".to_string()),
        database,
        clients,
    )
    .await
    .expect("failed to build test app");
    let project_id = app
        .services
        .db()
        .projects()
        .upsert_project(&base_path.to_string_lossy(), None)
        .await
        .expect("failed to insert project");
    app.services
        .db()
        .sessions()
        .insert_session(
            "done-source",
            model_fixture::CODEX_MODEL_ID,
            "release",
            "Done",
            project_id,
        )
        .await
        .expect("failed to insert source session row");
    let merged_commit_hash = "704de31d0f4b5a1234567890abcdef1234567890";
    app.services
        .db()
        .sessions()
        .update_session_merged_commit_hash("done-source", Some(merged_commit_hash.to_string()))
        .await
        .expect("failed to persist merged commit hash");
    let mut source_session = crate::test_support::SessionFixtureBuilder::new()
        .id("done-source")
        .status(Status::Done)
        .project_name("project-alpha")
        .title(Some("Done source".to_string()))
        .build();
    source_session.base_branch = "release".to_string();
    app.sessions.push_session(source_session);

    let mut mock_git_client = ag_git::MockGitClient::new();
    mock_git_client
        .expect_find_git_repo_root()
        .never()
        .returning(|path| Box::pin(async move { Some(path) }));
    crate::test_support::expect_test_origin(&mut mock_git_client);
    mock_git_client
        .expect_fetch_remote()
        .times(0..)
        .returning(|_, _| Box::pin(async { Ok(()) }));
    mock_git_client
        .expect_branch_tracking_statuses()
        .times(0..)
        .returning(|_| Box::pin(async { Ok(HashMap::new()) }));
    mock_git_client
        .expect_get_ref_ahead_behind()
        .times(0..)
        .returning(|_, _, _| Box::pin(async { Ok((0, 0)) }));
    install_mock_git_client(&mut app, mock_git_client);

    // Act
    let continued_session_id = app
        .continue_terminal_session("done-source")
        .await
        .expect("expected terminal continuation to succeed");

    // Assert
    assert_ne!(continued_session_id, "done-source");
    assert!(matches!(
        app.mode,
        AppMode::Prompt {
            ref input,
            ref session_id,
            ..
        } if session_id.as_str() == continued_session_id
            && input.text().is_empty()
    ));
    let continued_session = app
        .sessions
        .sessions()
        .iter()
        .find(|session| session.id == continued_session_id)
        .expect("expected created continuation draft");
    assert!(continued_session.is_draft_session());
    assert_eq!(continued_session.base_branch, "release");
    assert_eq!(continued_session.status, Status::Draft);
    assert_eq!(
        continued_session.prompt,
        format!("Use {merged_commit_hash} commit as an initial context for this session")
    );
    assert!(matches!(
        app.selected_session(),
        Some(session) if session.id == continued_session_id
    ));
}
