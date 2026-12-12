//! Antigravity backend command construction and CLI validation unit tests.

use ag_contracts::{AgentRequestKind, ReasoningLevel};
use ag_protocol::{SessionTurnKind, TurnPromptAttachment};
use ag_session::AgentModel;
use serde_json::Value;
use tempfile::{TempDir, tempdir};

use crate::agent::antigravity::{ANTIGRAVITY_PRINT_TIMEOUT, AntigravityBackend};
use crate::agent::backend::{AgentBackend, AgentBackendError, BuildCommandRequest};
use crate::agent::prompt::{CliPromptAccessRootMode, cli_prompt_access_directories};
use crate::model::reasoning;

fn session_start_request_kind() -> AgentRequestKind {
    AgentRequestKind::SessionStart
}

/// Creates a backend whose compatibility boundary accepts the test CLI.
fn supported_backend() -> AntigravityBackend {
    AntigravityBackend {
        path_value: None,
        validate_cached_cli: |_| Ok(()),
    }
}

/// Creates a temp directory whose own basename is visible so command
/// assertions are stable on platforms where `tempdir()` uses dot prefixes.
fn visible_tempdir() -> TempDir {
    tempfile::Builder::new()
        .prefix("agentty-antigravity-test-")
        .tempdir()
        .expect("failed to create visible temp dir")
}

#[test]
/// Verifies the turn's tool environment reaches the `agy` process.
fn test_antigravity_build_command_sets_the_tool_environment() {
    // Arrange
    let temp_directory = visible_tempdir();
    let backend = supported_backend();
    let tool_environment = ag_contracts::ToolEnvironment::with_build_jobs(
        std::num::NonZeroUsize::new(2).expect("job cap"),
        |_| None,
    );

    // Act
    let command = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: AgentModel::Gemini4Argon.provider_model_str(),
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Build the project",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            sync_mcp_config_path: None,
            sync_mcp_name: None,
            tool_environment: &tool_environment,
        },
    )
    .expect("command should build");

    // Assert
    let environment = command
        .get_envs()
        .filter_map(|(name, value)| Some((name.to_str()?, value?.to_str()?)))
        .collect::<Vec<_>>();
    assert_eq!(environment, tool_environment.iter().collect::<Vec<_>>());
}

#[test]
/// Verifies Antigravity starts in native structured streaming-input mode.
fn test_antigravity_build_command_uses_stream_input_mode_with_sandbox() {
    // Arrange
    let temp_directory = visible_tempdir();
    let backend = supported_backend();
    let requested_model = AgentModel::Gemini4Argon.provider_model_str();

    // Act
    let command = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: requested_model,
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Write tests",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            sync_mcp_config_path: None,
            sync_mcp_name: None,
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
    )
    .expect("command should build");
    let args = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let session_folder = temp_directory.path().to_string_lossy().into_owned();

    // Assert
    assert_eq!(
        args,
        vec![
            "--add-dir".to_string(),
            session_folder,
            "--sandbox".to_string(),
            "--dangerously-skip-permissions".to_string(),
            "--print-timeout".to_string(),
            ANTIGRAVITY_PRINT_TIMEOUT.to_string(),
            "--model".to_string(),
            requested_model.to_string(),
            "--effort".to_string(),
            reasoning::antigravity(requested_model, ReasoningLevel::default())
                .expect("Argon accepts effort")
                .to_string(),
            "--input-format".to_string(),
            "stream-json".to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--json-schema".to_string(),
            args[args.len() - 1].clone(),
        ]
    );
    assert_eq!(command.get_current_dir(), Some(temp_directory.path()));
    let schema: Value = serde_json::from_str(args.last().expect("schema argument should exist"))
        .expect("schema should be JSON");
    assert_eq!(schema["required"], serde_json::json!(["answer"]));
    assert!(schema["properties"].get("summary").is_none());
    assert!(!args.iter().any(|argument| argument == "--print"));
}

