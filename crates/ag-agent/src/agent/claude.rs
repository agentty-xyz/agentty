//! Claude CLI backend that builds per-turn `stream-json` subprocess commands.

use std::path::Path;
use std::process::{Command, Stdio};

use ag_protocol::{SchemaRequiredPolicy, TurnPrompt, protocol_output_schema};
use serde_json::Value;

use super::backend::{AgentBackend, AgentBackendError, BuildCommandRequest};
use super::prompt::{CliPromptAccessRootMode, append_cli_prompt_access_directories};
use crate::model::{reasoning, session};

/// Backend implementation for the Claude CLI.
///
/// Worker policies can select `--strict-mcp-config` so provider-level MCP
/// connector defaults (for example Claude.ai account connectors) are ignored
/// unless explicitly configured by Agentty. Claude reads `stream-json` user
/// messages from stdin, so session turns can receive steering prompts while
/// they run, and writes `stream-json` so progress and tool-use events surface
/// live while the final turn still honors native schema validation.
pub(super) struct ClaudeBackend;

impl AgentBackend for ClaudeBackend {
    fn setup(&self, _folder: &Path) -> Result<(), AgentBackendError> {
        // Claude Code needs no config files
        Ok(())
    }

    fn build_command<'request>(
        &'request self,
        request: BuildCommandRequest<'request>,
    ) -> Result<Command, AgentBackendError> {
        super::execution_policy::validate(ag_session::AgentKind::Claude, request.execution_policy)?;
        let BuildCommandRequest {
            execution_policy,
            attachments,
            folder,
            main_checkout_root,
            model,
            permission_mode,
            request_kind,
            prompt: _prompt,
            replay_transcript: _replay_transcript,
            reasoning_level,
            session_turn_kind,
            speed_mode,
            sync_mcp_config_path,
            sync_mcp_name,
            ..
        } = request;
        let mut command = Command::new("claude");

        if request_kind.is_resume() {
            command.arg("-c");
        }

        append_cli_prompt_access_directories(
            &mut command,
            folder,
            attachments,
            CliPromptAccessRootMode::AttachmentsOnly,
        );

        let strict_mcp = execution_policy.mcp == ag_contracts::McpPolicy::Disabled
            || !loads_mcp_servers(permission_mode);
        let active_mcp_name = (!strict_mcp && sync_mcp_config_path.is_some())
            .then_some(sync_mcp_name)
            .flatten();
        command.arg("-p");
        super::execution_policy::apply_claude_tools(
            &mut command,
            &execution_policy.tools,
            permission_mode,
            active_mcp_name,
        );
        append_claude_workspace_settings(
            &mut command,
            folder,
            main_checkout_root,
            permission_mode,
            speed_mode,
        );
        command
            .arg("--append-system-prompt")
            .arg(ag_protocol::workspace_instructions(folder));
        command.arg("--input-format").arg("stream-json");
        if strict_mcp {
            command.arg("--strict-mcp-config");
        } else if let Some(config_path) = sync_mcp_config_path {
            command.arg("--mcp-config").arg(config_path);
        }
        command.arg("--verbose");
        command
            .arg("--effort")
            .arg(reasoning::claude(reasoning_level));
        command.arg("--output-format").arg("stream-json");
        command.arg("--json-schema").arg(
            protocol_output_schema(
                request_kind.protocol_profile(),
                session_turn_kind,
                SchemaRequiredPolicy::MinimumProtocolKeys,
            )
            .to_string(),
        );
        command
            .env("ANTHROPIC_MODEL", model)
            .current_dir(folder)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if let Some(limit) = execution_policy.max_concurrent_subagents {
            command.env("CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS", limit.to_string());
        }
        // Claude Code runs its `Bash` tool with its own environment.
        request.apply_tool_environment(&mut command);

        Ok(command)
    }
}

