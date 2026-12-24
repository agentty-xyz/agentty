//! Codex runtime lifecycle unit tests covering bootstrap, turn tracking,
//! usage billing, and event loop termination.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_contracts::test_support::token_usage;
use ag_contracts::{ContextFill, PermissionMode, ReasoningLevel, SpeedMode};
use ag_protocol::{ProtocolRequestProfile, TurnPrompt};
use ag_session::test_support as model_fixture;
use ag_telemetry::Span;
use mockall::Sequence;
use opentelemetry::{KeyValue, global};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use serde_json::Value;
use tempfile::tempdir;
use tokio::sync::mpsc;

use super::support::remember_request_id;
use crate::agent::app_server::codex::lifecycle::{
    CodexRuntimeState, CodexTurnEventLoopInput, CodexTurnEventLoopState, compaction_timeout_error,
    execute_turn_event_loop, finalize_turn_completion, initialize_runtime, resume_thread,
    runtime_command, start_runtime, start_runtime_with_built_command, start_thread,
    turn_completed_timeout_error,
};
use crate::agent::app_server::codex::usage;
use crate::agent::app_server::stdio_transport::MockAppServerRuntimeTransport as MockCodexRuntimeTransport;
use crate::app_server::{AppServerError, AppServerStreamEvent, AppServerTurnRequest};
use crate::app_server_transport::AppServerTransportError;
use crate::telemetry::TRACER_PROVIDER_LOCK;

