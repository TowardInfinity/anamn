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
    /// Optional scoped token for per-call authentication and privilege checks.
    pub token: Option<String>,
}

fn validate_token(opts: &Options) -> Result<Option<anamn_core::store::AuthToken>, (i64, String)> {
    let Some(ref tok) = opts.token else {
        return Ok(None);
    };
    if tok.is_empty() {
        return Err((-32603, "refusing empty token".to_string()));
    }
    let path = anamn_core::store::Store::default_path()
        .map_err(|e| (-32603, format!("store path: {e}")))?;
    let (mut store, _) = anamn_core::store::Store::open_with_resolved_key(&path)
        .map_err(|e| (-32603, format!("store open: {e}")))?;
    let auth = store
        .token_validate(tok)
        .map_err(|e| (-32603, format!("unauthorized: {e}")))?;
    Ok(Some(auth))
}

/// Whether `remember` is hidden and refused: `--read-only`, or a token whose
/// scope cannot write.
fn writes_refused(opts: &Options, auth: Option<&anamn_core::store::AuthToken>) -> bool {
    opts.read_only || auth.is_some_and(|a| !a.scope.can_write())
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
        // `initialize` never fails on the token: one that does not validate
        // gets the read-only text, and every later call reports why.
        "initialize" => Ok(initialize_result(
            &msg,
            validate_token(opts).map_or(true, |auth| writes_refused(opts, auth.as_ref())),
        )),
        "ping" => validate_token(opts).map(|_| json!({})),
        "tools/list" => validate_token(opts)
            .map(|auth| json!({ "tools": tool_defs(writes_refused(opts, auth.as_ref())) })),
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

/// What the client puts in the model's prompt. opencode 2 sends it with
/// every session and pi shows only line 1, so line 1 stands alone and the
/// whole stays short. pi and omp already inject `<anamn-context>` each turn,
/// so `context` is for a prompt without one. This is guidance, not recall.
const INSTRUCTIONS: &str = "anamn is your long-term memory across sessions and agents: \
     recall what is known before you plan, and keep what will matter later.
- If the conversation holds no <anamn-context> block, call `context` with the task; \
     if it does, that block is the recall already.
- To look something up, `search`, then `get` or `history`.
- Call `remember` only for a durable fact (a preference, a convention, a quirk, \
     a lesson learned), never for this turn's progress.";

/// [`INSTRUCTIONS`] for a server that refuses `remember`.
const READ_ONLY_INSTRUCTIONS: &str = "anamn is your long-term memory across sessions and agents \
     (read-only here): recall what is known before you plan.
- If the conversation holds no <anamn-context> block, call `context` with the task; \
     if it does, that block is the recall already.
- To look something up, `search`, then `get` or `history`.";

fn initialize_result(msg: &Value, read_only: bool) -> Value {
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
        "instructions": if read_only { READ_ONLY_INSTRUCTIONS } else { INSTRUCTIONS },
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

    // If a token was configured, validate it per-call.
    let auth = match validate_token(opts) {
        Ok(a) => a,
        Err((_code, msg)) => {
            return Ok(tool_result(&msg, true));
        }
    };
    let is_read_only = writes_refused(opts, auth.as_ref());

    // A tool this server refuses (read-only) is a tool result, so the model
    // reads the reason; a tool it does not know is a request error.
    if name == "remember" && is_read_only {
        return Ok(tool_result(
            "this server is read-only: remember is not exposed",
            true,
        ));
    }
    let argv = tool_argv(name, &args, is_read_only).map_err(|e| (-32602, e))?;
    let (text, is_error) = run_tool(&argv, opts.token.as_deref()).map_err(|e| (-32603, e))?;
    Ok(tool_result(&text, is_error))
}

fn tool_result(text: &str, is_error: bool) -> Value {
    json!({
        "content": [ { "type": "text", "text": text } ],
        "isError": is_error,
    })
}

/// The child process for one tool call. The caller's credential is handed
/// over in the environment, never in argv: argv is world-readable in the
/// process table (`ps -Ao command=`), which would defeat the point of a
/// token store (#273 finding 3). `ANAMN_TOKEN` *is* the documented form, so
/// the child reads it exactly as a user-exported one.
///
/// The environment is set from this server's own resolved credential, and
/// cleared when it has none, so the child can never pick up an ambient
/// `ANAMN_TOKEN` this server did not validate.
fn tool_child(argv: &[String], token: Option<&str>) -> Result<Command, String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot resolve the anamn binary: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.env_remove("ANAMN_TOKEN");
    if let Some(t) = token {
        cmd.env("ANAMN_TOKEN", t);
    }
    cmd.arg("--json");
    cmd.args(argv);
    Ok(cmd)
}

