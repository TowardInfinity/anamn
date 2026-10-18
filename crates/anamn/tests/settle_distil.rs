//! J3b (#353): `hook settle` distils the turns captured since the last settle
//! into at most a few facts with the configured `[extract]` LLM, as pending
//! proposals only — a contradiction of a live memory becomes a `supersede`
//! proposal, never an overwrite. `maintain --apply` applies them; `review
//! --drop` discards one. The LLM is a loopback stub that records requests.

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};

const KEY: &str = "test-key-wp1a";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db(tag: &str) -> common::TempPath {
    common::file(&format!("anamn-settle-distil-{tag}"))
}

/// Run with `stdin` piped in; every caller env that could point anamn at a
/// real store, key or LLM is scrubbed.
fn run(db: &Path, args: &[&str], stdin: &str) -> (i32, String, String) {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", KEY)
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_HARNESS", "pi")
        .env("ANAMN_SESSION", "s-settle");
    for k in [
        "ANAMN_KEY",
        "ANAMN_EXTRACT_PROVIDER",
        "ANAMN_EXTRACT_MODEL",
        "ANAMN_EXTRACT_BASE_URL",
        "ANAMN_EXTRACT_PROTOCOL",
        "ANAMN_EXTRACT_ALLOW_HOSTS",
        "OPENCODE_API_KEY",
        "OPENROUTER_API_KEY",
    ] {
        cmd.env_remove(k);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn anamn");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn data(db: &Path, args: &[&str]) -> Value {
    let (code, out, err) = run(db, args, "");
    assert_eq!(code, 0, "{args:?}: {err}{out}");
    serde_json::from_str::<Value>(&out).expect("JSON")["data"].clone()
}

fn config(db: &Path, body: &str) {
    let dir = db.with_extension("cfg").join("anamn");
    std::fs::create_dir_all(&dir).expect("config dir");
    std::fs::write(dir.join("config.toml"), body).expect("config");
}

fn llm_config(base_url: &str) -> String {
    format!("[extract]\nprovider = \"ollama\"\nmodel = \"stub\"\nbase_url = \"{base_url}\"\n")
}

/// Read one request through its `Content-Length` body.
fn read_request(s: &mut std::net::TcpStream) -> String {
    let mut req = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = s.read(&mut buf) {
        if n == 0 {
            break;
        }
        req.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&req);
        if let Some(h) = text.find("\r\n\r\n") {
            let len = text[..h]
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if req.len() >= h + 4 + len {
                return text[h + 4..].to_string();
            }
        }
    }
    String::new()
}

/// A chat-completions stub that answers every request with `content` and
/// keeps each request body.
fn stub(content: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            let body = read_request(&mut s);
            log.lock().expect("log").push(body);
            let reply = json!({"choices": [{"message": {"content": content}}]}).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    (format!("http://{addr}/v1"), seen)
}

/// A short explicit turn: stored verbatim at capture, never sent to the
/// model there, so settle is the first to distil it.
fn capture(db: &Path, user: &str) -> String {
    let (code, out, err) = run(
        db,
        &["hook", "capture", "--json"],
        &json!({"user": user}).to_string(),
    );
    assert_eq!(code, 0, "{err}{out}");
    let d = serde_json::from_str::<Value>(&out).expect("JSON")["data"].clone();
    assert_eq!(d["stored"], true, "{d}");
    d["id"].as_str().expect("id").to_string()
}

fn settle(db: &Path) -> Value {
    data(db, &["hook", "settle", "--json", "--every", "0"])
}

fn rows(db: &Path) -> Value {
    let (code, out, err) = run(db, &["export", "--plaintext", "--confirm"], "");
    assert_eq!(code, 0, "export: {err}{out}");
    serde_json::from_str(&out).expect("export is a JSON array")
}

/// The pending settle proposals `maintain` lists.
fn pending(db: &Path) -> Vec<Value> {
    data(db, &["maintain", "--json"])["proposals"]
        .as_array()
        .expect("proposals")
        .iter()
        .filter(|p| p["kind"] == "distil" || p["kind"] == "supersede")
        .cloned()
        .collect()
}

