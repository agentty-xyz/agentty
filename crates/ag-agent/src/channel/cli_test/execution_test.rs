//! CLI channel turn execution tests covering spawning, stdin delivery, exit
//! and signal handling, error mapping, and progress forwarding.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ag_contracts::{
    AgentChannel, AgentDefinitionPrompt, AgentRequestKind, ReasoningLevel, TurnContinuation,
    TurnEvent, TurnRequest,
};
use ag_protocol::{TurnPrompt, TurnPromptAttachment, TurnPromptTextSource};
use ag_session::AgentKind;
use tempfile::{tempdir, tempdir_in};
use tokio::sync::mpsc;

use super::support::{make_turn_request, stdin_capture_command};
use crate::agent::cli::execution::{CliExecutionError, CliExecutionObserver, CliStdoutPayload};
use crate::agent::{MockAgentBackend, claude_usage, create_backend};
use crate::app_server::steering::TurnSteeringRegistry;
use crate::channel::cli::{
    CliAgentChannel, CliTurnObserver, build_command_request, map_cli_turn_execution_error,
};

/// Delivers one stdout line with the payload the shared executor parses.
fn observe_line(observer: &CliTurnObserver, line: &str) {
    observer.stdout_line(line, &CliStdoutPayload::parse(line));
}

/// Drains all currently buffered turn events from a test receiver.
#[test]
fn test_map_cli_turn_execution_error_preserves_error_categories() {
    // Arrange
    let command_error = CliExecutionError::CommandBuild(
        crate::agent::AgentBackendError::CommandBuild("command".to_string()),
    );
    let spawn_error = CliExecutionError::Spawn(std::io::Error::other("spawn unavailable"));
    let stdin_error = CliExecutionError::StdinBuild(crate::agent::AgentBackendError::CommandBuild(
        "stdin".to_string(),
    ));
    let io_error = CliExecutionError::StdinWrite("write unavailable".to_string());

    // Act
    let command_message = map_cli_turn_execution_error(command_error).to_string();
    let spawn_message = map_cli_turn_execution_error(spawn_error).to_string();
    let stdin_message = map_cli_turn_execution_error(stdin_error).to_string();
    let io_message = map_cli_turn_execution_error(io_error).to_string();

    // Assert
    assert_eq!(command_message, "Failed to build command: command");
    assert_eq!(spawn_message, "Failed to spawn process: spawn unavailable");
    assert_eq!(
        stdin_message,
        "Failed to build command stdin payload: stdin"
    );
    assert_eq!(io_message, "stdin delivery failed: write unavailable");
}

#[test]
fn test_cli_turn_observer_ignores_blank_progress_text() {
    // Arrange
    let (events, mut event_receiver) = mpsc::unbounded_channel();
    let observer = CliTurnObserver::new(events, AgentKind::Codex, true);

    // Act
    observe_line(
        &observer,
        r#"{"type":"item.updated","item":{"type":"reasoning","text":"   "}}"#,
    );

    // Assert
    assert!(event_receiver.try_recv().is_err());
}

#[test]
fn test_build_command_request_uses_agent_facing_prompt_text() {
    // Arrange
    let request = TurnRequest {
        base_commit: None,
        context_compaction: ag_contracts::ContextCompaction::Off,
        delegation: ag_contracts::Delegation::Off,
        provider_call_budget: None,
        execution_policy: ag_contracts::ExecutionPolicy {
            max_concurrent_subagents: std::num::NonZeroUsize::new(7),
            ..ag_contracts::ExecutionPolicy::default()
        },
        continuation: ag_contracts::TurnContinuation::fresh(),
        folder: PathBuf::from("/tmp/session"),
        main_checkout_root: Some(PathBuf::from("/tmp/main")),
        model: "claude-sonnet-5-5".to_string(),
        permission_mode: ag_contracts::PermissionMode::AutoEdit,
        agent_profile: ag_contracts::AgentDefinitionPrompt::default(),
        prompt: TurnPrompt::from("Review @src/main.rs"),
        reasoning_level: ReasoningLevel::default(),
        request_kind: AgentRequestKind::SessionStart,
        response_style: ag_contracts::ResponseStyle::default(),
        sandbox_escapes: ag_contracts::SandboxEscapes::Unavailable,
        session_turn_kind: ag_protocol::SessionTurnKind::Chat,
        host_caches: ag_contracts::HostCacheSharing::PerSession,
        speed_mode: ag_contracts::SpeedMode::default(),
        sync_mcp: None,
        orchestrator_brief: None,
        task_context: None,
        task_milestone: None,
        tool_environment: ag_contracts::ToolEnvironment::default(),
    };
    let prompt_text = request.prompt.agent_text();

    // Act
    let build_request = build_command_request(&request, &prompt_text);

    // Assert
    assert_eq!(build_request.execution_policy, &request.execution_policy);
    assert_eq!(build_request.prompt, "Review \"src/main.rs\"");
    assert_eq!(
        build_request.main_checkout_root,
        Some(std::path::Path::new("/tmp/main"))
    );
}

