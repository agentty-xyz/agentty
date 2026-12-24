//! Antigravity runtime lifecycle unit tests covering restored state, startup,
//! and turn execution failures.

#[cfg(unix)]
use std::ffi::OsString;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_contracts::{PermissionMode, ReasoningLevel, SpeedMode};
use ag_protocol::{TurnPrompt, TurnPromptAttachment};
use ag_session::AgentModel;
use ag_telemetry::Span;
use mockall::Sequence;
use opentelemetry::{KeyValue, global};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use tempfile::tempdir;
use tokio::sync::mpsc;

use crate::agent::app_server::antigravity::lifecycle::{
    AntigravityRuntimeState, append_conversation_argument, run_turn_with_runtime,
    run_turn_with_timeout, start_runtime_with_backend, start_runtime_with_built_command,
};
use crate::agent::app_server::stdio_transport::MockAppServerRuntimeTransport;
use crate::agent::backend::{AgentBackendError, MockAgentBackend};
use crate::app_server::{AppServerStreamEvent, AppServerTurnRequest};
use crate::app_server_transport;
use crate::telemetry::TRACER_PROVIDER_LOCK;

fn request(folder: PathBuf) -> AppServerTurnRequest {
    AppServerTurnRequest {
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        provider_call_budget: None,
        folder,
        live_transcript: None,
        main_checkout_root: None,
        model: AgentModel::Gemini4Argon.as_str().to_string(),
        permission_mode: PermissionMode::AutoEdit,
        persisted_instruction_conversation_id: None,
        agent_profile: ag_contracts::AgentDefinitionPrompt::default(),
        prompt: TurnPrompt::from("Inspect the architecture"),
        provider_conversation_id: None,
        reasoning_level: ReasoningLevel::High,
        replay_transcript: None,
        request_kind: ag_contracts::AgentRequestKind::SessionStart,
        session_id: "session-1".to_string(),
        session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
        speed_mode: SpeedMode::default(),
        sync_mcp: None,
        tool_environment: ag_contracts::ToolEnvironment::default(),
    }
}

#[test]
fn restored_state_exposes_conversation_and_matches_original_request() {
    // Arrange
    let folder = tempdir().expect("create runtime folder");
    let mut request = request(folder.path().to_path_buf());
    request.provider_conversation_id = Some("conversation-1".to_string());

    // Act
    let state = AntigravityRuntimeState::new(&request, None);

    // Assert
    assert_eq!(state.conversation_id(), Some("conversation-1"));
    assert!(state.restored_context());
    assert!(state.matches_request(&request));
}

#[test]
fn runtime_rejects_changed_launch_settings_and_new_attachment_roots() {
    // Arrange
    let folder = tempdir().expect("create runtime folder");
    let attachment_folder = tempdir().expect("create attachment folder");
    let request = request(folder.path().to_path_buf());
    let state = AntigravityRuntimeState::new(&request, None);
    let mut changed_model = request.clone();
    changed_model.model = "different-model".to_string();
    let mut changed_permission = request.clone();
    changed_permission.permission_mode = PermissionMode::ReadOnly;
    let mut changed_reasoning = request.clone();
    changed_reasoning.reasoning_level = ReasoningLevel::Low;
    let mut changed_tool_environment = request.clone();
    changed_tool_environment.tool_environment =
        ag_contracts::ToolEnvironment::with_build_jobs(std::num::NonZeroUsize::MIN, |_| None);
    let mut added_attachment = request;
    added_attachment.prompt.attachments = vec![TurnPromptAttachment {
        placeholder: "[Image #1]".to_string(),
        local_image_path: attachment_folder.path().join("image.png"),
    }];

    // Act / Assert
    assert!(!state.matches_request(&changed_model));
    assert!(!state.matches_request(&changed_permission));
    assert!(!state.matches_request(&changed_reasoning));
    assert!(!state.matches_request(&changed_tool_environment));
    assert!(!state.matches_request(&added_attachment));
}

#[test]
fn conversation_argument_is_appended_for_native_resume() {
    // Arrange
    let mut command = Command::new("agy");

    // Act
    append_conversation_argument(&mut command, "conversation-1");

    // Assert
    assert_eq!(
        command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        vec!["--conversation", "conversation-1"]
    );
}

