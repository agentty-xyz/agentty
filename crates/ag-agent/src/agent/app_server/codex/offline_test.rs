//! What an offline Codex runtime switches off: how servers and features are
//! listed, which overrides they become, and every way listing them fails.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use ag_contracts::PermissionMode;

use super::{Listings, offline_overrides_within};

/// A listing command that runs `script` in `sh`.
fn listing(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);

    command
}

#[test]
fn servers_and_features_are_listed_by_codex_in_the_session_folder() {
    // Arrange
    let folder = Path::new("/tmp/agentty-session");

    // Act
    let listings = Listings::of(folder);

    // Assert
    for (command, arguments) in [
        (&listings.servers, vec!["mcp", "list", "--json"]),
        (&listings.features, vec!["features", "list"]),
    ] {
        assert_eq!(command.get_program(), "codex");
        assert_eq!(command.get_args().collect::<Vec<_>>(), arguments);
        assert_eq!(command.get_current_dir(), Some(folder));
    }
}

#[tokio::test]
async fn an_offline_runtime_switches_off_every_server_and_every_feature_it_does_not_keep() {
    // Arrange: `browser_use` and a feature Agentty does not know are on,
    // `fast_mode` is kept, and `code_mode` is already off.
    let offline = Listings {
        features:
            listing(
                "printf '%s\\n' 'browser_use                stable             true' \
                 'brand_new_tool             under development  true' 'fast_mode                  \
                 stable             true' 'code_mode                  under development  false'",
            ),
        servers: listing(r#"printf '%s' '[{"name":"github","enabled":true},{"name":"docs_2"}]'"#),
    };

    // Act
    let overrides = offline_overrides_within(
        PermissionMode::ReadOnlyOffline,
        offline,
        Duration::from_secs(5),
    )
    .await;
    // The listings would fail, so these prove they never run.
    let mut others = Vec::new();
    for mode in [PermissionMode::AutoEdit, PermissionMode::ReadOnly] {
        others.push(
            offline_overrides_within(
                mode,
                Listings {
                    features: listing("exit 1"),
                    servers: listing("exit 1"),
                },
                Duration::from_secs(5),
            )
            .await,
        );
    }

    // Assert
    assert_eq!(
        overrides,
        Ok(vec![
            "mcp_servers.github.enabled=false".to_string(),
            "mcp_servers.docs_2.enabled=false".to_string(),
            "features.browser_use=false".to_string(),
            "features.brand_new_tool=false".to_string(),
        ])
    );
    assert_eq!(others, [Ok(Vec::new()), Ok(Vec::new())]);
}

#[tokio::test]
async fn servers_or_features_that_cannot_be_listed_or_named_keep_the_runtime_from_starting() {
    // Arrange
    let servers_ok = || listing("printf '[]'");
    let features_ok = || listing("printf 'fast_mode stable true\\n'");
    let cases = [
        (
            Command::new("/nonexistent/agentty-codex"),
            features_ok(),
            "`codex mcp list --json` could not start",
        ),
        (
            listing("exit 3"),
            features_ok(),
            "`codex mcp list --json` failed with",
        ),
        (
            listing("printf 'No MCP servers'"),
            features_ok(),
            "`codex mcp list --json` printed no server list",
        ),
        (
            listing(r#"printf '%s' '[{"name":"a.b"}]'"#),
            features_ok(),
            "the name \"a.b\" cannot be switched off by name",
        ),
        (
            listing("sleep 5"),
            features_ok(),
            "`codex mcp list --json` timed out",
        ),
        (
            servers_ok(),
            listing("exit 4"),
            "`codex features list` failed with",
        ),
        (
            servers_ok(),
            listing("printf ''"),
            "`codex features list` printed no feature",
        ),
        (
            servers_ok(),
            listing("printf 'browser_use stable maybe\\n'"),
            "`codex features list` printed \"browser_use stable maybe\"",
        ),
        (
            servers_ok(),
            listing("printf 'browser.use stable true\\n'"),
            "the name \"browser.use\" cannot be switched off by name",
        ),
    ];

    for (servers, features, reason) in cases {
        // Only the listing that hangs waits for the short deadline, so a slow
        // machine never turns another case into a timeout.
        let timeout = if reason.ends_with("timed out") {
            Duration::from_millis(200)
        } else {
            Duration::from_secs(30)
        };

        // Act
        let overrides = offline_overrides_within(
            PermissionMode::ReadOnlyOffline,
            Listings { features, servers },
            timeout,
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
