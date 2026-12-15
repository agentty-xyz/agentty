//! Live provider contract compliance tests through the worker runtime.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::time::Duration;

use ag_contracts::{AgentRequestKind, TurnContinuation, TurnRequest};
use ag_worker::{RuntimeConfig, SessionRunClient};
use agentty::domain::agent::{AgentKind, AgentModel, ReasoningLevel};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

/// Prompt used for live provider protocol-compliance validation.
const PROTOCOL_COMPLIANCE_PROMPT: &str = concat!(
    "Do not call tools, run commands, or edit files. ",
    "Reply in the structured protocol JSON format only. ",
    "Include at least one `answer` message with concise text."
);

/// Maximum duration allowed for one session start or turn execution.
const TURN_TIMEOUT: Duration = Duration::from_secs(90);

/// Maximum duration allowed for session shutdown cleanup.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum duration allowed for provider CLI readiness preflight checks.
const PROVIDER_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(5);

/// Verifies real Codex (`gpt-6.1-sol`) turn execution through
/// the worker runtime yields a non-empty protocol `answer`.
#[tokio::test]
#[ignore = "requires real Codex CLI credentials and network"]
async fn codex_protocol_compliance_e2e() {
    // Arrange
    let model = AgentModel::Gpt61Sol;
    if provider_preflight_skip_reason(AgentKind::Codex)
        .await
        .is_some()
    {
        return;
    }

    // Act
    let result =
        assert_provider_protocol_compliance(AgentKind::Codex, model, &RuntimeConfig::default())
            .await;

    // Assert
    if let Err(error) = result {
        if is_skippable_provider_environment_failure(&error) {
            return;
        }
        assert!(error.is_empty(), "{error}");
    }
}

/// Verifies real Antigravity CLI turn execution through
/// the worker runtime yields a non-empty protocol `answer`.
#[tokio::test]
#[ignore = "requires real Antigravity CLI credentials and network"]
async fn antigravity_protocol_compliance_e2e() {
    // Arrange
    let model = AgentKind::Antigravity.default_model();
    if provider_preflight_skip_reason(AgentKind::Antigravity)
        .await
        .is_some()
    {
        return;
    }

    // Act
    let result = assert_provider_protocol_compliance(
        AgentKind::Antigravity,
        model,
        &RuntimeConfig::default(),
    )
    .await;

    // Assert
    if let Err(error) = result {
        if is_skippable_provider_environment_failure(&error) {
            return;
        }
        assert!(error.is_empty(), "{error}");
    }
}

/// Verifies real Claude Sonnet (`claude-sonnet-5-5`) turn execution through
/// the worker runtime yields a non-empty protocol `answer`.
#[tokio::test]
#[ignore = "requires real Claude CLI credentials and network"]
async fn claude_sonnet_protocol_compliance_e2e() {
    // Arrange
    let model = AgentModel::ClaudeSonnet55;
    if provider_preflight_skip_reason(AgentKind::Claude)
        .await
        .is_some()
    {
        return;
    }

    // Act
    let result =
        assert_provider_protocol_compliance(AgentKind::Claude, model, &RuntimeConfig::default())
            .await;

    // Assert
    if let Err(error) = result {
        if is_skippable_provider_environment_failure(&error) {
            return;
        }
        assert!(error.is_empty(), "{error}");
    }
}

/// Verifies every Harness model whose provider is configured answers a real
/// in-process turn through the worker runtime with a non-empty protocol
/// `answer`.
#[tokio::test]
#[ignore = "requires Harness provider credentials and network"]
async fn harness_protocol_compliance_e2e() {
    // Arrange
    let data_root = tempfile::tempdir().expect("harness data root");
    let config = RuntimeConfig::default().with_native_harness(data_root.path().to_path_buf());
    let mut failures = Vec::new();

    // Act
    for &model in AgentKind::Harness.models() {
        let result = assert_provider_protocol_compliance(AgentKind::Harness, model, &config).await;
        let status = match result {
            Ok(()) => "pass",
            Err(error)
                if error.contains("before starting Agentty")
                    || error.contains("to paste its API key")
                    || error.contains("not signed in with ChatGPT") =>
            {
                "skipped"
            }
            Err(error) => {
                failures.push(error);

                "fail"
            }
        };
        let _ = writeln!(
            io::stdout().lock(),
            "LIVE harness_protocol model={} result={status}",
            model.as_str()
        );
    }

    // Assert
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Returns a skip reason when the provider CLI is unavailable or unhealthy.
async fn provider_preflight_skip_reason(kind: AgentKind) -> Option<String> {
    let (provider_name, executable_name) = match kind {
        AgentKind::Antigravity => ("Antigravity", "agy"),
        AgentKind::Codex => ("Codex", "codex"),
        AgentKind::Claude => ("Claude", "claude"),
        AgentKind::Harness => return Some("The harness has no CLI to preflight.".to_string()),
    };
    let mut command = tokio::process::Command::new(executable_name);
    command.arg("--version");

    let output = match timeout(PROVIDER_PREFLIGHT_TIMEOUT, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            return Some(format!(
                "{provider_name} CLI preflight failed running `{executable_name} --version`: \
                 {error}"
            ));
        }
        Err(_) => {
            return Some(format!(
                "{provider_name} CLI preflight timed out after {} seconds running \
                 `{executable_name} --version`",
                PROVIDER_PREFLIGHT_TIMEOUT.as_secs()
            ));
        }
    };
    if output.status.success() {
        return None;
    }

    let stderr = String::from_utf8_lossy(&output.stderr);

    Some(format!(
        "{provider_name} CLI preflight failed with exit code {:?}: {}",
        output.status.code(),
        stderr.trim()
    ))
}