/// Renders one prompt as a newline-terminated Claude `stream-json` user
/// message.
///
/// The message carries its own `uuid`, which Claude Code echoes as
/// `user_message_uuid` on the result of the turn that answers it, so the
/// parser can tell that result from one of a turn a notification started.
pub(super) fn stream_json_user_message(prompt_text: &str) -> Vec<u8> {
    let message = serde_json::json!({
        "type": "user",
        "uuid": uuid::Uuid::new_v4().to_string(),
        "message": {
            "role": "user",
            "content": prompt_text,
        },
        "parent_tool_use_id": null,
    });
    let mut line = message.to_string().into_bytes();
    line.push(b'\n');

    line
}

/// Renders one steering prompt for a running Claude turn.
///
/// Claude reads the message once its running tool calls finish, or answers it
/// in a follow-up turn of the same process when the turn ends first. Images
/// wait for a later turn, which grants Claude access to their directories.
///
/// # Errors
/// Returns an error when the prompt carries image attachments.
pub(super) fn encode_steering_prompt(prompt: &TurnPrompt) -> Result<Vec<u8>, AgentBackendError> {
    if !prompt.attachments.is_empty() {
        return Err(AgentBackendError::command_build(
            "Claude cannot receive images during a turn",
        ));
    }

    Ok(stream_json_user_message(&prompt.agent_text()))
}

/// Returns whether one Claude `stream-json` payload ends a turn.
pub(super) fn is_turn_result(payload: &Value) -> bool {
    payload.get("type").and_then(Value::as_str) == Some("result")
}

/// Appends per-turn Claude Code permission and sandbox settings.
///
/// Edit-tool deny rules keep known non-session checkouts read-only. `Auto
/// Edit` disables Claude Code's command sandbox to match Codex full access, so
/// commands can use host caches, local ports, PTYs, and container sockets.
/// `Read Only` keeps a sandbox that denies writes and unsandboxed retries.
fn append_claude_workspace_settings(
    command: &mut Command,
    workspace_folder: &Path,
    main_checkout_root: Option<&Path>,
    permission_mode: ag_contracts::PermissionMode,
    speed_mode: ag_contracts::SpeedMode,
) {
    let mut deny_rules = Vec::new();
    let mut deny_write_paths = Vec::new();
    if let Some(main_checkout_root) = main_checkout_root {
        let main_checkout_rule_path = claude_absolute_permission_path(main_checkout_root);
        deny_rules.push(format!("Edit({main_checkout_rule_path}/**)"));
        deny_write_paths.push(main_checkout_root.to_string_lossy().into_owned());
    }

    let sandbox = if permission_mode.is_read_only() {
        deny_rules.push(format!(
            "Edit({}/**)",
            claude_absolute_permission_path(workspace_folder)
        ));
        deny_write_paths.push(workspace_folder.to_string_lossy().into_owned());

        serde_json::json!({
            "enabled": true,
            "filesystem": {
                "allowWrite": [],
                "denyWrite": deny_write_paths,
            },
            "network": {
                "allowedDomains": [],
                "allowLocalBinding": false,
                "allowUnixSockets": []
            },
            "allowUnsandboxedCommands": false
        })
    } else {
        serde_json::json!({ "enabled": false })
    };
    let settings = serde_json::json!({
        "fastMode": session::claude_fast_mode(speed_mode),
        "permissions": {
            "deny": deny_rules,
        },
        "sandbox": sandbox
    });

    command.arg("--settings").arg(settings.to_string());
}

/// Returns whether a Claude turn in `permission_mode` loads the MCP servers
/// configured for the CLI; every mode is decided here, so a new one cannot
/// load them by default.
fn loads_mcp_servers(permission_mode: ag_contracts::PermissionMode) -> bool {
    match permission_mode {
        ag_contracts::PermissionMode::AutoEdit | ag_contracts::PermissionMode::ReadOnly => true,
        ag_contracts::PermissionMode::ReadOnlyOffline => false,
    }
}

/// Returns a Claude Code permission-rule absolute path using the `//`
/// prefix required by `Read` and `Edit` path rules.
fn claude_absolute_permission_path(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    let path_without_root = path.trim_start_matches('/');

    format!("//{path_without_root}")
}

#[cfg(test)]
#[path = "claude_test.rs"]
mod tests;