#[tokio::test]
/// Verifies spawn failure returns `Err` with a descriptive message and
/// does not emit any turn events when the process never starts.
async fn test_run_turn_spawn_failure_returns_err_without_delta() {
    // Arrange
    let dir = tempdir().expect("failed to create temp dir");
    let mut mock_backend = MockAgentBackend::new();
    mock_backend
        .expect_build_command()
        .returning(|_| Ok(std::process::Command::new("/no-such-binary-agentty-test")));
    let channel = CliAgentChannel {
        active: Arc::default(),
        backend: Arc::new(mock_backend),
        kind: AgentKind::Claude,
        steering: TurnSteeringRegistry::default(),
    };
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let req = make_turn_request(dir.path().to_path_buf());

    // Act
    let result = channel.run_turn("sess-1".to_string(), req, events_tx).await;

    // Assert
    let error_message = result
        .expect_err("expected Err for spawn failure")
        .to_string();
    assert!(
        error_message.contains("Failed to spawn process"),
        "error was: {error_message}"
    );
    assert!(
        events_rx.try_recv().is_err(),
        "no events should be emitted when the process never spawned"
    );
}

#[tokio::test]
/// Verifies kill-by-signal returns `Err` with a `[Stopped]` message and
/// does not emit any loader updates.
async fn test_run_turn_kill_signal_returns_err_without_stopped_delta() {
    // Arrange
    let dir = tempdir().expect("failed to create temp dir");
    let mut mock_backend = MockAgentBackend::new();
    mock_backend.expect_build_command().returning(|_| {
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg("kill -9 $$");

        Ok(cmd)
    });
    let channel = CliAgentChannel {
        active: Arc::default(),
        backend: Arc::new(mock_backend),
        kind: AgentKind::Claude,
        steering: TurnSteeringRegistry::default(),
    };
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let req = make_turn_request(dir.path().to_path_buf());

    // Act
    let result = channel.run_turn("sess-1".to_string(), req, events_tx).await;

    // Assert
    let error_message = result
        .expect_err("expected Err for kill-by-signal")
        .to_string();
    assert!(
        error_message.contains("[Stopped]"),
        "error was: {error_message}"
    );

    // Drain `PidUpdate` events and verify no loader update was emitted.
    while let Ok(event) = events_rx.try_recv() {
        assert!(
            matches!(event, TurnEvent::PidUpdate(_)),
            "only PidUpdate events expected, got: {event:?}"
        );
    }
}

#[tokio::test]
/// Verifies that a clean process exit returns `Ok(TurnResult)` with no
/// context reset (CLI turns never reset context).
async fn test_run_turn_clean_exit_returns_ok_result_without_context_reset() {
    // Arrange
    let dir = tempdir().expect("failed to create temp dir");
    let mut mock_backend = MockAgentBackend::new();
    mock_backend.expect_build_command().returning(|_| {
        let mut command = std::process::Command::new("sh");
        command
            .arg("-c")
            .arg("printf '{\"answer\":\"ok\",\"questions\":[]}'");

        Ok(command)
    });
    let channel = CliAgentChannel {
        active: Arc::default(),
        backend: Arc::new(mock_backend),
        kind: AgentKind::Claude,
        steering: TurnSteeringRegistry::default(),
    };
    let (events_tx, _events_rx) = mpsc::unbounded_channel();
    let req = make_turn_request(dir.path().to_path_buf());

    // Act
    let result = channel.run_turn("sess-1".to_string(), req, events_tx).await;

    // Assert
    let turn_result = result.expect("expected Ok for clean exit");
    assert!(!turn_result.context_reset);
}

