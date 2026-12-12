//! Execution policy validation and Claude tool policy unit tests.

use std::num::{NonZeroU64, NonZeroUsize};
use std::process::Command;

use ag_contracts::{CostCap, ExecutionPolicy, McpPolicy, PermissionMode, ToolPolicy};
use ag_session::AgentKind;

use crate::agent::execution_policy::{apply_claude_tools, validate};

#[test]
fn unsupported_explicit_controls_fail_instead_of_becoming_hints() {
    // Arrange
    let policies = [
        ExecutionPolicy {
            max_concurrent_subagents: NonZeroUsize::new(4),
            ..ExecutionPolicy::default()
        },
        ExecutionPolicy {
            tools: ToolPolicy::AllowOnly(vec![]),
            ..ExecutionPolicy::default()
        },
        ExecutionPolicy {
            mcp: McpPolicy::Disabled,
            ..ExecutionPolicy::default()
        },
        ExecutionPolicy {
            cost_cap: Some(CostCap::new(NonZeroU64::MIN)),
            ..ExecutionPolicy::default()
        },
    ];
    for kind in AgentKind::ALL {
        // Act / Assert
        assert!(validate(*kind, &ExecutionPolicy::default()).is_ok());
        for (index, policy) in policies.iter().enumerate() {
            let result = validate(*kind, policy);
            let supported = match index {
                0 => matches!(kind, AgentKind::Claude | AgentKind::Codex),
                3 => *kind == AgentKind::Harness,
                _ => *kind == AgentKind::Claude,
            };
            assert_eq!(result.is_ok(), supported, "{kind}: {policy:?}");
            if let Err(error) = result {
                assert!(error.to_string().contains("does not support the requested"));
            }
        }
    }
}

#[test]
fn claude_tool_policy_controls_availability_and_preserves_read_only_permissions() {
    // Arrange
    let cases = [
        (ToolPolicy::Inherit, PermissionMode::AutoEdit, vec![]),
        (
            ToolPolicy::AutoApprove(vec!["Bash".into()]),
            PermissionMode::AutoEdit,
            vec!["--allowedTools", "Bash"],
        ),
        (
            ToolPolicy::AllowOnly(vec![]),
            PermissionMode::AutoEdit,
            vec!["--tools", "", "--allowedTools", ""],
        ),
        (
            ToolPolicy::AllowOnly(vec!["Read".into(), "Bash".into()]),
            PermissionMode::AutoEdit,
            vec!["--tools", "Read,Bash", "--allowedTools", "Read,Bash"],
        ),
        (
            ToolPolicy::AllowOnly(vec!["Read".into(), "Bash".into()]),
            PermissionMode::ReadOnly,
            vec![
                "--tools",
                "Read",
                "--allowedTools",
                "Read",
                "--permission-mode",
                "plan",
            ],
        ),
        (
            ToolPolicy::AutoApprove(vec!["Write".into()]),
            PermissionMode::ReadOnly,
            vec![
                "--tools",
                "Read,Glob,Grep,WebSearch,WebFetch",
                "--allowedTools",
                "Read,Glob,Grep,WebSearch,WebFetch",
                "--permission-mode",
                "plan",
            ],
        ),
        (
            ToolPolicy::AllowOnly(vec!["Read".into(), "WebFetch".into()]),
            PermissionMode::ReadOnlyOffline,
            vec![
                "--tools",
                "Read",
                "--allowedTools",
                "Read",
                "--permission-mode",
                "plan",
            ],
        ),
        (
            ToolPolicy::Inherit,
            PermissionMode::ReadOnlyOffline,
            vec![
                "--tools",
                "Read,Glob,Grep",
                "--allowedTools",
                "Read,Glob,Grep",
                "--permission-mode",
                "plan",
            ],
        ),
    ];
    for (policy, permissions, expected) in cases {
        let mut command = Command::new("claude");
        // Act
        apply_claude_tools(&mut command, &policy, permissions, None);
        // Assert
        assert_eq!(command.get_args().collect::<Vec<_>>(), expected);
    }

    let mut command = Command::new("claude");
    apply_claude_tools(
        &mut command,
        &ToolPolicy::AutoApprove(vec!["Bash".into()]),
        PermissionMode::AutoEdit,
        Some("agentty-sync"),
    );
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        vec!["--allowedTools", "Bash,mcp__agentty-sync__*"]
    );
}

#[test]
fn claude_sync_mcp_wildcard_applies_to_online_modes() {
    // Arrange
    let mcp_cases = [
        (
            ToolPolicy::AllowOnly(vec!["Read".into(), "Bash".into()]),
            PermissionMode::AutoEdit,
            vec![
                "--tools",
                "Read,Bash",
                "--allowedTools",
                "Read,Bash,mcp__agentty-sync__*",
            ],
        ),
        (
            ToolPolicy::Inherit,
            PermissionMode::AutoEdit,
            vec!["--allowedTools", "mcp__agentty-sync__*"],
        ),
        (
            ToolPolicy::Inherit,
            PermissionMode::ReadOnly,
            vec![
                "--tools",
                "Read,Glob,Grep,WebSearch,WebFetch",
                "--allowedTools",
                "Read,Glob,Grep,WebSearch,WebFetch,mcp__agentty-sync__*",
                "--permission-mode",
                "plan",
            ],
        ),
        (
            ToolPolicy::Inherit,
            PermissionMode::ReadOnlyOffline,
            vec![
                "--tools",
                "Read,Glob,Grep",
                "--allowedTools",
                "Read,Glob,Grep",
                "--permission-mode",
                "plan",
            ],
        ),
    ];
    for (policy, permissions, expected) in mcp_cases {
        let mut mcp_command = Command::new("claude");
        // Act
        apply_claude_tools(&mut mcp_command, &policy, permissions, Some("agentty-sync"));
        // Assert
        assert_eq!(mcp_command.get_args().collect::<Vec<_>>(), expected);
    }
}
