//! Shared session Sync MCP configuration gating and secure config-file
//! materialization across agent provider backends.

use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use ag_contracts::{ExecutionPolicy, McpPolicy, PermissionMode, SessionMcpServer};
use serde_json::json;

use super::backend::AgentBackendError;

/// Environment variable supplying Codex with the session's loopback MCP
/// bearer token without placing secrets on the command line.
pub(crate) const AGENTTY_SYNC_MCP_TOKEN_ENV: &str = "AGENTTY_SYNC_MCP_TOKEN";

/// Returns `sync_mcp` when enabled by policy and permission mode; returns
/// `None` in [`PermissionMode::ReadOnlyOffline`] or [`McpPolicy::Disabled`].
pub(crate) fn effective_sync_mcp<'a>(
    sync_mcp: Option<&'a SessionMcpServer>,
    policy: &ExecutionPolicy,
    permission_mode: PermissionMode,
) -> Option<&'a SessionMcpServer> {
    if permission_mode == PermissionMode::ReadOnlyOffline || policy.mcp == McpPolicy::Disabled {
        return None;
    }

    sync_mcp.filter(|server| is_valid_server_name(&server.name))
}

/// Returns whether `name` is safe for use as an MCP server key across CLI
/// flags, TOML overrides, and `mcp__<name>__*` tool patterns.
fn is_valid_server_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Returns Claude Code's `--allowedTools` wildcard pattern for all tools from
/// `server_name`.
pub(crate) fn claude_allowed_mcp_wildcard(server_name: &str) -> String {
    format!("mcp__{server_name}__*")
}

/// Writes a `0600` temporary JSON file for `claude --mcp-config <path>`.
///
/// The caller must hold the returned [`tempfile::NamedTempFile`] for the turn
/// lifetime so the file stays on disk while Claude reads it and is removed
/// automatically on drop.
///
/// # Errors
/// Returns [`AgentBackendError::CommandBuild`] if creating or writing the
/// temporary configuration file fails.
pub(crate) fn write_claude_mcp_config(
    server: &SessionMcpServer,
) -> Result<tempfile::NamedTempFile, AgentBackendError> {
    write_claude_mcp_config_in(&std::env::temp_dir(), server)
}

fn write_claude_mcp_config_in(
    temp_root: &Path,
    server: &SessionMcpServer,
) -> Result<tempfile::NamedTempFile, AgentBackendError> {
    write_claude_mcp_at(temp_root, server).map_err(AgentBackendError::command_build)
}

/// Creates a private temporary workspace directory containing
/// `.agents/mcp_config.json` (`0600`) for `agy --add-dir <dir>`.
///
/// Holding the returned [`tempfile::TempDir`] across the runtime lifetime
/// exposes the session's loopback MCP config cleanly without touching user or
/// worktree files and deletes it on drop.
///
/// # Errors
/// Returns [`AgentBackendError::CommandBuild`] if creating or writing the
/// temporary directory or config file fails.
pub(crate) fn write_antigravity_mcp_dir(
    server: &SessionMcpServer,
) -> Result<tempfile::TempDir, AgentBackendError> {
    write_antigravity_mcp_dir_in(&std::env::temp_dir(), server)
}

fn write_antigravity_mcp_dir_in(
    temp_root: &Path,
    server: &SessionMcpServer,
) -> Result<tempfile::TempDir, AgentBackendError> {
    create_antigravity_mcp_dir_in(temp_root, server).map_err(AgentBackendError::command_build)
}

fn write_claude_mcp_at(
    temp_root: &Path,
    server: &SessionMcpServer,
) -> std::io::Result<tempfile::NamedTempFile> {
    let mut file = tempfile::Builder::new()
        .prefix("agentty-claude-mcp-")
        .suffix(".json")
        .tempfile_in(temp_root)?;
    let payload = json!({
        "mcpServers": {
            &server.name: {
                "type": "http",
                "url": &server.url,
                "headers": {
                    "Authorization": format!("Bearer {}", server.bearer_token.expose()),
                },
            }
        }
    });
    let serialized = serde_json::to_vec(&payload).unwrap_or_default();
    write_and_flush(&mut file, &serialized)?;

    Ok(file)
}

fn create_antigravity_mcp_dir_in(
    temp_root: &Path,
    server: &SessionMcpServer,
) -> std::io::Result<tempfile::TempDir> {
    let temp_dir = tempfile::Builder::new()
        .prefix("agentty-agy-mcp-")
        .tempdir_in(temp_root)?;
    write_antigravity_mcp_at(temp_dir.path(), server)?;

    Ok(temp_dir)
}

fn write_and_flush(writer: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    writer.write_all(bytes)?;
    writer.flush()
}

fn write_antigravity_mcp_at(root: &Path, server: &SessionMcpServer) -> std::io::Result<()> {
    let agents_dir = root.join(".agents");
    std::fs::create_dir(&agents_dir)?;
    #[cfg(unix)]
    {
        std::fs::set_permissions(&agents_dir, std::fs::Permissions::from_mode(0o700))?;
    }

    let config_path = agents_dir.join("mcp_config.json");
    let payload = json!({
        "mcpServers": {
            &server.name: {
                "serverUrl": &server.url,
                "headers": {
                    "Authorization": format!("Bearer {}", server.bearer_token.expose()),
                },
            }
        }
    });
    let serialized = serde_json::to_vec(&payload).unwrap_or_default();
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let mut file = options.open(config_path)?;
    write_and_flush(&mut file, &serialized)
}

#[cfg(test)]
#[path = "sync_mcp_test.rs"]
mod tests;
