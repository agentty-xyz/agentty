//! Registers Sync MCP tools on native `ag-harness` [`ToolSet`]s via
//! [`McpJsonRpcClient`].

use std::sync::Arc;

use ag_contracts::{McpJsonRpcClient, SessionMcpServer};
use ag_harness::tool::{
    ToolContext, ToolDefinition, ToolEffects, ToolError, ToolHandler, ToolOutput,
};
use async_trait::async_trait;
use serde_json::{Value, json};

/// MCP tool handler forwarding one remote MCP tool over [`McpJsonRpcClient`].
struct McpToolHandler {
    client: Arc<dyn McpJsonRpcClient>,
    definition: ToolDefinition,
    effects: ToolEffects,
    remote_name: String,
}

#[async_trait]
impl ToolHandler for McpToolHandler {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn effects(&self) -> ToolEffects {
        self.effects
    }

    async fn call(&self, arguments: Value, _context: ToolContext) -> Result<ToolOutput, ToolError> {
        let request = json!({
            "id": 1,
            "jsonrpc": "2.0",
            "method": "tools/call",
            "params": {
                "arguments": arguments,
                "name": self.remote_name,
            },
        });
        let response = self.client.send(request).await.map_err(|error| {
            ToolError::rejected(format!(
                "Sync MCP tool `{}` failed: {error}",
                self.remote_name
            ))
        })?;
        if let Some(error) = response.get("error").filter(|error| !error.is_null()) {
            return Err(ToolError::rejected(extract_error_message(error)));
        }

        let result = response.get("result").unwrap_or(&response);
        let text = extract_tool_text(result);
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            return Err(ToolError::rejected(text));
        }

        Ok(ToolOutput::new(text))
    }
}

/// Discovers Sync MCP tools over `server.client` and returns [`ToolHandler`]
/// instances ready to attach to `ag_harness::tool_handler::ToolSet`.
///
/// Degrades gracefully by logging and returning an empty vector when `client`
/// is missing or discovery (`initialize` / `tools/list`) fails.
pub(crate) async fn load_mcp_tool_handlers(
    server: &SessionMcpServer,
    read_only: bool,
) -> Vec<Arc<dyn ToolHandler>> {
    let Some(client) = &server.client else {
        return Vec::new();
    };
    let init_request = json!({
        "id": 1,
        "jsonrpc": "2.0",
        "method": "initialize",
        "params": {
            "capabilities": {},
            "clientInfo": { "name": "agentty", "version": env!("CARGO_PKG_VERSION") },
            "protocolVersion": "2025-11-25",
        },
    });
    let init_response = match client.send(init_request).await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(error = %error, "Sync MCP initialize failed");
            return Vec::new();
        }
    };
    if let Some(error) = init_response.get("error").filter(|error| !error.is_null()) {
        tracing::warn!(error = %extract_error_message(error), "Sync MCP initialize returned error");
        return Vec::new();
    }

    let list_request = json!({
        "id": 2,
        "jsonrpc": "2.0",
        "method": "tools/list",
        "params": {},
    });
    let list_response = match client.send(list_request).await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(error = %error, "Sync MCP tools/list failed");
            return Vec::new();
        }
    };
    if let Some(error) = list_response.get("error").filter(|error| !error.is_null()) {
        tracing::warn!(error = %extract_error_message(error), "Sync MCP tools/list returned error");
        return Vec::new();
    }
    let Some(tools) = list_response
        .get("result")
        .and_then(|result| result.get("tools"))
        .and_then(Value::as_array)
    else {
        tracing::warn!("Sync MCP tools/list response omitted result.tools");
        return Vec::new();
    };

    build_handlers(client, &server.name, tools, read_only)
}

fn build_handlers(
    client: &Arc<dyn McpJsonRpcClient>,
    server_name: &str,
    tools: &[Value],
    read_only: bool,
) -> Vec<Arc<dyn ToolHandler>> {
    let mut handlers: Vec<Arc<dyn ToolHandler>> = Vec::new();
    for entry in tools {
        let Some(remote_name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        let effects = classify_effects(remote_name, entry);
        if read_only && effects != ToolEffects::ReadOnly {
            continue;
        }
        let local_name = format!("mcp__{server_name}__{remote_name}");
        let description = entry
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("Sync MCP tool");
        let parameters = entry
            .get("inputSchema")
            .cloned()
            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
        let Ok(definition) = ToolDefinition::new(local_name, description, parameters) else {
            continue;
        };

        handlers.push(Arc::new(McpToolHandler {
            client: Arc::clone(client),
            definition,
            effects,
            remote_name: remote_name.to_string(),
        }));
    }

    handlers
}

fn classify_effects(name: &str, entry: &Value) -> ToolEffects {
    let hint = entry
        .get("annotations")
        .and_then(|annotations| annotations.get("readOnlyHint"))
        .and_then(Value::as_bool);
    if hint == Some(true)
        || (hint.is_none()
            && matches!(
                name,
                "project_context" | "get_milestone" | "search_tasks" | "get_task" | "list_changes"
            ))
    {
        return ToolEffects::ReadOnly;
    }

    ToolEffects::Writes
}

fn extract_error_message(error: &Value) -> String {
    error
        .get("message")
        .and_then(Value::as_str)
        .map_or_else(|| error.to_string(), str::to_string)
}

fn extract_tool_text(result: &Value) -> String {
    let Some(items) = result.get("content").and_then(Value::as_array) else {
        return result.to_string();
    };
    let parts: Vec<&str> = items
        .iter()
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .collect();
    if parts.is_empty() {
        return result.to_string();
    }

    parts.join("\n")
}

#[cfg(test)]
#[path = "mcp_tools_test.rs"]
mod tests;