#[tokio::test]
async fn prebuilt_runtime_starts_with_restored_state() {
    // Arrange
    let folder = tempdir().expect("create runtime folder");
    let mut request = request(folder.path().to_path_buf());
    request.provider_conversation_id = Some("conversation-1".to_string());

    // Act
    let (mut child, mut transport, state) =
        start_runtime_with_built_command(Command::new("cat"), &request, None)
            .expect("`cat` should start as an Antigravity runtime stand-in");

    // Assert
    assert_eq!(state.conversation_id(), Some("conversation-1"));
    assert!(state.restored_context());
    transport.close_stdin();
    app_server_transport::shutdown_child(&mut child).await;
}

#[tokio::test]
async fn backend_runtime_builds_and_starts_the_returned_command() {
    // Arrange
    let folder = tempdir().expect("create runtime folder");
    let request = request(folder.path().to_path_buf());
    let mut backend = MockAgentBackend::new();
    backend
        .expect_build_command()
        .times(1)
        .returning(|build_request| {
            assert_eq!(build_request.prompt, "Inspect the architecture");

            Ok(Command::new("cat"))
        });

    // Act
    let (mut child, mut transport, state) =
        start_runtime_with_backend(&request, &backend).expect("mock backend command should start");

    // Assert
    assert!(state.matches_request(&request));
    transport.close_stdin();
    app_server_transport::shutdown_child(&mut child).await;
}

#[test]
fn backend_runtime_wraps_command_build_errors() {
    // Arrange
    let folder = tempdir().expect("create runtime folder");
    let request = request(folder.path().to_path_buf());
    let mut backend = MockAgentBackend::new();
    backend.expect_build_command().times(1).returning(|_| {
        Err(AgentBackendError::CommandBuild(
            "unsupported test CLI".to_string(),
        ))
    });

    // Act
    let error = start_runtime_with_backend(&request, &backend)
        .err()
        .expect("command build failure should fail startup");

    // Assert
    assert_eq!(
        error.to_string(),
        "Failed to build Antigravity runtime command: unsupported test CLI"
    );
}

#[tokio::test]
async fn turn_writes_user_event_and_returns_step_usage() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let folder = tempdir().expect("create runtime folder");
    let request = request(folder.path().to_path_buf());
    let mut state = AntigravityRuntimeState::new(&request, None);
    let written_payload = Arc::new(Mutex::new(None));
    let mut transport = MockAppServerRuntimeTransport::new();
    let mut sequence = Sequence::new();
    let written_payload_clone = Arc::clone(&written_payload);
    transport
        .expect_write_json_line()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(move |payload| {
            *written_payload_clone.lock().expect("payload lock") = Some(payload);

            Box::pin(async { Ok(()) })
        });
    let lines = Arc::new(Mutex::new(vec![
        serde_json::json!({
            "event": "result",
            "result": {
                "conversation_id": "conversation-1",
                "status": "SUCCESS",
                "response": "{\"answer\":\"done\"}",
                "usage": {"input_tokens": 110, "output_tokens": 12},
            },
        })
        .to_string(),
        serde_json::json!({
            "event": "step_update",
            "step_update": {
                "conversation_id": "conversation-1",
                "step_index": 2,
                "state": "DONE",
                "step_type": "agent_response",
                "text_delta": "partial",
                "duration_seconds": 0.25,
                "usage": {"input_tokens": 10, "output_tokens": 2},
            },
        })
        .to_string(),
        serde_json::json!({"event":"step_update","step_update":{"conversation_id":"conversation-1","step_index":1,"step_type":"tool","state":"DONE","tool_info":{"name":"run_command","parameters":{"CommandLine":"pwd"},"output":"project"}}}).to_string(),
        serde_json::json!({"event": "init"}).to_string(),
        "not-json".to_string(),
    ]));
    transport.expect_next_stdout().times(5).returning(move || {
        let line = lines.lock().expect("line lock").pop();

        Box::pin(async move { Ok(line) })
    });
    let (stream_tx, mut stream_rx) = mpsc::unbounded_channel();

    // Act
    let output = Span::root("agent.attempt", Vec::new())
        .scope(run_turn_with_runtime(
            &mut transport,
            &mut state,
            &request.prompt,
            stream_tx,
        ))
        .await
        .expect("turn should succeed");

    // Assert
    assert_eq!(output.0, "{\"answer\":\"done\"}");
    assert_eq!((output.1.input_tokens(), output.1.output_tokens()), (10, 2));
    let spans = exporter.get_finished_spans().expect("spans");
    let attempt = spans
        .iter()
        .find(|span| span.name == "agent.attempt")
        .expect("attempt");
    let response = spans
        .iter()
        .find(|span| span.name == "agent.response")
        .expect("response step");
    assert_eq!(response.parent_span_id, attempt.span_context.span_id());
    assert!(
        response
            .attributes
            .contains(&KeyValue::new("agentty.provider.duration_ms", 250.0))
    );
    assert_eq!(state.conversation_id(), Some("conversation-1"));
    let payload = written_payload
        .lock()
        .expect("payload lock")
        .clone()
        .expect("prompt payload should be written");
    assert_eq!(payload["event"], "user");
    assert_eq!(payload["message"]["content"], "Inspect the architecture");
    assert_command_activity(stream_rx.try_recv().expect("tool activity"));
    assert_eq!(
        stream_rx.try_recv().expect("assistant delta should stream"),
        AppServerStreamEvent::AssistantMessage {
            is_delta: true,
            message: "partial".to_string(),
            phase: None,
        }
    );
}

