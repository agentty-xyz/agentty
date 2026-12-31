//! Claude CLI command construction unit tests for models, effort, schemas,
//! and prompt delivery.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use ag_contracts::{AgentRequestKind, ReasoningLevel};
use ag_protocol::{ProtocolSchemaInstructionMode, SessionTurnKind, TurnPromptAttachment};
use serde_json::Value;
use tempfile::tempdir;

use super::support::{session_start_request_kind, settings_argument, utility_request_kind};
use crate::agent::backend::{AgentBackend, BuildCommandRequest};
use crate::agent::claude::ClaudeBackend;
use crate::agent::prompt as shared_prompt;

#[test]
fn setup_creates_no_files() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let backend = ClaudeBackend;

    // Act
    AgentBackend::setup(&backend, temp_directory.path()).expect("setup should succeed");

    // Assert
    let entry_count = std::fs::read_dir(temp_directory.path())
        .expect("failed to read dir")
        .count();
    assert_eq!(entry_count, 0);
}

#[test]
fn transcript_replay_is_independent_of_claude_native_resume() {
    // Arrange
    for (request_kind, replay_transcript, native_resume) in [
        (AgentRequestKind::SessionStart, None, false),
        (
            AgentRequestKind::SessionStart,
            Some("assistant: Which target?\nuser: Local only"),
            false,
        ),
        (AgentRequestKind::SessionResume, None, true),
        (
            AgentRequestKind::SessionResume,
            Some("assistant: Which target?\nuser: Local only"),
            true,
        ),
    ] {
        let request = BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: Path::new("worktree"),
            main_checkout_root: None,
            replay_transcript,
            model: "claude-sonnet-5-5",
            permission_mode: ag_contracts::PermissionMode::ReadOnly,
            agent_profile_prompt: Some("Follow this node's captured instructions"),
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Continue this node",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &request_kind,
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        };

        // Act
        let command = ClaudeBackend
            .build_command(request)
            .expect("Claude command");
        let prompt = shared_prompt::build_cli_prompt_text(
            request,
            ProtocolSchemaInstructionMode::TransportSchema,
            "Claude",
        )
        .expect("Claude stdin");

        // Assert
        assert_eq!(
            command.get_args().any(|argument| argument == "-c"),
            native_resume,
        );
        assert!(prompt.contains("Continue this node"));
        assert!(prompt.contains("Follow this node's captured instructions"));
        assert_eq!(
            prompt.contains("Which target?"),
            replay_transcript.is_some()
        );
        assert_eq!(prompt.contains("Local only"), replay_transcript.is_some());
    }
}

#[test]
/// Verifies Claude fast sessions enable the noninteractive `fastMode`
/// setting.
fn test_claude_fast_mode_sets_workspace_setting() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let backend = ClaudeBackend;

    // Act
    let command = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: "claude-opus-5-5",
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Respond quickly",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::Fast,
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
    )
    .expect("command should build");
    let settings = settings_argument(&command);
    let args = command.get_args().collect::<Vec<_>>();
    assert!(
        args.windows(2)
            .any(|pair| pair[0] == "--append-system-prompt"
                && pair[1] == ag_protocol::workspace_instructions(temp_directory.path()).as_str())
    );
    assert!(!args.contains(&OsStr::new("--system-prompt")));

    // Assert
    assert_eq!(
        settings.get("fastMode").and_then(Value::as_bool),
        Some(true)
    );
}

#[test]
/// Verifies Claude commands pass the selected Opus 5.5 model through the
/// Claude Code model environment variable.
fn test_claude_command_sets_anthropic_model_to_claude_opus_55() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let backend = ClaudeBackend;

    // Act
    let command = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: "claude-opus-5-5",
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Use Opus",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
    )
    .expect("command should build");
    let anthropic_model = command
        .get_envs()
        .find(|(key, _value)| *key == OsStr::new("ANTHROPIC_MODEL"))
        .and_then(|(_key, value)| value)
        .map(|value| value.to_string_lossy().into_owned());

    // Assert
    assert_eq!(anthropic_model, Some("claude-opus-5-5".to_string()));
}