#[test]
/// Verifies Antigravity read-only turns deny commands and file writes through
/// explicit rules instead of provider plan mode or bypassed permissions, and
/// offline turns also the web and MCP tools.
fn test_antigravity_read_only_mode_denies_commands_and_writes() {
    for (permission_mode, deny) in [
        (
            ag_contracts::PermissionMode::ReadOnly,
            serde_json::json!(["command(*)", "write_file(*)"]),
        ),
        (
            ag_contracts::PermissionMode::ReadOnlyOffline,
            serde_json::json!([
                "command(*)",
                "write_file(*)",
                "read_url(*)",
                "execute_url(*)",
                "download_url(*)",
                "mcp(*)"
            ]),
        ),
    ] {
        // Arrange
        let temp_directory = visible_tempdir();
        let backend = supported_backend();

        // Act
        let command = AgentBackend::build_command(
            &backend,
            BuildCommandRequest {
                execution_policy: &ag_contracts::ExecutionPolicy::default(),
                attachments: &[],
                folder: temp_directory.path(),
                main_checkout_root: None,
                replay_transcript: None,
                model: AgentModel::Gemini4Argon.provider_model_str(),
                permission_mode,
                agent_profile_prompt: None,
                agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
                prompt: "Inspect the architecture",
                reasoning_level: ReasoningLevel::default(),
                request_kind: &session_start_request_kind(),
                session_turn_kind: Some(SessionTurnKind::Chat),
                speed_mode: ag_contracts::SpeedMode::default(),
                sync_mcp_config_path: None,
                sync_mcp_name: None,
                tool_environment: &ag_contracts::ToolEnvironment::default(),
            },
        )
        .expect("command should build");
        let args = command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();

        let settings_index = args
            .iter()
            .position(|argument| argument == "--settings")
            .expect("read-only command should pass session settings");
        let settings = serde_json::from_str::<Value>(&args[settings_index + 1])
            .expect("settings should be JSON");

        // Assert
        assert!(args.iter().any(|argument| argument == "--sandbox"));
        assert_eq!(
            settings,
            serde_json::json!({
                "permissions": {"deny": deny},
            })
        );
        assert!(!args.iter().any(|argument| argument == "--mode"));
        assert!(
            !args
                .iter()
                .any(|argument| argument == "--dangerously-skip-permissions")
        );
    }
}

#[test]
/// Verifies Antigravity receives every supported effort and caps higher
/// Agentty reasoning levels at the CLI's highest accepted value.
fn test_antigravity_build_command_passes_supported_effort() {
    // Arrange
    let temp_directory = visible_tempdir();
    let backend = supported_backend();
    let cases = ReasoningLevel::ALL;

    for reasoning_level in cases {
        // Act
        let command = AgentBackend::build_command(
            &backend,
            BuildCommandRequest {
                execution_policy: &ag_contracts::ExecutionPolicy::default(),
                attachments: &[],
                folder: temp_directory.path(),
                main_checkout_root: None,
                replay_transcript: None,
                model: AgentModel::Gemini4Argon.provider_model_str(),
                permission_mode: ag_contracts::PermissionMode::AutoEdit,
                agent_profile_prompt: None,
                agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
                prompt: "Write tests",
                reasoning_level,
                request_kind: &session_start_request_kind(),
                session_turn_kind: Some(SessionTurnKind::Chat),
                speed_mode: ag_contracts::SpeedMode::default(),
                sync_mcp_config_path: None,
                sync_mcp_name: None,
                tool_environment: &ag_contracts::ToolEnvironment::default(),
            },
        )
        .expect("command should build");
        let args = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let effort_position = args
            .iter()
            .position(|arg| arg == "--effort")
            .expect("--effort flag should be present");

        // Assert
        assert_eq!(
            Some(args[effort_position + 1].as_str()),
            reasoning::antigravity(AgentModel::Gemini4Argon.as_str(), reasoning_level)
        );
    }
}

#[test]
/// Verifies the Antigravity orchestrator, which rejects `--effort`, starts
/// without the flag.
fn test_antigravity_build_command_omits_effort_for_orchestrator() {
    // Arrange
    let temp_directory = visible_tempdir();
    let backend = supported_backend();

    // Act
    let command = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: AgentModel::GeminiProOrchestrator.provider_model_str(),
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Write tests",
            reasoning_level: ReasoningLevel::Max,
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            sync_mcp_config_path: None,
            sync_mcp_name: None,
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
    )
    .expect("command should build");
    let args = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();

    // Assert
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--model", "gemini-pro-orchestrator-g1-pro"])
    );
    assert!(!args.iter().any(|arg| arg == "--effort"));
}

#[test]
/// Verifies Antigravity receives the real session worktree even when its
/// path contains a hidden component.
fn test_antigravity_build_command_uses_hidden_session_folder_directly() {
    // Arrange
    let temp_directory = visible_tempdir();
    let session_folder = temp_directory
        .path()
        .join(".agentty")
        .join("wt")
        .join("00cbfefe");
    std::fs::create_dir_all(&session_folder).expect("failed to create hidden session folder");
    let backend = supported_backend();
    let requested_model = AgentModel::Gemini4Argon.provider_model_str();

    // Act
    let command = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: &session_folder,
            main_checkout_root: None,
            replay_transcript: None,
            model: requested_model,
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Write tests",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            sync_mcp_config_path: None,
            sync_mcp_name: None,
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
    )
    .expect("command should build");
    let args = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let session_folder_display = session_folder.to_string_lossy().into_owned();

    // Assert
    assert_eq!(command.get_current_dir(), Some(session_folder.as_path()));
    assert_eq!(args[0], "--add-dir");
    assert_eq!(args[1], session_folder_display);
}