#[tokio::test]
async fn codex_turn_processing_traces_only_operations_from_the_active_turn_and_thread() {
    // Arrange
    let _guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let (stream_tx, mut stream_rx) = mpsc::unbounded_channel();

    // Act
    Span::root("agent.attempt", Vec::new()).scope(async {
        let mut state = CodexTurnEventLoopState::new(stream_tx, ProtocolRequestProfile::SessionTurn, "thread-1");
        state.process_turn_start_response(&serde_json::json!({"result": {"turn": {"id": "turn-1"}}})).expect("turn start");
        for (method, thread, turn, id) in [
            ("item/started", "thread-1", "turn-1", "call-1"),
            ("item/completed", "thread-2", "turn-1", "call-1"),
            ("item/started", "thread-1", "turn-2", "other-call"),
            ("item/completed", "thread-1", "turn-1", "call-1"),
        ] {
            state.process_stream_response(&serde_json::json!({"method": method, "params": {
                "threadId": thread, "turnId": turn,
                "item": {"id": id, "type": "commandExecution", "exitCode": 0, "command": "cargo test private command", "durationMs": 30},
            }})).expect("stream event");
        }
        state.process_stream_response(&serde_json::json!({"method": "turn/completed", "params": {
            "threadId": "thread-1", "turn": {"id": "turn-1", "status": "completed"},
        }})).expect("turn completion without a snapshot");
    }).await;

    // Assert
    let spans = exporter.get_finished_spans().expect("spans");
    assert_eq!(spans.len(), 2);
    let attempt = spans
        .iter()
        .find(|span| span.name == "agent.attempt")
        .expect("attempt");
    let tool = spans
        .iter()
        .find(|span| span.name == "agent.tool")
        .expect("tool");
    assert_eq!(tool.parent_span_id, attempt.span_context.span_id());
    assert!(
        tool.attributes
            .contains(&KeyValue::new("agentty.timing.source", "lifecycle"))
    );
    assert!(
        tool.attributes
            .contains(&KeyValue::new("agentty.outcome", "completed"))
    );
    assert!(!format!("{spans:?}").contains("private"));
    let activities = std::iter::from_fn(|| stream_rx.try_recv().ok())
        .filter_map(|event| match event {
            crate::app_server::AppServerStreamEvent::Activity(activity) => Some(activity),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(activities.len(), 2);
    assert_eq!(activities[0].id, "call-1");
    assert_eq!(
        activities[1].status,
        ag_contracts::ActivityStatus::Completed
    );
}

#[tokio::test]
async fn codex_terminal_items_complete_responses_and_deduplicate_item_notifications() {
    // Arrange
    let _guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();
    let items = serde_json::json!([
        {"id": "completion-only", "type": "agentMessage", "text": "private final response"},
        {"id": "started", "type": "agentMessage", "text": "private final response"},
        {"id": "already-completed", "type": "agentMessage", "text": "private final response"},
        {"id": "command", "type": "commandExecution", "command": "cargo test private command", "exitCode": 17, "durationMs": 30},
    ]);

    // Act
    Span::root("agent.attempt", Vec::new()).scope(async {
        let mut state = CodexTurnEventLoopState::new(stream_tx, ProtocolRequestProfile::SessionTurn, "thread-1");
        state.process_turn_start_response(&serde_json::json!({"result": {"turn": {"id": "turn-1"}}})).expect("turn start");
        for item in items.as_array().expect("items").iter().skip(1) {
            state.process_stream_response(&serde_json::json!({"method": "item/started", "params": {
                "threadId": "thread-1", "turnId": "turn-1", "item": item,
            }})).expect("item start");
        }
        state.process_stream_response(&serde_json::json!({"method": "item/completed", "params": {
            "threadId": "thread-1", "turnId": "turn-1", "item": items[2],
        }})).expect("standalone completion");
        let result = state.process_stream_response(&serde_json::json!({"method": "turn/completed", "params": {
            "threadId": "thread-1", "turn": {"id": "turn-1", "status": "completed", "items": items},
        }})).expect("turn completion");
        let (message, turn_usage) = result.expect("completed turn");
        assert_eq!(message, "private final response");
        assert_eq!(turn_usage.models[0].unreported_requests, 1);
    }).await;

    // Assert
    let spans = exporter.get_finished_spans().expect("spans");
    let attempt = spans
        .iter()
        .find(|span| span.name == "agent.attempt")
        .expect("attempt");
    assert_eq!(spans.len(), 5);
    let responses = spans
        .iter()
        .filter(|span| span.name == "agent.response")
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 3);
    for response in &responses {
        assert_eq!(response.parent_span_id, attempt.span_context.span_id());
        assert_eq!(
            response.span_context.trace_id(),
            attempt.span_context.trace_id()
        );
        assert!(
            response
                .attributes
                .contains(&KeyValue::new("agentty.outcome", "completed"))
        );
    }
    assert_eq!(
        responses
            .iter()
            .filter(|span| span
                .attributes
                .contains(&KeyValue::new("agentty.timing.source", "lifecycle")))
            .count(),
        2
    );
    assert_eq!(
        responses
            .iter()
            .filter(|span| span
                .attributes
                .contains(&KeyValue::new("agentty.timing.source", "completion")))
            .count(),
        1
    );
    let tool = spans
        .iter()
        .find(|span| span.name == "agent.tool")
        .expect("command");
    assert!(
        tool.attributes
            .contains(&KeyValue::new("agentty.outcome", "failed"))
    );
    assert!(
        tool.attributes
            .contains(&KeyValue::new("agentty.provider.exit_code", 17_i64))
    );
    assert!(
        tool.attributes
            .contains(&KeyValue::new("agentty.provider.duration_ms", 30.0))
    );
    assert!(!format!("{spans:?}").contains("private"));
}

#[tokio::test]
async fn codex_terminal_items_require_a_matching_successful_turn_and_thread() {
    // Arrange
    let _guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let ignored_completions = [
        serde_json::json!({"threadId": "thread-1", "turnId": "turn-1", "turn": {"id": "other-turn", "status": "completed"}}),
        serde_json::json!({"threadId": "thread-1", "turn": {"status": "completed"}}),
        serde_json::json!({"threadId": "other-thread", "turn": {"id": "turn-1", "status": "completed"}}),
        serde_json::json!({"threadId": "thread-1", "turn": {"id": "turn-1", "status": "failed"}}),
        serde_json::json!({"threadId": "thread-1", "turn": {"id": "turn-1", "status": "interrupted"}}),
    ];

    // Act
    Span::root("agent.attempt", Vec::new()).scope(async {
        for mut params in ignored_completions.clone() {
            let (stream_tx, _stream_rx) = mpsc::unbounded_channel();
            let mut state = CodexTurnEventLoopState::new(stream_tx, ProtocolRequestProfile::SessionTurn, "thread-1");
            state.process_turn_start_response(&serde_json::json!({"result": {"turn": {"id": "turn-1"}}})).expect("turn start");
            state.process_stream_response(&serde_json::json!({"method": "item/started", "params": {
                "threadId": "thread-1", "turnId": "turn-1", "item": {"id": "started", "type": "agentMessage"},
            }})).expect("item start");
            params["turn"]["items"] = serde_json::json!([
                {"id": "started", "type": "agentMessage", "text": "private ignored response"},
                {"id": "completion-only", "type": "agentMessage", "text": "private ignored response"},
            ]);
            let _ = state.process_stream_response(&serde_json::json!({"method": "turn/completed", "params": params}));
        }
    }).await;

    // Assert
    let spans = exporter.get_finished_spans().expect("spans");
    assert_eq!(spans.len(), ignored_completions.len() + 1);
    for response in spans.iter().filter(|span| span.name == "agent.response") {
        assert!(
            response
                .attributes
                .contains(&KeyValue::new("agentty.timing.source", "lifecycle"))
        );
        assert!(
            response
                .attributes
                .contains(&KeyValue::new("agentty.outcome", "canceled"))
        );
    }
    assert!(!format!("{spans:?}").contains("private"));
}

#[tokio::test]
async fn start_runtime_omits_agent_profile_from_the_process_command() {
    // Arrange
    let runtime_parent = tempdir().expect("create runtime parent");
    let request = AppServerTurnRequest {
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        provider_call_budget: None,
        folder: runtime_parent.path().join("missing-runtime"),
        live_transcript: None,
        main_checkout_root: None,
        model: model_fixture::CODEX_MODEL.as_str().to_string(),
        permission_mode: PermissionMode::AutoEdit,
        agent_profile: ag_contracts::AgentDefinitionPrompt::active(
            "Review carefully.".to_string(),
            true,
        ),
        prompt: TurnPrompt::from("Run the turn"),
        request_kind: ag_contracts::AgentRequestKind::SessionStart,
        session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
        replay_transcript: None,
        provider_conversation_id: None,
        persisted_instruction_conversation_id: None,
        reasoning_level: ReasoningLevel::High,
        session_id: "session-1".to_string(),
        speed_mode: SpeedMode::default(),
        sync_mcp: None,
        tool_environment: ag_contracts::ToolEnvironment::default(),
    };

    // Act
    let result = start_runtime(&request).await;

    // Assert
    assert!(matches!(
        result,
        Err(error)
            if error.to_string().contains("Failed to spawn `codex app-server`")
                && !error.to_string().contains("Review carefully.")
    ));
}

#[tokio::test]
async fn an_offline_runtime_whose_mcp_servers_cannot_be_listed_does_not_start() {
    // Arrange: `codex mcp list` cannot run in a folder that is gone.
    let runtime_parent = tempdir().expect("create runtime parent");
    let request = AppServerTurnRequest {
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        provider_call_budget: None,
        folder: runtime_parent.path().join("missing-runtime"),
        live_transcript: None,
        main_checkout_root: None,
        model: model_fixture::CODEX_MODEL.as_str().to_string(),
        permission_mode: PermissionMode::ReadOnlyOffline,
        agent_profile: ag_contracts::AgentDefinitionPrompt::default(),
        prompt: TurnPrompt::from("Direct the graphs"),
        request_kind: ag_contracts::AgentRequestKind::SessionStart,
        session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
        replay_transcript: None,
        provider_conversation_id: None,
        persisted_instruction_conversation_id: None,
        reasoning_level: ReasoningLevel::High,
        session_id: "session-1".to_string(),
        speed_mode: SpeedMode::default(),
        sync_mcp: None,
        tool_environment: ag_contracts::ToolEnvironment::default(),
    };

    // Act
    let result = start_runtime(&request).await;

    // Assert
    assert!(matches!(
        result,
        Err(error)
            if error.to_string().contains(
                "Codex did not start an offline turn, since its MCP servers and features \
                 could not be switched off: `codex mcp list --json` could not start"
            )
    ));
}

#[tokio::test]
async fn an_offline_runtime_starts_with_what_its_listings_name_switched_off() {
    // Arrange: one configured server and one feature that is on.
    let folder = tempdir().expect("create runtime folder");
    let request = AppServerTurnRequest {
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        provider_call_budget: None,
        folder: folder.path().to_path_buf(),
        live_transcript: None,
        main_checkout_root: None,
        model: model_fixture::CODEX_MODEL.as_str().to_string(),
        permission_mode: PermissionMode::ReadOnlyOffline,
        agent_profile: ag_contracts::AgentDefinitionPrompt::default(),
        prompt: TurnPrompt::from("Direct the graphs"),
        request_kind: ag_contracts::AgentRequestKind::SessionResume,
        session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
        replay_transcript: None,
        provider_conversation_id: None,
        persisted_instruction_conversation_id: None,
        reasoning_level: ReasoningLevel::High,
        session_id: "session-1".to_string(),
        speed_mode: SpeedMode::default(),
        sync_mcp: None,
        tool_environment: ag_contracts::ToolEnvironment::default(),
    };
    let listing = |script: &str| {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", script]);

        command
    };

    // Act
    let command = runtime_command(
        &request,
        crate::agent::app_server::codex::offline::Listings {
            features: listing("printf 'apps stable true\\n'"),
            servers: listing(r#"printf '%s' '[{"name":"github"}]'"#),
        },
    )
    .await
    .expect("command");

    // Assert: the overrides precede the subcommand they configure.
    let arguments = command
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let app_server = arguments
        .iter()
        .position(|argument| argument == "app-server")
        .expect("subcommand");
    assert_eq!(
        arguments[..app_server]
            .windows(2)
            .filter(|pair| pair[0] == "-c")
            .map(|pair| pair[1].as_str())
            .collect::<Vec<_>>(),
        ["mcp_servers.github.enabled=false", "features.apps=false"]
    );
}

#[tokio::test]
async fn start_runtime_with_built_command_bootstraps_thread_start_with_the_requested_speed() {
    // Arrange
    let folder = tempdir().expect("create runtime folder");
    let request = AppServerTurnRequest {
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        provider_call_budget: None,
        folder: folder.path().to_path_buf(),
        live_transcript: None,
        main_checkout_root: None,
        model: model_fixture::CODEX_MODEL.as_str().to_string(),
        permission_mode: PermissionMode::AutoEdit,
        agent_profile: ag_contracts::AgentDefinitionPrompt::default(),
        prompt: TurnPrompt::from("Run the turn"),
        request_kind: ag_contracts::AgentRequestKind::SessionStart,
        session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
        replay_transcript: None,
        provider_conversation_id: None,
        persisted_instruction_conversation_id: None,
        reasoning_level: ReasoningLevel::High,
        session_id: "session-1".to_string(),
        speed_mode: SpeedMode::Fast,
        sync_mcp: None,
        tool_environment: ag_contracts::ToolEnvironment::default(),
    };

    // Act
    let result =
        start_runtime_with_built_command(std::process::Command::new("cat"), &request).await;

    // Assert
    let error = result
        .err()
        .expect("an echoing runtime should not return a usable thread id");
    assert!(
        error.to_string().contains("thread/start"),
        "unexpected bootstrap error: {error}"
    );
}

#[tokio::test]
async fn runtime_bootstrap_bills_fresh_threads_but_establishes_a_baseline_for_resumed_history() {
    // Arrange
    let folder = tempdir().expect("runtime folder");
    for resumed in [false, true] {
        let request = AppServerTurnRequest {
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            provider_call_budget: None,
            folder: folder.path().to_path_buf(),
            live_transcript: None,
            main_checkout_root: None,
            model: model_fixture::CODEX_MODEL.as_str().to_string(),
            permission_mode: PermissionMode::AutoEdit,
            agent_profile: ag_contracts::AgentDefinitionPrompt::default(),
            prompt: TurnPrompt::from("Run the turn"),
            request_kind: ag_contracts::AgentRequestKind::SessionStart,
            session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
            replay_transcript: None,
            provider_conversation_id: resumed.then(|| "thread-bootstrap".to_string()),
            persisted_instruction_conversation_id: None,
            reasoning_level: ReasoningLevel::High,
            session_id: "session-1".to_string(),
            speed_mode: SpeedMode::Fast,
            sync_mcp: None,
            tool_environment: ag_contracts::ToolEnvironment::default(),
        };
        let script = r#"while IFS= read -r request; do
            case "$request" in *'"method":"initialized"'*) continue ;; esac
            request_id=$(printf '%s' "$request" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
            printf '{"id":"%s","result":{"thread":{"id":"thread-bootstrap"}}}\n' "$request_id"
        done"#;
        let mut command = std::process::Command::new("sh");
        command.arg("-c").arg(script);

        // Act
        let (mut child, mut transport, mut state) =
            start_runtime_with_built_command(command, &request)
                .await
                .expect("bootstrap runtime");
        transport.close_stdin();
        crate::app_server_transport::shutdown_child(&mut child).await;
        state.usage.begin_turn();
        state.usage.observe(&serde_json::json!({"method":"thread/tokenUsage/updated","params":{"tokenUsage":{"total":{"inputTokens":100,"outputTokens":10}}}}), None);
        let first = state.usage.totals();
        state.usage.finish_turn();
        state.usage.begin_turn();
        state.usage.observe(&serde_json::json!({"method":"thread/tokenUsage/updated","params":{"tokenUsage":{"total":{"inputTokens":150,"outputTokens":15}}}}), None);

        // Assert
        assert_eq!(state.thread_id, "thread-bootstrap");
        assert_eq!(state.restored_context, resumed);
        assert_eq!(first, (!resumed).then_some((100, 10)));
        assert_eq!(state.usage.totals(), Some((50, 5)));
    }
}

#[test]
fn codex_runtime_state_new_initializes_zero_tokens_and_empty_thread_id() {
    // Arrange
    let folder = PathBuf::from("/tmp/agentty-codex-state");
    let model = model_fixture::CODEX_MODEL.as_str().to_string();

    // Act
    let state = CodexRuntimeState::new(folder.clone(), model.clone(), PermissionMode::AutoEdit);

    // Assert
    assert_eq!(state.folder, folder);
    assert_eq!(state.model, model);
    assert_eq!(state.latest_input_tokens, 0);
    assert!(!state.restored_context);
    assert_eq!(state.thread_id, "");
}

#[test]
fn final_completion_fallback_uses_only_the_active_protocol_profile() {
    // Arrange
    let assistant_messages = vec![
        r#"{"project_impact":[],"suggestions":[]}"#.to_string(),
        "later status text".to_string(),
    ];
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();

    // Act
    let result = finalize_turn_completion(
        Ok(()),
        None,
        &assistant_messages,
        ProtocolRequestProfile::SessionTurn,
        &stream_tx,
        token_usage("", 12, 34),
    )
    .expect("completed turn should produce a response");

    // Assert
    assert_eq!(
        result,
        ("later status text".to_string(), token_usage("", 12, 34))
    );
}

#[test]
fn turn_completed_timeout_error_message_includes_seconds_and_method() {
    // Arrange
    let timeout = Duration::from_secs(123);

    // Act
    let error = turn_completed_timeout_error(timeout);

    // Assert
    let message = error.to_string();
    assert!(message.contains("123"));
    assert!(message.contains("turn/completed"));
}

#[test]
fn compaction_timeout_error_message_includes_seconds_and_compaction_label() {
    // Arrange
    let timeout = Duration::from_secs(456);

    // Act
    let error = compaction_timeout_error(timeout);

    // Assert
    let message = error.to_string();
    assert!(message.contains("456"));
    assert!(message.contains("compaction"));
}

#[tokio::test]
async fn initialize_runtime_writes_initialize_payload_then_initialized_notification() {
    // Arrange
    let request_id = Arc::new(Mutex::new(None));
    let mut transport = MockCodexRuntimeTransport::new();
    let mut sequence = Sequence::new();

    transport
        .expect_write_json_line()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(|payload| {
            payload.get("method").and_then(Value::as_str) == Some("initialize")
                && payload.get("id").and_then(Value::as_str).is_some()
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
        .returning({
            let request_id = Arc::clone(&request_id);

            move |_| {
                let response_id = request_id
                    .lock()
                    .expect("initialize id mutex should lock")
                    .clone()
                    .expect("initialize id should be recorded");

                Box::pin(async move {
                    Ok(serde_json::json!({"id": response_id, "result": {}}).to_string())
                })
            }
        });
    transport
        .expect_write_json_line()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(|payload| {
            payload.get("method").and_then(Value::as_str) == Some("initialized")
                && payload.get("id").is_none()
        })
        .returning(|_| Box::pin(async { Ok(()) }));

    // Act
    let result = initialize_runtime(&mut transport).await;

    // Assert
    assert!(
        result.is_ok(),
        "initialize_runtime should succeed: {result:?}"
    );
}

#[tokio::test]
async fn initialize_runtime_propagates_transport_termination_error() {
    // Arrange
    let mut transport = MockCodexRuntimeTransport::new();

    transport
        .expect_write_json_line()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));
    transport
        .expect_wait_for_response_line()
        .times(1)
        .returning(|_| {
            Box::pin(async {
                Err(crate::app_server_transport::AppServerTransportError::ProcessTerminated)
            })
        });

    // Act
    let result = initialize_runtime(&mut transport).await;

    // Assert
    let error = result.expect_err("initialize_runtime should propagate transport error");
    assert!(matches!(error, AppServerError::Transport(_)));
}

#[tokio::test]
async fn completed_turn_uses_cumulative_deltas_without_overwriting_request_context() {
    // Arrange
    let _guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let (stream_tx, mut stream_rx) = mpsc::unbounded_channel();
    let mut state =
        CodexTurnEventLoopState::new(stream_tx, ProtocolRequestProfile::SessionTurn, "thread-1");
    state.model = model_fixture::CODEX_MODEL.as_str().to_string();
    state.usage.begin_turn();
    state
        .process_turn_start_response(&serde_json::json!({"result":{"turn":{"id":"turn-1"}}}))
        .expect("start");
    // Act
    let result = Span::root("agent.attempt", Vec::new()).scope(async {
        for (thread, total, last, cached) in [("thread-1", 100, 100, 30), ("thread-1", 250, 150, 70), ("thread-2", 5_000, 4_000, 3_000), ("thread-1", 250, 150, 70)] {
            state.process_stream_response(&serde_json::json!({"method":"thread/tokenUsage/updated","params":{"threadId":thread,"turnId":"turn-1","tokenUsage":{"total":{"inputTokens":total,"outputTokens":30,"cachedInputTokens":cached},"last":{"inputTokens":last,"outputTokens":20},"modelContextWindow":400_000}}})).expect("usage event");
        }
        state.process_stream_response(&serde_json::json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"turn-1","status":"completed","usage":{"inputTokens":150,"outputTokens":20}}}})).expect("completion")
    }).await;
    // Assert
    let (_, turn_usage) = result.expect("completed turn");
    let model_usage = &turn_usage.models[0];
    assert_eq!(model_usage.model, model_fixture::CODEX_MODEL.as_str());
    assert_eq!(
        (model_usage.input_tokens, model_usage.output_tokens),
        (250, 30)
    );
    assert_eq!(model_usage.cache_read_tokens, Some(70));
    assert_eq!(
        model_usage.context,
        Some(ContextFill {
            last_input_tokens: 150,
            peak_input_tokens: 150,
            window_tokens: Some(400_000),
        })
    );
    assert!(model_usage.cost.is_some());
    let streamed = std::iter::from_fn(|| stream_rx.try_recv().ok())
        .filter_map(|event| match event {
            AppServerStreamEvent::UsageUpdated(usage) => Some(usage.input_tokens()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(streamed, [100, 250, 250]);
    assert_eq!(state.usage.latest_input, Some(150));
    let spans = exporter.get_finished_spans().expect("spans");
    let attempt = spans
        .iter()
        .find(|span| span.name == "agent.attempt")
        .expect("attempt");
    for attribute in [
        KeyValue::new("agentty.usage.aggregate_known", true),
        KeyValue::new("gen_ai.usage.cache_read.input_tokens", 70_i64),
    ] {
        assert!(attempt.attributes.contains(&attribute));
    }
}

#[tokio::test]
async fn completed_turns_never_rebill_fallback_usage_after_a_counter_gap() {
    // Arrange
    let _guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let mut results = Vec::new();
    // Act
    for include_last in [false, true] {
        let mut tracker = crate::agent::app_server::codex::usage::UsageTracker::default();
        for (total, last) in [
            (Some((100, 10)), true),
            (None, true),
            (Some((200, 20)), include_last),
            (Some((250, 25)), true),
        ] {
            let (stream_tx, _) = mpsc::unbounded_channel();
            let mut state = CodexTurnEventLoopState::new(
                stream_tx,
                ProtocolRequestProfile::SessionTurn,
                "thread-1",
            );
            state.usage = tracker;
            state.usage.begin_turn();
            let mut usage = serde_json::json!({});
            if last {
                usage["last"] = serde_json::json!({"inputTokens":50,"outputTokens":5});
            }
            if let Some((input, output)) = total {
                usage["total"] = serde_json::json!({"inputTokens":input,"outputTokens":output});
            }
            let result = Span::root("agent.attempt", Vec::new()).scope(async {
            state.process_turn_start_response(&serde_json::json!({"result":{"turn":{"id":"turn-1"}}})).expect("start");
            state.process_stream_response(&serde_json::json!({"method":"thread/tokenUsage/updated","params":{"threadId":"thread-1","turnId":"turn-1","tokenUsage":usage}})).expect("usage");
            state.process_stream_response(&serde_json::json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"turn-1","status":"completed"}}})).expect("completion").expect("completed turn")
        }).await;
            results.push((
                result.1.input_tokens(),
                result.1.output_tokens(),
                result.1.models[0].unreported_requests,
            ));
            tracker = state.usage;
        }
    }
    // Assert
    assert_eq!(
        results,
        [
            (100, 10, 0),
            (50, 5, 0),
            (0, 0, 1),
            (50, 5, 0),
            (100, 10, 0),
            (50, 5, 0),
            (50, 5, 0),
            (50, 5, 0)
        ]
    );
    let spans = exporter.get_finished_spans().expect("spans");
    let known = spans
        .iter()
        .filter(|span| span.name == "agent.attempt")
        .map(|span| {
            span.attributes
                .contains(&KeyValue::new("agentty.usage.aggregate_known", true))
        })
        .collect::<Vec<_>>();
    // A fresh snapshot with its latest response reconstructs the baseline.
    assert_eq!(known, [true, false, false, true, true, false, true, true]);
}