/// Run the mapped command as a child and return its stdout envelope plus
/// whether it should count as an error result.
fn run_tool(argv: &[String], token: Option<&str>) -> Result<(String, bool), String> {
    let out = tool_child(argv, token)?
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
            // `since`/`until` take a duration back from now or a unix
            // timestamp, exactly as on the CLI; `limit`/`offset` page the
            // filtered set.
            for (key, name) in [
                ("since", "--since"),
                ("until", "--until"),
                ("sort", "--sort"),
            ] {
                // A unix timestamp may arrive as a JSON number; never drop
                // it and run unfiltered.
                let value = match obj.get(key) {
                    Some(Value::Number(n)) => Some(n.to_string()),
                    _ => text(key),
                };
                if let Some(t) = value {
                    flag(&mut v, name, &t);
                }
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
            // Without it the pack follows the recorded lifecycle tier
            // (packet 4, #280): bodies for a working or episodic memory
            // while the budget allows, the 160-character summary for a
            // consolidated one. A caller that needs every stored body asks
            // for it here, as `--detail` does on the CLI (#270).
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
            "description": "Rank live memories for a query and return the versioned JSON envelope. To list what was saved recently, pass query \"*\" with `since` (e.g. \"1d\") and/or sort \"recent\".",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search text. \"*\" or empty (with since/until/sort) lists live memories instead of ranking." },
                    "limit": { "type": "integer", "minimum": 1, "description": "Maximum hits." },
                    "since": { "type": "string", "description": "Only memories last written within this long (\"30m\", \"2h\", \"1d\", \"7d\", \"2w\") or at/after this unix timestamp." },
                    "until": { "type": "string", "description": "Only memories last written at or before this time (same forms as since)." },
                    "sort": { "type": "string", "enum": ["relevance", "recent"], "description": "relevance (default) or recent (newest first)." },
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
            "description": "Build a budgeted context pack for a question. How much of each body is packed follows its recorded lifecycle tier (working/episodic bodies, long-term summaries) unless `detail` is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": { "type": "string" },
                    "budget": { "type": "integer", "minimum": 1, "description": "Body-character budget (default 4000)." },
                    "entity": { "type": "string", "description": "Focus on one entity." },
                    "detail": { "type": "boolean", "description": "Pack each stored body in full instead of the tier's detail (body or 160-character summary)." }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(name: &str) -> Vec<String> {
        vec![name.to_string(), "--".to_string(), "query".to_string()]
    }

    /// Issue #273 finding 3: the re-exec'd CLI must never receive the
    /// credential in argv, where every local account can read it from the
    /// process table. This asserts the built `Command` exactly, rather than
    /// racing a `ps` sample against a short-lived child.
    #[test]
    fn tool_child_never_puts_the_token_in_argv() {
        let secret = "tok_0123456789abcdefghijklmnopqrstuvwxyz012345";
        let cmd = tool_child(&argv("search"), Some(secret)).expect("child");
        for arg in cmd.get_args() {
            let arg = arg.to_string_lossy().into_owned();
            assert!(
                !arg.contains(secret),
                "the credential must not be an argument: {arg:?}"
            );
            assert!(
                !arg.starts_with("--token"),
                "no --token argv at all: {arg:?}"
            );
        }
        let env: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(
            env,
            vec![("ANAMN_TOKEN".to_string(), Some(secret.to_string()))],
            "the credential rides in the environment"
        );
    }

    /// With no credential of its own the child gets no ambient one either:
    /// it can only be authorized by what this server validated.
    #[test]
    fn tool_child_clears_an_ambient_token_when_it_has_none() {
        let cmd = tool_child(&argv("search"), None).expect("child");
        let env: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(env, vec![("ANAMN_TOKEN".to_string(), None)], "{env:?}");
        assert!(
            cmd.get_args()
                .all(|a| !a.to_string_lossy().contains("token"))
        );
    }
}