#[test]
fn settle_proposes_a_fact_and_writes_no_memory() {
    let db = tmp_db("propose");
    let (url, seen) = stub("ADD c1: Deploys go out on Tuesdays.");
    config(&db, &llm_config(&url));
    data(&db, &["init", "--json"]);
    let cap = capture(&db, "always deploy on tuesdays, never on fridays");
    let before = rows(&db);

    let report = settle(&db);
    assert_eq!(report["distil"]["ran"], true, "{report}");
    assert_eq!(report["distil"]["captures"], 1, "{report}");
    assert_eq!(report["distil"]["proposed"], 1, "{report}");
    assert!(
        !report.to_string().contains("Tuesdays"),
        "the report doctor keeps carries no memory text: {report}"
    );
    let sent = seen.lock().expect("log").join("\n");
    assert!(sent.contains("deploy on tuesdays"), "{sent}");
    assert_eq!(rows(&db), before, "settle wrote no memory");

    let props = pending(&db);
    assert_eq!(props.len(), 1, "{props:?}");
    assert_eq!(props[0]["kind"], "distil");
    assert_eq!(props[0]["body"], "Deploys go out on Tuesdays.");
    assert_eq!(props[0]["ids"], json!([cap]));
    assert!(props[0]["pending"].as_str().is_some(), "{:?}", props[0]);
}