/// Checks the rich activity emitted through the runtime boundary.
fn assert_command_activity(event: AppServerStreamEvent) {
    let activity = match event {
        AppServerStreamEvent::Activity(activity) => Some(activity),
        _ => None,
    }
    .expect("expected tool activity");
    assert_eq!(activity.input.as_deref(), Some("pwd"));
    assert_eq!(activity.output.as_deref(), Some("project"));
    assert_eq!(activity.status, ag_contracts::ActivityStatus::Completed);
}

#[tokio::test]
async fn turn_reports_runtime_eof_before_result() {
    // Arrange
    let folder = tempdir().expect("create runtime folder");
    let request = request(folder.path().to_path_buf());
    let mut state = AntigravityRuntimeState::new(&request, None);
    let mut transport = MockAppServerRuntimeTransport::new();
    transport
        .expect_write_json_line()
        .returning(|_| Box::pin(async { Ok(()) }));
    transport
        .expect_next_stdout()
        .returning(|| Box::pin(async { Ok(None) }));
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();

    // Act
    let error = run_turn_with_runtime(&mut transport, &mut state, &request.prompt, stream_tx)
        .await
        .expect_err("stdout EOF should fail the turn");

    // Assert
    assert_eq!(
        error.to_string(),
        "Antigravity terminated before emitting a turn result"
    );
}

#[tokio::test]
async fn turn_timeout_reports_configured_seconds() {
    // Arrange
    let folder = tempdir().expect("create runtime folder");
    let request = request(folder.path().to_path_buf());
    let mut state = AntigravityRuntimeState::new(&request, None);
    let mut transport = MockAppServerRuntimeTransport::new();
    transport
        .expect_write_json_line()
        .returning(|_| Box::pin(async { Ok(()) }));
    transport
        .expect_next_stdout()
        .returning(|| Box::pin(std::future::pending()));
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();

    // Act
    let error = run_turn_with_timeout(
        &mut transport,
        &mut state,
        &request.prompt,
        stream_tx,
        Duration::ZERO,
    )
    .await
    .expect_err("pending stdout should time out");

    // Assert
    assert_eq!(
        error.to_string(),
        "Timed out waiting for Antigravity turn completion after 0 seconds"
    );
}

