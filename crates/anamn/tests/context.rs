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
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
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
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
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

// --- #270: a deterministic summary by default, the full body with --detail ---
//
// A few long bodies used to swallow the whole budget and crowd out the
// rest. By default each packed item now carries a deterministic summary of
// the stored body — no model call, same body same summary — and that
// summary is what counts against `--budget`. `--detail` packs the body
// itself, byte for byte what the pre-#270 CLI packed.

/// Over the 160-character summary cap, with a searchable marker the summary
/// keeps and trailing text the summary must leave unpacked.
const SUMMARY_LONG: &str = "the bramblewick lantern ledger sits under the cartographic atlas and every entry in it names a drumlin, a hollow, and the long survey line that crosses them both near the winter boundary, and the keeper walks it twice a season to check the entries against the ground itself";

fn envelope_of(out: &str) -> serde_json::Value {
    envelope(out)["data"].clone()
}

#[test]
fn context_packs_a_summary_by_default_and_the_body_with_detail() {
    let db = tmp_db();
    remember(&db, SUMMARY_LONG, &[]);

    let env = envelope_of(&run(&db, &["context", "--json", "bramblewick"]).1);
    let items = env["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "one matching row: {env}");
    let packed = items[0]["body"].as_str().expect("body");
    assert_ne!(
        packed, SUMMARY_LONG,
        "the default pack must not be the full body"
    );
    assert!(
        packed.chars().count() < SUMMARY_LONG.chars().count(),
        "the summary must be shorter than the body"
    );
    // The summary, not the body, is what the budget measured.
    let used = env["used_chars"].as_u64().expect("used_chars");
    assert_eq!(
        used,
        packed.chars().count() as u64,
        "the summary counts against the budget: {env}"
    );

    // Deterministic: the same body packs the same text on a second run.
    let env2 = envelope_of(&run(&db, &["context", "--json", "bramblewick"]).1);
    let packed2 = env2["items"][0]["body"].as_str().expect("body");
    assert_eq!(packed, packed2, "same body must yield the same summary");

    // `--detail` packs the body itself, byte for byte.
    let env = envelope_of(&run(&db, &["context", "--json", "--detail", "bramblewick"]).1);
    let items = env["items"].as_array().expect("items");
    assert_eq!(
        items[0]["body"], SUMMARY_LONG,
        "--detail packs the full body"
    );
}

#[test]
fn context_explain_records_what_the_summary_displaced() {
    let db = tmp_db();
    remember(&db, SUMMARY_LONG, &[]);

    // Summary path: the displacement is recorded, per packed hit, and it
    // is exactly the body characters the summary left out.
    let (code, out) = run(&db, &["context", "--json", "--explain", "bramblewick"]);
    assert_eq!(code, 0, "context --explain: {out}");
    let env: serde_json::Value = envelope(&out);
    let items = env["data"]["items"].as_array().expect("items");
    let packed = items[0]["body"].as_str().expect("body");
    let entry = &env["explain"][0];
    let displaced = entry["summary_displaced"]
        .as_u64()
        .unwrap_or_else(|| panic!("summary path records the displacement: {entry}"));
    assert_eq!(
        displaced as usize,
        SUMMARY_LONG.chars().count() - (packed.chars().count() - 1),
        "displacement is the omitted body scalars, the marker excluded: {entry}"
    );
    assert!(
        packed.chars().count() <= 160,
        "the summary never runs past the cap, marker included: {packed:?}"
    );
    assert!(
        packed.ends_with('…'),
        "a cut carries the marker: {packed:?}"
    );

    // `--detail` packs the body: nothing was displaced and no note exists.
    let (code, out) = run(
        &db,
        &["context", "--json", "--explain", "--detail", "bramblewick"],
    );
    assert_eq!(code, 0, "context --detail --explain: {out}");
    let env: serde_json::Value = envelope(&out);
    let entry = &env["explain"][0];
    assert!(
        entry.get("summary_displaced").is_none(),
        "no displacement note on the --detail path: {entry}"
    );
}

#[test]
fn context_human_explain_line_reports_the_summary_displacement() {
    let db = tmp_db();
    remember(&db, SUMMARY_LONG, &[]);

    let (code, out) = run(&db, &["context", "--explain", "bramblewick"]);
    assert_eq!(code, 0, "context --explain: {out}");
    let line = out
        .lines()
        .find(|l| l.starts_with("  explain: "))
        .unwrap_or_else(|| panic!("human output carries the explain line: {out}"));
    assert!(
        line.contains("summary-packed="),
        "the human line reports the displacement too: {out}"
    );
    assert!(
        !out.contains(SUMMARY_LONG),
        "the human pack prints the summary, not the full body: {out}"
    );
}

/// The 161-scalar false zero, end to end: the pack never runs past the cap
/// (marker included) and `summary_displaced` counts the dropped body
/// scalars, not the length delta.
#[test]
fn context_caps_the_summary_with_the_marker_inside() {
    let db = tmp_db();
    // A searchable token, then 149 spaceless scalars: 161 in all, one over
    // the cap, with no whitespace to cut back to. The old pack emitted 161
    // scalars — the body's own length — and reported a displacement of 0.
    let body = format!("bramblewick-{}", "z".repeat(149));
    assert_eq!(body.chars().count(), 161, "fixture: cap + 1 scalars");
    remember(&db, &body, &[]);

    let (code, out) = run(&db, &["context", "--json", "--explain", "bramblewick"]);
    assert_eq!(code, 0, "context --explain: {out}");
    let env = envelope(&out);
    let packed = env["data"]["items"][0]["body"]
        .as_str()
        .expect("packed body");
    assert_eq!(
        packed.chars().count(),
        160,
        "the marker is inside the cap: {packed:?}"
    );
    assert!(packed.ends_with('…'), "capped text carries the marker");
    assert!(
        body.starts_with(&packed[..packed.len() - '…'.len_utf8()]),
        "the summary is the body's own prefix: {packed:?}"
    );
    assert_eq!(
        env["explain"][0]["summary_displaced"], 2,
        "the two dropped body scalars: {out}"
    );
    // The human line states the same count.
    let (code, out) = run(&db, &["context", "--explain", "bramblewick"]);
    assert_eq!(code, 0, "context --explain: {out}");
    assert!(
        out.contains("summary-packed=2"),
        "the human line reports the dropped scalars: {out}"
    );
}

/// A memory the summary packs unchanged reports nothing: `--explain` on a
/// short body is exactly the pre-#270 output, JSON and human alike.
#[test]
fn context_short_body_displaces_nothing() {
    let db = tmp_db();
    let short = "bramblewick lantern ledger";
    assert!(short.chars().count() <= 160);
    remember(&db, short, &[]);

    let (code, out) = run(&db, &["context", "--json", "--explain", "bramblewick"]);
    assert_eq!(code, 0, "context --explain: {out}");
    let env = envelope(&out);
    assert_eq!(
        env["data"]["items"][0]["body"], short,
        "a short body packs unchanged: {out}"
    );
    let entry = &env["explain"][0];
    assert!(
        entry.get("summary_displaced").is_none(),
        "nothing was displaced, so no field is emitted: {entry}"
    );

    let (code, out) = run(&db, &["context", "--explain", "bramblewick"]);
    assert_eq!(code, 0, "context --explain: {out}");
    assert!(
        !out.contains("summary-packed="),
        "nothing was displaced, so the human token is absent: {out}"
    );
}

/// `--detail` packs the body in the human output too, and reports nothing.
#[test]
fn context_human_detail_packs_the_body_and_reports_nothing() {
    let db = tmp_db();
    remember(&db, SUMMARY_LONG, &[]);

    let (code, out) = run(&db, &["context", "--explain", "--detail", "bramblewick"]);
    assert_eq!(code, 0, "context --detail --explain: {out}");
    assert!(
        out.contains(SUMMARY_LONG),
        "the human pack prints the full body: {out}"
    );
    assert!(
        !out.contains("summary-packed="),
        "--detail displaces nothing: {out}"
    );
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
    let (port, calls) = embed_stub_bound("127.0.0.1");
    (format!("http://127.0.0.1:{port}"), calls)
}

/// The same stub on an explicit bind address, returning the port so a
/// caller can point a URL it built itself at it (#265).
fn embed_stub_bound(bind: &str) -> (u16, Arc<Mutex<Vec<usize>>>) {
    let listener = std::net::TcpListener::bind((bind, 0)).expect("bind");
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
    (addr.port(), calls)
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

#[test]
fn context_semantic_refuses_a_cleartext_non_loopback_base() {
    // #265: the embeddings arm obeys the same transport rule as every LLM
    // call (P1a, #182) — a cleartext non-loopback base would put the
    // question and the candidate bodies (up to `--semantic-candidates`) on
    // the wire in the clear. The refusal lands in the CLI, before the arm
    // is called: an error raised inside the embedder would be swallowed by
    // the BM25 fallback in core, which still exits 0 — a guard whose error
    // a fallback absorbs is not a guard.
    let db = tmp_db();
    remember(&db, "bramblewick ledger alpha", &[]);

    // The refused base is a socket that really answers: `127.1` is the
    // historical shorthand for `127.0.0.1`, which the transport rule
    // refuses because it accepts only an *exact* loopback host
    // (`127.0.0.1` / `localhost` / `::1`, no tricks), while the resolver
    // still maps it onto the loopback stub below. Zero recorded calls
    // therefore means "never sent", not "never arrived". A genuinely
    // remote clear base is covered further down.
    let (port, calls) = embed_stub_bound("127.0.0.1");
    let remote = format!("http://127.1:{port}");
    assert_ne!(
        remote,
        format!("http://127.0.0.1:{port}"),
        "the refused fixture must not be the exact-loopback base the rule accepts"
    );

    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            &remote,
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 1, "a cleartext non-loopback base is refused: {out}");
    let env = envelope(&out);
    assert_eq!(env["ok"], false);
    assert_eq!(env["error"]["code"], "invalid");
    let msg = env["error"]["message"].as_str().expect("message");
    assert!(
        msg.contains("semantic: refuse cleartext HTTP to a non-loopback host"),
        "the message names the arm and the rule: {msg}"
    );
    assert!(msg.contains(&remote), "the message names the base: {msg}");
    assert!(msg.contains("https://"), "the message names the fix: {msg}");
    assert!(
        msg.ends_with("(transport: refused)"),
        "the refusal names the transport class, as the LLM path's does: {msg}"
    );
    assert!(
        calls.lock().expect("calls").is_empty(),
        "a refused transport sends nothing — not even a fallback request"
    );

    // The human path refuses identically: exit 1, message on stderr, no
    // envelope.
    let out = Command::new(bin())
        .args(["context", "--semantic", &remote, "bramblewick ledger"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp2-cli-key")
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
        .output()
        .expect("run anamn");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(
        err.contains("refuse cleartext HTTP to a non-loopback host"),
        "stderr: {err}"
    );
    assert!(out.stdout.is_empty(), "a refused run packs nothing");
    assert!(calls.lock().expect("calls").is_empty(), "still no request");

    // An address that would otherwise hang (TEST-NET-2 is unroutable) is
    // refused just as fast: the refusal is the CLI guard, not a connection
    // that happened to fail.
    let started = std::time::Instant::now();
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            "http://198.51.100.7/v1",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 1, "an unroutable cleartext base is refused: {out}");
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "the guard must fail before the request, took {elapsed:?}"
    );

    // Loopback `http://` is still accepted — and really used.
    let (local, local_calls) = embed_stub();
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            &local,
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 0, "loopback http still runs the arm: {out}");
    assert_eq!(envelope(&out)["data"]["semantic"], "ran");
    assert_eq!(
        local_calls.lock().expect("calls").as_slice(),
        &[2],
        "question + 1 candidate"
    );

    // `https://` clears the guard; the connection to the closed port 1 then
    // fails, so the arm falls back as before.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            "https://127.0.0.1:1",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 0, "https is not refused: {out}");
    assert_eq!(envelope(&out)["data"]["semantic"], "fallback");
    assert!(
        !out.contains("refuse cleartext"),
        "https must not be refused: {out}"
    );

    // A reachable-but-broken endpoint keeps its documented fallback.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            "http://127.0.0.1:1",
            "bramblewick ledger",
        ],
    );
    assert_eq!(
        code, 0,
        "a broken loopback endpoint still falls back: {out}"
    );
    assert_eq!(envelope(&out)["data"]["semantic"], "fallback");

    let _ = std::fs::remove_file(&db);
}
