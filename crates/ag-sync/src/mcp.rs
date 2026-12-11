//! The MCP server: the tools, the prompt, and the instructions an agent's
//! client receives. The MCP endpoint has authenticated the caller and found the
//! project before a request reaches it; see `crate::http::mcp_endpoint`.

mod prompt;
mod render;
mod server;
mod tool;

pub(crate) use server::{McpCaller, SyncMcp};

#[cfg(test)]
#[path = "mcp/evaluation_test.rs"]
mod evaluation;
