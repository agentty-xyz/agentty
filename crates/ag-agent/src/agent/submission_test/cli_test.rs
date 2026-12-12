//! One-shot submission unit tests through CLI backends.

use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_contracts::{AgentRequestKind, OneShotRequest, PermissionMode, ReasoningLevel, SpeedMode};
use ag_session::{AgentKind, AgentModel, test_support as model_fixture};
use tempfile::tempdir;

use super::support::{mock_shell_command, stdin_capture_shell_command};
use crate::agent::MockAgentBackend;
use crate::agent::cli::execution::{CliExecutionError, CliExecutionObserver, CliStdoutPayload};
use crate::agent::submission::{
    OneShotCliObserver, clear_child_pid_slot, format_one_shot_execution_error,
    submit_one_shot_with_backend,
};

#[test]
fn test_format_one_shot_execution_error_preserves_build_context() {
    // Arrange
    let command_error = CliExecutionError::CommandBuild(
        crate::agent::AgentBackendError::CommandBuild("command".to_string()),
    );
    let stdin_error = CliExecutionError::StdinBuild(crate::agent::AgentBackendError::CommandBuild(
        "stdin".to_string(),
    ));
    let execution_error = CliExecutionError::StdinWrite("write".to_string());

    // Act
    let command_message = format_one_shot_execution_error(command_error);
    let stdin_message = format_one_shot_execution_error(stdin_error);
    let execution_message = format_one_shot_execution_error(execution_error);

    // Assert
    assert_eq!(
        command_message,
        "Failed to build one-shot agent command: command"
    );
    assert_eq!(
        stdin_message,
        "Failed to build one-shot agent stdin payload: stdin"
    );
    assert_eq!(
        execution_message,
        "Failed to execute one-shot agent command: stdin delivery failed: write"
    );
}

#[test]
fn test_one_shot_cli_observer_updates_child_pid_slot() {
    // Arrange
    let child_pid = Arc::new(Mutex::new(None));
    let observer = OneShotCliObserver {
        activity: Mutex::new(crate::agent::activity::ActivityObserver::new(|_| {})),
        kind: AgentKind::Claude,
        child_pid: Some(Arc::clone(&child_pid)),
    };

    // Act
    observer.pid_updated(Some(42));
    let active_pid = *child_pid.lock().expect("PID lock should be available");
    observer.stdout_line(
        "collected output",
        &CliStdoutPayload::parse("collected output"),
    );
    observer.pid_updated(None);
    let cleared_pid = *child_pid.lock().expect("PID lock should be available");

    // Assert
    assert_eq!(active_pid, Some(42));
    assert_eq!(cleared_pid, None);
}

#[test]
fn test_poisoned_child_pid_slot_is_left_untouched() {
    // Arrange
    let child_pid = Arc::new(Mutex::new(Some(7)));
    let poisoning = std::thread::spawn({
        let child_pid = Arc::clone(&child_pid);

        move || {
            let _guard = child_pid.lock();
            std::panic::resume_unwind(Box::new("fixture panic while PID lock is held"));
        }
    });
    let poisoning_result = poisoning.join();
    let observer = OneShotCliObserver {
        activity: Mutex::new(crate::agent::activity::ActivityObserver::new(|_| {})),
        kind: AgentKind::Claude,
        child_pid: Some(Arc::clone(&child_pid)),
    };

    // Act
    observer.pid_updated(Some(42));
    clear_child_pid_slot(Some(&child_pid));

    // Assert
    assert!(poisoning_result.is_err());
    let stored_pid = *child_pid
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(stored_pid, Some(7));
}

#[tokio::test]
async fn test_submit_one_shot_with_backend_reports_signal_interruption() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let mut backend = MockAgentBackend::new();
    backend.expect_build_command().returning(|_| {
        let mut command = Command::new("sh");
        command.arg("-c").arg("kill -9 $$");

        Ok(command)
    });

    // Act
    let error = submit_one_shot_with_backend(
        &backend,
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
            request_kind: AgentRequestKind::UtilityPrompt,
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
            reasoning_level: ReasoningLevel::default(),
            speed_mode: SpeedMode::Normal,
        },
    )
    .await
    .expect_err("signal termination should interrupt the one-shot command");

    // Assert
    assert_eq!(error, "One-shot agent command was interrupted");
}