#[test]
fn apply_writes_the_fact_links_its_source_and_retires_it() {
    let db = tmp_db("apply");
    let (url, _) = stub("ADD c1: Deploys go out on Tuesdays.");
    config(&db, &llm_config(&url));
    data(&db, &["init", "--json"]);
    let cap = capture(&db, "always deploy on tuesdays, never on fridays");
    settle(&db);

    let report = data(&db, &["maintain", "--apply", "--json"]);
    let distilled = report["distilled"].as_array().expect("distilled");
    assert_eq!(distilled.len(), 1, "{report}");
    let fact_id = distilled[0]["id"].as_str().expect("fact id");
    let fact = data(&db, &["get", "--linked", "--json", fact_id]);
    assert_eq!(fact["memory"]["body"], "Deploys go out on Tuesdays.");
    assert!(
        fact["memory"]["provenance"]
            .as_str()
            .is_some_and(|p| p.contains("extract:ollama:stub")),
        "{fact}"
    );
    assert_eq!(
        fact["linked"],
        json!([{"id": cap, "relation": "derives", "direction": "out"}]),
        "{fact}"
    );
    // The source is retired, so recall never serves it beside the fact.
    let live: Vec<String> = rows(&db)["memories"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|m| m["id"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(live, vec![fact_id.to_string()], "{live:?}");
    let ctx = data(
        &db,
        &["context", "--json", "--budget", "2000", "deploy tuesdays"],
    );
    assert!(!ctx.to_string().contains("never on fridays"), "{ctx}");
    assert!(pending(&db).is_empty(), "applied proposals are gone");
}

#[test]
fn a_contradiction_becomes_a_supersede_proposal_never_an_overwrite() {
    let db = tmp_db("supersede");
    let (url, seen) = stub("SUPERSEDE m1 c1: The staging host is green.");
    config(&db, &llm_config(&url));
    data(&db, &["init", "--json"]);
    let old = data(
        &db,
        &["remember", "--json", "--text", "the staging host is blue"],
    );
    let old_id = old["id"].as_str().expect("id").to_string();
    let cap = capture(&db, "always use the green staging host from now on");

    let report = settle(&db);
    assert_eq!(report["distil"]["supersede"], 1, "{report}");
    let sent = seen.lock().expect("log").join("\n");
    assert!(sent.contains("the staging host is blue"), "{sent}");
    let kept = data(&db, &["get", "--json", &old_id]);
    assert_eq!(
        kept["body"], "the staging host is blue",
        "never overwritten"
    );
    assert_eq!(kept["version"], 1);

    let props = pending(&db);
    assert_eq!(props.len(), 1, "{props:?}");
    assert_eq!(props[0]["kind"], "supersede");
    assert_eq!(props[0]["ids"], json!([old_id, cap]));

    let report = data(&db, &["maintain", "--apply", "--json"]);
    assert_eq!(report["superseded"], json!([old_id]), "{report}");
    let now = data(&db, &["get", "--json", &old_id]);
    assert_eq!(now["body"], "The staging host is green.");
    assert_eq!(now["version"], 2);
}

#[test]
fn a_supersede_of_a_memory_edited_since_is_skipped_as_stale() {
    let db = tmp_db("stale");
    let (url, _) = stub("SUPERSEDE m1 c1: The staging host is green.");
    config(&db, &llm_config(&url));
    data(&db, &["init", "--json"]);
    let old = data(
        &db,
        &["remember", "--json", "--text", "the staging host is blue"],
    );
    let old_id = old["id"].as_str().expect("id").to_string();
    capture(&db, "always use the green staging host from now on");
    settle(&db);
    data(
        &db,
        &[
            "supersede",
            "--json",
            &old_id,
            "--text",
            "the staging host is red",
        ],
    );

    let report = data(&db, &["maintain", "--apply", "--json"]);
    assert_eq!(report["superseded"], json!([]), "{report}");
    assert_eq!(
        report["stale"].as_array().map(Vec::len),
        Some(1),
        "{report}"
    );
    assert_eq!(
        data(&db, &["get", "--json", &old_id])["body"],
        "the staging host is red"
    );
    assert!(pending(&db).is_empty(), "a stale proposal is discarded");
}

#[test]
fn review_drop_discards_a_proposal() {
    let db = tmp_db("drop");
    let (url, _) = stub("ADD c1: Deploys go out on Tuesdays.");
    config(&db, &llm_config(&url));
    data(&db, &["init", "--json"]);
    let cap = capture(&db, "always deploy on tuesdays, never on fridays");
    settle(&db);
    let id = pending(&db)[0]["pending"]
        .as_str()
        .expect("pending id")
        .to_string();

    let report = data(&db, &["review", "--json", "--drop", &id]);
    assert_eq!(report["dropped"], true, "{report}");
    assert!(pending(&db).is_empty());
    assert_eq!(data(&db, &["get", "--json", &cap])["tombstone"], false);
}

#[test]
fn only_captures_since_the_last_settle_are_sent() {
    let db = tmp_db("since");
    let (url, seen) = stub("NONE");
    config(&db, &llm_config(&url));
    data(&db, &["init", "--json"]);
    capture(&db, "always deploy on tuesdays, never on fridays");
    assert_eq!(settle(&db)["distil"]["proposed"], 0);
    assert_eq!(seen.lock().expect("log").len(), 1);

    let again = settle(&db);
    assert_eq!(
        again["distil"],
        json!({"ran": false, "reason": "no new captures"})
    );
    assert_eq!(seen.lock().expect("log").len(), 1, "nothing re-sent");
}

#[test]
fn invalid_labels_and_unusable_lines_propose_nothing() {
    let db = tmp_db("labels");
    let (url, _) =
        stub("ADD c9: Not a capture.\nSUPERSEDE m7 c1: No such memory.\nADD: No source.\n```");
    config(&db, &llm_config(&url));
    data(&db, &["init", "--json"]);
    capture(&db, "always deploy on tuesdays, never on fridays");
    let report = settle(&db);
    assert_eq!(report["distil"]["proposed"], 0, "{report}");
    assert_eq!(report["distil"]["supersede"], 0, "{report}");
    assert!(pending(&db).is_empty());
}

#[test]
fn a_fact_the_store_already_holds_is_not_proposed() {
    let db = tmp_db("dup");
    let (url, _) = stub("ADD c1: deploys go out on tuesdays every week");
    config(&db, &llm_config(&url));
    data(&db, &["init", "--json"]);
    data(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "deploys go out on tuesdays every week",
        ],
    );
    capture(&db, "always deploy on tuesdays, never on fridays");
    let report = settle(&db);
    assert_eq!(report["distil"]["proposed"], 0, "{report}");
    assert_eq!(report["distil"]["known"], 1, "{report}");
}

#[test]
fn an_unreachable_llm_proposes_nothing_and_settle_still_succeeds() {
    let db = tmp_db("down");
    // Bind then drop: nothing listens on the port.
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    config(&db, &llm_config(&format!("http://127.0.0.1:{port}/v1")));
    data(&db, &["init", "--json"]);
    capture(&db, "always deploy on tuesdays, never on fridays");
    let report = settle(&db);
    assert_eq!(report["settled"], true, "{report}");
    assert_eq!(
        report["distil"],
        json!({"ran": false, "reason": "llm unreachable"}),
        "{report}"
    );
    assert!(pending(&db).is_empty());
}

#[test]
fn without_a_named_llm_settle_sends_nothing() {
    let db = tmp_db("none");
    data(&db, &["init", "--json"]);
    capture(&db, "always deploy on tuesdays, never on fridays");
    let report = settle(&db);
    assert_eq!(
        report["distil"],
        json!({"ran": false, "reason": "no llm configured"}),
        "{report}"
    );
}

#[test]
fn a_decorated_reply_still_parses() {
    let db = tmp_db("decorated");
    let (url, _) = stub("Here are the facts:\n\n- **add** c1,c2: Deploys go out on Tuesdays.");
    config(&db, &llm_config(&url));
    data(&db, &["init", "--json"]);
    let a = capture(&db, "always deploy on tuesdays, never on fridays");
    let b = capture(&db, "remember that tuesday is the deploy day");
    assert_eq!(settle(&db)["distil"]["proposed"], 1);
    assert_eq!(pending(&db)[0]["ids"], json!([a, b]));
}

#[test]
fn a_reply_in_no_shape_leaves_the_turns_for_the_next_settle() {
    let db = tmp_db("unusable");
    let (url, seen) = stub("I cannot help with that.");
    config(&db, &llm_config(&url));
    data(&db, &["init", "--json"]);
    capture(&db, "always deploy on tuesdays, never on fridays");
    assert_eq!(settle(&db)["distil"]["reason"], "reply unusable");
    assert_eq!(settle(&db)["distil"]["captures"], 1, "re-sent");
    assert_eq!(seen.lock().expect("log").len(), 2);
}

/// #383: two captures settle into two proposals, one per turn.
fn two_proposals(tag: &str) -> (common::TempPath, Vec<Value>) {
    let db = tmp_db(tag);
    let (url, _) = stub("ADD c1: Deploys go out on Tuesdays.\nADD c2: The staging host is green.");
    config(&db, &llm_config(&url));
    data(&db, &["init", "--json"]);
    capture(&db, "always deploy on tuesdays, never on fridays");
    capture(&db, "always use the green staging host from now on");
    assert_eq!(settle(&db)["distil"]["proposed"], 2);
    let props = pending(&db);
    assert_eq!(props.len(), 2, "{props:?}");
    (db, props)
}

#[test]
fn accept_applies_one_proposal_and_leaves_the_rest_pending() {
    let (db, props) = two_proposals("accept-one");
    let id = props[0]["pending"].as_str().expect("pending id");
    let receipt = data(&db, &["maintain", "--json", "--accept", id]);
    assert_eq!(receipt["proposal"], id, "{receipt}");
    assert_eq!(receipt["kind"], "distil", "{receipt}");
    assert_eq!(receipt["result"], "distilled", "{receipt}");
    assert_eq!(receipt["retired"], props[0]["ids"], "{receipt}");
    let fact = receipt["memory"].as_str().expect("memory id");
    assert_eq!(
        data(&db, &["get", "--json", fact])["body"],
        props[0]["body"],
        "{receipt}"
    );
    let left = pending(&db);
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0]["pending"], props[1]["pending"]);
    let src = props[1]["ids"][0].as_str().expect("source");
    assert_eq!(data(&db, &["get", "--json", src])["tombstone"], false);

    let (code, out, _) = run(&db, &["maintain", "--json", "--accept", id], "");
    assert_ne!(code, 0, "an accepted proposal is gone: {out}");
    let env: Value = serde_json::from_str(&out).expect("JSON");
    assert_eq!(env["error"]["code"], "not-found", "{env}");
}

