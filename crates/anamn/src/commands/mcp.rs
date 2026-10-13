//! `anamn mcp`: a local Model Context Protocol server over stdio.
//!
//! One JSON-RPC message per line on stdin, one response per line on stdout,
//! and nothing else on stdout: diagnostics go to stderr. Every tool is a thin
//! call into the existing `--json` envelope, because this module spawns the
//! same binary with the mapped argv and returns that envelope text. There is
//! no second code path to keep in step, and the child inherits the same
//! store, key, and permissions as the CLI.
//!
//! Stdio only: no listener, no network, no daemon.

use std::io::{BufRead, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use anamn_core::store::Error;

use crate::Failure;

/// Revision served when the client asks for one this server does not know.
const DEFAULT_PROTOCOL: &str = "2025-06-18";
/// Revisions this server speaks. The client's own revision is echoed when it
/// appears here, as MCP requires.
const SUPPORTED_PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// Options for one server run.
pub struct Options {
    /// Expose read tools only: `remember` is refused and absent from
    /// `tools/list`.
    pub read_only: bool,
}

/// Serve MCP until stdin closes.
pub fn run(opts: Options) -> Result<(), Failure> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| Failure::new(Error::Io(e)))?;
        if line.trim().is_empty() {
            continue;
        }
        let Some(response) = handle_line(&line, &opts) else {
            continue; // a notification: never answered
        };
        let text = serde_json::to_string(&response)
            .map_err(|e| Failure::new(Error::Invalid(format!("mcp: encode: {e}"))))?;
        writeln!(stdout, "{text}").map_err(|e| Failure::new(Error::Io(e)))?;
        stdout.flush().map_err(|e| Failure::new(Error::Io(e)))?;
    }
    Ok(())
}

/// One request line to at most one response. `None` means "notification".
fn handle_line(line: &str, opts: &Options) -> Option<Value> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(error_response(
                Value::Null,
                -32700,
                &format!("parse error: {e}"),
            ));
        }
    };
    // A batch or a bare scalar is valid JSON but not a request; JSON-RPC
    // wants -32600, and staying silent would hang the client.
    if !msg.is_object() {
        return Some(error_response(
            Value::Null,
            -32600,
            "invalid request: expected a JSON object",
        ));
    }
    let has_id = msg.get("id").is_some();
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    if method.is_empty() {
        return if has_id {
            Some(error_response(id, -32600, "missing method"))
        } else {
            None
        };
    }
    if !has_id {
        // `notifications/initialized` and friends need no answer.
        return None;
    }
    let result = match method {
        "initialize" => Ok(initialize_result(&msg)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_defs(opts.read_only) })),
        "tools/call" => call_tool(&msg, opts),
        other => Err((-32601, format!("method not found: {other}"))),
    };
    Some(match result {
        Ok(value) => json!({ "jsonrpc": "2.0", "id": id, "result": value }),
        Err((code, message)) => error_response(id, code, &message),
    })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn initialize_result(msg: &Value) -> Value {
    let asked = msg
        .pointer("/params/protocolVersion")
        .and_then(Value::as_str);
    let version = match asked {
        Some(v) if SUPPORTED_PROTOCOLS.contains(&v) => v,
        _ => DEFAULT_PROTOCOL,
    };
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "anamn", "version": env!("CARGO_PKG_VERSION") },
    })
}

/// `tools/call`: build argv, run it, and hand the envelope back as text.
/// A tool that runs and reports `ok: false` is a successful call with
/// `isError`, not a JSON-RPC error; only a bad request or a failure to start
/// the child is a protocol error.
fn call_tool(msg: &Value, opts: &Options) -> Result<Value, (i64, String)> {
    let name = msg
        .pointer("/params/name")
        .and_then(Value::as_str)
        .unwrap_or("");
    if name.is_empty() {
        return Err((-32602, "tools/call needs params.name".to_string()));
    }
    let args = msg
        .pointer("/params/arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    // A tool this server refuses (read-only) is a tool result, so the model
    // reads the reason; a tool it does not know is a request error.
    if name == "remember" && opts.read_only {
        return Ok(tool_result(
            "this server is read-only: remember is not exposed",
            true,
        ));
    }
    let argv = tool_argv(name, &args, opts.read_only).map_err(|e| (-32602, e))?;
    let (text, is_error) = run_tool(&argv).map_err(|e| (-32603, e))?;
    Ok(tool_result(&text, is_error))
}

fn tool_result(text: &str, is_error: bool) -> Value {
    json!({
        "content": [ { "type": "text", "text": text } ],
        "isError": is_error,
    })
}

/// Run the mapped command as a child and return its stdout envelope plus
/// whether it should count as an error result.
fn run_tool(argv: &[String]) -> Result<(String, bool), String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot resolve the anamn binary: {e}"))?;
    let out = Command::new(exe)
        .arg("--json")
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("cannot run anamn {}: {e}", argv.join(" ")))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        return Ok((
            format!(
                "anamn {} produced no JSON envelope (exit {})",
                argv.join(" "),
                out.status
            ),
            true,
        ));
    }
    let ok = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v.get("ok").and_then(Value::as_bool))
        .unwrap_or(false);
    Ok((text, !ok || !out.status.success()))
}