#[tokio::test]
/// Verifies one-shot execution returns the parsed structured answer whether or
/// not the caller requests activity delivery.
async fn test_submit_one_shot_with_backend_returns_protocol_response() {
    for collect_activity in [true, false] {
        // Arrange
        let temp_directory = tempdir().expect("failed to create temp dir");
        let (activity_tx, mut activity_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut backend = MockAgentBackend::new();
        backend.expect_build_command().returning(|request| {
            assert!(matches!(
                request.request_kind,
                AgentRequestKind::UtilityPrompt
            ));
            assert_eq!(request.permission_mode, PermissionMode::ReadOnly);
            assert_eq!(request.prompt, "Generate title");

            Ok(mock_shell_command(
                concat!(
                    r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"call","name":"Read"}]}}"#, "\n",
                    r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"call"}]}}"#, "\n",
                    r#"{"type":"result","result":"{\"answer\":\"Generated title\"}"}"#,
                ), "", 0))
        });

        // Act
        let response = submit_one_shot_with_backend(
            &backend,
            OneShotRequest {
                activity_tx: collect_activity.then_some(activity_tx),
                attachments: Vec::new(),
                execution_policy: ag_contracts::ExecutionPolicy::default(),
                provider_call_budget: None,
                harness: (AgentKind::Claude).to_string(),
                child_pid: None,
                folder: temp_directory.path().to_path_buf(),
                model: AgentModel::ClaudeSonnet55.as_str().to_string(),
                permission_mode: PermissionMode::ReadOnly,
                prompt: "Generate title".to_string(),
                request_kind: AgentRequestKind::UtilityPrompt,
                session_turn_kind: ag_protocol::SessionTurnKind::Chat,
                reasoning_level: ReasoningLevel::default(),
                speed_mode: SpeedMode::Normal,
            },
        )
        .await
        .expect("one-shot prompt should succeed");

        // Assert
        let events = std::iter::from_fn(|| activity_rx.try_recv().ok()).collect::<Vec<_>>();
        if collect_activity {
            assert_eq!(events.len(), 2);
            assert_eq!(events[0].name, "Read");
            assert_eq!(events[1].status, ag_contracts::ActivityStatus::Completed);
        } else {
            assert_eq!(events, [] as [ag_contracts::ActivityEvent; 0]);
        }
        assert_eq!(
            response.response.answers(),
            vec!["Generated title".to_string()]
        );
    }
}

#[tokio::test]
/// Verifies one-shot execution does not deadlock when the child delays
/// reading stdin until after it emits early stderr output.
async fn test_submit_one_shot_with_backend_writes_large_stdin_concurrently() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let large_prompt = "x".repeat(512 * 1024);
    let mut backend = MockAgentBackend::new();
    backend.expect_build_command().returning(|_| {
        let mut command = Command::new("sh");
        command.arg("-c").arg(
            "printf 'warming up\\n' >&2; sleep 0.1; cat >/dev/null; printf '%s' \
             '{\"answer\":\"done\"}'",
        );
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());

        Ok(command)
    });

    // Act
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        submit_one_shot_with_backend(
            &backend,
            OneShotRequest {
                activity_tx: None,
                attachments: Vec::new(),
                execution_policy: ag_contracts::ExecutionPolicy::default(),
                provider_call_budget: None,
                harness: (AgentKind::Claude).to_string(),
                child_pid: None,
                folder: temp_directory.path().to_path_buf(),
                model: AgentModel::ClaudeSonnet55.as_str().to_string(),
                permission_mode: PermissionMode::AutoEdit,
                prompt: large_prompt.clone(),
                request_kind: AgentRequestKind::UtilityPrompt,
                session_turn_kind: ag_protocol::SessionTurnKind::Chat,
                reasoning_level: ReasoningLevel::default(),
                speed_mode: SpeedMode::Normal,
            },
        ),
    )
    .await
    .expect("one-shot prompt should not deadlock")
    .expect("one-shot prompt should succeed");

    // Assert
    assert_eq!(response.response.answers(), vec!["done".to_string()]);
}

