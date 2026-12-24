//! Unit tests for [`crate::mcp`].

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::{McpBearerToken, McpJsonRpcClient, SessionMcpServer};

struct DummyClient;

#[async_trait]
impl McpJsonRpcClient for DummyClient {
    async fn send(&self, request: Value) -> Result<Value, String> {
        Ok(request)
    }
}

#[tokio::test]
async fn bearer_token_and_server_redact_secrets_and_compare_endpoints() {
    // Arrange
    let token = McpBearerToken::new("loopback-secret".to_string());
    let first = SessionMcpServer {
        bearer_token: token.clone(),
        client: Some(Arc::new(DummyClient)),
        name: "agentty-sync".to_string(),
        records_decisions: false,
        url: "http://127.0.0.1:4321/mcp".to_string(),
    };
    let second = SessionMcpServer {
        bearer_token: token.clone(),
        client: None,
        name: "agentty-sync".to_string(),
        records_decisions: false,
        url: "http://127.0.0.1:4321/mcp".to_string(),
    };
    let different = SessionMcpServer {
        bearer_token: token.clone(),
        client: None,
        name: "agentty-sync".to_string(),
        records_decisions: false,
        url: "http://127.0.0.1:9999/mcp".to_string(),
    };

    // Act
    let debug_text = format!("{first:?}");
    let echoed = first
        .client
        .as_ref()
        .expect("dummy client")
        .send(json!({ "ok": true }))
        .await
        .expect("dummy response");

    // Assert
    assert_eq!(token.expose(), "loopback-secret");
    assert_eq!(format!("{token:?}"), "McpBearerToken(<redacted>)");
    assert!(debug_text.contains("McpBearerToken(<redacted>)"));
    assert!(debug_text.contains("has_client: true"));
    assert!(!debug_text.contains("loopback-secret"));
    assert_eq!(first, second);
    assert_ne!(first, different);
    assert_eq!(echoed, json!({ "ok": true }));
}