#[tokio::test]
/// Verifies Claude CLI turns avoid deadlock when the child emits stderr
/// before it starts reading a large stdin prompt.
async fn test_run_turn_writes_large_stdin_concurrently_for_claude() {
    // Arrange
    let dir = tempdir().expect("failed to create temp dir");
    let mut mock_backend = MockAgentBackend::new();
    mock_backend.expect_build_command().returning(|_| {
        let mut command = std::process::Command::new("sh");
        command.arg("-c").arg(
            "printf 'warming up\\n' >&2; sleep 0.1; head -n 1 >/dev/null; printf '%s' \
             '{\"answer\":\"ok\",\"questions\":[]}'",
        );

        Ok(command)
    });
    let channel = CliAgentChannel {
        active: Arc::default(),
        backend: Arc::new(mock_backend),
        kind: AgentKind::Claude,
        steering: TurnSteeringRegistry::default(),
    };
    let (events_tx, _events_rx) = mpsc::unbounded_channel();
    let mut req = make_turn_request(dir.path().to_path_buf());
    req.prompt = "x".repeat(512 * 1024).into();

    // Act
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        channel.run_turn("sess-1".to_string(), req, events_tx),
    )
    .await
    .expect("turn should not deadlock")
    .expect("turn should succeed");

    // Assert
    assert_eq!(result.assistant_message.to_display_text(), "ok");
}

#[tokio::test]
/// Verifies Claude CLI turns stream image-aware prompt text through stdin
/// so large multimodal session prompts do not rely on argv transport.
async fn test_run_turn_writes_prompt_to_stdin_for_claude() {
    // Arrange
    let dir = tempdir().expect("failed to create temp dir");
    let capture_path = dir.path().join("stdin.txt");
    let image_path = dir.path().join("pasted-image.png");
    std::fs::write(&image_path, b"image-bytes").expect("image should be written");
    let mut mock_backend = MockAgentBackend::new();
    mock_backend.expect_build_command().returning({
        let capture_path = capture_path.clone();

        move |_| Ok(stdin_capture_command(&capture_path))
    });
    let channel = CliAgentChannel {
        active: Arc::default(),
        backend: Arc::new(mock_backend),
        kind: AgentKind::Claude,
        steering: TurnSteeringRegistry::default(),
    };
    let (events_tx, _events_rx) = mpsc::unbounded_channel();
    let mut req = make_turn_request(dir.path().to_path_buf());
    req.prompt = TurnPrompt {
        attachments: vec![TurnPromptAttachment {
            placeholder: "[Image #1]".to_string(),
            local_image_path: image_path.clone(),
        }],
        text: "Review [Image #1]".to_string(),
        text_source: TurnPromptTextSource::UserPrompt,
    };

    // Act
    let result = channel
        .run_turn("sess-1".to_string(), req, events_tx)
        .await
        .expect("turn should succeed");
    let captured_prompt =
        std::fs::read_to_string(&capture_path).expect("captured stdin payload should exist");

    // Assert
    assert_eq!(result.assistant_message.to_display_text(), "ok");
    assert!(captured_prompt.contains("Structured response protocol:"));
    assert!(captured_prompt.contains(image_path.to_string_lossy().as_ref()));
    assert!(!captured_prompt.contains("[Image #1]"));
}

#[tokio::test]
async fn resumed_claude_turn_delivers_legacy_instruction_withdrawal_over_stdin() {
    // Arrange
    let directory = tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("capture directory");
    let capture_path = directory.path().join("stdin.txt");
    let mut backend = MockAgentBackend::new();
    backend.expect_build_command().times(1).returning({
        let capture_path = capture_path.clone();
        move |request| {
            let command = create_backend(AgentKind::Claude).build_command(request)?;
            assert!(command.get_args().any(|argument| argument == "-c"));

            Ok(stdin_capture_command(&capture_path))
        }
    });
    let channel = CliAgentChannel {
        active: Arc::default(),
        backend: Arc::new(backend),
        kind: AgentKind::Claude,
        steering: TurnSteeringRegistry::default(),
    };
    let mut request = make_turn_request(directory.path().to_path_buf());
    request.request_kind = AgentRequestKind::SessionResume;
    request.continuation = TurnContinuation::replaying("Earlier ordinary conversation".into());
    request.agent_profile = AgentDefinitionPrompt::cleared(true);
    let (events_tx, _events_rx) = mpsc::unbounded_channel();

    // Act
    let result = channel
        .run_turn("session".into(), request, events_tx)
        .await
        .expect("resumed turn");
    let stdin = std::fs::read_to_string(capture_path).expect("captured stdin");

    // Assert
    assert_eq!(result.assistant_message.to_display_text(), "ok");
    assert!(stdin.contains("Disregard previous personality and agent-profile instructions."));
    assert!(stdin.contains("Earlier ordinary conversation"));
    assert!(stdin.contains("Write a test"));
}

