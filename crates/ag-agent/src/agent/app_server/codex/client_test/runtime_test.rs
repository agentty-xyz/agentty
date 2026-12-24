//! Codex app-server runtime reuse, thread startup, and turn event loop unit
//! tests.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_contracts::{ReasoningLevel, SpeedMode, ToolPolicy};
use ag_protocol::{ProtocolRequestProfile, ProtocolSchemaInstructionMode, TurnPrompt};
use ag_session::test_support as model_fixture;
use mockall::Sequence;
use serde_json::Value;
use tempfile::tempdir;
use tokio::sync::mpsc;

use super::support::{
    build_stopped_session_runtime, expect_commentary_then_completed_final_turn,
    expect_user_input_request_turn, remember_request_id,
};
use crate::agent::app_server::client::{
    RuntimeClientProvider, RuntimeClientRuntime, RuntimeTurnOptions,
};
use crate::agent::app_server::codex::client::{CodexRuntimeProvider, CodexSessionRuntime};
use crate::agent::app_server::codex::{lifecycle, stream_parser, usage};
use crate::agent::app_server::stdio_transport::{
    AppServerStdioTransport, MockAppServerRuntimeTransport as MockCodexRuntimeTransport,
};
use crate::app_server::{AppServerError, AppServerTurnRequest};
use crate::app_server_transport;

#[tokio::test]
async fn runtime_reuse_requires_matching_permission_mode() {
    // Arrange
    let mut runtime = build_stopped_session_runtime("thread-permission");
    let mut request = runtime_request(&runtime);

    // Act
    let auto_edit_matches = runtime.matches_request(&request);
    request.permission_mode = ag_contracts::PermissionMode::ReadOnly;
    let read_only_matches = runtime.matches_request(&request);
    runtime.shutdown_runtime().await;

    // Assert
    assert!(auto_edit_matches);
    assert!(!read_only_matches);
}

#[tokio::test]
async fn runtime_reuse_requires_matching_execution_policy_and_tool_environment() {
    // Arrange
    let mut runtime = build_stopped_session_runtime("thread-policy");
    let mut request = runtime_request(&runtime);
    let mut capped = runtime_request(&runtime);
    capped.tool_environment =
        ag_contracts::ToolEnvironment::with_build_jobs(std::num::NonZeroUsize::MIN, |_| None);
    // Act
    let original_matches = runtime.matches_request(&request);
    let capped_matches = runtime.matches_request(&capped);
    request.execution_policy.max_concurrent_subagents = std::num::NonZeroUsize::new(4);
    let changed_matches = runtime.matches_request(&request);
    request.execution_policy = ag_contracts::ExecutionPolicy::default();
    request.sync_mcp = Some(ag_contracts::SessionMcpServer {
        bearer_token: ag_contracts::McpBearerToken::new("codex-secret".to_string()),
        client: None,
        name: "agentty-sync".to_string(),
        records_decisions: false,
        url: "http://127.0.0.1:4321/mcp".to_string(),
    });
    let sync_mcp_matches = runtime.matches_request(&request);
    runtime.shutdown_runtime().await;
    // Assert
    assert!(original_matches);
    assert!(!capped_matches);
    assert!(!changed_matches);
    assert!(!sync_mcp_matches);
}

#[tokio::test]
async fn bootstrapped_runtime_reports_its_restored_thread() {
    // Arrange
    let folder = tempdir().expect("runtime folder");
    let mut stopped_runtime = build_stopped_session_runtime("thread-restored");
    let mut request = runtime_request(&stopped_runtime);
    stopped_runtime.shutdown_runtime().await;
    request.folder = folder.path().to_path_buf();
    request.provider_conversation_id = Some("thread-restored".to_string());
    let script = r#"while IFS= read -r request; do
        case "$request" in *'"method":"initialized"'*) continue ;; esac
        request_id=$(printf '%s' "$request" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
        printf '{"id":"%s","result":{"thread":{"id":"thread-restored"}}}\n' "$request_id"
    done"#;
    let mut command = std::process::Command::new("sh");
    command.arg("-c").arg(script);

    // Act
    let mut runtime = lifecycle::start_runtime_with_built_command(command, &request)
        .await
        .map(CodexSessionRuntime::from_parts)
        .expect("fixture bootstrap should succeed");

    // Assert
    assert!(runtime.pid().is_some());
    assert_eq!(
        runtime.provider_conversation_id().as_deref(),
        Some("thread-restored")
    );
    assert!(runtime.restored_context());
    assert!(runtime.matches_request(&request));
    runtime.shutdown_runtime().await;
}