#[test]
fn reject_discards_one_proposal_and_changes_no_memory() {
    let (db, props) = two_proposals("reject-one");
    let before = rows(&db);
    let id = props[0]["pending"].as_str().expect("pending id");
    let receipt = data(&db, &["maintain", "--json", "--reject", id]);
    assert_eq!(receipt["proposal"], id, "{receipt}");
    assert_eq!(receipt["kind"], "distil", "{receipt}");
    assert_eq!(receipt["result"], "rejected", "{receipt}");
    assert_eq!(receipt["memories_changed"], 0, "{receipt}");
    assert_eq!(rows(&db), before, "reject wrote no memory");
    let left = pending(&db);
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0]["pending"], props[1]["pending"]);
}

#[test]
fn accept_and_reject_take_only_proposal_ids() {
    let (db, _) = two_proposals("accept-shape");
    for flag in ["--accept", "--reject"] {
        let (code, out, _) = run(&db, &["maintain", "--json", flag, "sp_nope"], "");
        assert_ne!(code, 0, "{out}");
        let env: Value = serde_json::from_str(&out).expect("JSON");
        assert_eq!(env["error"]["code"], "not-found", "{flag}: {env}");
    }
    let (code, _, err) = run(&db, &["maintain", "--accept", "sp_x", "--apply"], "");
    assert_ne!(code, 0, "--accept and --apply conflict: {err}");
    assert_eq!(pending(&db).len(), 2, "nothing applied");
}