#[tokio::test]
/// Verifies a broken stdin pipe does not hide the backend stderr or exit
/// status when the CLI exits before consuming the full prompt.
async fn test_run_turn_preserves_child_error_after_broken_pipe() {
    // Arrange
    let dir = tempdir().expect("failed to create temp dir");
    let mut mock_backend = MockAgentBackend::new();
    mock_backend.expect_build_command().returning(|_| {
        let mut command = std::process::Command::new("sh");
        command.arg("-c").arg("printf 'auth failed' >&2; exit 9");

        Ok(command)
    });
    let channel = CliAgentChannel {
        active: Arc::default(),
        backend: Arc::new(mock_backend),
        kind: AgentKind::Claude,
        steering: TurnSteeringRegistry::default(),
    };
    let (events_tx, _events_rx) = mpsc::unbounded_channel();
    let mut req = make_turn_request(dir.path().to_path_buf());
    req.prompt = "x".repeat(512 * 1024).into();

    // Act
    let error = channel
        .run_turn("sess-1".to_string(), req, events_tx)
        .await
        .expect_err("turn should surface the child exit");

    // Assert
    let error_message = error.to_string();
    assert!(
        error_message.contains("auth failed"),
        "error was: {error_message}"
    );
    assert!(
        !error_message.contains("stdin payload"),
        "stdin write error should not mask child failure: {error_message}"
    );
}

#[tokio::test]
async fn cli_archive_failure_stops_before_spawning_provider() {
    // Arrange
    let folder = tempdir().expect("workspace");
    let backend = Arc::new(MockAgentBackend::new());
    let channel = CliAgentChannel::with_backend(backend, AgentKind::Claude);
    let mut request = make_turn_request(folder.path().join("missing"));
    request.continuation = ag_contracts::TurnContinuation::replaying("x".repeat(40 * 1024));
    let (events, _receiver) = mpsc::unbounded_channel();

    // Act
    let result = channel.run_turn("session".into(), request, events).await;

    // Assert
    assert!(result.is_err());
}

#[tokio::test]
/// Verifies non-zero CLI turn exits surface actionable Claude
/// re-authentication guidance instead of protocol schema errors.
async fn test_run_turn_returns_claude_auth_guidance_for_expired_token() {
    // Arrange
    let dir = tempdir().expect("failed to create temp dir");
    let mut mock_backend = MockAgentBackend::new();
    mock_backend.expect_build_command().times(1).returning(|_| {
        let mut command = std::process::Command::new("sh");
        command.arg("-c").arg(
            "printf '%s' \
             '{\"type\":\"error\",\"error\":{\"type\":\"authentication_error\",\"message\":\"\
             OAuth token has expired. Please obtain a new token or refresh your existing \
             token.\"}}'; exit 1",
        );

        Ok(command)
    });
    let channel = CliAgentChannel {
        active: Arc::default(),
        backend: Arc::new(mock_backend),
        kind: AgentKind::Claude,
        steering: TurnSteeringRegistry::default(),
    };
    let (events_tx, _events_rx) = mpsc::unbounded_channel();
    let req = make_turn_request(dir.path().to_path_buf());

    // Act
    let error_message = channel
        .run_turn("sess-1".to_string(), req, events_tx)
        .await
        .expect_err("expired Claude auth should fail")
        .to_string();

    // Assert
    assert!(error_message.contains("Agent command failed because Claude authentication expired"));
    assert!(error_message.contains("`claude auth login`"));
    assert!(error_message.contains("`claude auth status`"));
}

