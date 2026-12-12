//! One-shot submission unit tests through the app-server client.

use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use ag_contracts::test_support::token_usage;
use ag_contracts::{
    ActivityEvent, ActivityKind, ActivityStatus, AgentRequestKind, OneShotRequest, PermissionMode,
    ReasoningLevel, SpeedMode,
};
use ag_protocol::TurnPromptAttachment;
use ag_session::{AgentKind, AgentModel, test_support as model_fixture};
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::agent::submission::{
    attempt_one_shot_app_server_repair, submit_one_shot_with_app_server_client,
};
use crate::app_server::{
    AppServerError, AppServerStreamEvent, AppServerTurnResponse, MockAppServerClient,
};

#[tokio::test]
/// Verifies app-server-backed one-shot execution returns the parsed
/// structured answer, usage totals, and all activity before returning.
async fn test_submit_one_shot_with_app_server_client_returns_protocol_response() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let (activity_tx, mut activity_rx) = mpsc::unbounded_channel();
    let mut app_server_client = MockAppServerClient::new();
    app_server_client
        .expect_run_turn()
        .times(1)
        .returning(|request, stream| {
            assert_eq!(request.model, model_fixture::CODEX_MODEL.as_str());
            assert!(matches!(
                request.request_kind,
                AgentRequestKind::UtilityPrompt
            ));
            assert_eq!(request.permission_mode, PermissionMode::ReadOnly);
            assert_eq!(request.prompt.text, "Generate title");
            assert_eq!(request.speed_mode, SpeedMode::Fast);

            Box::pin(async move {
                stream
                    .send(AppServerStreamEvent::ProgressUpdate("Reading".into()))
                    .expect("transport remains open");
                for status in [ActivityStatus::Running, ActivityStatus::Completed] {
                    stream
                        .send(AppServerStreamEvent::Activity(activity_event(status)))
                        .expect("transport remains open");
                }
                Ok(AppServerTurnResponse {
                    assistant_message: r#"{"answer":"Generated title"}"#.to_string(),
                    context_reset: false,
                    pid: Some(42),
                    provider_conversation_id: Some("thread-1".to_string()),
                    usage: token_usage(model_fixture::CODEX_MODEL.as_str(), 11, 7),
                })
            })
        });
    app_server_client
        .expect_shutdown_session()
        .times(1)
        .returning(|_| Box::pin(async {}));

    // Act
    let response = submit_one_shot_with_app_server_client(
        Arc::new(app_server_client),
        OneShotRequest {
            activity_tx: Some(activity_tx),
            attachments: Vec::new(),
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            provider_call_budget: None,
            harness: (AgentKind::Codex).to_string(),
            child_pid: None,
            folder: temp_directory.path().to_path_buf(),
            model: model_fixture::CODEX_MODEL.as_str().to_string(),
            permission_mode: PermissionMode::ReadOnly,
            prompt: "Generate title".to_string(),
            request_kind: AgentRequestKind::UtilityPrompt,
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
            reasoning_level: ReasoningLevel::default(),
            speed_mode: SpeedMode::Fast,
        },
        CancellationToken::new(),
        CancellationToken::new(),
    )
    .await
    .expect("one-shot prompt should succeed");

    // Assert
    assert_eq!(
        response.response.answers(),
        vec!["Generated title".to_string()]
    );
    assert_eq!(
        response.usage,
        token_usage(model_fixture::CODEX_MODEL.as_str(), 11, 7)
    );
    assert_eq!(
        activity_rx.try_recv().expect("started activity is ready"),
        activity_event(ActivityStatus::Running)
    );
    assert_eq!(
        activity_rx.try_recv().expect("completed activity is ready"),
        activity_event(ActivityStatus::Completed)
    );
    assert_eq!(
        activity_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Disconnected)
    );
}

#[tokio::test]
/// Verifies app-server turn failures shut down the temporary session and
/// clear the caller's shared child-process slot after delivering activity.
async fn test_submit_one_shot_with_app_server_client_clears_pid_after_turn_failure() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let child_pid = Arc::new(Mutex::new(Some(42)));
    let (activity_tx, mut activity_rx) = mpsc::unbounded_channel();
    let mut app_server_client = MockAppServerClient::new();
    app_server_client
        .expect_run_turn()
        .times(1)
        .returning(|_, stream| {
            Box::pin(async move {
                stream
                    .send(AppServerStreamEvent::Activity(activity_event(
                        ActivityStatus::Failed,
                    )))
                    .expect("transport remains open");
                Err(AppServerError::Provider(
                    "app-server turn failed".to_string(),
                ))
            })
        });
    app_server_client
        .expect_shutdown_session()
        .times(1)
        .returning(|_| Box::pin(async {}));

    // Act
    let error = submit_one_shot_with_app_server_client(
        Arc::new(app_server_client),
        OneShotRequest {
            activity_tx: Some(activity_tx),
            attachments: Vec::new(),
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            provider_call_budget: None,
            harness: (AgentKind::Codex).to_string(),
            child_pid: Some(Arc::clone(&child_pid)),
            folder: temp_directory.path().to_path_buf(),
            model: model_fixture::CODEX_MODEL.as_str().to_string(),
            permission_mode: PermissionMode::AutoEdit,
            prompt: "Generate title".to_string(),
            request_kind: AgentRequestKind::UtilityPrompt,
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
            reasoning_level: ReasoningLevel::default(),
            speed_mode: SpeedMode::Normal,
        },
        CancellationToken::new(),
        CancellationToken::new(),
    )
    .await
    .expect_err("app-server turn failure should surface");

    // Assert
    assert!(error.contains("app-server turn failed"));
    assert_eq!(
        activity_rx.try_recv().expect("failed activity is ready"),
        activity_event(ActivityStatus::Failed)
    );
    assert_eq!(
        activity_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Disconnected)
    );
    assert_eq!(
        *child_pid.lock().expect("child pid lock should succeed"),
        None
    );
}