/// Runs one real provider turn through the channel layer and validates that
/// the final assistant payload contains a non-empty `answer` message.
async fn assert_provider_protocol_compliance(
    kind: AgentKind,
    model: AgentModel,
    config: &RuntimeConfig,
) -> Result<(), String> {
    let folder = resolve_workspace_folder()?;
    // Harness model ids such as `chatgpt/gpt-6-luna` name their provider, and
    // a harness session id must be one path component.
    let session_id = format!(
        "protocol-e2e-{}",
        model.provider_model_str().replace('/', "-")
    );
    let channel = SessionRunClient::new(session_id.clone(), kind, config);
    let (events_tx, _events_rx) = mpsc::unbounded_channel();
    let turn_request = build_turn_request(folder, model);
    let run_result = timeout(
        TURN_TIMEOUT,
        channel.submit(turn_request, events_tx, CancellationToken::new()),
    )
    .await;

    let turn_result = match run_result {
        Ok(Ok(turn_result)) => turn_result,
        Ok(Err(error)) => {
            let _ = shutdown_channel_session(&channel, &session_id).await;

            return Err(format!(
                "channel turn failed for `{}`: {}",
                model.as_str(),
                error
            ));
        }
        Err(_) => {
            let _ = shutdown_channel_session(&channel, &session_id).await;

            return Err(format!(
                "channel turn timed out after {} seconds for `{}`",
                TURN_TIMEOUT.as_secs(),
                model.as_str()
            ));
        }
    };
    let has_non_empty_answer = turn_result
        .assistant_message
        .answers()
        .iter()
        .any(|answer| !answer.trim().is_empty());
    if !has_non_empty_answer {
        let _ = shutdown_channel_session(&channel, &session_id).await;

        return Err(format!(
            "assistant response has no non-empty `answer` message for `{}`\ncontext_reset: \
             {}\ninput_tokens: {}\noutput_tokens: {}\ndisplay_text:\n{}",
            model.as_str(),
            turn_result.context_reset,
            turn_result.usage.input_tokens(),
            turn_result.usage.output_tokens(),
            turn_result.assistant_message.to_display_text()
        ));
    }

    shutdown_channel_session(&channel, &session_id).await
}

/// Returns whether a failed live-provider run should be treated as an
/// environment skip instead of a protocol regression.
fn is_skippable_provider_environment_failure(error: &str) -> bool {
    error.contains("EPERM: operation not permitted")
        || error.contains("Lock acquisition failed")
        || error.contains("Timed out waiting for app-server response `init-")
        || error.contains("Failed to authenticate")
        || error.contains("authentication_error")
        || error.contains("OAuth token has expired")
        || error.contains("You are not logged into Antigravity")
}

/// Resolves the workspace folder used to execute real provider turns.
fn resolve_workspace_folder() -> Result<PathBuf, String> {
    std::env::current_dir()
        .map_err(|error| format!("failed to resolve current workspace directory: {error}"))
}

/// Builds one standard turn request for protocol-compliance validation.
fn build_turn_request(folder: PathBuf, model: AgentModel) -> TurnRequest {
    TurnRequest {
        base_commit: None,
        context_compaction: ag_contracts::ContextCompaction::Off,
        delegation: ag_contracts::Delegation::Off,
        provider_call_budget: None,
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        continuation: TurnContinuation::fresh(),
        folder,
        main_checkout_root: None,
        model: model.provider_model_str().to_string(),
        permission_mode: ag_contracts::PermissionMode::AutoEdit,
        agent_profile: ag_contracts::AgentDefinitionPrompt::default(),
        prompt: PROTOCOL_COMPLIANCE_PROMPT.to_string().into(),
        reasoning_level: ReasoningLevel::default(),
        request_kind: AgentRequestKind::SessionStart,
        response_style: ag_contracts::ResponseStyle::default(),
        sandbox_escapes: ag_contracts::SandboxEscapes::Unavailable,
        host_caches: ag_contracts::HostCacheSharing::PerSession,
        session_turn_kind: ag_protocol::SessionTurnKind::Chat,
        speed_mode: ag_contracts::SpeedMode::default(),
        sync_mcp: None,
        orchestrator_brief: None,
        task_context: None,
        task_milestone: None,
        tool_environment: ag_contracts::ToolEnvironment::default(),
    }
}

/// Shuts down one channel session with timeout protection.
async fn shutdown_channel_session(
    channel: &SessionRunClient,
    session_id: &str,
) -> Result<(), String> {
    timeout(SHUTDOWN_TIMEOUT, channel.shutdown())
        .await
        .map_err(|_| {
            format!(
                "timed out after {} seconds while shutting down session `{session_id}`",
                SHUTDOWN_TIMEOUT.as_secs()
            )
        })?
        .map_err(|error| format!("failed to shut down session `{session_id}`: {error}"))
}