#[tokio::test]
/// Verifies non-zero CLI turn exits preserve generic stderr details for
/// non-authentication failures.
async fn test_run_turn_returns_exit_error_for_non_zero_status() {
    // Arrange
    let dir = tempdir().expect("failed to create temp dir");
    let mut mock_backend = MockAgentBackend::new();
    mock_backend.expect_build_command().times(1).returning(|_| {
        let mut command = std::process::Command::new("sh");
        command
            .arg("-c")
            .arg("printf '%s' 'assist failed' >&2; exit 7");

        Ok(command)
    });
    let channel = CliAgentChannel {
        active: Arc::default(),
        backend: Arc::new(mock_backend),
        kind: AgentKind::Claude,
        steering: TurnSteeringRegistry::default(),
    };
    let (events_tx, _events_rx) = mpsc::unbounded_channel();
    let req = make_turn_request(dir.path().to_path_buf());

    // Act
    let error_message = channel
        .run_turn("sess-1".to_string(), req, events_tx)
        .await
        .expect_err("non-zero exit should fail")
        .to_string();

    // Assert
    assert!(error_message.contains("Agent command failed with exit code 7"));
    assert!(error_message.contains("assist failed"));
}

#[tokio::test]
/// Verifies an offline Claude turn that Claude refuses at startup, as it
/// refuses `--strict-mcp-config` where a managed MCP file is deployed, fails
/// with Claude's reason, once, and is never rebuilt with a weaker mode.
async fn an_offline_turn_claude_refuses_at_startup_fails_closed_with_its_reason() {
    // Arrange
    let dir = tempdir().expect("failed to create temp dir");
    let mut mock_backend = MockAgentBackend::new();
    mock_backend
        .expect_build_command()
        .times(1)
        .returning(|request| {
            assert_eq!(
                request.permission_mode,
                ag_contracts::PermissionMode::ReadOnlyOffline
            );
            let mut command = std::process::Command::new("sh");
            command
                .arg("-c")
                .arg("printf '%s' 'managed MCP servers cannot be skipped' >&2; exit 1");

            Ok(command)
        });
    let channel = CliAgentChannel {
        active: Arc::default(),
        backend: Arc::new(mock_backend),
        kind: AgentKind::Claude,
        steering: TurnSteeringRegistry::default(),
    };
    let (events_tx, _events_rx) = mpsc::unbounded_channel();
    let mut req = make_turn_request(dir.path().to_path_buf());
    req.permission_mode = ag_contracts::PermissionMode::ReadOnlyOffline;

    // Act
    let error_message = channel
        .run_turn("sess-1".to_string(), req, events_tx)
        .await
        .expect_err("a refused start should fail")
        .to_string();

    // Assert
    assert!(error_message.contains("Agent command failed with exit code 1"));
    assert!(error_message.contains("managed MCP servers cannot be skipped"));
}

#[tokio::test]
/// Verifies CLI channels surface only transient loader text while the
/// final assistant response is returned at turn completion.
async fn test_run_turn_surfaces_only_loader_updates_for_strict_protocol_provider() {
    // Arrange
    let dir = tempdir().expect("failed to create temp dir");
    let mut mock_backend = MockAgentBackend::new();
    mock_backend.expect_build_command().returning(|_| {
        let mut command = std::process::Command::new("sh");
        command.arg("-c").arg(concat!(
            r#"echo '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Bash"}]}}';"#,
            r#"echo '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"streamed fragment"}]}}';"#,
            r#"echo '{"result":"{\"answer\":\"final answer\",\"questions\":[]}","usage":{"input_tokens":5,"output_tokens":3},"modelUsage":{"claude-sonnet-5-5":{"inputTokens":5,"outputTokens":3,"costUSD":0.0125}}}'"#,
        ));

        Ok(command)
    });
    let channel = CliAgentChannel {
        active: Arc::default(),
        backend: Arc::new(mock_backend),
        kind: AgentKind::Claude,
        steering: TurnSteeringRegistry::default(),
    };
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let req = make_turn_request(dir.path().to_path_buf());

    // Act
    let result = channel
        .run_turn("sess-1".to_string(), req, events_tx)
        .await
        .expect("turn should succeed");

    // Assert
    let mut saw_loader_update = false;
    let mut usage_updates = Vec::new();
    while let Ok(event) = events_rx.try_recv() {
        match event {
            TurnEvent::ThoughtDelta(_) => saw_loader_update = true,
            TurnEvent::UsageUpdated(usage) => usage_updates.push(usage),
            _ => {}
        }
    }
    assert!(saw_loader_update, "loader updates should be streamed live");
    assert_eq!(result.assistant_message.to_display_text(), "final answer");
    assert_eq!(
        usage_updates
            .iter()
            .map(ag_contracts::TurnUsage::input_tokens)
            .collect::<Vec<_>>(),
        [5]
    );
    assert_eq!(result.usage.models[0].model, "claude-sonnet-5-5");
    assert_eq!(
        (result.usage.input_tokens(), result.usage.output_tokens()),
        (5, 3)
    );
    assert_eq!(
        result.usage.models[0].cost,
        Some(ag_contracts::CostEstimate::new(
            ag_contracts::CostBasis::AgentReported,
            12_500
        ))
    );
}