#[test]
fn accept_supersedes_and_a_stale_accept_writes_nothing() {
    let db = tmp_db("accept-supersede");
    let (url, _) = stub("SUPERSEDE m1 c1: The staging host is green.");
    config(&db, &llm_config(&url));
    data(&db, &["init", "--json"]);
    let old = data(
        &db,
        &["remember", "--json", "--text", "the staging host is blue"],
    );
    let old_id = old["id"].as_str().expect("id").to_string();
    let cap = capture(&db, "always use the green staging host from now on");
    settle(&db);
    let id = pending(&db)[0]["pending"].as_str().expect("id").to_string();
    let receipt = data(&db, &["maintain", "--json", "--accept", &id]);
    assert_eq!(receipt["kind"], "supersede", "{receipt}");
    assert_eq!(receipt["result"], "superseded", "{receipt}");
    assert_eq!(receipt["memory"], old_id.as_str(), "{receipt}");
    assert_eq!(receipt["retired"], json!([cap]), "{receipt}");
    assert_eq!(
        data(&db, &["get", "--json", &old_id])["body"],
        "The staging host is green."
    );

    // Settle again, then edit the target: the accept is stale and writes nothing.
    capture(&db, "always use the green staging host from now on, really");
    settle(&db);
    let Some(p) = pending(&db).into_iter().next() else {
        return;
    };
    data(
        &db,
        &[
            "supersede",
            "--json",
            &old_id,
            "--text",
            "the staging host is red",
        ],
    );
    let before = rows(&db);
    let id = p["pending"].as_str().expect("id");
    let receipt = data(&db, &["maintain", "--json", "--accept", id]);
    assert_eq!(receipt["result"], "stale", "{receipt}");
    assert_eq!(receipt["memory"], Value::Null, "{receipt}");
    assert_eq!(receipt["retired"], json!([]), "{receipt}");
    assert_eq!(rows(&db), before, "a stale accept wrote nothing");
    assert!(pending(&db).is_empty(), "and is discarded");
}