#[tokio::test]
async fn provider_conversation_id_is_absent_until_a_thread_is_assigned() {
    // Arrange
    let mut runtime = build_stopped_session_runtime("thread-assigned");
    let assigned_conversation_id = runtime.provider_conversation_id();

    // Act
    runtime.state.thread_id.clear();
    let pending_conversation_id = runtime.provider_conversation_id();
    runtime.shutdown_runtime().await;

    // Assert
    assert_eq!(assigned_conversation_id.as_deref(), Some("thread-assigned"));
    assert_eq!(pending_conversation_id, None);
}

#[tokio::test]
async fn start_runtime_rejects_unsupported_execution_policy_without_spawning() {
    // Arrange
    let mut stopped_runtime = build_stopped_session_runtime("thread-policy");
    let mut request = runtime_request(&stopped_runtime);
    stopped_runtime.shutdown_runtime().await;
    request.execution_policy.tools = ToolPolicy::AllowOnly(vec!["Read".to_string()]);

    // Act
    let result = CodexRuntimeProvider::start_runtime(request).await;

    // Assert
    assert!(matches!(
        result,
        Err(AppServerError::Provider(message))
            if message.starts_with("Failed to build `codex app-server` command")
    ));
}

#[test]
fn codex_runtimes_are_retained_steerable_and_enforce_schema_at_transport_level() {
    // Arrange / Act
    let retains_runtime = CodexRuntimeProvider::retain_runtime_after_turn();
    let schema_instruction_mode = CodexRuntimeProvider::schema_instruction_mode();
    let supports_steering = CodexRuntimeProvider::supports_steering();

    // Assert
    assert!(retains_runtime);
    assert!(supports_steering);
    assert_eq!(
        schema_instruction_mode,
        ProtocolSchemaInstructionMode::TransportSchema
    );
}

#[tokio::test]
async fn run_turn_forwards_speed_mode_and_surfaces_transport_failures() {
    // Arrange
    let mut runtime = build_stopped_session_runtime("thread-run-turn");
    let prompt = TurnPrompt::from("Implement the task");
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();

    // Act
    let result = CodexRuntimeProvider::run_turn(
        &mut runtime,
        &prompt,
        RuntimeTurnOptions {
            protocol_profile: ProtocolRequestProfile::SessionTurn,
            reasoning_level: ReasoningLevel::default(),
            session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
            speed_mode: SpeedMode::Fast,
        },
        stream_tx,
        None,
    )
    .await;

    // Assert
    let error = result.expect_err("a closed runtime stdin should fail the turn");
    assert!(matches!(error, AppServerError::Transport(_)));
}

#[test]
fn turn_completed_timeout_error_includes_timeout_seconds() {
    // Arrange
    let timeout = Duration::from_secs(9_001);

    // Act
    let error = lifecycle::turn_completed_timeout_error(timeout);

    // Assert
    let error_message = error.to_string();
    assert!(error_message.contains("9001"));
    assert!(error_message.contains("turn/completed"));
}

#[tokio::test]
async fn start_thread_returns_thread_id_from_matching_response() {
    // Arrange
    let folder = tempdir().expect("temporary folder should be created");
    let request_id = Arc::new(Mutex::new(None));
    let mut transport = MockCodexRuntimeTransport::new();
    let mut sequence = Sequence::new();

    transport
        .expect_write_json_line()
        .times(1)
        .in_sequence(&mut sequence)
        .withf({
            let folder = folder.path().to_path_buf();

            move |payload| {
                payload.get("method").and_then(Value::as_str) == Some("thread/start")
                    && payload
                        .get("params")
                        .and_then(|params| params.get("cwd"))
                        .and_then(Value::as_str)
                        == Some(folder.to_string_lossy().as_ref())
            }
        })
        .returning({
            let request_id = Arc::clone(&request_id);

            move |payload| {
                remember_request_id(&request_id, &payload);

                Box::pin(async { Ok(()) })
            }
        });
    transport
        .expect_wait_for_response_line()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(move |_| {
            let response_id = request_id
                .lock()
                .expect("request id mutex should lock")
                .clone()
                .expect("thread/start id should be recorded");

            Box::pin(async move {
                Ok(serde_json::json!({
                    "id": response_id,
                    "result": {"thread": {"id": "thread-123"}}
                })
                .to_string())
            })
        });

    // Act
    let thread_id = lifecycle::start_thread(
        &mut transport,
        folder.path(),
        model_fixture::CODEX_MODEL.as_str(),
        ag_contracts::PermissionMode::AutoEdit,
        ReasoningLevel::default(),
        SpeedMode::default(),
    )
    .await;

    // Assert
    assert_eq!(thread_id.expect("thread should start"), "thread-123");
}

