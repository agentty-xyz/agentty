//! Antigravity CLI backend that builds the persistent `agy` runtime command.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::{Command, Stdio};

use ag_protocol::{SchemaRequiredPolicy, protocol_output_schema};

use super::availability;
use super::backend::{AgentBackend, AgentBackendError, BuildCommandRequest};
use super::prompt::{self as shared_prompt, CliPromptAccessRootMode};
use crate::model::reasoning;

/// Wall-clock limit passed to Antigravity headless mode for one Agentty turn.
///
/// Antigravity CLI defaults print mode to five minutes, which is too short
/// for repository edits.
const ANTIGRAVITY_PRINT_TIMEOUT: &str = "1h";
/// Backend implementation for the Antigravity CLI.
///
/// Agentty starts `agy` in its persistent NDJSON input/output mode and sends
/// prompts through stdin. The provider runtime owns native conversation
/// history and context compaction, while Agentty persists the returned
/// conversation id for recovery after process or application restarts.
/// Agentty validates the installed CLI version during background discovery,
/// then checks the cached executable fingerprint during setup and before every
/// runtime start so persisted sessions cannot invoke an incompatible or
/// replaced executable.
pub(super) struct AntigravityBackend {
    path_value: Option<OsString>,
    validate_cached_cli: fn(Option<&OsStr>) -> Result<(), String>,
}

impl AntigravityBackend {
    /// Creates the production backend with real CLI compatibility checks.
    pub(super) fn new() -> Self {
        Self {
            path_value: std::env::var_os("PATH"),
            validate_cached_cli: availability::ensure_cached_antigravity_cli_supported_on_path,
        }
    }
}

impl AgentBackend for AntigravityBackend {
    fn setup(&self, _folder: &Path) -> Result<(), AgentBackendError> {
        (self.validate_cached_cli)(self.path_value.as_deref()).map_err(AgentBackendError::Setup)
    }

    fn build_command<'request>(
        &'request self,
        request: BuildCommandRequest<'request>,
    ) -> Result<Command, AgentBackendError> {
        super::execution_policy::validate(
            ag_session::AgentKind::Antigravity,
            request.execution_policy,
        )?;
        (self.validate_cached_cli)(self.path_value.as_deref())
            .map_err(AgentBackendError::CommandBuild)?;
        let BuildCommandRequest {
            attachments,
            folder,
            main_checkout_root: _main_checkout_root,
            model,
            permission_mode,
            prompt: _prompt,
            request_kind,
            replay_transcript: _replay_transcript,
            reasoning_level,
            session_turn_kind,
            sync_mcp_config_path,
            ..
        } = request;
        let mut command = Command::new("agy");

        shared_prompt::append_cli_prompt_access_directories(
            &mut command,
            folder,
            attachments,
            CliPromptAccessRootMode::WorkspaceThenAttachments,
        );
        if let Some(mcp_dir) = sync_mcp_config_path
            && !permission_mode.is_offline()
            && request.execution_policy.mcp != ag_contracts::McpPolicy::Disabled
        {
            command.arg("--add-dir").arg(mcp_dir);
        }

        command.arg("--sandbox");
        if let Some(settings) = read_only_settings(permission_mode) {
            command.arg("--settings").arg(settings.to_string());
        } else {
            command.arg("--dangerously-skip-permissions");
        }
        command
            .arg("--print-timeout")
            .arg(ANTIGRAVITY_PRINT_TIMEOUT)
            .arg("--model")
            .arg(model);
        if let Some(effort) = reasoning::antigravity(model, reasoning_level) {
            command.arg("--effort").arg(effort);
        }
        command
            .arg("--input-format")
            .arg("stream-json")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--json-schema")
            .arg(
                protocol_output_schema(
                    request_kind.protocol_profile(),
                    session_turn_kind,
                    SchemaRequiredPolicy::MinimumProtocolKeys,
                )
                .to_string(),
            )
            .current_dir(folder)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        request.apply_tool_environment(&mut command);

        Ok(command)
    }
}

/// Returns session-only settings that keep read-only turns inspection-only,
/// and none for `Auto Edit`.
///
/// Explicit deny rules return a tool error the model can recover from. The
/// headless fallback for unapproved tools instead ends the turn without a
/// response, and provider plan mode answers with an implementation plan
/// instead of the requested result. An offline turn is also denied URL
/// reads, page visits, downloads, and MCP tools.
/// Every mode is decided here, so a new one cannot run without rules.
fn read_only_settings(permission_mode: ag_contracts::PermissionMode) -> Option<serde_json::Value> {
    let deny = match permission_mode {
        ag_contracts::PermissionMode::AutoEdit => return None,
        ag_contracts::PermissionMode::ReadOnly => vec!["command(*)", "write_file(*)"],
        ag_contracts::PermissionMode::ReadOnlyOffline => vec![
            "command(*)",
            "write_file(*)",
            "read_url(*)",
            "execute_url(*)",
            "download_url(*)",
            "mcp(*)",
        ],
    };

    Some(serde_json::json!({
        "permissions": {
            "deny": deny,
        },
    }))
}

#[cfg(test)]
#[path = "antigravity_test.rs"]
mod tests;
