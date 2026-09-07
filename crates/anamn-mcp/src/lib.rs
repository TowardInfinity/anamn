//! anamn-mcp: stdio MCP server wrapping the local store.
//!
//! JSON-RPC 2.0, newline-delimited, no network. Exposes exactly four tools —
//! `remember`, `get`, `search`, `context` — over the same [`Store`] the CLI
//! uses. Served by `anamn mcp` (see the CLI crate).
//!
//! Domain failures (not-found, abstain, storage) come back as tool results
//! with `isError: true`; malformed requests get JSON-RPC errors instead.

use std::io::{BufRead, Write};

use anamn_core::recommend::{self, CtxError};
use anamn_core::store::{Error, NewMemory, Store, WriteResult};

/// MCP protocol version we speak.
pub const PROTOCOL_VERSION: &str = "2024-11-05";
/// Server name reported in `initialize`.
pub const SERVER_NAME: &str = "anamn-mcp";

/// Serve JSON-RPC requests from `input`, writing responses to `output`.
/// Returns on EOF or on an unrecoverable output error.
pub fn serve(store: &mut Store, input: impl BufRead, mut output: impl Write) -> Result<(), Error> {
    for line in input.lines() {
        let line = line.map_err(Error::from)?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = handle_message(store, &line) {
            output
                .write_all(response.as_bytes())
                .map_err(Error::from)?;
            output.write_all(b"\n").map_err(Error::from)?;
            output.flush().map_err(Error::from)?;
        }
    }
    Ok(())
}

/// Tool descriptors served by `tools/list` (and asserted in unit tests).
pub fn tool_descriptors() -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "name": "remember",
            "description": "Store a new memory. Reusing an existing id records a conflict, never overwrites.",
            "inputSchema": {
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": {"type": "string"},
                    "facet": {"type": "array", "items": {"type": "string"}},
                    "tag": {"type": "array", "items": {"type": "string"}},
                    "id": {"type": "string"}
                }
            }
        }),
        serde_json::json!({
            "name": "get",
            "description": "Fetch the current version of a memory by id.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {"id": {"type": "string"}}
            }
        }),
        serde_json::json!({
            "name": "search",
            "description": "Full-text search over current memories.",
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {"query": {"type": "string"}}
            }
        }),
        serde_json::json!({
            "name": "context",
            "description": "Pack relevant memories for a question (offline BM25 + recency + facet boosts). Abstains on weak signal.",
            "inputSchema": {
                "type": "object",
                "required": ["question"],
                "properties": {
                    "question": {"type": "string"},
                    "budget": {"type": "integer", "default": 4000}
                }
            }
        }),
    ]
}

/// Handle one raw JSON-RPC line. `None` means "notification, no reply".
fn handle_message(store: &mut Store, line: &str) -> Option<String> {
    let msg: serde_json::Value = match serde_json::from_str(line) {
        Ok(m) => m,
        Err(_) => return Some(rpc_error(None, -32700, "parse error")),
    };
    let id = msg.get("id").cloned().unwrap_or(serde_json::Value::Null);
    let has_id = msg.get("id").is_some();
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(serde_json::Value::Null);

    let result: Result<serde_json::Value, (i64, String)> = if method == "tools/call" {
        // Domain failures are tool results ({content, isError: true}),
        // not JSON-RPC errors.
        return match call_tool(store, &params) {
            Ok(result) => has_id.then(|| rpc_result(&id, &result)),
            Err(ToolError::Protocol(message)) => {
                has_id.then(|| rpc_error(Some(&id), -32602, &message))
            }
            Err(ToolError::Domain(message)) => {
                has_id.then(|| rpc_result(&id, &tool_err_text(&message)))
            }
        };
    } else {
        match method {
            "initialize" => Ok(serde_json::json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION")}
            })),
            "ping" => Ok(serde_json::json!({})),
            "tools/list" => Ok(serde_json::json!({"tools": tool_descriptors()})),
            _ if method.starts_with("notifications/") || !has_id => return None,
            _ => Err((-32601, "method not found".to_string())),
        }
    };

    match result {
        Ok(value) => has_id.then(|| rpc_result(&id, &value)),
        Err((code, message)) => has_id.then(|| rpc_error(Some(&id), code, &message)),
    }
}