#[tokio::test]
async fn resumed_turns_with_only_cumulative_usage_never_bill_retained_history() {
    // Arrange
    let _guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let mut results = Vec::new();
    // Act
    for snake_case in [false, true] {
        let mut tracker = crate::agent::app_server::codex::usage::UsageTracker::default();
        tracker.resumed();
        for (input, output) in [(50_000, 1_000), (50_050, 1_005)] {
            let (stream_tx, _) = mpsc::unbounded_channel();
            let mut state = CodexTurnEventLoopState::new(
                stream_tx,
                ProtocolRequestProfile::SessionTurn,
                "thread-1",
            );
            state.usage = tracker;
            state.usage.begin_turn();
            let notification = if snake_case {
                serde_json::json!({"method":"thread/token_usage/updated","params":{"thread_id":"thread-1","turn_id":"turn-1","token_usage":{"total_token_usage":{"input_tokens":input,"output_tokens":output}}}})
            } else {
                serde_json::json!({"method":"thread/tokenUsage/updated","params":{"threadId":"thread-1","turnId":"turn-1","tokenUsage":{"total":{"inputTokens":input,"outputTokens":output}}}})
            };
            let result = Span::root("agent.attempt", Vec::new()).scope(async {
                state.process_turn_start_response(&serde_json::json!({"result":{"turn":{"id":"turn-1"}}})).expect("start");
                state.process_stream_response(&notification).expect("usage");
                state.process_stream_response(&serde_json::json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"turn-1","status":"completed"}}})).expect("completion").expect("completed turn")
            }).await;
            results.push((
                result.1.input_tokens(),
                result.1.output_tokens(),
                result.1.models[0].unreported_requests,
            ));
            tracker = state.usage;
        }
    }
    // Assert
    assert_eq!(results, [(0, 0, 1), (50, 5, 0), (0, 0, 1), (50, 5, 0)]);
    let known = exporter
        .get_finished_spans()
        .expect("spans")
        .iter()
        .filter(|span| span.name == "agent.attempt")
        .map(|span| {
            span.attributes
                .contains(&KeyValue::new("agentty.usage.aggregate_known", true))
        })
        .collect::<Vec<_>>();
    assert_eq!(known, [false, true, false, true]);
}

