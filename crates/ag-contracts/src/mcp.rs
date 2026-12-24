//! Session-scoped MCP server descriptor and in-process JSON-RPC client
//! bridge shared between the host application and agent runtime crates.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

/// Per-session bearer secret sent to a local MCP proxy listener. Its `Debug`
/// representation hides the raw secret.
#[derive(Clone, Eq, PartialEq)]
pub struct McpBearerToken(String);

impl McpBearerToken {
    /// Wraps a loopback bearer token generated for one session proxy.
    pub fn new(token: String) -> Self {
        Self(token)
    }

    /// Returns the raw bearer token for an `Authorization` header or MCP
    /// config.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for McpBearerToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("McpBearerToken(<redacted>)")
    }
}

/// Optional in-process JSON-RPC transport backed directly by the host proxy.
///
/// In-process harnesses such as `ag-harness` use this bridge to list and
/// invoke coordinated MCP tools without allocating an extra loopback HTTP
/// client inside `ag-agent`.
#[async_trait]
pub trait McpJsonRpcClient: Send + Sync {
    /// Dispatches one JSON-RPC request object and returns the JSON-RPC
    /// response or a safe error string.
    ///
    /// # Errors
    /// Returns a human-readable error message when dispatching or decoding the
    /// JSON-RPC payload fails.
    async fn send(&self, request: Value) -> Result<Value, String>;
}

/// Descriptor for a session-scoped loopback MCP server wired into agent turns.
#[derive(Clone)]
pub struct SessionMcpServer {
    /// Per-session bearer token expected by the loopback listener.
    pub bearer_token: McpBearerToken,
    /// Optional in-process JSON-RPC transport for native harness sessions.
    pub client: Option<Arc<dyn McpJsonRpcClient>>,
    /// Configured MCP server identifier (such as `agentty-sync`).
    pub name: String,
    /// Whether the server lets the turn's agent record a decision on the
    /// session's shared task, so that the turn's prompt may say it can.
    pub records_decisions: bool,
    /// Loopback HTTP endpoint URL (such as `http://127.0.0.1:{port}/mcp`).
    pub url: String,
}

impl fmt::Debug for SessionMcpServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionMcpServer")
            .field("bearer_token", &self.bearer_token)
            .field("has_client", &self.client.is_some())
            .field("name", &self.name)
            .field("records_decisions", &self.records_decisions)
            .field("url", &self.url)
            .finish()
    }
}

impl PartialEq for SessionMcpServer {
    fn eq(&self, other: &Self) -> bool {
        self.bearer_token == other.bearer_token && self.name == other.name && self.url == other.url
    }
}

impl Eq for SessionMcpServer {}

#[cfg(test)]
#[path = "mcp_test.rs"]
mod tests;