#[tokio::test]
async fn one_shot_app_server_repair_preserves_permissions_and_conversation() {
    for permission_mode in PermissionMode::ALL
        .into_iter()
        .chain([PermissionMode::ReadOnlyOffline])
    {
        // Arrange
        let folder = tempdir().expect("workspace");
        let (activity_tx, mut activity_rx) = mpsc::unbounded_channel();
        let mut client = MockAppServerClient::new();
        client
            .expect_run_turn()
            .times(1)
            .returning(move |request, stream| {
                assert_eq!(request.permission_mode, permission_mode);
                assert_eq!(request.session_id, "one-shot-session");
                assert_eq!(
                    request.provider_conversation_id.as_deref(),
                    Some("native-session")
                );

                Box::pin(async move {
                    stream
                        .send(AppServerStreamEvent::Activity(activity_event(
                            ActivityStatus::Completed,
                        )))
                        .expect("transport remains open");
                    Ok(AppServerTurnResponse {
                        assistant_message: r#"{"answer":"Repaired"}"#.into(),
                        context_reset: false,
                        pid: None,
                        provider_conversation_id: Some("native-session".into()),
                        usage: token_usage("repair-model", 2, 1),
                    })
                })
            });
        let request = OneShotRequest {
            activity_tx: Some(activity_tx),
            attachments: Vec::new(),
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            provider_call_budget: None,
            harness: (AgentKind::Antigravity).to_string(),
            child_pid: None,
            folder: folder.path().to_owned(),
            model: AgentModel::Gemini4Argon.as_str().to_string(),
            permission_mode,
            prompt: "Generate title".into(),
            request_kind: AgentRequestKind::UtilityPrompt,
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
            reasoning_level: ReasoningLevel::default(),
            speed_mode: SpeedMode::Normal,
        };

        // Act
        let (response, repair_usage) = attempt_one_shot_app_server_repair(
            &client,
            "invalid JSON",
            "malformed",
            request,
            "one-shot-session",
            Some("native-session"),
            false,
        )
        .await
        .expect("repair succeeds");

        // Assert
        assert_eq!(response.to_display_text(), "Repaired");
        assert_eq!(repair_usage, token_usage("repair-model", 2, 1));
        assert_eq!(
            activity_rx.try_recv().expect("repair activity is ready"),
            activity_event(ActivityStatus::Completed)
        );
        assert_eq!(
            activity_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        );
    }
}

#[tokio::test]
/// Verifies app-server-backed one-shot execution rejects plain-text
/// utility output after both the original parse and the protocol-repair
/// retry fail.
async fn test_submit_one_shot_with_app_server_client_rejects_plain_text_utility_output() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let mut app_server_client = MockAppServerClient::new();
    app_server_client
        .expect_run_turn()
        .times(2)
        .returning(|request, _| {
            assert_eq!(request.model, model_fixture::CODEX_MODEL.as_str());
            assert_eq!(request.permission_mode, PermissionMode::ReadOnly);
            assert_eq!(request.speed_mode, SpeedMode::Fast);

            Box::pin(async {
                Ok(AppServerTurnResponse {
                    assistant_message: "plain text".to_string(),
                    context_reset: false,
                    pid: None,
                    provider_conversation_id: None,
                    usage: token_usage("model", 2, 1),
                })
            })
        });
    app_server_client
        .expect_shutdown_session()
        .times(1)
        .returning(|_| Box::pin(async {}));

    // Act
    let error = submit_one_shot_with_app_server_client(
        Arc::new(app_server_client),
        OneShotRequest {
            activity_tx: None,
            attachments: Vec::new(),
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            provider_call_budget: None,
            harness: (AgentKind::Codex).to_string(),
            child_pid: None,
            folder: temp_directory.path().to_path_buf(),
            model: model_fixture::CODEX_MODEL.as_str().to_string(),
            permission_mode: PermissionMode::ReadOnly,
            prompt: "Generate title".to_string(),
            request_kind: AgentRequestKind::UtilityPrompt,
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
            reasoning_level: ReasoningLevel::default(),
            speed_mode: SpeedMode::Fast,
        },
        CancellationToken::new(),
        CancellationToken::new(),
    )
    .await
    .expect_err("plain-text utility output should fail");

    // Assert
    assert!(error.contains("did not match the required JSON schema"));
    assert!(error.contains("debug_details:"));
    assert!(error.contains("response:\nplain text"));
}

