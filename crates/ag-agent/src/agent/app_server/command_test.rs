//! Codex app-server command argument tests.

use std::path::Path;

use super::{build_codex_app_server_command, toml_basic_string};

#[test]
fn tool_values_are_quoted_as_valid_toml_basic_strings() {
    // Arrange
    let cases = [
        ("-j4", r#""-j4""#),
        ("say \"hi\"", r#""say \"hi\"""#),
        ("C:\\path", r#""C:\\path""#),
        ("line\nnext\ttab", r#""line\u000Anext\u0009tab""#),
        ("del\u{7f}", r#""del\u007F""#),
        ("é", "\"é\""),
    ];

    for (value, expected) in cases {
        // Act
        let quoted = toml_basic_string(value);

        // Assert
        assert_eq!(quoted, expected, "{value:?}");
        let parsed: toml::Value = toml::from_str(&format!("value = {quoted}")).expect("valid TOML");
        assert_eq!(parsed["value"].as_str(), Some(value));
    }
}

#[test]
fn config_overrides_are_passed_before_the_app_server_subcommand() {
    // Arrange
    let overrides = [
        "mcp_servers.github.enabled=false".to_string(),
        "mcp_servers.docs.enabled=false".to_string(),
    ];

    // Act
    let command = build_codex_app_server_command(
        Path::new("/tmp/agentty-session"),
        "gpt-5.5",
        &ag_contracts::ExecutionPolicy::default(),
        &ag_contracts::ToolEnvironment::default(),
        &overrides,
    );

    // Assert
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [
            "--model",
            "gpt-5.5",
            "-c",
            "mcp_servers.github.enabled=false",
            "-c",
            "mcp_servers.docs.enabled=false",
            "app-server",
            "--listen",
            "stdio://",
        ]
    );
}
