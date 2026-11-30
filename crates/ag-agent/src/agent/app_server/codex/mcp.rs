//! The MCP servers an offline Codex turn switches off.
//!
//! Codex loads every MCP server its merged configuration and its plugins
//! define, and an override can only switch one off by name, never remove
//! it. Before an offline runtime starts, `codex mcp list --json`, Codex's
//! documented listing, names them for the session folder, and the app server
//! starts with `mcp_servers.<name>.enabled=false` for each. A runtime whose
//! servers cannot be listed does not start, since it could reach them.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use ag_contracts::PermissionMode;
use serde::Deserialize;

/// Longest wait for `codex mcp list --json`.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// One server `codex mcp list --json` prints.
#[derive(Deserialize)]
struct ListedServer {
    /// The server's name in `mcp_servers`.
    name: String,
}

/// Returns the command that lists the MCP servers Codex configures for
/// `folder`.
pub(super) fn list_command(folder: &Path) -> Command {
    let mut command = Command::new("codex");
    command.args(["mcp", "list", "--json"]).current_dir(folder);

    command
}

/// Returns the `-c` overrides that switch off every MCP server `list`
/// names, for a runtime in `permission_mode`: none unless it is offline,
/// and then without running `list` for any other mode.
///
/// # Errors
/// Returns why the servers could not be listed or switched off: `list`
/// cannot start, fails, times out, or prints no server list, or a name
/// cannot be written as a configuration key.
pub(super) async fn offline_overrides(
    permission_mode: PermissionMode,
    list: Command,
) -> Result<Vec<String>, String> {
    offline_overrides_within(permission_mode, list, LIST_TIMEOUT).await
}

/// Returns what [`offline_overrides`] does, waiting at most `timeout` for
/// `list`.
///
/// # Errors
/// Returns what [`offline_overrides`] does.
async fn offline_overrides_within(
    permission_mode: PermissionMode,
    list: Command,
    timeout: Duration,
) -> Result<Vec<String>, String> {
    if !permission_mode.is_offline() {
        return Ok(Vec::new());
    }
    let output = tokio::process::Command::from(list)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(timeout, output)
        .await
        .map_err(|_| "`codex mcp list --json` timed out".to_string())?
        .map_err(|error| format!("`codex mcp list --json` could not start: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "`codex mcp list --json` failed with {}",
            output.status
        ));
    }

    disabling_overrides(&output.stdout)
}

/// Returns one override that switches off each server `listing` names.
///
/// # Errors
/// Returns why `listing` is not a server list, or the first name that is
/// not a bare configuration key.
fn disabling_overrides(listing: &[u8]) -> Result<Vec<String>, String> {
    let servers = serde_json::from_slice::<Vec<ListedServer>>(listing)
        .map_err(|error| format!("`codex mcp list --json` printed no server list: {error}"))?;

    servers
        .into_iter()
        .map(|server| {
            let is_bare_key = !server.name.is_empty()
                && server
                    .name
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || "-_".contains(character));
            if is_bare_key {
                Ok(format!("mcp_servers.{}.enabled=false", server.name))
            } else {
                Err(format!(
                    "the MCP server name {:?} cannot be switched off by name",
                    server.name
                ))
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "mcp_test.rs"]
mod tests;