/// Map one tool call to an argv for the CLI. Every branch is a thin argument
/// mapper; behavior stays in the command it calls.
fn tool_argv(name: &str, args: &Value, read_only: bool) -> Result<Vec<String>, String> {
    let obj = args
        .as_object()
        .ok_or_else(|| "arguments must be a JSON object".to_string())?;
    let text = |k: &str| obj.get(k).and_then(Value::as_str).map(str::to_string);
    let required = |k: &str| text(k).ok_or_else(|| format!("missing required argument: {k}"));
    let number = |k: &str| obj.get(k).and_then(Value::as_i64);
    let list = |k: &str| -> Vec<String> {
        obj.get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    // Values ride as `--flag=value` and positionals after `--`, so a tool
    // argument that looks like a flag stays data.
    let flag = |v: &mut Vec<String>, name: &str, value: &str| {
        v.push(format!("{name}={value}"));
    };
    let mut v: Vec<String> = Vec::new();
    match name {
        "search" => {
            v.push("search".to_string());
            if let Some(n) = number("limit") {
                flag(&mut v, "--limit", &n.to_string());
            }
            for f in list("facet") {
                flag(&mut v, "--facet", &f);
            }
            for t in list("tag") {
                flag(&mut v, "--tag", &t);
            }
            v.push("--".to_string());
            v.push(required("query")?);
        }
        "get" => {
            v.push("get".to_string());
            if obj.get("linked").and_then(Value::as_bool).unwrap_or(false) {
                v.push("--linked".to_string());
            }
            v.push("--".to_string());
            v.push(required("id")?);
        }
        "history" => {
            v.push("history".to_string());
            v.push("--".to_string());
            v.push(required("id")?);
        }
        "context" => {
            v.push("context".to_string());
            if let Some(b) = number("budget") {
                flag(&mut v, "--budget", &b.to_string());
            }
            if let Some(e) = text("entity") {
                flag(&mut v, "--entity", &e);
            }
            // Without it the pack carries each body's 160-character
            // summary; a caller that needs the stored body asks for it
            // here, as `--detail` does on the CLI (#270).
            if obj.get("detail").and_then(Value::as_bool).unwrap_or(false) {
                v.push("--detail".to_string());
            }
            v.push("--".to_string());
            v.push(required("question")?);
        }
        "remember" => {
            if read_only {
                return Err("this server is read-only: remember is not exposed".to_string());
            }
            v.push("remember".to_string());
            flag(&mut v, "--text", &required("text")?);
            for f in list("facet") {
                flag(&mut v, "--facet", &f);
            }
            for t in list("tag") {
                flag(&mut v, "--tag", &t);
            }
            if obj.get("dedup").and_then(Value::as_bool).unwrap_or(false) {
                v.push("--dedup".to_string());
            }
        }
        other => return Err(format!("unknown tool: {other}")),
    }
    Ok(v)
}

/// The advertised tools. Read-only drops the one writer.
fn tool_defs(read_only: bool) -> Vec<Value> {
    let string_array = json!({ "type": "array", "items": { "type": "string" } });
    let mut tools = vec![
        json!({
            "name": "search",
            "description": "Rank live memories for a query and return the versioned JSON envelope.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search text." },
                    "limit": { "type": "integer", "minimum": 1, "description": "Maximum hits." },
                    "facet": string_array,
                    "tag": string_array
                },
                "required": ["query"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "get",
            "description": "Fetch one memory by id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "linked": { "type": "boolean", "description": "Include linked memories." }
                },
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "history",
            "description": "List the versions of one memory id.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "context",
            "description": "Build a budgeted context pack for a question. Bodies are packed as deterministic summaries unless `detail` is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": { "type": "string" },
                    "budget": { "type": "integer", "minimum": 1, "description": "Body-character budget (default 4000)." },
                    "entity": { "type": "string", "description": "Focus on one entity." },
                    "detail": { "type": "boolean", "description": "Pack each stored body in full instead of its 160-character summary." }
                },
                "required": ["question"],
                "additionalProperties": false
            }
        }),
    ];
    if !read_only {
        tools.push(json!({
            "name": "remember",
            "description": "Store a durable memory. Writes to the local store.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "facet": string_array,
                    "tag": string_array,
                    "dedup": { "type": "boolean", "description": "Skip a near-duplicate of a live memory." }
                },
                "required": ["text"],
                "additionalProperties": false
            }
        }));
    }
    tools
}
