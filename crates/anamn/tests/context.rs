//! WP2 CLI context tests: relevance packing, budget, abstention exit codes.
//!
//! NOTE: `context_flow` mutates process env, so it is the only test here
//! that touches `ANAMN_DB` / `ANAMN_TEST_KEY`.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-ctx-{}-{}.db", std::process::id(), n))
}

fn run(db: &std::path::Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", "wp2-cli-key")
        .env_remove("ANAMN_KEY")
        // A leaked harness must not reach the pack: `prefer-harness`
        // reorders rows and adds a note (#260).
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
        .output()
        .expect("run anamn");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

#[test]
fn context_flow_prefers_budget_abstains() {
    let db = tmp_db();

    for body in [
        "halcyon drumlin cartography atlas",
        "bramblewick lantern ledger juxtapose",
    ] {
        let (code, _) = run(&db, &["remember", "--text", body, "--facet", "idea"]);
        assert_eq!(code, 0);
    }

    // Relevant pack prefers the matching body.
    let (code, out) = run(
        &db,
        &["context", "--json", "where is the bramblewick ledger"],
    );
    assert_eq!(code, 0, "context must exit 0, got: {out}");
    let env: serde_json::Value = serde_json::from_str(&out).expect("envelope");
    assert_eq!(env["ok"], true);
    assert_eq!(env["schema"], 1);
    let items = env["data"]["items"].as_array().expect("items");
    assert!(!items.is_empty());
    assert_eq!(items[0]["body"], "bramblewick lantern ledger juxtapose");

    // Budget respected: used_chars within budget, bodies within used_chars.
    let (code, out) = run(&db, &["context", "--json", "--budget", "50", "bramblewick"]);
    assert_eq!(code, 0, "budget context must exit 0, got: {out}");
    let env: serde_json::Value = serde_json::from_str(&out).expect("envelope");
    let used = env["data"]["used_chars"].as_u64().expect("used_chars");
    assert!(used <= 50, "used {used} over budget 50");
    let total: usize = env["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["body"].as_str().unwrap().chars().count())
        .sum();
    assert!(total as u64 <= used);

    // Empty store abstains: exit 3, code abstained (not a failure).
    let empty_db = tmp_db();
    let (code, out) = run(&empty_db, &["context", "--json", "anything at all"]);
    assert_eq!(code, 3, "abstain must exit 3, got: {out}");
    let env: serde_json::Value = serde_json::from_str(&out).expect("envelope");
    assert_eq!(env["ok"], false);
    assert_eq!(env["error"]["code"], "abstained");

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_file(&empty_db);
}

#[test]
fn context_human_abstain_exits_3_with_the_code_once() {
    // P0b (#83): without --json the human line carries the code exactly
    // once (the bare reason is not re-prefixed) and the process exits 3
    // — abstention is "no memory", not breakage.
    let db = tmp_db();
    let out = Command::new(bin())
        .args(["context", "anything at all"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp2-cli-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("run anamn");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(3), "stderr: {err}");
    assert!(out.stdout.is_empty(), "human abstain writes no stdout");
    assert!(
        err.contains("anamn: error [abstained]:"),
        "human line names the code: {err}"
    );
    assert!(
        !err.contains("[abstained]: abstained"),
        "the code must not be printed twice: {err}"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn context_help_works() {
    let out = Command::new(bin())
        .args(["context", "--help"])
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.contains("--budget"));
}

// --- #260: `context --semantic` honours `--facet` / `--tag` ---
//
// On the arm's own path the filters narrow the candidate set *before* the
// bodies are embedded, so a row they exclude is never a scored candidate
// and never paid for. The BM25 fallback keeps the lexical path's behaviour,
// neighbour expansion included, so these fixtures assert only what they
// exercise. The stub below records how many inputs each embeddings call
// carried, which is what makes the pre-embed ordering — and the absence of
// a call — observable.

fn envelope(out: &str) -> serde_json::Value {
    serde_json::from_str(out).expect("envelope")
}

/// `remember --text`, returning the new id.
fn remember(db: &std::path::Path, text: &str, extra: &[&str]) -> String {
    let mut args = vec!["remember", "--json", "--text", text];
    args.extend_from_slice(extra);
    let (code, out) = run(db, &args);
    assert_eq!(code, 0, "remember {text:?}: {out}");
    envelope(&out)["data"]["id"]
        .as_str()
        .expect("remember returns an id")
        .to_string()
}

/// The packed bodies, sorted: the tests assert membership, not order.
fn bodies(env: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = env["data"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|i| i["body"].as_str().expect("body").to_string())
        .collect();
    out.sort();
    out
}

/// The `notes` of every `explain` entry, flattened.
fn all_notes(env: &serde_json::Value) -> Vec<String> {
    env["explain"]
        .as_array()
        .expect("explain array")
        .iter()
        .flat_map(|e| {
            e["notes"]
                .as_array()
                .expect("notes array")
                .iter()
                .map(|n| n.as_str().expect("note").to_string())
        })
        .collect()
}

/// Read one request's body in full (`Content-Length`). Replying with an
/// unread body still in the socket risks a reset on the client side.
fn read_body(s: &mut TcpStream) -> Option<Vec<u8>> {
    let mut req = Vec::new();
    let mut buf = [0u8; 4096];
    let mut header_end = None;
    while let Ok(n) = s.read(&mut buf) {
        if n == 0 {
            break;
        }
        req.extend_from_slice(&buf[..n]);
        if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = Some(pos + 4);
            break;
        }
        if req.len() > 16384 {
            break;
        }
    }
    let header_end = header_end?;
    let content_len: usize = String::from_utf8_lossy(&req[..header_end])
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .find_map(|(k, v)| {
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().unwrap_or(0))
        })
        .unwrap_or(0);
    while req.len() < header_end + content_len {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => req.extend_from_slice(&buf[..n]),
        }
    }
    Some(req[header_end..].to_vec())
}

/// A loopback OpenAI-compatible `/embeddings` stub: one vector per input,
/// with the input count of every call recorded. No network beyond loopback.
fn embed_stub() -> (String, Arc<Mutex<Vec<usize>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let calls: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    thread::spawn(move || {
        for incoming in listener.incoming().take(8) {
            let Ok(mut s) = incoming else { continue };
            let Some(body) = read_body(&mut s) else {
                continue;
            };
            let inputs = serde_json::from_slice::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v["input"].as_array().map(|a| a.len()))
                .expect("an embeddings request carries input[]");
            seen.lock().expect("stub lock").push(inputs);
            let data: Vec<serde_json::Value> = (0..inputs)
                .map(|_| serde_json::json!({"embedding": [1.0, 0.0]}))
                .collect();
            let payload = serde_json::json!({"data": data}).to_string();
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = s.flush();
            let _ = s.shutdown(std::net::Shutdown::Write);
        }
    });
    (format!("http://{addr}"), calls)
}

