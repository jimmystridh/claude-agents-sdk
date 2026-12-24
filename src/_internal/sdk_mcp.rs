//! Answers the messages that the CLI sends to in-process MCP servers.

use serde_json::{json, Value};

use crate::types::McpServersConfig;

#[cfg(feature = "mcp")]
use {
    crate::mcp::{McpSdkServerConfig, ToolResult},
    crate::types::McpServerConfig,
    futures::FutureExt,
    std::{collections::HashMap, panic::AssertUnwindSafe, sync::Arc},
};

const METHOD_NOT_FOUND: i32 = -32601;
#[cfg(feature = "mcp")]
const INVALID_PARAMS: i32 = -32602;

/// A JSON-RPC error code and message.
type RpcError = (i32, String);

/// The in-process servers of a query. Without the `mcp` feature there are none.
#[derive(Clone)]
pub struct SdkMcpServers {
    #[cfg(feature = "mcp")]
    by_name: Arc<HashMap<String, McpSdkServerConfig>>,
}

impl SdkMcpServers {
    #[cfg(feature = "mcp")]
    pub fn new(config: &McpServersConfig) -> Self {
        let by_name = match config {
            McpServersConfig::Map(servers) => servers
                .iter()
                .filter_map(|(name, server)| match server {
                    McpServerConfig::Sdk(server) => Some((name.clone(), server.clone())),
                    _ => None,
                })
                .collect(),
            McpServersConfig::Path(_) => HashMap::new(),
        };
        Self {
            by_name: Arc::new(by_name),
        }
    }

    #[cfg(not(feature = "mcp"))]
    pub fn new(_: &McpServersConfig) -> Self {
        Self {}
    }

    pub fn is_empty(&self) -> bool {
        #[cfg(feature = "mcp")]
        return self.by_name.is_empty();
        #[cfg(not(feature = "mcp"))]
        true
    }

    /// Answer a JSON-RPC message. Notifications are acknowledged, as the control request
    /// that carries one still needs a response.
    pub async fn answer(&self, server_name: &str, message: &Value) -> Value {
        match self.respond(server_name, message).await {
            Ok(result) if message.get("id").is_none() => {
                json!({"jsonrpc": "2.0", "result": result})
            }
            Ok(result) => json!({"jsonrpc": "2.0", "id": message["id"], "result": result}),
            Err((code, reason)) => json!({
                "jsonrpc": "2.0",
                "id": message["id"],
                "error": {"code": code, "message": reason},
            }),
        }
    }

    async fn respond(&self, server_name: &str, _message: &Value) -> Result<Value, RpcError> {
        #[cfg(feature = "mcp")]
        if let Some(server) = self.by_name.get(server_name) {
            return respond_from(server, _message).await;
        }
        Err((
            METHOD_NOT_FOUND,
            format!("Server '{server_name}' not found"),
        ))
    }
}

#[cfg(feature = "mcp")]
async fn respond_from(server: &McpSdkServerConfig, message: &Value) -> Result<Value, RpcError> {
    if message.get("id").is_none() {
        return Ok(json!({}));
    }

    match message["method"].as_str().unwrap_or_default() {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": server.name, "version": server.version},
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": server.tools})),
        "tools/call" => {
            let params = &message["params"];
            let name = params["name"]
                .as_str()
                .ok_or_else(|| (INVALID_PARAMS, "Missing tool name".to_string()))?;
            let result = call_tool(server, name, &params["arguments"]).await;
            Ok(json!({
                "content": result.content,
                "isError": result.is_error.unwrap_or(false),
            }))
        }
        method => Err((METHOD_NOT_FOUND, format!("Method '{method}' not found"))),
    }
}

/// Run a tool. Every failure is a result, so that Claude can read it and try again.
#[cfg(feature = "mcp")]
async fn call_tool(server: &McpSdkServerConfig, name: &str, arguments: &Value) -> ToolResult {
    let Some(tool) = server.tools.iter().find(|tool| tool.name == name) else {
        return ToolResult::error(format!("Tool '{name}' not found"));
    };

    let arguments = match arguments {
        Value::Null => json!({}),
        given => given.clone(),
    };
    if let Err(problem) = tool.input_schema.check(&arguments) {
        return ToolResult::error(format!("Input validation error: {problem}"));
    }

    AssertUnwindSafe(async { (tool.handler)(arguments).await })
        .catch_unwind()
        .await
        .unwrap_or_else(|_| ToolResult::error(format!("Tool '{name}' panicked")))
}
