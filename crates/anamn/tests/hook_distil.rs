//! J3 (#343): `hook capture` condenses a correction or a long explicit turn
//! to one fact with the configured `[extract]` LLM, and stores the turn
//! verbatim whenever it cannot — no LLM named, the call failed, or the reply
//! is not one usable line. A short explicit turn is the user's own words and
//! never reaches the model. The LLM is a loopback stub that counts requests.

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use serde_json::{Value, json};

const KEY: &str = "test-key-wp1a";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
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
        .env("ANAMN_SESSION", "s-distil");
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

fn config(db: &Path, body: &str) {
    let dir = db.with_extension("cfg").join("anamn");
    std::fs::create_dir_all(&dir).expect("config dir");
    std::fs::write(dir.join("config.toml"), body).expect("config");
}

fn llm_config(base_url: &str) -> String {
    format!("[extract]\nprovider = \"ollama\"\nmodel = \"stub\"\nbase_url = \"{base_url}\"\n")
}

/// Read one request through its `Content-Length` body.
fn read_request(s: &mut std::net::TcpStream) {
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
                break;
            }
        }
    }
}

/// A chat-completions stub that answers every request with `content` and
/// counts them.
fn stub(content: &'static str) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            read_request(&mut s);
            counter.fetch_add(1, Ordering::SeqCst);
            let body = json!({"choices": [{"message": {"content": content}}]}).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    (format!("http://{addr}/v1"), hits)
}

fn capture(db: &Path, payload: Value) -> Value {
    let (code, out, err) = run(db, &["hook", "capture", "--json"], &payload.to_string());
    assert_eq!(code, 0, "{err}{out}");
    serde_json::from_str::<Value>(&out).expect("JSON")["data"].clone()
}

fn get(db: &Path, id: &str) -> Value {
    let (code, out, err) = run(db, &["get", "--json", id], "");
    assert_eq!(code, 0, "{err}{out}");
    serde_json::from_str::<Value>(&out).expect("JSON")["data"].clone()
}

fn correction() -> Value {
    json!({
        "user": "No, the key lives in db.key on a1, not in the shell",
        "assistant": "Right — a1 reads ~/.config/anamn/db.key through the wrapper.",
    })
}