#[test]
/// Verifies the `--effort` flag is passed to Claude with the correct value
/// for each `ReasoningLevel`.
fn test_claude_command_passes_effort_flag_for_each_reasoning_level() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let backend = ClaudeBackend;
    let cases = [
        (ReasoningLevel::Low, "low"),
        (ReasoningLevel::Medium, "medium"),
        (ReasoningLevel::High, "high"),
        (ReasoningLevel::XHigh, "max"),
        (ReasoningLevel::Max, "max"),
    ];

    for (reasoning_level, expected_effort) in cases {
        // Act
        let command = AgentBackend::build_command(
            &backend,
            BuildCommandRequest {
                execution_policy: &ag_contracts::ExecutionPolicy::default(),
                attachments: &[],
                folder: temp_directory.path(),
                main_checkout_root: None,
                replay_transcript: None,
                model: "claude-sonnet-5-5",
                permission_mode: ag_contracts::PermissionMode::AutoEdit,
                agent_profile_prompt: None,
                agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
                prompt: "Do work",
                reasoning_level,
                request_kind: &session_start_request_kind(),
                session_turn_kind: Some(SessionTurnKind::Chat),
                speed_mode: ag_contracts::SpeedMode::default(),
                tool_environment: &ag_contracts::ToolEnvironment::default(),
            },
        )
        .expect("command should build");
        let args = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();

        // Assert
        let effort_pos = args
            .iter()
            .position(|arg| arg == "--effort")
            .expect("--effort flag should be present");
        assert_eq!(
            args[effort_pos + 1],
            expected_effort,
            "expected effort={expected_effort} for {reasoning_level:?}"
        );
    }
}

#[test]
/// Verifies Claude turns grant filesystem access to pasted-image parent
/// directories.
fn test_claude_command_adds_attachment_access_directories() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let backend = ClaudeBackend;
    let attachments = vec![
        TurnPromptAttachment {
            placeholder: "[Image #1]".to_string(),
            local_image_path: PathBuf::from("/tmp/agentty/images/one.png"),
        },
        TurnPromptAttachment {
            placeholder: "[Image #2]".to_string(),
            local_image_path: PathBuf::from("/tmp/agentty/images/two.png"),
        },
    ];

    // Act
    let command = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &attachments,
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: "claude-sonnet-5-5",
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Inspect [Image #1] and [Image #2]",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
    )
    .expect("command should build");
    let args = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        args.iter()
            .filter(|arg| arg.as_str() == "--add-dir")
            .count(),
        1
    );
    assert!(args.iter().any(|arg| arg == "/tmp/agentty/images"));
}

#[test]
/// Verifies Claude prompts include repo-root-relative path guidance.
fn test_claude_prompt_stdin_payload_includes_repo_root_path_instructions() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");

    // Act
    let prompt = shared_prompt::build_cli_prompt_text(
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: "claude-sonnet-5-5",
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Plan prompt",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
        ProtocolSchemaInstructionMode::TransportSchema,
        "Claude",
    )
    .expect("prompt payload should build");

    // Assert
    assert!(prompt.contains("repository-root-relative POSIX paths"));
    assert!(prompt.contains("`path:line:column`"));
    assert!(!prompt.contains("summary"));
}

#[test]
/// Text generation answers from its prompt alone, so its prompt carries the
/// response contract without the workspace policy other utilities keep.
fn text_generation_prompt_omits_workspace_policy() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let prompt_for = |request_kind: &AgentRequestKind| {
        shared_prompt::build_cli_prompt_text(
            BuildCommandRequest {
                execution_policy: &ag_contracts::ExecutionPolicy::default(),
                attachments: &[],
                folder: temp_directory.path(),
                main_checkout_root: None,
                replay_transcript: None,
                model: "claude-sonnet-5-5",
                permission_mode: ag_contracts::PermissionMode::ReadOnly,
                agent_profile_prompt: None,
                agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
                prompt: "Generate a concise title.",
                reasoning_level: ReasoningLevel::default(),
                request_kind,
                session_turn_kind: Some(SessionTurnKind::Chat),
                speed_mode: ag_contracts::SpeedMode::default(),
                tool_environment: &ag_contracts::ToolEnvironment::default(),
            },
            ProtocolSchemaInstructionMode::TransportSchema,
            "Claude",
        )
        .expect("prompt payload should build")
    };

    // Act
    let text_generation = prompt_for(&AgentRequestKind::TextGeneration);
    let utility = prompt_for(&utility_request_kind());

    // Assert
    assert!(text_generation.starts_with("Structured response protocol:"));
    assert!(text_generation.contains(r#"return only `{"answer":"..."}`"#));
    assert!(text_generation.ends_with("Generate a concise title."));
    for policy_heading in [
        "File path output requirements:",
        "Workspace isolation requirements:",
        "Quality check requirements:",
        "Instruction boundaries:",
    ] {
        assert!(
            !text_generation.contains(policy_heading),
            "{policy_heading}"
        );
        assert!(utility.contains(policy_heading), "{policy_heading}");
    }
    assert!(utility.ends_with(&text_generation));
}

#[test]
/// Verifies one-shot Claude prompts keep protocol JSON guidance while
/// native schema enforcement carries the full response schema.
fn test_claude_one_shot_command_enforces_json_schema() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let backend = ClaudeBackend;

    // Act
    let command = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: "claude-sonnet-5-5",
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Generate title",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &utility_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
    )
    .expect("command should build");
    let debug_command = format!("{command:?}");
    let prompt = shared_prompt::build_cli_prompt_text(
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: "claude-sonnet-5-5",
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Generate title",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &utility_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
        ProtocolSchemaInstructionMode::TransportSchema,
        "Claude",
    )
    .expect("prompt payload should build");

    // Assert
    assert!(prompt.contains("Structured response protocol:"));
    assert!(!prompt.contains("summary"));
    assert!(!prompt.contains("Authoritative JSON Schema:"));
    assert!(debug_command.contains("--output-format"));
    assert!(debug_command.contains("stream-json"));
    assert!(debug_command.contains("--json-schema"));
    assert!(
        command
            .get_args()
            .collect::<Vec<_>>()
            .windows(2)
            .any(|pair| pair == [OsStr::new("--input-format"), OsStr::new("stream-json")])
    );
}

