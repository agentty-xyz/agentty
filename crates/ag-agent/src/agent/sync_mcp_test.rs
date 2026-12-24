//! Unit tests for [`crate::agent::sync_mcp`].

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use ag_contracts::{ExecutionPolicy, McpBearerToken, McpPolicy, PermissionMode, SessionMcpServer};

use super::{
    claude_allowed_mcp_wildcard, effective_sync_mcp, write_antigravity_mcp_dir,
    write_antigravity_mcp_dir_in, write_claude_mcp_config, write_claude_mcp_config_in,
};

fn sample_server(name: &str) -> SessionMcpServer {
    SessionMcpServer {
        bearer_token: McpBearerToken::new("loopback-secret".to_string()),
        client: None,
        name: name.to_string(),
        records_decisions: false,
        url: "http://127.0.0.1:4321/mcp".to_string(),
    }
}

#[test]
fn effective_sync_mcp_gates_offline_disabled_and_invalid_names() {
    // Arrange
    let server = sample_server("agentty-sync");
    let bad_name = sample_server("bad.name!");
    let default_policy = ExecutionPolicy::default();
    let disabled_policy = ExecutionPolicy {
        mcp: McpPolicy::Disabled,
        ..ExecutionPolicy::default()
    };

    // Act & Assert
    assert!(effective_sync_mcp(Some(&server), &default_policy, PermissionMode::AutoEdit).is_some());
    assert!(effective_sync_mcp(Some(&server), &default_policy, PermissionMode::ReadOnly).is_some());
    assert!(
        effective_sync_mcp(
            Some(&server),
            &default_policy,
            PermissionMode::ReadOnlyOffline
        )
        .is_none()
    );
    assert!(
        effective_sync_mcp(Some(&server), &disabled_policy, PermissionMode::AutoEdit).is_none()
    );
    assert!(
        effective_sync_mcp(Some(&bad_name), &default_policy, PermissionMode::AutoEdit).is_none()
    );
    assert_eq!(
        claude_allowed_mcp_wildcard("agentty-sync"),
        "mcp__agentty-sync__*"
    );
}

#[test]
fn write_claude_and_antigravity_configs_create_private_files_and_clean_up() {
    // Arrange
    let server = sample_server("agentty-sync");

    // Act
    let claude_file = write_claude_mcp_config(&server).expect("claude temp file");
    let claude_path = claude_file.path().to_path_buf();
    let claude_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&claude_path).expect("claude read"))
            .expect("claude json");

    let agy_dir = write_antigravity_mcp_dir(&server).expect("antigravity temp dir");
    let agy_config = agy_dir.path().join(".agents/mcp_config.json");
    let agy_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&agy_config).expect("agy read"))
            .expect("agy json");

    // Assert
    assert_eq!(
        claude_json["mcpServers"]["agentty-sync"]["url"],
        "http://127.0.0.1:4321/mcp"
    );
    assert_eq!(
        claude_json["mcpServers"]["agentty-sync"]["headers"]["Authorization"],
        "Bearer loopback-secret"
    );
    assert_eq!(
        agy_json["mcpServers"]["agentty-sync"]["serverUrl"],
        "http://127.0.0.1:4321/mcp"
    );
    assert_eq!(
        agy_json["mcpServers"]["agentty-sync"]["headers"]["Authorization"],
        "Bearer loopback-secret"
    );
    #[cfg(unix)]
    {
        let claude_mode = std::fs::metadata(&claude_path)
            .expect("claude meta")
            .permissions()
            .mode()
            & 0o777;
        let agy_mode = std::fs::metadata(&agy_config)
            .expect("agy meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(claude_mode, 0o600);
        assert_eq!(agy_mode, 0o600);
    }

    // Missing parent root returns AgentBackendError rather than panicking.
    let missing_root = agy_dir.path().join("does-not-exist/sub");
    assert!(write_claude_mcp_config_in(&missing_root, &server).is_err());
    assert!(write_antigravity_mcp_dir_in(&missing_root, &server).is_err());

    let agy_dir_path = agy_dir.path().to_path_buf();
    drop(claude_file);
    drop(agy_dir);
    assert!(!claude_path.exists());
    assert!(!agy_dir_path.exists());
}