#[tokio::test]
/// Verifies app-server-backed non-utility one-shot execution still
/// rejects plain-text output after both the original parse and the
/// protocol-repair retry fail.
async fn test_submit_one_shot_with_app_server_client_rejects_plain_text_non_utility_output() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let mut app_server_client = MockAppServerClient::new();
    app_server_client
        .expect_run_turn()
        .times(2)
        .returning(|request, _| {
            assert!(matches!(
                request.request_kind,
                AgentRequestKind::SessionStart
            ));

            Box::pin(async {
                Ok(AppServerTurnResponse {
                    assistant_message: "plain text".to_string(),
                    context_reset: false,
                    pid: None,
                    provider_conversation_id: None,
                    usage: token_usage("model", 2, 1),
                })
            })
        });
    app_server_client
        .expect_shutdown_session()
        .times(1)
        .returning(|_| Box::pin(async {}));

    // Act
    let error = submit_one_shot_with_app_server_client(
        Arc::new(app_server_client),
        OneShotRequest {
            activity_tx: None,
            attachments: Vec::new(),
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            provider_call_budget: None,
            harness: (AgentKind::Codex).to_string(),
            child_pid: None,
            folder: temp_directory.path().to_path_buf(),
            model: model_fixture::CODEX_MODEL.as_str().to_string(),
            permission_mode: PermissionMode::AutoEdit,
            prompt: "Generate title".to_string(),
            request_kind: AgentRequestKind::SessionStart,
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
            reasoning_level: ReasoningLevel::default(),
            speed_mode: SpeedMode::Normal,
        },
        CancellationToken::new(),
        CancellationToken::new(),
    )
    .await
    .expect_err("invalid non-utility output should fail");

    // Assert
    assert!(error.contains("did not match the required JSON schema"));
    assert!(error.contains("debug_details:"));
    assert!(error.contains("response:\nplain text"));
}

/// Representative provider activity whose metadata must survive submission.
fn activity_event(status: ActivityStatus) -> ActivityEvent {
    ActivityEvent {
        attempt_id: "attempt".into(),
        exit_code: None,
        facts: Box::default(),
        id: "call".into(),
        input: None,
        kind: ActivityKind::Tool,
        name: "read_file".into(),
        observed_at: SystemTime::UNIX_EPOCH,
        output: None,
        parent_id: Some("parent".into()),
        status,
    }
}

#[tokio::test]
/// Verifies one-shot images reach only the initial app-server turn; the
/// protocol repair stays text-only on the same session.
async fn test_submit_one_shot_with_app_server_client_sends_images_only_initially() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let attachment = TurnPromptAttachment {
        local_image_path: "design.png".into(),
        placeholder: "[Task image #1]".into(),
    };
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    let mut app_server_client = MockAppServerClient::new();
    app_server_client
        .expect_run_turn()
        .times(2)
        .returning(move |request, _| {
            let mut seen = recorded.lock().expect("turns");
            seen.push(request.prompt.attachments);
            let assistant_message = if seen.len() == 1 {
                "plain text"
            } else {
                r#"{"answer":"Seen"}"#
            }
            .to_string();

            Box::pin(async move {
                Ok(AppServerTurnResponse {
                    assistant_message,
                    context_reset: false,
                    pid: None,
                    provider_conversation_id: None,
                    usage: token_usage("model", 1, 1),
                })
            })
        });
    app_server_client
        .expect_shutdown_session()
        .times(1)
        .returning(|_| Box::pin(async {}));

    // Act
    let response = submit_one_shot_with_app_server_client(
        Arc::new(app_server_client),
        OneShotRequest {
            activity_tx: None,
            attachments: vec![attachment.clone()],
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            provider_call_budget: None,
            harness: (AgentKind::Codex).to_string(),
            child_pid: None,
            folder: temp_directory.path().to_path_buf(),
            model: model_fixture::CODEX_MODEL.as_str().to_string(),
            permission_mode: PermissionMode::ReadOnly,
            prompt: "Describe [Task image #1]".to_string(),
            request_kind: AgentRequestKind::UtilityPrompt,
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
            reasoning_level: ReasoningLevel::default(),
            speed_mode: SpeedMode::Normal,
        },
        CancellationToken::new(),
        CancellationToken::new(),
    )
    .await
    .expect("repaired one-shot prompt should succeed");

    // Assert
    assert_eq!(response.response.answers(), vec!["Seen".to_string()]);
    assert_eq!(*seen.lock().expect("turns"), [vec![attachment], Vec::new()]);
    assert_eq!(response.usage.models.len(), 1);
    assert_eq!(response.usage.models[0].requests, 2);
    assert_eq!(
        (
            response.usage.input_tokens(),
            response.usage.output_tokens()
        ),
        (2, 2)
    );
}
