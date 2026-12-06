//! Execution policy validation per agent kind and Claude tool-control
//! translation.

use ag_contracts::{ExecutionPolicy, McpPolicy, PermissionMode, ToolPolicy};
use ag_session::AgentKind;

use super::backend::AgentBackendError;

/// Rejects requested controls that the selected adapter cannot enforce.
pub(crate) fn validate(kind: AgentKind, policy: &ExecutionPolicy) -> Result<(), AgentBackendError> {
    let unsupported = if policy.max_concurrent_subagents.is_some()
        && !matches!(kind, AgentKind::Claude | AgentKind::Codex)
    {
        Some("subagent concurrency")
    } else if policy.tools != ToolPolicy::Inherit && kind != AgentKind::Claude {
        Some("built-in tool policy")
    } else if policy.mcp != McpPolicy::Inherit && kind != AgentKind::Claude {
        Some("MCP policy")
    } else {
        None
    };
    if let Some(control) = unsupported {
        return Err(AgentBackendError::CommandBuild(format!(
            "{kind} does not support the requested {control}"
        )));
    }

    Ok(())
}

/// Translates Claude tool controls without weakening research permissions;
/// an offline turn gets no web tool. Every mode is decided here, so a new
/// one cannot fall through to the web tools.
pub(super) fn apply_claude_tools(
    command: &mut std::process::Command,
    policy: &ToolPolicy,
    permission_mode: PermissionMode,
    sync_mcp_name: Option<&str>,
) {
    const READ_ONLY: &[&str] = &["Read", "Glob", "Grep", "WebSearch", "WebFetch"];
    const OFFLINE: &[&str] = &["Read", "Glob", "Grep"];
    let read_only_tools = match permission_mode {
        PermissionMode::AutoEdit => None,
        PermissionMode::ReadOnly => Some(READ_ONLY),
        PermissionMode::ReadOnlyOffline => Some(OFFLINE),
    };
    if let Some(allowed) = read_only_tools {
        let tools = match policy {
            ToolPolicy::AllowOnly(tools) => tools
                .iter()
                .filter(|tool| allowed.contains(&tool.as_str()))
                .cloned()
                .collect::<Vec<_>>()
                .join(","),
            ToolPolicy::AutoApprove(_) | ToolPolicy::Inherit => allowed.join(","),
        };
        command
            .arg("--tools")
            .arg(&tools)
            .arg("--allowedTools")
            .arg(tools)
            .arg("--permission-mode")
            .arg("plan");
        return;
    }
    match policy {
        ToolPolicy::AllowOnly(tools) => {
            let tools = tools.join(",");
            command
                .arg("--tools")
                .arg(&tools)
                .arg("--allowedTools")
                .arg(tools);
        }
        ToolPolicy::AutoApprove(tools) => {
            let mut allowed = tools.clone();
            if let Some(server_name) = sync_mcp_name {
                allowed.push(super::sync_mcp::claude_allowed_mcp_wildcard(server_name));
            }
            command.arg("--allowedTools").arg(allowed.join(","));
        }
        ToolPolicy::Inherit => {}
    }
}

#[cfg(test)]
#[path = "execution_policy_test.rs"]
mod tests;