#[tokio::test]
async fn thread_bootstrap_rejects_non_json_responses() {
    // Arrange
    let folder = PathBuf::from("/tmp/agentty-codex-bootstrap");
    let mut start_transport = non_json_response_transport();
    let mut resume_transport = non_json_response_transport();

    // Act
    let started = start_thread(
        &mut start_transport,
        &folder,
        model_fixture::CODEX_MODEL.as_str(),
        PermissionMode::AutoEdit,
        ReasoningLevel::default(),
        SpeedMode::default(),
    )
    .await;
    let resumed = resume_thread(
        &mut resume_transport,
        &folder,
        "thread-1",
        model_fixture::CODEX_MODEL.as_str(),
        PermissionMode::AutoEdit,
        ReasoningLevel::default(),
        SpeedMode::default(),
    )
    .await;

    // Assert
    assert!(matches!(
        started,
        Err(AppServerError::Provider(message))
            if message.starts_with("Failed to parse thread/start response JSON")
    ));
    assert!(matches!(
        resumed,
        Err(AppServerError::Provider(message))
            if message.starts_with("Failed to parse thread/resume response JSON")
    ));
}

/// Builds a transport that accepts one request and answers it with non-JSON.
fn non_json_response_transport() -> MockCodexRuntimeTransport {
    let mut transport = MockCodexRuntimeTransport::new();
    transport
        .expect_write_json_line()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));
    transport
        .expect_wait_for_response_line()
        .times(1)
        .returning(|_| Box::pin(async { Ok("not json".to_string()) }));

    transport
}