#[tokio::test]
async fn turn_surfaces_provider_result_error() {
    // Arrange
    let folder = tempdir().expect("create runtime folder");
    let request = request(folder.path().to_path_buf());
    let mut state = AntigravityRuntimeState::new(&request, None);
    let mut transport = MockAppServerRuntimeTransport::new();
    transport
        .expect_write_json_line()
        .returning(|_| Box::pin(async { Ok(()) }));
    transport.expect_next_stdout().returning(|| {
        Box::pin(async {
            Ok(Some(
                serde_json::json!({
                    "event": "result",
                    "result": {"status": "ERROR", "error": "quota exhausted"},
                })
                .to_string(),
            ))
        })
    });
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();

    // Act
    let error = run_turn_with_runtime(&mut transport, &mut state, &request.prompt, stream_tx)
        .await
        .expect_err("failed provider result should fail the turn");

    // Assert
    assert_eq!(error.to_string(), "quota exhausted");
}

#[tokio::test]
async fn turn_reports_missing_result_response() {
    // Arrange
    let folder = tempdir().expect("create runtime folder");
    let request = request(folder.path().to_path_buf());
    let mut state = AntigravityRuntimeState::new(&request, None);
    let mut transport = MockAppServerRuntimeTransport::new();
    transport
        .expect_write_json_line()
        .returning(|_| Box::pin(async { Ok(()) }));
    transport.expect_next_stdout().returning(|| {
        Box::pin(async {
            Ok(Some(
                serde_json::json!({
                    "event": "result",
                    "result": {"status": "SUCCESS"},
                })
                .to_string(),
            ))
        })
    });
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();

    // Act
    let error = run_turn_with_runtime(&mut transport, &mut state, &request.prompt, stream_tx)
        .await
        .expect_err("response-free result should fail the turn");

    // Assert
    assert_eq!(
        error.to_string(),
        "Antigravity result did not contain a response"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn turn_rejects_non_utf8_attachment_path_before_writing() {
    // Arrange
    let folder = tempdir().expect("create runtime folder");
    let request = request(folder.path().to_path_buf());
    let mut state = AntigravityRuntimeState::new(&request, None);
    let prompt = TurnPrompt {
        attachments: vec![TurnPromptAttachment {
            placeholder: "[Image #1]".to_string(),
            local_image_path: OsString::from_vec(vec![0x66, 0x80, 0x6f]).into(),
        }],
        ..TurnPrompt::from("Review [Image #1]")
    };
    let mut transport = MockAppServerRuntimeTransport::new();
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();

    // Act
    let error = run_turn_with_runtime(&mut transport, &mut state, &prompt, stream_tx)
        .await
        .expect_err("non-UTF-8 image path should fail prompt rendering");

    // Assert
    assert_eq!(
        error.to_string(),
        "Antigravity prompt image path is not valid UTF-8"
    );
}

#[tokio::test]
async fn start_runtime_creates_and_matches_sync_mcp_dir() {
    // Arrange
    let folder = tempdir().expect("create runtime folder");
    let mut request = request(folder.path().to_path_buf());
    request.sync_mcp = Some(ag_contracts::SessionMcpServer {
        bearer_token: ag_contracts::McpBearerToken::new("agy-secret".to_string()),
        client: None,
        name: "agentty-sync".to_string(),
        records_decisions: false,
        url: "http://127.0.0.1:4321/mcp".to_string(),
    });
    let mut mock_backend = crate::agent::MockAgentBackend::new();
    let captured_dir = std::sync::Arc::new(std::sync::Mutex::new(None));
    mock_backend.expect_build_command().once().returning({
        let captured_dir = std::sync::Arc::clone(&captured_dir);
        move |build_req| {
            *captured_dir.lock().expect("dir lock") = build_req
                .sync_mcp_config_path
                .map(std::path::Path::to_path_buf);
            Ok(Command::new("cat"))
        }
    });

    // Act
    let (mut child, mut transport, state) = start_runtime_with_backend(&request, &mock_backend)
        .expect("runtime with sync mcp should start");
    let config_dir = captured_dir
        .lock()
        .expect("dir lock")
        .clone()
        .expect("sync_mcp_config_path passed to backend");

    // Assert
    assert!(config_dir.join(".agents/mcp_config.json").exists());
    assert!(state.matches_request(&request));
    let mut changed = request.clone();
    changed.sync_mcp = None;
    assert!(!state.matches_request(&changed));

    transport.close_stdin();
    app_server_transport::shutdown_child(&mut child).await;
    drop(state);
    assert!(!config_dir.exists());
}