/// Returns a Claude stub on a subscription login: no API key, then a
/// response, then a result naming Anthropic's own API as the provider,
/// with `bearer_token` exported when set and every alternate-credential
/// variable of the test process removed otherwise.
fn subscription_claude_command(bearer_token: Option<&str>) -> std::process::Command {
    let mut command = std::process::Command::new("sh");
    command.arg("-c").arg(concat!(
        r#"echo '{"type":"system","subtype":"init","apiKeySource":"none"}';"#,
        r#"echo '{"type":"assistant","message":{"id":"msg-1","model":"claude-sonnet-5-5","content":[{"type":"text","text":"working"}],"usage":{"input_tokens":5,"output_tokens":1}}}';"#,
        r#"echo '{"result":"{\"answer\":\"final answer\",\"questions\":[]}","usage":{"input_tokens":5,"output_tokens":3},"modelUsage":{"claude-sonnet-5-5":{"provider":"firstParty","inputTokens":5,"outputTokens":3,"costUSD":0.0125}}}'"#,
    ));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("ANTHROPIC_") || name.starts_with("CLAUDE_CODE_USE_") {
            command.env_remove(&key);
        }
    }
    if let Some(token) = bearer_token {
        command.env("ANTHROPIC_AUTH_TOKEN", token);
    }

    command
}

#[tokio::test]
/// Verifies a subscription turn's live usage carries no price until its
/// result names the provider, and its result carries an API equivalent,
/// while a process with a bearer token carries an unmarked charge live and
/// in its result.
async fn subscription_turns_price_as_api_equivalents_unless_a_bearer_token_is_set() {
    for (bearer_token, is_plan_billed) in [(None, true), (Some("token"), false)] {
        // Arrange
        let dir = tempdir().expect("failed to create temp dir");
        let mut mock_backend = MockAgentBackend::new();
        mock_backend
            .expect_build_command()
            .returning(move |_| Ok(subscription_claude_command(bearer_token)));
        let channel = CliAgentChannel::with_backend(Arc::new(mock_backend), AgentKind::Claude);
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let req = make_turn_request(dir.path().to_path_buf());

        // Act
        let result = channel
            .run_turn("sess-1".to_string(), req, events_tx)
            .await
            .expect("turn should succeed");

        // Assert
        let live_costs = std::iter::from_fn(|| events_rx.try_recv().ok())
            .filter_map(|event| match event {
                TurnEvent::UsageUpdated(usage) => Some(usage.models[0].cost),
                _ => None,
            })
            .collect::<Vec<_>>();
        if is_plan_billed {
            assert_eq!(live_costs.first(), Some(&None));
            assert!(
                live_costs
                    .last()
                    .copied()
                    .flatten()
                    .is_some_and(|cost| cost.api_equivalent().is_some())
            );
        } else {
            // A bearer token bills per token from the start, so every live
            // update carries an unmarked charge.
            assert_eq!(live_costs.len(), 2, "one response and one result");
            assert!(live_costs.iter().all(|cost| cost.is_some_and(|cost| {
                cost.charge().is_some() && cost.api_equivalent().is_none()
            })));
        }
        let cost = result.usage.models[0].cost.expect("the turn is priced");
        assert_eq!(
            cost.api_equivalent().is_some(),
            is_plan_billed,
            "{bearer_token:?}"
        );
        assert_eq!(cost.charge().is_some(), !is_plan_billed, "{bearer_token:?}");
    }
}