#[test]
fn turn_start_error_without_message_uses_default_description() {
    // Arrange
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();
    let mut state =
        CodexTurnEventLoopState::new(stream_tx, ProtocolRequestProfile::SessionTurn, "thread-1");

    // Act
    let result = state.process_turn_start_response(&serde_json::json!({"error": {"code": -1}}));

    // Assert
    assert!(matches!(
        result,
        Err(AppServerError::Provider(message))
            if message == "Codex app-server returned an error for `turn/start`"
    ));
}

#[test]
fn turn_tracking_follows_started_and_handoff_turns_and_streams_phase_progress() {
    // Arrange
    let (stream_tx, mut stream_rx) = mpsc::unbounded_channel();
    let mut state =
        CodexTurnEventLoopState::new(stream_tx, ProtocolRequestProfile::SessionTurn, "thread-1");
    let pending_events = [
        serde_json::json!({"method": "item/reasoning/textDelta", "params": {"turnId": "turn-1", "delta": "Plan"}}),
        serde_json::json!({"method": "item/reasoning/textDelta", "params": {"turnId": "turn-1", "delta": " more"}}),
        serde_json::json!({"method": "turn/completed", "params": {"turn": {"id": "turn-1", "status": "interrupted"}}}),
        serde_json::json!({"method": "item/updated", "params": {"item": {"type": "reasoning", "delta": "Handoff"}}}),
        serde_json::json!({"method": "item/completed", "params": {"item": {"type": "agentMessage", "text": "Unphased"}}}),
        serde_json::json!({"method": "item/completed", "params": {"item": {"type": "agentMessage", "phase": "final_answer", "text": "Draft"}}}),
    ];

    // Act
    let untracked_turn_start =
        state.process_turn_start_response(&serde_json::json!({"result": {}}));
    let started = state.process_stream_response(
        &serde_json::json!({"method": "turn/started", "params": {"turn": {"id": "turn-1"}}}),
    );
    let late_turn_start = state
        .process_turn_start_response(&serde_json::json!({"result": {"turn": {"id": "turn-0"}}}));
    let pending_results = pending_events
        .iter()
        .map(|event| {
            state
                .process_stream_response(event)
                .map(|result| result.is_none())
        })
        .collect::<Vec<_>>();
    let completion = state
        .process_stream_response(&serde_json::json!({
            "method": "turn/completed",
            "params": {"turn": {
                "id": "turn-2",
                "status": "completed",
                "items": [{"type": "agentMessage", "phase": "final_answer", "text": "Done"}]
            }}
        }))
        .expect("handoff turn completion")
        .expect("handoff turn should complete");

    // Assert
    assert!(untracked_turn_start.is_ok());
    assert!(matches!(started, Ok(None)));
    assert!(late_turn_start.is_ok());
    assert!(
        pending_results
            .iter()
            .all(|result| matches!(result, Ok(true)))
    );
    assert_eq!(completion.0, "Done");
    let streamed = std::iter::from_fn(|| stream_rx.try_recv().ok())
        .filter(|event| {
            matches!(
                event,
                AppServerStreamEvent::ProgressUpdate(_)
                    | AppServerStreamEvent::AssistantMessage { .. }
            )
        })
        .collect::<Vec<_>>();
    let delta = |message: &str| AppServerStreamEvent::AssistantMessage {
        is_delta: true,
        message: message.to_string(),
        phase: Some("thinking".to_string()),
    };
    assert_eq!(
        streamed,
        [
            AppServerStreamEvent::ProgressUpdate("Phase: thinking".to_string()),
            delta("Plan"),
            delta(" more"),
            delta("Handoff"),
            AppServerStreamEvent::AssistantMessage {
                is_delta: false,
                message: "Unphased".to_string(),
                phase: None,
            },
            AppServerStreamEvent::ProgressUpdate("Phase: final_answer".to_string()),
            AppServerStreamEvent::AssistantMessage {
                is_delta: false,
                message: "Draft".to_string(),
                phase: Some("final_answer".to_string()),
            },
        ]
    );
}

