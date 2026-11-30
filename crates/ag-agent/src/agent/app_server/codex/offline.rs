//! What an offline Codex runtime switches off beside web search and command
//! network access: every MCP server, and every feature but a short list.
//!
//! Codex loads every MCP server its merged configuration and its plugins
//! define, and gives a thread the tools of features that are on, such as
//! the apps of a `ChatGPT` sign-in, browser use, and plugins. An override can
//! only switch a server or a feature off by name, so when an offline runtime
//! starts, Codex's documented listings name them for the session folder: `codex
//! mcp list --json` for the servers and `codex features list` for the features.
//! The app server then starts with `mcp_servers.<name>.enabled=false` for each
//! server and `features.<name>=false` for each feature that is on, unless
//! [`KEPT_FEATURES`] names it. A feature Agentty does not know is switched
//! off. A runtime whose servers or features cannot be listed does not start,
//! since it could reach them. The lists are read once per process: an offline
//! runtime that serves several turns keeps what it read when it started.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use ag_contracts::PermissionMode;
use serde::Deserialize;

/// Longest wait for each listing.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// Features an offline runtime keeps on: the ones Codex's documentation
/// shows add no tool, network access, or side effect. `fast_mode` and
/// `ultrafast_mode` only decide which service tiers the model may use.
const KEPT_FEATURES: &[&str] = &["fast_mode", "ultrafast_mode"];

/// One server `codex mcp list --json` prints.
#[derive(Deserialize)]
struct ListedServer {
    /// The server's name in `mcp_servers`.
    name: String,
}

/// The commands that list what Codex configures for a session folder.
pub(super) struct Listings {
    /// Lists every known feature with its stage and whether it is on.
    pub(super) features: Command,
    /// Lists the configured MCP servers as JSON.
    pub(super) servers: Command,
}

impl Listings {
    /// Returns the listings of what Codex configures for `folder`.
    pub(super) fn of(folder: &Path) -> Self {
        let listing = |arguments: &[&str]| {
            let mut command = Command::new("codex");
            command.args(arguments).current_dir(folder);

            command
        };

        Self {
            features: listing(&["features", "list"]),
            servers: listing(&["mcp", "list", "--json"]),
        }
    }
}

/// Returns the `-c` overrides that switch off every server and every
/// feature but [`KEPT_FEATURES`] that `listings` name, for a runtime in
/// `permission_mode`: none unless it is offline, and then without running
/// the listings for any other mode.
///
/// # Errors
/// Returns why something could not be listed or switched off: a listing
/// cannot start, fails, times out, or prints nothing it can read, or a name
/// cannot be written as a configuration key.
pub(super) async fn offline_overrides(
    permission_mode: PermissionMode,
    listings: Listings,
) -> Result<Vec<String>, String> {
    offline_overrides_within(permission_mode, listings, LIST_TIMEOUT).await
}

/// Returns what [`offline_overrides`] does, waiting at most `timeout` for
/// each listing.
///
/// # Errors
/// Returns what [`offline_overrides`] does.
async fn offline_overrides_within(
    permission_mode: PermissionMode,
    listings: Listings,
    timeout: Duration,
) -> Result<Vec<String>, String> {
    if !permission_mode.is_offline() {
        return Ok(Vec::new());
    }
    let servers = listed(listings.servers, "codex mcp list --json", timeout).await?;
    let features = listed(listings.features, "codex features list", timeout).await?;
    let mut overrides = server_overrides(&servers)?;
    overrides.extend(feature_overrides(&features)?);

    Ok(overrides)
}

/// Runs `listing`, named `name`, and returns what it printed.
///
/// # Errors
/// Returns why it cannot start, failed, or timed out.
async fn listed(listing: Command, name: &str, timeout: Duration) -> Result<Vec<u8>, String> {
    let output = tokio::process::Command::from(listing)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(timeout, output)
        .await
        .map_err(|_| format!("`{name}` timed out"))?
        .map_err(|error| format!("`{name}` could not start: {error}"))?;
    if !output.status.success() {
        return Err(format!("`{name}` failed with {}", output.status));
    }

    Ok(output.stdout)
}

/// Returns one override that switches off each server `listing` names.
///
/// # Errors
/// Returns why `listing` is not a server list, or the first name that is
/// not a bare configuration key.
fn server_overrides(listing: &[u8]) -> Result<Vec<String>, String> {
    let servers = serde_json::from_slice::<Vec<ListedServer>>(listing)
        .map_err(|error| format!("`codex mcp list --json` printed no server list: {error}"))?;

    servers
        .into_iter()
        .map(|server| {
            Ok(format!(
                "mcp_servers.{}.enabled=false",
                bare_key(&server.name)?
            ))
        })
        .collect()
}

/// Returns one override that switches off each feature `listing` shows on
/// that [`KEPT_FEATURES`] does not name. Each line of `listing` is a
/// feature's key, its stage, and `true` or `false`.
///
/// # Errors
/// Returns why `listing` is not a feature list, or the first key that is
/// not a bare configuration key.
fn feature_overrides(listing: &[u8]) -> Result<Vec<String>, String> {
    let listing = String::from_utf8_lossy(listing);
    let mut overrides = Vec::new();
    let mut listed = 0;
    for line in listing.lines().filter(|line| !line.trim().is_empty()) {
        let mut words = line.split_whitespace();
        let name = words.next().unwrap_or_default();
        let state = words.next_back().unwrap_or_default();
        let is_on = match state {
            "true" => true,
            "false" => false,
            _ => return Err(format!("`codex features list` printed {line:?}")),
        };
        listed += 1;
        if is_on && !KEPT_FEATURES.contains(&name) {
            overrides.push(format!("features.{}=false", bare_key(name)?));
        }
    }
    if listed == 0 {
        return Err("`codex features list` printed no feature".to_string());
    }

    Ok(overrides)
}

/// Returns `name` when it is a bare configuration key.
///
/// # Errors
/// Returns why a name that is not one cannot be switched off by name.
fn bare_key(name: &str) -> Result<&str, String> {
    let is_bare = !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-_".contains(character));
    if is_bare {
        Ok(name)
    } else {
        Err(format!("the name {name:?} cannot be switched off by name"))
    }
}

#[cfg(test)]
#[path = "offline_test.rs"]
mod tests;