#[test]
fn context_semantic_filters_before_embedding() {
    let db = tmp_db();
    let alpha = remember(
        &db,
        "bramblewick ledger alpha",
        // `project` is `remember`'s default facet, so the facet test needs
        // one only this row carries.
        &["--facet", "ledgerkeep", "--tag", "keepme"],
    );
    let beta = remember(&db, "bramblewick ledger beta", &[]);
    let (url, calls) = embed_stub();

    // Unfiltered, both bodies are candidates and both are packed: pinning
    // the arm's behaviour when no filter is asked for.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            &url,
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 0, "unfiltered semantic pack: {out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["semantic"], "ran");
    assert_eq!(env["data"]["semantic_candidates"], 2);
    assert_eq!(
        bodies(&env),
        vec!["bramblewick ledger alpha", "bramblewick ledger beta"]
    );
    assert_eq!(
        calls.lock().expect("calls").as_slice(),
        &[3],
        "question + 2 candidates"
    );

    // `--tag`: the untagged body is not a candidate at all, so it cannot
    // be scored, packed or reported — and one body fewer is embedded.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--explain",
            "--semantic",
            &url,
            "--tag",
            "keepme",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 0, "tag-filtered semantic pack: {out}");
    let env = envelope(&out);
    assert_eq!(bodies(&env), vec!["bramblewick ledger alpha"]);
    assert_eq!(env["data"]["semantic_candidates"], 1);
    assert_eq!(
        calls.lock().expect("calls").as_slice(),
        &[3, 2],
        "the filtered set is what gets embedded: question + 1 candidate"
    );
    let notes = all_notes(&env);
    assert!(notes.contains(&"tag-filter".to_string()), "{env}");
    assert!(
        !notes.contains(&"facet-filter".to_string()),
        "only the filter that was asked for is reported: {env}"
    );
    assert!(
        !env["explain"]
            .as_array()
            .expect("explain")
            .iter()
            .any(|e| e["id"] == beta.as_str()),
        "a filtered-out row is unreachable, not merely unlabelled: {env}"
    );

    // `--facet`, the same way.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--explain",
            "--semantic",
            &url,
            "--facet",
            "ledgerkeep",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 0, "facet-filtered semantic pack: {out}");
    let env = envelope(&out);
    assert_eq!(bodies(&env), vec!["bramblewick ledger alpha"]);
    assert_eq!(env["data"]["semantic_candidates"], 1);
    assert_eq!(calls.lock().expect("calls").as_slice(), &[3, 2, 2]);
    let notes = all_notes(&env);
    assert!(notes.contains(&"facet-filter".to_string()), "{env}");
    assert!(!notes.contains(&"tag-filter".to_string()), "{env}");
    assert!(
        !env["explain"]
            .as_array()
            .expect("explain")
            .iter()
            .any(|e| e["id"] == beta.as_str()),
        "{env}"
    );
    assert!(
        env["explain"]
            .as_array()
            .expect("explain")
            .iter()
            .any(|e| e["id"] == alpha.as_str()),
        "the eligible row is the one that was scored: {env}"
    );

    // A filter nothing carries abstains, and pays for no embedding at all.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            &url,
            "--tag",
            "nosuchtag",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 3, "no eligible row abstains: {out}");
    assert_eq!(envelope(&out)["error"]["code"], "abstained");
    assert_eq!(
        calls.lock().expect("calls").len(),
        3,
        "an empty candidate set embeds nothing"
    );

    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db.display()));
    }
}