#[tokio::test]
async fn claude_cli_activity_reports_skill_and_interrupted_tool() {
    // Arrange
    let directory = tempdir().expect("test fixture should succeed");
    let mut backend = MockAgentBackend::new();
    backend.expect_build_command().returning(|_| {
        let mut command = std::process::Command::new("sh");
        command.arg("-c").arg(r#"printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"one","name":"Skill","input":{"skill":"review"}},{"type":"tool_use","id":"two","name":"Read"}]}}' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"one"}]}}' '{"type":"result","result":"{\"answer\":\"done\",\"questions\":[]}"}'"#);
        Ok(command)
    });
    let channel = CliAgentChannel::with_backend(Arc::new(backend), AgentKind::Claude);
    let (sender, mut receiver) = mpsc::unbounded_channel();

    // Act
    channel
        .run_turn(
            "session".into(),
            make_turn_request(directory.path().into()),
            sender,
        )
        .await
        .expect("test fixture should succeed");
    let mut activities = Vec::new();
    while let Some(event) = receiver.recv().await {
        if let TurnEvent::Activity(event) = event {
            activities.push(event);
        }
    }

    // Assert
    assert_eq!(activities.len(), 4);
    assert_eq!(activities[0].kind, ag_contracts::ActivityKind::Skill);
    assert_eq!(activities[0].name, "review");
    assert_eq!(
        activities[2].status,
        ag_contracts::ActivityStatus::Completed
    );
    assert_eq!(
        activities[3].status,
        ag_contracts::ActivityStatus::Interrupted
    );
}

#[test]
fn repair_activity_is_forwarded_without_private_loader_text() {
    // Arrange
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let observer = CliTurnObserver::new(sender, AgentKind::Claude, false);

    // Act
    observe_line(
        &observer,
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"call","name":"Read"},{"type":"text","text":"private repair text"}]}}"#,
    );
    drop(observer);
    let events = std::iter::from_fn(|| receiver.try_recv().ok()).collect::<Vec<_>>();

    // Assert
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .all(|event| matches!(event, TurnEvent::Activity(_)))
    );
}