#[test]
/// Verifies structured Claude commands include native JSON schema
/// validation that offers only the optional fields of the turn's kind.
fn test_claude_start_command_includes_json_schema() {
    // Arrange
    let temp_directory = tempdir().expect("failed to create temp dir");
    let backend = ClaudeBackend;

    // Act
    let command = AgentBackend::build_command(
        &backend,
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: "claude-sonnet-5-5",
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Return protocol response",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::ReviewComments),
            speed_mode: ag_contracts::SpeedMode::default(),
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
    )
    .expect("command should build");
    let debug_command = format!("{command:?}");
    let args = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let schema_position = args
        .iter()
        .position(|arg| arg == "--json-schema")
        .expect("--json-schema flag should be present");
    let schema: Value =
        serde_json::from_str(&args[schema_position + 1]).expect("schema JSON should parse");
    let prompt = shared_prompt::build_cli_prompt_text(
        BuildCommandRequest {
            execution_policy: &ag_contracts::ExecutionPolicy::default(),
            attachments: &[],
            folder: temp_directory.path(),
            main_checkout_root: None,
            replay_transcript: None,
            model: "claude-sonnet-5-5",
            permission_mode: ag_contracts::PermissionMode::AutoEdit,
            agent_profile_prompt: None,
            agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
            prompt: "Return protocol response",
            reasoning_level: ReasoningLevel::default(),
            request_kind: &session_start_request_kind(),
            session_turn_kind: Some(SessionTurnKind::Chat),
            speed_mode: ag_contracts::SpeedMode::default(),
            tool_environment: &ag_contracts::ToolEnvironment::default(),
        },
        ProtocolSchemaInstructionMode::TransportSchema,
        "Claude",
    )
    .expect("prompt payload should build");

    // Assert
    assert!(debug_command.contains("AgentResponse"));
    let properties = schema["properties"]
        .as_object()
        .expect("schema properties should exist");
    assert!(properties.contains_key("review_comment_outcomes"));
    assert!(!properties.contains_key("graph_directives"));
    assert!(!properties.contains_key("notes"));
    assert!(prompt.contains("Structured response protocol:"));
    assert!(!prompt.contains("summary"));
    assert!(!prompt.contains("Authoritative JSON Schema:"));
}

#[test]
fn an_mcp_server_the_user_configured_for_claude_code_reaches_an_online_session_turn() {
    // Arrange: Claude Code finds the user's servers through its own
    // configuration directory and the `.mcp.json` of its working directory.
    let folder = tempdir().expect("create session folder");
    let request_kind = session_start_request_kind();
    let execution_policy = ag_contracts::ExecutionPolicy::default();
    let agent_profile_update = ag_contracts::AgentDefinitionPromptUpdate::Unchanged;
    let tool_environment = ag_contracts::ToolEnvironment::default();

    for permission_mode in [
        ag_contracts::PermissionMode::AutoEdit,
        ag_contracts::PermissionMode::ReadOnly,
    ] {
        // Act
        let command = ClaudeBackend
            .build_command(BuildCommandRequest {
                execution_policy: &execution_policy,
                attachments: &[],
                folder: folder.path(),
                main_checkout_root: None,
                replay_transcript: None,
                model: "claude-sonnet-5-5",
                permission_mode,
                agent_profile_prompt: None,
                agent_profile_update: &agent_profile_update,
                prompt: "Look the issue up",
                reasoning_level: ReasoningLevel::default(),
                request_kind: &request_kind,
                session_turn_kind: Some(SessionTurnKind::Chat),
                speed_mode: ag_contracts::SpeedMode::default(),
                tool_environment: &tool_environment,
            })
            .expect("Claude command");

        // Assert: nothing hides, replaces, or denies a configured server.
        assert_eq!(command.get_current_dir(), Some(folder.path()));
        for hidden_by in ["--strict-mcp-config", "--mcp-config", "--setting-sources"] {
            assert!(
                command.get_args().all(|argument| argument != hidden_by),
                "{permission_mode:?} passes {hidden_by}"
            );
        }
        for moved_by in ["HOME", "CLAUDE_CONFIG_DIR"] {
            assert!(
                command.get_envs().all(|(name, _)| name != moved_by),
                "{permission_mode:?} sets {moved_by}"
            );
        }
        assert!(!settings_argument(&command).to_string().contains("mcp"));
    }
}