#[test]
fn context_semantic_fallback_still_applies_the_filters() {
    // The endpoint is closed, so the arm falls back to BM25. The fallback
    // keeps the lexical path's behaviour: the filter picks the candidates,
    // while its one-hop neighbour expansion is not filtered (nothing here
    // is linked, so this fixture proves only the former).
    let db = tmp_db();
    let alpha = remember(
        &db,
        "bramblewick ledger alpha",
        &["--facet", "project", "--tag", "keepme"],
    );
    let beta = remember(&db, "bramblewick ledger beta", &[]);
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--explain",
            "--semantic",
            "http://127.0.0.1:1",
            "--tag",
            "keepme",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 0, "fallback pack: {out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["semantic"], "fallback");
    assert_eq!(bodies(&env), vec!["bramblewick ledger alpha"]);
    assert!(all_notes(&env).contains(&"tag-filter".to_string()), "{env}");
    assert!(
        !env["explain"]
            .as_array()
            .expect("explain")
            .iter()
            .any(|e| e["id"] == beta.as_str()),
        "the untagged row stays out on the fallback path: {env}"
    );
    assert!(
        env["explain"]
            .as_array()
            .expect("explain")
            .iter()
            .any(|e| e["id"] == alpha.as_str()),
        "the tagged row is what the fallback packed: {env}"
    );

    let _ = std::fs::remove_file(&db);
}

#[test]
fn context_semantic_embeds_nothing_when_the_filter_empties_the_candidates() {
    // The query's only lexical match is a row the filter excludes, so the
    // candidate set is empty even though the filtered live set is not: no
    // candidate means no embedding round trip, not a lone question POST.
    let db = tmp_db();
    let untagged = remember(&db, "bramblewick ledger untagged", &[]);
    remember(&db, "quillfeather cipher row", &["--tag", "keepme"]);
    let (url, calls) = embed_stub();

    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            &url,
            "--tag",
            "keepme",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 3, "the filter leaves no candidate: {out}");
    let env = envelope(&out);
    assert_eq!(env["error"]["code"], "abstained");
    let seen = calls.lock().expect("calls").clone();
    assert_eq!(
        seen.len(),
        0,
        "no candidate may be embedded, the stub saw {seen:?}"
    );
    assert!(
        !out.contains(&untagged),
        "the excluded row is not reported either: {out}"
    );

    let _ = std::fs::remove_file(&db);
}