#[test]
/// Verifies modern Antigravity setup does not mutate repository metadata.
fn test_antigravity_setup_does_not_create_git_excludes() {
    // Arrange
    let temp_directory = visible_tempdir();
    let backend = supported_backend();

    // Act
    AgentBackend::setup(&backend, temp_directory.path()).expect("setup should succeed");

    // Assert
    assert!(!temp_directory.path().join(".git").exists());
}

#[test]
/// Verifies setup surfaces the compatibility probe's actionable error.
fn test_antigravity_setup_rejects_unsupported_cli() {
    // Arrange
    let temp_directory = visible_tempdir();
    let backend = AntigravityBackend {
        path_value: None,
        validate_cached_cli: |_| Err("Run `agy update`, then retry.".to_string()),
    };

    // Act
    let error = AgentBackend::setup(&backend, temp_directory.path())
        .expect_err("unsupported Antigravity should fail setup");

    // Assert
    assert_eq!(
        error,
        AgentBackendError::Setup("Run `agy update`, then retry.".to_string())
    );
}

#[test]
/// Verifies every turn surfaces the cached compatibility error without
/// launching another version subprocess.
fn test_antigravity_build_command_rejects_cached_cli_error() {
    // Arrange
    let temp_directory = visible_tempdir();
    let backend = AntigravityBackend {
        path_value: None,
        validate_cached_cli: |_| Err("Run `agy update`, then retry.".to_string()),
    };

    // Act
    let error = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: AgentModel::Gemini4Argon.provider_model_str(),
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Write tests",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            sync_mcp_config_path: None,
            sync_mcp_name: None,
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
    )
    .expect_err("unsupported Antigravity should fail the turn");

    // Assert
    assert_eq!(
        error,
        AgentBackendError::CommandBuild("Run `agy update`, then retry.".to_string())
    );
}

#[test]
/// Verifies Antigravity grants workspace roots for the session folder and
/// external prompt image attachments.
fn test_antigravity_build_command_adds_workspace_directories() {
    // Arrange
    let temp_directory = visible_tempdir();
    let attachment_directory = temp_directory.path().join("images");
    let attachment = TurnPromptAttachment {
        placeholder: "[Image #1]".to_string(),
        local_image_path: attachment_directory.join("one.png"),
    };
    let backend = supported_backend();
    let requested_model = "gemini-3.8-flash";

    // Act
    let command = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[attachment],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: requested_model,
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Review [Image #1]",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            sync_mcp_config_path: None,
            sync_mcp_name: None,
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
    )
    .expect("command should build");
    let args = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let expected_workspace_args = vec![
        "--add-dir".to_string(),
        temp_directory.path().to_string_lossy().into_owned(),
        "--add-dir".to_string(),
        attachment_directory.to_string_lossy().into_owned(),
    ];
    let expected_model_args = ["--model".to_string(), requested_model.to_string()];

    // Assert
    assert_eq!(args[..4], expected_workspace_args);
    assert!(
        args.windows(2)
            .any(|pair| pair[0] == expected_model_args[0] && pair[1] == expected_model_args[1]),
        "command should include requested model"
    );
}

#[test]
/// Verifies Antigravity keeps the session worktree as the primary
/// workspace even when an attachment directory sorts before it.
fn test_workspace_access_directories_keep_session_folder_first() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let session_folder = temp_directory.path().join("z-session");
    let attachment_directory = temp_directory.path().join("a-images");
    let attachment = TurnPromptAttachment {
        placeholder: "[Image #1]".to_string(),
        local_image_path: attachment_directory.join("one.png"),
    };

    // Act
    let workspace_directories = cli_prompt_access_directories(
        &session_folder,
        &[attachment],
        CliPromptAccessRootMode::WorkspaceThenAttachments,
    );

    // Assert
    assert_eq!(
        workspace_directories,
        vec![session_folder, attachment_directory]
    );
}

#[test]
fn test_antigravity_adds_mcp_dir_except_when_offline() {
    // Arrange
    let temp_directory = visible_tempdir();
    let mcp_directory = tempdir().expect("mcp dir");
    let backend = supported_backend();

    // Act
    let active = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: "gemini-3.8-flash",
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Run",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            sync_mcp_config_path: Some(mcp_directory.path()),
            sync_mcp_name: Some("agentty-sync"),
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
    )
    .expect("active agy");
    let offline = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: "gemini-3.8-flash",
            permission_mode: ag_contracts::PermissionMode::ReadOnlyOffline,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Run",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            sync_mcp_config_path: Some(mcp_directory.path()),
            sync_mcp_name: Some("agentty-sync"),
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
    )
    .expect("offline agy");

    // Assert
    let active_args = active
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let offline_args = offline
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let mcp_str = mcp_directory.path().to_string_lossy().into_owned();
    assert!(active_args.contains(&mcp_str));
    assert!(!offline_args.contains(&mcp_str));
}