#[test]
fn a_correction_is_condensed_to_one_fact() {
    let db = common::file("anamn-distil-fact");
    let (url, hits) = stub("On a1 the anamn key is read from ~/.config/anamn/db.key.");
    config(&db, &llm_config(&url));
    let r = capture(&db, correction());
    assert_eq!(r["stored"], json!(true), "{r}");
    assert_eq!(r["distilled"], json!(true), "{r}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let m = get(&db, r["id"].as_str().expect("id"));
    assert_eq!(
        m["body"],
        json!("On a1 the anamn key is read from ~/.config/anamn/db.key.")
    );
    let prov = m["provenance"].as_str().expect("provenance");
    for token in ["capture:correction", "extract:ollama:stub", "harness:pi"] {
        assert!(
            prov.split_whitespace().any(|t| t == token),
            "{token} in {prov}"
        );
    }
    assert!(
        m["tags"]
            .as_array()
            .expect("tags")
            .contains(&json!("distilled")),
        "{m}"
    );

    // Said again, it reinforces the fact it became instead of adding a row.
    let again = capture(&db, correction());
    assert_eq!(again["stored"], json!(false), "{again}");
    assert_eq!(again["reinforced"], r["id"], "{again}");
}

#[test]
fn a_short_explicit_turn_never_reaches_the_model() {
    let db = common::file("anamn-distil-explicit");
    let (url, hits) = stub("should not be used");
    config(&db, &llm_config(&url));
    let r = capture(
        &db,
        json!({"user": "From now on, always run the gate before a PR"}),
    );
    assert_eq!(r["stored"], json!(true), "{r}");
    assert_eq!(r["distilled"], Value::Null, "{r}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let m = get(&db, r["id"].as_str().expect("id"));
    assert_eq!(
        m["body"],
        json!("From now on, always run the gate before a PR")
    );
}

#[test]
fn without_a_named_llm_nothing_is_sent_and_the_turn_is_verbatim() {
    let db = common::file("anamn-distil-none");
    // No `[extract]` at all: a hook never falls back to the default
    // (remote) provider.
    let r = capture(&db, correction());
    assert_eq!(r["stored"], json!(true), "{r}");
    assert_eq!(r["distilled"], json!("no llm configured"), "{r}");
    let body = get(&db, r["id"].as_str().expect("id"))["body"]
        .as_str()
        .expect("body")
        .to_string();
    assert!(body.contains("db.key on a1") && body.contains("through the wrapper"));
}

#[test]
fn a_model_alone_or_empty_names_do_not_name_an_llm() {
    let db = common::file("anamn-distil-empty");
    // `resolve_extract` skips empty strings and falls back to the default
    // remote preset; the hook must treat them as no LLM at all.
    config(
        &db,
        "[extract]\nprovider = \"\"\nbase_url = \"\"\nmodel = \"stub\"\n",
    );
    let r = capture(&db, correction());
    assert_eq!(r["stored"], json!(true), "{r}");
    assert_eq!(r["distilled"], json!("no llm configured"), "{r}");
}

#[test]
fn an_unreachable_llm_stores_the_turn_verbatim_and_silently() {
    let db = common::file("anamn-distil-down");
    // Bound but never accepted: the request hangs until the hook's own
    // timeout, and the port stays ours so no parallel stub can take it.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    config(&db, &llm_config(&format!("http://127.0.0.1:{port}/v1")));
    let start = std::time::Instant::now();
    let (code, out, err) = run(&db, &["hook", "capture"], &correction().to_string());
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
    assert!(
        start.elapsed() < std::time::Duration::from_secs(8),
        "distil is bounded: {:?}",
        start.elapsed()
    );
    let r = capture(
        &db,
        json!({"user": "No, the gate runs serially, not in parallel"}),
    );
    assert_eq!(r["distilled"], json!("llm unreachable"), "{r}");
    assert_eq!(r["stored"], json!(true), "{r}");
    drop(listener);
}

#[test]
fn a_secret_in_the_reply_is_scrubbed_from_the_fact() {
    let db = common::file("anamn-distil-scrub");
    let (url, _) = stub("CI uses the token ghp_abcdefghijklmnopqrstuvwxyz0123456789.");
    config(&db, &llm_config(&url));
    let r = capture(&db, correction());
    assert_eq!(r["distilled"], json!(true), "{r}");
    let body = get(&db, r["id"].as_str().expect("id"))["body"]
        .as_str()
        .expect("body")
        .to_string();
    assert!(!body.contains("ghp_abcdef"), "{body}");
    assert!(body.contains("[redacted:github]"), "{body}");
}

#[test]
fn an_unusable_reply_or_the_switch_keeps_the_turn_verbatim() {
    for (reply, extra, reason) in [
        ("NONE", "", "llm reply rejected"),
        ("first line\nsecond line", "", "llm reply rejected"),
        ("```\nfenced\n```", "", "llm reply rejected"),
        ("A fine fact.", "[hooks]\ndistil = false\n", "distil off"),
    ] {
        let db = common::file("anamn-distil-reject");
        let (url, _) = stub(reply);
        config(&db, &format!("{extra}{}", llm_config(&url)));
        let r = capture(&db, correction());
        assert_eq!(r["stored"], json!(true), "{reply}: {r}");
        assert_eq!(r["distilled"], json!(reason), "{reply}: {r}");
        let body = get(&db, r["id"].as_str().expect("id"))["body"]
            .as_str()
            .expect("body")
            .to_string();
        assert!(body.contains("db.key on a1"), "{reply}: {body}");
    }
}