#[tokio::test]
async fn turn_event_loop_skips_unusable_lines_until_the_runtime_exits() {
    // Arrange
    let folder = tempdir().expect("runtime folder");
    let mut transport = MockCodexRuntimeTransport::new();
    let mut sequence = Sequence::new();
    transport
        .expect_write_json_line()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));
    for stdout_line in [Some("  "), Some("not json"), None] {
        transport
            .expect_next_stdout()
            .times(1)
            .in_sequence(&mut sequence)
            .returning(move || Box::pin(async move { Ok(stdout_line.map(ToString::to_string)) }));
    }
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();
    let mut usage_state = usage::UsageTracker::default();

    // Act
    let result = execute_turn_event_loop(
        &mut transport,
        turn_event_loop_input(
            folder.path(),
            stream_tx,
            Duration::from_secs(60),
            &mut usage_state,
        ),
    )
    .await;

    // Assert
    assert!(matches!(
        result,
        Err(AppServerError::Provider(message))
            if message == "Codex app-server terminated before `turn/completed` was received"
    ));
}

#[tokio::test(start_paused = true)]
async fn turn_event_loop_times_out_when_completion_never_arrives() {
    // Arrange
    let folder = tempdir().expect("runtime folder");
    let mut transport = MockCodexRuntimeTransport::new();
    transport
        .expect_write_json_line()
        .times(1)
        .returning(|_| Box::pin(async { Ok(()) }));
    transport.expect_next_stdout().times(1).returning(|| {
        Box::pin(std::future::pending::<
            Result<Option<String>, AppServerTransportError>,
        >())
    });
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();
    let mut usage_state = usage::UsageTracker::default();

    // Act
    let result = execute_turn_event_loop(
        &mut transport,
        turn_event_loop_input(
            folder.path(),
            stream_tx,
            Duration::from_secs(5),
            &mut usage_state,
        ),
    )
    .await;

    // Assert
    assert!(matches!(
        result,
        Err(AppServerError::Provider(message))
            if message == "Timed out waiting for Codex app-server `turn/completed` after 5 seconds"
    ));
}

