//! anamn-mcp protocol tests: tool schemas and a full stdio session over a
//! temp store. No network, no env key needed (explicit test keys).
//!
//! Run: `cargo test -p anamn-mcp`

use anamn_core::store::Store;
use anamn_mcp::{SERVER_NAME, serve, tool_descriptors};
use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_db(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-mcp-{}-{}-{}.db", std::process::id(), n, tag))
}

fn cleanup(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

fn session(store: &mut Store, lines: &[&str]) -> Vec<serde_json::Value> {
    let input = lines.join("\n") + "\n";
    let mut output = Vec::new();
    serve(store, Cursor::new(input.into_bytes()), &mut output).expect("serve");
    String::from_utf8(output)
        .expect("utf8")
        .lines()
        .map(|l| serde_json::from_str(l).expect("response line"))
        .collect()
}

fn by_id(responses: &[serde_json::Value]) -> HashMap<i64, serde_json::Value> {
    responses
        .iter()
        .map(|r| (r["id"].as_i64().expect("numeric id"), r.clone()))
        .collect()
}

#[test]
fn tool_schemas_cover_four_tools() {
    let tools = tool_descriptors();
    let names: Vec<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(names, vec!["remember", "get", "search", "context"]);
    for t in &tools {
        assert_eq!(t["inputSchema"]["type"], "object");
    }
}

#[test]
fn stdio_session_initialize_list_call() {
    let path = tmp_db("session");
    let mut store = Store::open(&path, "mcp-test-key").expect("open");

    let out = session(
        &mut store,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"remember","arguments":{"text":"mcp session kelp harbor"}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"search","arguments":{"query":"kelp"}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get","arguments":{"id":"no-such-id"}}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"bogus/method","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"nope","arguments":{}}}"#,
        ],
    );
    // Notification (no id) yields no response: 8 lines in, 7 responses out.
    assert_eq!(out.len(), 7);
    let map = by_id(&out);

    assert_eq!(map[&1]["result"]["serverInfo"]["name"], SERVER_NAME);

    let tools = map[&2]["result"]["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 4);

    let text = map[&3]["result"]["content"][0]["text"].as_str().expect("text");
    let created: serde_json::Value = serde_json::from_str(text).expect("memory json");
    assert_eq!(created["body"], "mcp session kelp harbor");

    let text = map[&4]["result"]["content"][0]["text"].as_str().expect("text");
    let hits: serde_json::Value = serde_json::from_str(text).expect("hits json");
    assert_eq!(hits.as_array().unwrap().len(), 1);

    // Domain failure: tool result with isError, not a JSON-RPC error.
    assert_eq!(map[&5]["result"]["isError"], true);
    assert!(map[&5].get("error").is_none());

    // Unknown method: JSON-RPC method-not-found.
    assert_eq!(map[&6]["error"]["code"], -32601);

    // Unknown tool: invalid params.
    assert_eq!(map[&7]["error"]["code"], -32602);

    drop(store);
    cleanup(&path);
}

#[test]
fn malformed_line_is_a_parse_error() {
    let path = tmp_db("parse");
    let mut store = Store::open(&path, "mcp-test-key-2").expect("open");
    let out = session(&mut store, &["{not json"]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["error"]["code"], -32700);
    drop(store);
    cleanup(&path);
}