#[tokio::test]
async fn start_or_resume_thread_falls_back_to_thread_start_after_resume_failure() {
    // Arrange
    let folder = tempdir().expect("temporary folder should be created");
    let resume_id = Arc::new(Mutex::new(None));
    let start_id = Arc::new(Mutex::new(None));
    let mut transport = MockCodexRuntimeTransport::new();
    let mut sequence = Sequence::new();

    transport
        .expect_write_json_line()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(|payload| payload.get("method").and_then(Value::as_str) == Some("thread/resume"))
        .returning({
            let resume_id = Arc::clone(&resume_id);

            move |payload| {
                remember_request_id(&resume_id, &payload);

                Box::pin(async { Ok(()) })
            }
        });
    transport
        .expect_wait_for_response_line()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(move |_| {
            let response_id = resume_id
                .lock()
                .expect("resume mutex should lock")
                .clone()
                .expect("resume id should be recorded");

            Box::pin(async move {
                Ok(serde_json::json!({
                    "id": response_id,
                    "result": {"thread": {}}
                })
                .to_string())
            })
        });
    transport
        .expect_write_json_line()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(|payload| payload.get("method").and_then(Value::as_str) == Some("thread/start"))
        .returning({
            let start_id = Arc::clone(&start_id);

            move |payload| {
                remember_request_id(&start_id, &payload);

                Box::pin(async { Ok(()) })
            }
        });
    transport
        .expect_wait_for_response_line()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(move |_| {
            let response_id = start_id
                .lock()
                .expect("start mutex should lock")
                .clone()
                .expect("start id should be recorded");

            Box::pin(async move {
                Ok(serde_json::json!({
                    "id": response_id,
                    "result": {"thread": {"id": "thread-started"}}
                })
                .to_string())
            })
        });

    // Act
    let thread = lifecycle::start_or_resume_thread(
        &mut transport,
        folder.path(),
        model_fixture::CODEX_MODEL.as_str(),
        Some("thread-existing"),
        ag_contracts::PermissionMode::AutoEdit,
        ReasoningLevel::default(),
        SpeedMode::default(),
    )
    .await;

    // Assert
    assert_eq!(
        thread.expect("thread should be started after resume failure"),
        ("thread-started".to_string(), false)
    );
}

#[tokio::test]
async fn execute_turn_event_loop_answers_user_input_request_without_blocking() {
    // Arrange
    let folder = tempdir().expect("temporary folder should be created");
    let turn_start_id = Arc::new(Mutex::new(None));
    let mut transport = MockCodexRuntimeTransport::new();
    let mut sequence = Sequence::new();
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();

    expect_user_input_request_turn(&mut transport, &mut sequence, turn_start_id);

    // Act
    let result = lifecycle::execute_turn_event_loop(
        &mut transport,
        lifecycle::CodexTurnEventLoopInput {
            folder: folder.path(),
            model: model_fixture::CODEX_MODEL.as_str(),
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            prompt: "Implement the task".into(),
            protocol_profile: ProtocolRequestProfile::SessionTurn,
            reasoning_level: ReasoningLevel::default(),
            session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
            speed_mode: SpeedMode::default(),
            steering: None,
            stream_tx,
            thread_id: "thread-1",
            turn_timeout: app_server_transport::TURN_TIMEOUT,
            usage_state: &mut usage::UsageTracker::default(),
        },
    )
    .await;

    // Assert
    let (message, turn_usage) = result.expect("turn should complete");
    assert_eq!(message, String::new());
    assert_eq!(turn_usage.models.len(), 1);
    assert_eq!(
        turn_usage.models[0].model,
        model_fixture::CODEX_MODEL.as_str()
    );
    assert_eq!(turn_usage.models[0].unreported_requests, 1);
    assert_eq!(turn_usage.input_tokens(), 0);
}