#[tokio::test]
async fn a_chatgpt_account_answer_prices_the_turn_as_an_api_equivalent() {
    // Arrange
    let folder = tempdir().expect("runtime folder");
    let mut transport = MockCodexRuntimeTransport::new();
    let (stream_tx, _stream_rx) = mpsc::unbounded_channel();
    let mut state =
        CodexTurnEventLoopState::new(stream_tx, ProtocolRequestProfile::SessionTurn, "thread-1");
    state.model = model_fixture::CODEX_MODEL.as_str().to_string();
    let account_request_id = state.usage.account_request()["id"].clone();
    state.usage.begin_turn();
    state
        .process_turn_start_response(&serde_json::json!({"result":{"turn":{"id":"turn-1"}}}))
        .expect("start");

    // Act
    let account_answer = state
        .process_response(
            &mut transport,
            PermissionMode::AutoEdit,
            folder.path(),
            "turn-start",
            serde_json::json!({"id": account_request_id, "result": {"account": {"type": "chatgpt", "email": null, "planType": "pro", "workspaceName": null}, "requiresOpenaiAuth": true}}),
        )
        .await;
    state.process_stream_response(&serde_json::json!({"method":"thread/tokenUsage/updated","params":{"threadId":"thread-1","turnId":"turn-1","tokenUsage":{"total":{"inputTokens":100,"outputTokens":10,"cachedInputTokens":40},"last":{"inputTokens":100,"outputTokens":10}}}})).expect("usage event");
    let (_, turn_usage) = state
        .process_stream_response(&serde_json::json!({"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"turn-1","status":"completed"}}}))
        .expect("completion")
        .expect("completed turn");

    // Assert
    assert!(matches!(account_answer, Ok(None)));
    let cost = turn_usage.models[0].cost.expect("the turn is priced");
    assert_eq!(cost.charge(), None);
    assert_eq!(
        cost.api_equivalent()
            .and_then(|equivalent| equivalent.login),
        Some(ag_contracts::PlanLogin::ChatGpt)
    );
}

/// Builds one auto-edit session-turn event-loop input for transport tests.
fn turn_event_loop_input<'a>(
    folder: &'a Path,
    stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
    turn_timeout: Duration,
    usage_state: &'a mut usage::UsageTracker,
) -> CodexTurnEventLoopInput<'a> {
    CodexTurnEventLoopInput {
        folder,
        model: model_fixture::CODEX_MODEL.as_str(),
        permission_mode: PermissionMode::AutoEdit,
        prompt: TurnPrompt::from("Do work"),
        protocol_profile: ProtocolRequestProfile::SessionTurn,
        reasoning_level: ReasoningLevel::default(),
        session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
        speed_mode: SpeedMode::default(),
        steering: None,
        stream_tx,
        thread_id: "thread-1",
        turn_timeout,
        usage_state,
    }
}

#[tokio::test]
async fn runtime_command_injects_sync_mcp_overrides_and_env_except_offline() {
    // Arrange
    let folder = tempdir().expect("runtime folder");
    let server_desc = ag_contracts::SessionMcpServer {
        bearer_token: ag_contracts::McpBearerToken::new("codex-secret".to_string()),
        client: None,
        name: "agentty-sync".to_string(),
        records_decisions: false,
        url: "http://127.0.0.1:4321/mcp".to_string(),
    };
    let mut active_request = AppServerTurnRequest {
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        provider_call_budget: None,
        folder: folder.path().to_path_buf(),
        live_transcript: None,
        main_checkout_root: None,
        model: model_fixture::CODEX_MODEL.as_str().to_string(),
        permission_mode: PermissionMode::AutoEdit,
        agent_profile: ag_contracts::AgentDefinitionPrompt::default(),
        prompt: TurnPrompt::from("Run"),
        request_kind: ag_contracts::AgentRequestKind::SessionStart,
        session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
        replay_transcript: None,
        provider_conversation_id: None,
        persisted_instruction_conversation_id: None,
        reasoning_level: ReasoningLevel::High,
        session_id: "session-1".to_string(),
        speed_mode: SpeedMode::Fast,
        sync_mcp: Some(server_desc),
        tool_environment: ag_contracts::ToolEnvironment::default(),
    };

    // Act
    let active_cmd = super::super::runtime_command(
        &active_request,
        super::super::offline::Listings::of(folder.path()),
    )
    .await
    .expect("active codex command");
    active_request.permission_mode = PermissionMode::ReadOnlyOffline;
    let mut empty_features = std::process::Command::new("sh");
    empty_features.arg("-c").arg("echo 'fast_mode stable true'");
    let mut empty_servers = std::process::Command::new("sh");
    empty_servers.arg("-c").arg("echo '[]'");
    let offline_listings = super::super::offline::Listings {
        features: empty_features,
        servers: empty_servers,
    };
    let offline_cmd = super::super::runtime_command(&active_request, offline_listings)
        .await
        .expect("offline codex command");

    // Assert
    let active_args = active_cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(
        active_args
            .iter()
            .any(|arg| arg == "mcp_servers.agentty-sync.url=\"http://127.0.0.1:4321/mcp\"")
    );
    assert!(active_args.iter().any(
        |arg| arg == "mcp_servers.agentty-sync.bearer_token_env_var=\"AGENTTY_SYNC_MCP_TOKEN\""
    ));
    assert!(
        active_args
            .iter()
            .any(|arg| arg == "mcp_servers.agentty-sync.enabled=true")
    );
    assert!(!active_args.iter().any(|arg| arg.contains("codex-secret")));
    assert!(
        !active_args
            .iter()
            .any(|arg| arg.contains("shell_environment_policy"))
    );

    let active_envs = active_cmd
        .get_envs()
        .filter_map(|(key, value)| {
            Some((
                key.to_string_lossy().into_owned(),
                value?.to_string_lossy().into_owned(),
            ))
        })
        .collect::<Vec<_>>();
    assert!(active_envs.contains(&(
        "AGENTTY_SYNC_MCP_TOKEN".to_string(),
        "codex-secret".to_string()
    )));

    let offline_args = offline_cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(!offline_args.iter().any(|arg| arg.contains("agentty-sync")));
    assert!(
        !offline_cmd
            .get_envs()
            .any(|(key, _)| key == "AGENTTY_SYNC_MCP_TOKEN")
    );
}
