//! `anamn mcp`: the stdio Model Context Protocol server. Framing, tool
//! list, dispatch, and the read-only switch.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp(tag: &str) -> common::TempPath {
    let p = common::dir(&format!("anamn-mcp-{tag}"));
    std::fs::create_dir_all(&p).expect("temp dir");
    p
}

/// The one place this file spawns the CLI, so no spawn site can forget the
/// isolation. `XDG_CONFIG_HOME` matters here more than elsewhere: the server
/// re-execs the CLI as a child with the inherited environment for its
/// `search`/`context` tools, so a host config would reach the tools through
/// the server even when the test's own invocation looks isolated.
fn env_cmd(db: &Path) -> Command {
    let mut cmd = Command::new(bin());
    cmd.env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "test-key-wp1a")
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env_remove("ANAMN_KEY");
    cmd
}

/// Create the store the server reads.
fn init(db: &Path) {
    let out = env_cmd(db)
        .args(["init", "--json"])
        .output()
        .expect("run init");
    assert!(
        out.status.success(),
        "init: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Send every request line, close stdin, and return the response lines.
fn serve(db: &Path, read_only: bool, requests: &[&str]) -> Vec<Value> {
    let mut cmd = env_cmd(db);
    cmd.arg("mcp");
    if read_only {
        cmd.arg("--read-only");
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn anamn mcp");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        for r in requests {
            writeln!(stdin, "{r}").expect("write request");
        }
    }
    let out = child.wait_with_output().expect("wait");
    assert!(
        out.status.success(),
        "server exit: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("bad response line {l}: {e}")))
        .collect()
}

fn tool_names(list: &Value) -> Vec<String> {
    list.pointer("/result/tools")
        .and_then(Value::as_array)
        .expect("tools array")
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
        .collect()
}

fn content_text(call: &Value) -> &str {
    call.pointer("/result/content/0/text")
        .and_then(Value::as_str)
        .expect("tool content text")
}

#[test]
fn initialize_and_tools_list() {
    let dir = tmp("init");
    let db = dir.join("m.db");
    init(&db);
    let out = serve(
        &db,
        false,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        ],
    );
    assert_eq!(out.len(), 2, "a notification must not be answered: {out:?}");
    assert_eq!(out[0]["id"], 1);
    assert_eq!(out[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(out[0]["result"]["serverInfo"]["name"], "anamn");
    assert!(out[0]["result"]["capabilities"]["tools"].is_object());
    assert_eq!(
        tool_names(&out[1]),
        vec!["search", "get", "history", "context", "remember"]
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The server tells the model how to use it: opencode 2 puts these
/// instructions in every prompt, pi shows only their first line, and neither
/// loads a memory file of ours any other way (#298). A harness that already
/// injects recall must not be sent to fetch it again, and a read-only server
/// must not offer a tool it refuses.
#[test]
fn initialize_serves_instructions_that_match_the_tools() {
    let dir = tmp("instructions");
    let db = dir.join("m.db");
    init(&db);
    for read_only in [false, true] {
        let out = serve(
            &db,
            read_only,
            &[
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            ],
        );
        let text = out[0]["result"]["instructions"]
            .as_str()
            .expect("instructions");
        let first = text.lines().next().unwrap_or_default();
        assert!(
            first.contains("anamn") && first.len() > 20,
            "line 1 stands alone: {first:?}"
        );
        assert!(text.contains("<anamn-context>"), "{text}");
        assert!(text.contains("`context`"), "{text}");
        assert_eq!(
            text.contains("`remember`"),
            !read_only,
            "read_only={read_only}: {text}"
        );
        assert!(text.len() < 700, "kept short: {} bytes", text.len());
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_unknown_revision_falls_back_to_the_default() {
    let dir = tmp("rev");
    let db = dir.join("m.db");
    init(&db);
    let out = serve(
        &db,
        false,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#,
        ],
    );
    assert_eq!(out[0]["result"]["protocolVersion"], "2025-06-18");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn read_only_hides_and_refuses_remember() {
    let dir = tmp("readonly");
    let db = dir.join("m.db");
    init(&db);
    let out = serve(
        &db,
        true,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"remember","arguments":{"text":"nope"}}}"#,
        ],
    );
    let names = tool_names(&out[0]);
    assert!(!names.contains(&"remember".to_string()), "{names:?}");
    assert_eq!(out[1]["result"]["isError"], true);
    assert!(content_text(&out[1]).contains("read-only"), "{:?}", out[1]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn search_returns_the_json_envelope() {
    let dir = tmp("search");
    let db = dir.join("m.db");
    init(&db);
    let remembered = env_cmd(&db)
        .args([
            "remember",
            "--text",
            "the deploy pipeline uses a signed mirror",
            "--facet",
            "project",
            "--json",
        ])
        .output()
        .expect("run remember");
    assert!(remembered.status.success());
    let out = serve(
        &db,
        false,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search","arguments":{"query":"deploy","limit":5}}}"#,
        ],
    );
    assert_eq!(out[0]["result"]["isError"], false);
    let env: Value = serde_json::from_str(content_text(&out[0])).expect("envelope");
    assert_eq!(env["ok"], true);
    assert_eq!(env["total"], 1);
    assert!(
        env["data"][0]["body"]
            .as_str()
            .unwrap_or("")
            .contains("signed mirror"),
        "{env}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn search_takes_since_until_and_sort() {
    let dir = tmp("since");
    let db = dir.join("m.db");
    init(&db);
    let remembered = env_cmd(&db)
        .args(["remember", "--text", "a fresh heron note", "--json"])
        .output()
        .expect("run remember");
    assert!(remembered.status.success());
    let out = serve(
        &db,
        false,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search","arguments":{"query":"*","since":"1d","sort":"recent"}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search","arguments":{"query":"heron","until":"1000"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search","arguments":{"query":"*","since":"later"}}}"#,
        ],
    );
    let env: Value = serde_json::from_str(content_text(&out[0])).expect("envelope");
    assert_eq!(env["total"], 1, "{env}");
    assert!(
        env["data"][0]["body"]
            .as_str()
            .unwrap_or("")
            .contains("heron")
    );
    let env: Value = serde_json::from_str(content_text(&out[1])).expect("envelope");
    assert_eq!(env["total"], 0, "{env}");
    assert_eq!(out[2]["result"]["isError"], true, "{:?}", out[2]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_argument_that_looks_like_a_flag_stays_data() {
    let dir = tmp("flags");
    let db = dir.join("m.db");
    init(&db);
    let out = serve(
        &db,
        false,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search","arguments":{"query":"--limit 5"}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get","arguments":{"id":"--linked"}}}"#,
        ],
    );
    // A usage error exits 2 with no envelope, so an ok envelope proves the
    // argument reached the command as data.
    for call in &out {
        let env: Value = serde_json::from_str(content_text(call)).expect("envelope");
        assert!(env["ok"].is_boolean(), "{env}");
    }
    assert_eq!(out[0]["result"]["isError"], false, "{:?}", out[0]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn bad_input_is_answered_and_the_loop_survives() {
    let dir = tmp("errors");
    let db = dir.join("m.db");
    init(&db);
    let out = serve(
        &db,
        false,
        &[
            "not json at all",
            r#"{"jsonrpc":"2.0","id":7,"method":"no/such/method"}"#,
            r#"{"jsonrpc":"2.0","id":8,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"search","arguments":{}}}"#,
        ],
    );
    assert_eq!(out.len(), 4, "{out:?}");
    assert_eq!(out[0]["error"]["code"], -32700);
    assert_eq!(out[1]["error"]["code"], -32601);
    assert_eq!(out[2]["result"], serde_json::json!({}));
    assert_eq!(out[3]["error"]["code"], -32602);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn remember_writes_and_history_and_context_read_it_back() {
    let dir = tmp("write");
    let db = dir.join("m.db");
    init(&db);
    let out = serve(
        &db,
        false,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"remember","arguments":{"text":"the rollout gate needs a signed sums file","facet":["project"]}}}"#,
        ],
    );
    assert_eq!(out[0]["result"]["isError"], false, "{:?}", out[0]);
    let env: Value = serde_json::from_str(content_text(&out[0])).expect("envelope");
    assert_eq!(env["ok"], true, "{env}");
    let id = env["data"]["id"].as_str().expect("stored id").to_string();

    let read = serve(
        &db,
        false,
        &[
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"history","arguments":{{"id":"{id}"}}}}}}"#
            ),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"context","arguments":{"question":"rollout gate","budget":2000}}}"#,
        ],
    );
    for call in &read {
        assert_eq!(call["result"]["isError"], false, "{call:?}");
        let env: Value = serde_json::from_str(content_text(call)).expect("envelope");
        assert_eq!(env["ok"], true, "{env}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_context_tool_advertises_detail_and_packs_by_lifecycle_tier() {
    let dir = tmp("ctx-detail");
    let db = dir.join("m.db");
    init(&db);
    // Over the 160-character summary cap, so a summary really displaces text
    // and the paths are distinguishable.
    let body = "the bramblewick lantern ledger sits under the cartographic atlas and every entry in it names a drumlin, a hollow, and the long survey line that crosses them both near the winter boundary, and the keeper walks it twice a season";
    assert!(body.chars().count() > 160, "fixture is over the cap");
    let out = serve(
        &db,
        false,
        &[
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"remember","arguments":{{"text":"{body}"}}}}}}"#
            ),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        ],
    );
    assert_eq!(out[0]["result"]["isError"], false, "{:?}", out[0]);
    // The schema says a caller may ask for the stored body.
    let context = out[1]["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|t| t["name"] == "context")
        .expect("context tool");
    assert_eq!(
        context["inputSchema"]["properties"]["detail"]["type"], "boolean",
        "the context schema advertises detail: {context}"
    );

    // A freshly written memory is `working`, so the default pack carries its
    // body (packet 4, #280) and the tool advertises that tier.
    let working = serve(
        &db,
        false,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"context","arguments":{"question":"bramblewick","budget":4000}}}"#,
        ],
    );
    let env: Value = serde_json::from_str(content_text(&working[0])).expect("envelope");
    let item = &env["data"]["items"][0];
    assert_eq!(item["body"], body, "working packs its body: {item}");
    assert_eq!(item["lifecycle"], "working", "{item}");

    // Consolidate it: the default pack now carries the summary, while
    // `detail: true` still returns every stored body.
    let id = env["data"]["items"][0]["id"]
        .as_str()
        .expect("id")
        .to_string();
    {
        let mut store = anamn_core::store::Store::open(&db, "test-key-wp1a")
            .expect("open the store the server uses");
        store
            .set_lifecycle(
                &id,
                anamn_core::store::Lifecycle::LongTerm,
                anamn_core::store::lifecycle::LifecycleRule::ReuseEvidence,
                anamn_core::store::now_secs(),
            )
            .expect("consolidate");
    }

    let summary = serve(
        &db,
        false,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"context","arguments":{"question":"bramblewick","budget":4000}}}"#,
        ],
    );
    let env: Value = serde_json::from_str(content_text(&summary[0])).expect("envelope");
    let item = &env["data"]["items"][0];
    let packed = item["body"].as_str().expect("body");
    assert_eq!(item["lifecycle"], "long-term", "{item}");
    assert!(packed.chars().count() <= 160, "summary pack: {packed:?}");
    assert!(packed.ends_with('…'));

    let full = serve(
        &db,
        false,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"context","arguments":{"question":"bramblewick","budget":4000,"detail":true}}}"#,
        ],
    );
    let env: Value = serde_json::from_str(content_text(&full[0])).expect("envelope");
    assert_eq!(
        env["data"]["items"][0]["body"], body,
        "detail: true packs the stored body"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_server_serves_without_a_prebuilt_store() {
    let dir = tmp("nostore");
    let db = dir.join("m.db"); // never initialized
    let out = serve(
        &db,
        false,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search","arguments":{"query":"anything"}}}"#,
        ],
    );
    // The handshake must not depend on the store existing; that is why the
    // server is dispatched before the CLI opens one.
    assert_eq!(out[0]["result"]["serverInfo"]["name"], "anamn");
    assert_eq!(out[1]["result"]["isError"], false, "{:?}", out[1]);
    let env: Value = serde_json::from_str(content_text(&out[1])).expect("envelope");
    assert_eq!(env["ok"], true);
    assert_eq!(env["total"], 0);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_missing_memory_is_a_tool_error_not_a_protocol_error() {
    let dir = tmp("missing");
    let db = dir.join("m.db");
    init(&db);
    let out = serve(
        &db,
        false,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get","arguments":{"id":"01ARZ3NDEKTSV4RRFFQ69G5FAV"}}}"#,
        ],
    );
    assert!(out[0].get("error").is_none(), "{:?}", out[0]);
    assert_eq!(out[0]["result"]["isError"], true);
    let env: Value = serde_json::from_str(content_text(&out[0])).expect("envelope");
    assert_eq!(env["ok"], false);
    assert_eq!(env["error"]["code"], "not-found");
    std::fs::remove_dir_all(&dir).ok();
}