#[tokio::test]
async fn execute_turn_event_loop_prefers_completed_final_message_over_commentary() {
    // Arrange
    let folder = tempdir().expect("temporary folder should be created");
    let turn_start_id = Arc::new(Mutex::new(None));
    let mut transport = MockCodexRuntimeTransport::new();
    let mut sequence = Sequence::new();
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();
    let final_response = r#"{"answer":"Final focused review.","questions":[]}"#;

    expect_commentary_then_completed_final_turn(
        &mut transport,
        &mut sequence,
        turn_start_id,
        final_response,
    );

    // Act
    let result = lifecycle::execute_turn_event_loop(
        &mut transport,
        lifecycle::CodexTurnEventLoopInput {
            folder: folder.path(),
            model: model_fixture::CODEX_MODEL.as_str(),
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            prompt: "Review the current diff".into(),
            protocol_profile: ProtocolRequestProfile::SessionTurn,
            reasoning_level: ReasoningLevel::default(),
            session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
            speed_mode: SpeedMode::default(),
            steering: None,
            stream_tx,
            thread_id: "thread-1",
            turn_timeout: app_server_transport::TURN_TIMEOUT,
            usage_state: &mut usage::UsageTracker::default(),
        },
    )
    .await;

    // Assert
    let (message, turn_usage) = result.expect("turn should return its final answer");
    assert_eq!(message, final_response);
    assert_eq!(turn_usage.models[0].unreported_requests, 1);
}

#[test]
fn parse_turn_completed_returns_success_for_completed_turn() {
    // Arrange
    let response_value = serde_json::json!({
        "method": "turn/completed",
        "params": {
            "turn": {
                "id": "turn-123",
                "status": "completed"
            }
        }
    });

    // Act
    let turn_result = stream_parser::parse_turn_completed(&response_value, Some("turn-123"));

    // Assert
    assert_eq!(turn_result, Some(Ok(())));
}

fn runtime_request(runtime: &CodexSessionRuntime) -> AppServerTurnRequest {
    AppServerTurnRequest {
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        provider_call_budget: None,
        folder: runtime.state.folder.clone(),
        live_transcript: None,
        main_checkout_root: None,
        model: runtime.state.model.clone(),
        permission_mode: ag_contracts::PermissionMode::AutoEdit,
        persisted_instruction_conversation_id: None,
        agent_profile: ag_contracts::AgentDefinitionPrompt::default(),
        prompt: TurnPrompt::from("Continue"),
        provider_conversation_id: Some("thread-permission".to_string()),
        reasoning_level: ReasoningLevel::default(),
        replay_transcript: None,
        request_kind: ag_contracts::AgentRequestKind::SessionResume,
        session_id: "session-1".to_string(),
        session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
        speed_mode: SpeedMode::default(),
        sync_mcp: None,
        tool_environment: ag_contracts::ToolEnvironment::default(),
    }
}

#[tokio::test]
async fn isolated_context_reset_keeps_process_and_discards_previous_conversation() {
    // Arrange
    let mut runtime = build_stopped_session_runtime("old-thread");
    let request = runtime_request(&runtime);
    let failed = CodexRuntimeProvider::reset_context(&mut runtime, &request).await;
    assert!(failed.is_err());
    runtime.shutdown_runtime().await;
    let script = r#"while IFS= read -r request; do
        request_id=$(printf '%s' "$request" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
        printf '{"id":"%s","result":{"thread":{"id":"fresh-context"}}}\n' "$request_id"
    done"#;
    let mut command = std::process::Command::new("sh");
    command.arg("-c").arg(script);
    let (child, stdin, stdout) =
        app_server_transport::spawn_runtime_command(command, "fixture").expect("runtime");
    runtime.child = child;
    runtime.transport = AppServerStdioTransport::new(stdin, stdout, "stdin", "stdout");
    runtime.state.restored_context = true;
    runtime.state.latest_input_tokens = 90_000;
    runtime.state.usage.begin_turn();
    runtime.state.usage.observe(&serde_json::json!({"method":"thread/tokenUsage/updated","params":{"tokenUsage":{"total":{"inputTokens":50,"outputTokens":10},"last":{"inputTokens":50,"outputTokens":10}}}}), None);

    let pid = runtime.pid();
    // Act
    let reset = CodexRuntimeProvider::reset_context(&mut runtime, &request)
        .await
        .expect("fresh context");
    // Assert
    assert!(reset);
    assert_eq!(runtime.pid(), pid);
    assert_eq!(runtime.state.thread_id, "fresh-context");
    assert!(!runtime.state.restored_context);
    assert_eq!(runtime.state.latest_input_tokens, 0);
    assert_eq!(runtime.state.usage.latest_input, None);
    runtime.state.usage.begin_turn();
    runtime.state.usage.observe(&serde_json::json!({"method":"thread/tokenUsage/updated","params":{"tokenUsage":{"total":{"inputTokens":100,"outputTokens":15},"last":{"inputTokens":100,"outputTokens":15}}}}), None);
    assert_eq!(runtime.state.usage.totals(), Some((100, 15)));
    runtime.shutdown_runtime().await;
}
