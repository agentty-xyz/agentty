//! Unit tests for [`crate::agent::native::mcp_tools`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ag_contracts::{McpBearerToken, McpJsonRpcClient, SessionMcpServer};
use ag_harness::tool::{ToolContext, ToolEffects};
use async_trait::async_trait;
use serde_json::{Value, json};

use super::load_mcp_tool_handlers;

struct ScriptedMcpClient {
    responses: Mutex<VecDeque<Result<Value, String>>>,
}

impl ScriptedMcpClient {
    fn new(responses: Vec<Result<Value, String>>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(VecDeque::from(responses)),
        })
    }
}

#[async_trait]
impl McpJsonRpcClient for ScriptedMcpClient {
    async fn send(&self, _request: Value) -> Result<Value, String> {
        self.responses
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_else(|| Err("unexpected request".to_string()))
    }
}

fn server_with(client: Option<Arc<dyn McpJsonRpcClient>>) -> SessionMcpServer {
    SessionMcpServer {
        bearer_token: McpBearerToken::new("secret".to_string()),
        client,
        name: "agentty-sync".to_string(),
        records_decisions: false,
        url: "http://127.0.0.1:4321/mcp".to_string(),
    }
}

fn context() -> ToolContext {
    ToolContext::new("call-1")
}

#[tokio::test]
async fn load_mcp_tool_handlers_filters_read_only_and_dispatches_tool_calls() {
    // Arrange
    let tools_list = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "result": {
            "tools": [
                { "missing_name": true },
                { "name": "invalid.name!", "description": "bad", "inputSchema": { "type": "object" } },
                {
                    "name": "get_task",
                    "description": "Read a task",
                    "inputSchema": { "type": "object", "properties": { "number": { "type": "integer" } } }
                },
                {
                    "name": "add_note",
                    "annotations": { "readOnlyHint": false },
                    "description": "Append a note",
                    "inputSchema": { "type": "object" }
                }
            ]
        }
    });
    let client = ScriptedMcpClient::new(vec![
        Ok(json!({ "jsonrpc": "2.0", "id": 1, "result": {} })),
        Ok(tools_list.clone()),
        Ok(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": null,
            "result": { "content": [{ "type": "text", "text": "task body" }] }
        })),
        Ok(
            json!({ "jsonrpc": "2.0", "id": 1, "result": { "content": [{ "type": "text", "text": "refused" }], "isError": true } }),
        ),
        Ok(json!({ "jsonrpc": "2.0", "id": 1, "error": { "message": "jsonrpc failure" } })),
        Ok(json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -32000 } })),
        Err("transport down".to_string()),
        Ok(json!({ "jsonrpc": "2.0", "id": 1, "result": {} })),
        Ok(tools_list),
    ]);
    let server = server_with(Some(client));

    // Act — AutoEdit keeps both valid tools; ReadOnly keeps only ReadOnly
    // tools.
    let handlers = load_mcp_tool_handlers(&server, false).await;

    // Assert
    assert_eq!(handlers.len(), 2);
    assert_eq!(
        handlers[0].definition().name(),
        "mcp__agentty-sync__get_task"
    );
    assert_eq!(handlers[0].effects(), ToolEffects::ReadOnly);
    assert_eq!(
        handlers[1].definition().name(),
        "mcp__agentty-sync__add_note"
    );
    assert_eq!(handlers[1].effects(), ToolEffects::Writes);

    let ok_output = handlers[0]
        .call(json!({ "number": 42 }), context())
        .await
        .expect("ok output");
    assert_eq!(ok_output.content(), "task body");

    let refused = handlers[1]
        .call(json!({}), context())
        .await
        .expect_err("isError refusal");
    assert!(refused.to_string().contains("refused"));

    let rpc_err = handlers[0]
        .call(json!({}), context())
        .await
        .expect_err("rpc error");
    assert!(rpc_err.to_string().contains("jsonrpc failure"));

    let raw_rpc_err = handlers[0]
        .call(json!({}), context())
        .await
        .expect_err("raw rpc error");
    assert!(raw_rpc_err.to_string().contains("-32000"));

    let transport_err = handlers[0]
        .call(json!({}), context())
        .await
        .expect_err("transport error");
    assert!(transport_err.to_string().contains("transport down"));

    let read_only_handlers = load_mcp_tool_handlers(&server, true).await;
    assert_eq!(read_only_handlers.len(), 1);
    assert_eq!(
        read_only_handlers[0].definition().name(),
        "mcp__agentty-sync__get_task"
    );
}

#[tokio::test]
async fn load_mcp_tool_handlers_degrades_gracefully_and_handles_non_text_results() {
    // Arrange & Act & Assert — missing client, init failure, list failure,
    // missing result.tools.
    assert!(
        load_mcp_tool_handlers(&server_with(None), false)
            .await
            .is_empty()
    );

    let init_fail = server_with(Some(ScriptedMcpClient::new(vec![Err(
        "init err".to_string()
    )])));
    assert!(load_mcp_tool_handlers(&init_fail, false).await.is_empty());

    let list_fail = server_with(Some(ScriptedMcpClient::new(vec![
        Ok(json!({})),
        Err("list err".to_string()),
    ])));
    assert!(load_mcp_tool_handlers(&list_fail, false).await.is_empty());

    let init_rpc_err = server_with(Some(ScriptedMcpClient::new(vec![Ok(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "error": { "message": "init refused" }
    }))])));
    assert!(
        load_mcp_tool_handlers(&init_rpc_err, false)
            .await
            .is_empty()
    );

    let list_rpc_err = server_with(Some(ScriptedMcpClient::new(vec![
        Ok(json!({ "jsonrpc": "2.0", "id": 1, "error": null, "result": {} })),
        Ok(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "error": { "message": "list refused" }
        })),
    ])));
    assert!(
        load_mcp_tool_handlers(&list_rpc_err, false)
            .await
            .is_empty()
    );

    let missing_tools = server_with(Some(ScriptedMcpClient::new(vec![
        Ok(json!({})),
        Ok(json!({ "result": {} })),
    ])));
    assert!(
        load_mcp_tool_handlers(&missing_tools, false)
            .await
            .is_empty()
    );

    // Structured/empty content falls back to JSON stringification cleanly.
    let client = ScriptedMcpClient::new(vec![
        Ok(json!({})),
        Ok(json!({ "result": { "tools": [{ "name": "ping" }] } })),
        Ok(json!({ "result": { "content": [{ "type": "image" }] } })),
        Ok(json!({ "result": { "plain": 123 } })),
    ]);
    let handlers = load_mcp_tool_handlers(&server_with(Some(client)), false).await;
    assert_eq!(handlers.len(), 1);
    assert!(handlers[0].call(json!({}), context()).await.is_ok());
    assert!(handlers[0].call(json!({}), context()).await.is_ok());
}