#[tokio::test]
/// Verifies one-shot execution streams Claude prompts through stdin so
/// large review requests avoid argv length limits.
async fn test_submit_one_shot_with_backend_writes_prompt_to_stdin() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let capture_path = temp_directory.path().join("stdin.txt");
    let mut backend = MockAgentBackend::new();
    backend.expect_build_command().returning({
        let capture_path = capture_path.clone();

        move |_| Ok(stdin_capture_shell_command(&capture_path))
    });

    // Act
    let response = submit_one_shot_with_backend(
        &backend,
        OneShotRequest {
            activity_tx: None,
            attachments: Vec::new(),
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            provider_call_budget: None,
            harness: (AgentKind::Claude).to_string(),
            child_pid: None,
            folder: temp_directory.path().to_path_buf(),
            model: AgentModel::ClaudeSonnet55.as_str().to_string(),
            permission_mode: PermissionMode::AutoEdit,
            prompt: "Generate title".to_string(),
            request_kind: AgentRequestKind::UtilityPrompt,
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
            reasoning_level: ReasoningLevel::default(),
            speed_mode: SpeedMode::Normal,
        },
    )
    .await
    .expect("one-shot prompt should succeed");
    let captured_prompt =
        std::fs::read_to_string(&capture_path).expect("captured stdin payload should exist");

    // Assert
    assert_eq!(response.response.answers(), vec!["captured".to_string()]);
    assert!(captured_prompt.contains("Structured response protocol:"));
    assert!(captured_prompt.contains("Generate title"));
}

#[tokio::test]
/// Verifies a broken stdin pipe does not hide the child exit status or
/// stderr when the backend exits before reading the full prompt.
async fn test_submit_one_shot_with_backend_preserves_exit_error_after_broken_pipe() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let large_prompt = "x".repeat(512 * 1024);
    let mut backend = MockAgentBackend::new();
    backend.expect_build_command().returning(|_| {
        let mut command = Command::new("sh");
        command.arg("-c").arg("printf 'auth failed' >&2; exit 7");
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());

        Ok(command)
    });

    // Act
    let error = submit_one_shot_with_backend(
        &backend,
        OneShotRequest {
            activity_tx: None,
            attachments: Vec::new(),
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            provider_call_budget: None,
            harness: (AgentKind::Claude).to_string(),
            child_pid: None,
            folder: temp_directory.path().to_path_buf(),
            model: AgentModel::ClaudeSonnet55.as_str().to_string(),
            permission_mode: PermissionMode::AutoEdit,
            prompt: large_prompt,
            request_kind: AgentRequestKind::UtilityPrompt,
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
            reasoning_level: ReasoningLevel::default(),
            speed_mode: SpeedMode::Normal,
        },
    )
    .await
    .expect_err("one-shot prompt should surface the child exit");

    // Assert
    assert!(error.contains("exit code 7"), "error was: {error}");
    assert!(error.contains("auth failed"), "error was: {error}");
    assert!(
        !error.contains("stdin payload"),
        "stdin write error should not mask child failure: {error}"
    );
}

#[tokio::test]
/// Verifies Claude authentication failures return actionable re-login
/// guidance instead of raw transport output.
async fn test_submit_one_shot_with_backend_surfaces_claude_auth_guidance() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let mut backend = MockAgentBackend::new();
    backend.expect_build_command().returning(|_| {
        Ok(mock_shell_command(
            r#"{"type":"error","error":{"type":"authentication_error","message":"OAuth token has expired. Please obtain a new token or refresh your existing token."}}"#,
            "",
            1,
        ))
    });

    // Act
    let error = submit_one_shot_with_backend(
        &backend,
        OneShotRequest {
            activity_tx: None,
            attachments: Vec::new(),
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            provider_call_budget: None,
            harness: (AgentKind::Claude).to_string(),
            child_pid: None,
            folder: temp_directory.path().to_path_buf(),
            model: AgentModel::ClaudeSonnet55.as_str().to_string(),
            permission_mode: PermissionMode::AutoEdit,
            prompt: "Generate title".to_string(),
            request_kind: AgentRequestKind::UtilityPrompt,
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
            reasoning_level: ReasoningLevel::default(),
            speed_mode: SpeedMode::Normal,
        },
    )
    .await
    .expect_err("expired Claude auth should fail");

    // Assert
    assert!(error.contains("One-shot agent command failed because Claude authentication expired"));
    assert!(error.contains("`claude auth login`"));
    assert!(error.contains("`claude auth status`"));
}