#[tokio::test]
/// Verifies a resumed Claude turn is charged the difference from the usage
/// checkpoint its continuation carries, and returns the next checkpoint.
async fn resumed_claude_turn_continues_from_the_usage_checkpoint() {
    // Arrange
    let directory = tempdir().expect("temporary folder");
    let mut backend = MockAgentBackend::new();
    backend.expect_build_command().times(1).returning(|_| {
        let mut command = std::process::Command::new("sh");
        command.arg("-c").arg(concat!(
            r#"printf '%s\n' '{"type":"system","subtype":"init","claude_code_version":"2.1.300"}' "#,
            r#"'{"type":"result","result":"{\"answer\":\"ok\",\"questions\":[]}","usage":{"input_tokens":30,"output_tokens":40},"#,
            r#""modelUsage":{"claude-sonnet-5-5":{"inputTokens":130,"outputTokens":50,"costUSD":0.015}}}'"#,
        ));

        Ok(command)
    });
    let channel = CliAgentChannel::with_backend(Arc::new(backend), AgentKind::Claude);
    let mut request = make_turn_request(directory.path().to_path_buf());
    request.request_kind = AgentRequestKind::SessionResume;
    request.continuation = TurnContinuation::fresh().with_usage_checkpoint(Some(
        r#"{"claude-sonnet-5-5":{"cache_read":0,"cache_write":0,"cost":5000,"input":100,"output":10,"thinking":null}}"#
            .to_string(),
    ));

    // Act
    let result = channel
        .run_turn("session".into(), request, mpsc::unbounded_channel().0)
        .await
        .expect("resumed turn");

    // Assert
    let usage = &result.usage.models[0];
    assert_eq!(
        (
            usage.model.as_str(),
            usage.input_tokens,
            usage.output_tokens
        ),
        ("claude-sonnet-5-5", 30, 40)
    );
    assert_eq!(
        usage.cost,
        Some(ag_contracts::CostEstimate::new(
            ag_contracts::CostBasis::AgentReported,
            10_000
        ))
    );
    assert!(
        result
            .usage
            .checkpoint
            .as_ref()
            .is_some_and(|checkpoint| checkpoint.totals.contains(r#""input":130"#))
    );
}

#[test]
fn cli_turn_observer_forwards_live_usage_only_for_new_claude_responses() {
    // Arrange
    let response = r#"{"type":"assistant","message":{"id":"msg-1","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":5,"cache_read_input_tokens":100,"output_tokens":1}}}"#;
    let cases = [
        (AgentKind::Claude, vec![105]),
        (AgentKind::Codex, Vec::new()),
    ];

    for (kind, expected_inputs) in cases {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let observer = CliTurnObserver::new(sender, kind, false)
            .with_usage("claude-opus-5-5", Path::new("/worktree"));

        // Act
        observe_line(&observer, response);
        observe_line(&observer, response);
        drop(observer);
        let usage_updates = std::iter::from_fn(|| receiver.try_recv().ok())
            .filter_map(|event| match event {
                TurnEvent::UsageUpdated(usage) => Some(usage),
                _ => None,
            })
            .collect::<Vec<_>>();

        // Assert
        assert_eq!(
            usage_updates
                .iter()
                .map(ag_contracts::TurnUsage::input_tokens)
                .collect::<Vec<_>>(),
            expected_inputs
        );
        for usage in &usage_updates {
            assert_eq!(usage.models[0].model, "claude-opus-5-5");
            assert_eq!(usage.models[0].cache_read_tokens, Some(100));
            assert!(usage.models[0].cost.is_some());
            // A failed turn stores its live usage, so it must also replace
            // the checkpoint from before the turn: otherwise the next
            // resumed turn's difference would count this process again.
            assert_eq!(
                usage.checkpoint,
                Some(claude_usage::unknown_checkpoint(Path::new("/worktree")))
            );
        }
    }
}

#[test]
fn cli_turn_observer_keeps_activity_and_progress_framing_for_each_line_shape() {
    // Arrange
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let observer = CliTurnObserver::new(sender, AgentKind::Claude, true);
    let tool_use = |id: &str| {
        format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"Bash"}}]}}}}"#
        )
    };

    // Act
    for line in [
        String::new(),
        "plain diagnostic text".to_string(),
        format!(" \t{}\t ", tool_use("json-whitespace")),
        format!("\u{a0}{}", tool_use("unicode-whitespace")),
        r#"{"type":"assistant","message":{"role":"assistant","content":"answer text"}}"#
            .to_string(),
    ] {
        observe_line(&observer, &line);
    }
    let events = std::iter::from_fn(|| receiver.try_recv().ok())
        .map(|event| match event {
            TurnEvent::Activity(activity) => {
                format!("activity {} {:?}", activity.id, activity.status)
            }
            TurnEvent::ThoughtDelta(text) => format!("thought {text}"),
            other => format!("{other:?}"),
        })
        .collect::<Vec<_>>();

    // Assert
    // Activity reads only lines that parse exactly, while stream progress
    // also accepts Unicode whitespace around the payload.
    assert_eq!(
        events,
        [
            "activity json-whitespace Running",
            "thought Running a command",
            "thought Running a command",
        ]
    );
}

#[tokio::test]
async fn claude_turn_materializes_and_cleans_sync_mcp_temp_config() {
    // Arrange
    let dir = tempdir().expect("failed to create temp dir");
    let captured_path = std::sync::Arc::new(std::sync::Mutex::new(None));
    let mut mock_backend = MockAgentBackend::new();
    mock_backend.expect_build_command().once().returning({
        let captured_path = std::sync::Arc::clone(&captured_path);
        move |build_request| {
            let path = build_request
                .sync_mcp_config_path
                .expect("claude turn should receive temp mcp config")
                .to_path_buf();
            assert_eq!(build_request.sync_mcp_name, Some("agentty-sync"));
            assert!(path.exists());
            *captured_path.lock().expect("path lock") = Some(path);
            Ok(subscription_claude_command(None))
        }
    });
    let channel = CliAgentChannel::with_backend(Arc::new(mock_backend), AgentKind::Claude);
    let (events_tx, _events_rx) = mpsc::unbounded_channel();
    let mut req = make_turn_request(dir.path().to_path_buf());
    req.sync_mcp = Some(ag_contracts::SessionMcpServer {
        bearer_token: ag_contracts::McpBearerToken::new("claude-loopback".to_string()),
        client: None,
        name: "agentty-sync".to_string(),
        records_decisions: false,
        url: "http://127.0.0.1:4321/mcp".to_string(),
    });

    // Act
    channel
        .run_turn("sess-claude-mcp".to_string(), req, events_tx)
        .await
        .expect("turn should succeed");

    // Assert — temporary MCP config is removed once the turn drops.
    let path = captured_path
        .lock()
        .expect("path lock")
        .clone()
        .expect("captured path");
    assert!(!path.exists());
}