/// Tool call failure classes: malformed requests vs domain failures.
enum ToolError {
    Protocol(String),
    Domain(String),
}

/// Dispatch `tools/call`. `Ok` is the `result` payload; `Err(Protocol)` is a
/// JSON-RPC error; `Err(Domain)` becomes `{content, isError: true}`.
fn call_tool(store: &mut Store, params: &serde_json::Value) -> Result<serde_json::Value, ToolError> {
    let name = params
        .get("name")
        .and_then(|n| n.as_str())
        .ok_or_else(|| ToolError::Protocol("missing tool name".to_string()))?;
    let args = params.get("arguments").cloned().unwrap_or(serde_json::json!({}));
    let str_arg = |key: &str| args.get(key).and_then(|v| v.as_str()).map(str::to_string);
    let str_list = |key: &str| -> Vec<String> {
        args.get(key)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };

    match name {
        "remember" => {
            let text = str_arg("text").ok_or_else(|| ToolError::Protocol("remember needs text".to_string()))?;
            match store
                .remember(NewMemory {
                    id: str_arg("id"),
                    body: text,
                    facets: str_list("facet"),
                    tags: str_list("tag"),
                    ..Default::default()
                })
                .map_err(|e| ToolError::Domain(e.to_string()))?
            {
                WriteResult::Created(mem) => Ok(tool_ok(&mem)),
                WriteResult::Conflict(c) => {
                    Ok(tool_ok(&serde_json::json!({"status": "conflict", "conflict": c})))
                }
            }
        }
        "get" => {
            let id = str_arg("id").ok_or_else(|| ToolError::Protocol("get needs id".to_string()))?;
            store
                .get(&id)
                .map(|m| tool_ok(&m))
                .map_err(|e| ToolError::Domain(e.to_string()))
        }
        "search" => {
            let query = str_arg("query")
                .ok_or_else(|| ToolError::Protocol("search needs query".to_string()))?;
            store
                .search(&query)
                .map(|h| tool_ok(&h))
                .map_err(|e| ToolError::Domain(e.to_string()))
        }
        "context" => {
            let question = str_arg("question")
                .ok_or_else(|| ToolError::Protocol("context needs question".to_string()))?;
            let budget = args
                .get("budget")
                .and_then(|b| b.as_u64())
                .unwrap_or(4000) as usize;
            if budget == 0 {
                return Err(ToolError::Protocol("budget must be > 0".to_string()));
            }
            recommend::context(store, &question, budget)
                .map(|p| tool_ok(&p))
                .map_err(|e| match e {
                    CtxError::Abstain(reason) => ToolError::Domain(format!("abstain: {reason}")),
                    CtxError::Store(e) => ToolError::Domain(e.to_string()),
                })
        }
        _ => Err(ToolError::Protocol(format!("unknown tool: {name}"))),
    }
}

fn tool_ok<T: serde::Serialize>(data: &T) -> serde_json::Value {
    serde_json::json!({"content": [{"type": "text", "text": serde_json::to_string(data).unwrap()}]})
}

fn tool_err_text(message: &str) -> serde_json::Value {
    serde_json::json!({"content": [{"type": "text", "text": message}], "isError": true})
}

fn rpc_result(id: &serde_json::Value, result: &serde_json::Value) -> String {
    serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

fn rpc_error(id: Option<&serde_json::Value>, code: i64, message: &str) -> String {
    let id = id.cloned().unwrap_or(serde_json::Value::Null);
    serde_json::json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        .to_string()
}
