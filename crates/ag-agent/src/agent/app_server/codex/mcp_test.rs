//! The MCP servers an offline Codex turn switches off: how they are listed,
//! which overrides they become, and every way listing them fails.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use ag_contracts::PermissionMode;

use super::{list_command, offline_overrides_within};

/// A listing command that runs `script` in `sh`.
fn listing(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);

    command
}

#[test]
fn servers_are_listed_by_codex_in_the_session_folder() {
    // Arrange
    let folder = Path::new("/tmp/agentty-session");

    // Act
    let command = list_command(folder);

    // Assert
    assert_eq!(command.get_program(), "codex");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["mcp", "list", "--json"]
    );
    assert_eq!(command.get_current_dir(), Some(folder));
}

#[tokio::test]
async fn an_offline_runtime_switches_off_every_listed_server_and_others_list_none() {
    // Arrange
    let listed = r#"printf '%s' '[{"name":"github","enabled":true},{"name":"docs_2"}]'"#;

    // Act
    let offline = offline_overrides_within(
        PermissionMode::ReadOnlyOffline,
        listing(listed),
        Duration::from_secs(5),
    )
    .await;
    let none = offline_overrides_within(
        PermissionMode::ReadOnlyOffline,
        listing("printf '[]'"),
        Duration::from_secs(5),
    )
    .await;
    // The listing would fail, so these prove it never runs.
    let mut others = Vec::new();
    for mode in [PermissionMode::AutoEdit, PermissionMode::ReadOnly] {
        others
            .push(offline_overrides_within(mode, listing("exit 1"), Duration::from_secs(5)).await);
    }

    // Assert
    assert_eq!(
        offline,
        Ok(vec![
            "mcp_servers.github.enabled=false".to_string(),
            "mcp_servers.docs_2.enabled=false".to_string(),
        ])
    );
    assert_eq!(none, Ok(Vec::new()));
    assert_eq!(others, [Ok(Vec::new()), Ok(Vec::new())]);
}

#[tokio::test]
async fn servers_that_cannot_be_listed_or_named_keep_the_runtime_from_starting() {
    // Arrange
    let cases = [
        (
            Command::new("/nonexistent/agentty-codex"),
            "`codex mcp list --json` could not start",
        ),
        (listing("exit 3"), "`codex mcp list --json` failed with"),
        (
            listing("printf 'No MCP servers'"),
            "`codex mcp list --json` printed no server list",
        ),
        (
            listing(r#"printf '%s' '[{"name":"a.b"}]'"#),
            "the MCP server name \"a.b\" cannot be switched off by name",
        ),
        (listing("sleep 5"), "`codex mcp list --json` timed out"),
    ];

    for (command, reason) in cases {
        // Act
        let overrides = offline_overrides_within(
            PermissionMode::ReadOnlyOffline,
            command,
            Duration::from_millis(200),
        )
        .await;

        // Assert
        assert!(
            overrides
                .as_ref()
                .is_err_and(|error| error.starts_with(reason)),
            "{overrides:?} should say {reason}"
        );
    }
}
