//! L1 `--with-llm` against loopback stub servers (no internet, no keys).
//!
//! Stubs speak the two auto-discovery dialects (Apple `/health` +
//! Ollama `/api/tags`) and a canned `/v1/chat/completions`. Each
//! command gets env explicitly (parallel-safe); ports are ephemeral.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-judge-cli-{}-{}-{}.db",
        std::process::id(),
        n,
        tag
    ))
}

struct Child {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(db: &std::path::Path, args: &[&str], extra: &[(&str, &str)]) -> Child {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-judge-key")
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
        .env_remove("ANAMN_MAINTAIN_MODEL")
        .env_remove("ANAMN_APPLE_FM_BASE_URL")
        .env_remove("ANAMN_OLLAMA_BASE_URL");
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run anamn");
    Child {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

fn data(stdout: &str) -> serde_json::Value {
    let env: serde_json::Value = serde_json::from_str(stdout).expect("envelope");
    assert_eq!(env["ok"], true);
    env["data"].clone()
}

fn cleanup(db: &std::path::Path) {
    let _ = std::fs::remove_file(db);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = db.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

/// Read headers + Content-Length body from one connection.
/// Returns (request path, header end offset, raw request bytes).
fn read_request(s: &mut std::net::TcpStream) -> Option<(String, usize, Vec<u8>)> {
    let mut req = Vec::new();
    let mut buf = [0u8; 4096];
    let mut header_end: Option<usize> = None;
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
    // Drain the POST body before responding: closing with an
    // unread body risks RST (client sees reset/truncated JSON),
    // flaky under parallel load.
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
            Ok(0) => break,
            Ok(n) => req.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }
    let path = String::from_utf8_lossy(&req)
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    Some((path, header_end, req))
}

fn reply(s: &mut std::net::TcpStream, code: &str, body: &str) {
    let _ = write!(
        s,
        "HTTP/1.1 {code}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.flush();
    let _ = s.shutdown(std::net::Shutdown::Write);
}

/// Serve fixed routes (path → body) on loopback; returns base URL.
/// Unknown paths 404. Enough connections for probe + verdicts.
fn serve(routes: HashMap<String, String>) -> String {
    serve_capturing(routes).0
}

/// `serve`, and the raw requests it answered (so a test can assert what the
/// product actually posted, not only what it replied).
fn serve_capturing(routes: HashMap<String, String>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let posted = Arc::clone(&captured);
    thread::spawn(move || {
        for incoming in listener.incoming().take(16) {
            let mut s = match incoming {
                Ok(s) => s,
                Err(_) => continue,
            };
            let Some((path, _, req)) = read_request(&mut s) else {
                continue;
            };
            posted
                .lock()
                .expect("captured")
                .push(String::from_utf8_lossy(&req).to_string());
            let (code, body) = match routes.get(&path) {
                Some(b) => ("200 OK".to_string(), b.clone()),
                None => ("404 Not Found".to_string(), String::new()),
            };
            reply(&mut s, &code, &body);
        }
    });
    (format!("http://{addr}"), captured)
}

/// The JSON body of one captured raw request, when it has one: the discovery
/// probe is a GET with no body, so absence is normal here.
fn request_json(raw: &str) -> Option<serde_json::Value> {
    let body = raw
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or(raw)
        .trim();
    if body.is_empty() {
        return None;
    }
    serde_json::from_str(body).ok()
}

/// The JSON bodies of captured requests that carry `key`: the chat body has
/// `messages` and the responses body has `input`, so the filter picks the
/// protocol's own POST out of probe/other traffic.
fn captured_bodies(captured: &Arc<Mutex<Vec<String>>>, key: &str) -> Vec<serde_json::Value> {
    captured
        .lock()
        .expect("captured")
        .iter()
        .filter_map(|raw| request_json(raw))
        .filter(|value| value.get(key).is_some())
        .collect()
}

fn chat_body(verdict_json: &str) -> String {
    serde_json::json!({
        "choices": [{"message": {"content": verdict_json}}]
    })
    .to_string()
}
fn seed_dup_pair(db: &std::path::Path) {
    for _ in 0..2 {
        let r = run(
            db,
            &[
                "remember",
                "--text",
                "duplicate wisteria ledger entry",
                "--json",
            ],
            &[],
        );
        assert_eq!(r.code, 0, "seed: {}", r.stderr);
    }
}

#[test]
fn responses_protocol_verdict_flows() {
    // opencode-zen + muse-spark resolves to the Responses protocol:
    // the verdict must travel /responses, not /v1/chat/completions.
    let db = tmp_db("responses");
    seed_dup_pair(&db);
    let verdict = r#"{"duplicate": true, "reason": "same ledger fact"}"#;
    let mut routes = HashMap::new();
    routes.insert(
        "/responses".to_string(),
        serde_json::json!({"output_text": verdict}).to_string(),
    );
    let base = serve(routes);
    let r = run(
        &db,
        &[
            "maintain",
            "--with-llm",
            "--provider",
            "opencode-zen",
            "--model",
            "muse-spark-stub",
            "--json",
        ],
        &[
            ("OPENCODE_API_KEY", "test-dummy"),
            ("ANAMN_EXTRACT_BASE_URL", &base),
        ],
    );
    assert_eq!(r.code, 0, "judge: {}", r.stderr);
    let d = data(&r.stdout);
    assert_eq!(d["verdicts"][0]["duplicate"], true);
    cleanup(&db);
}

#[test]
fn apple_discovery_confirms_duplicate() {
    let db = tmp_db("apple");
    seed_dup_pair(&db);
    let verdict = r#"{"duplicate": true, "reason": "same ledger fact"}"#;
    let mut routes = HashMap::new();
    routes.insert(
        "/health".to_string(),
        r#"{"status": "fm serve is running", "models": [{"name": "system", "available": true}]}"#
            .to_string(),
    );
    routes.insert("/v1/chat/completions".to_string(), chat_body(verdict));
    let base = serve(routes);
    let r = run(
        &db,
        &["maintain", "--with-llm", "--json"],
        &[
            ("ANAMN_APPLE_FM_BASE_URL", &format!("{base}/v1")),
            ("ANAMN_OLLAMA_BASE_URL", "http://127.0.0.1:1"),
        ],
    );
    assert_eq!(r.code, 0, "judge stdout: {} stderr: {}", r.stdout, r.stderr);
    let d = data(&r.stdout);
    assert_eq!(d["dry_run"], true);
    let verdicts = d["verdicts"].as_array().expect("verdicts").clone();
    assert_eq!(verdicts.len(), 1);
    assert_eq!(verdicts[0]["duplicate"], true);
    // Dry run wrote nothing: both still live.
    let r = run(&db, &["search", "--json", "duplicate"], &[]);
    assert_eq!(data(&r.stdout).as_array().expect("hits").len(), 2);
    cleanup(&db);
}

#[test]
fn ollama_rejection_skips_apply() {
    let db = tmp_db("ollama");
    seed_dup_pair(&db);
    let verdict = r#"{"duplicate": false, "reason": "different ledger periods"}"#;
    let mut routes = HashMap::new();
    routes.insert(
        "/api/tags".to_string(),
        r#"{"models": [{"name": "test-ollama"}]}"#.to_string(),
    );
    routes.insert("/v1/chat/completions".to_string(), chat_body(verdict));
    let base = serve(routes);
    let r = run(
        &db,
        &["maintain", "--apply", "--with-llm", "--json"],
        &[
            ("ANAMN_APPLE_FM_BASE_URL", "http://127.0.0.1:1/v1"),
            ("ANAMN_OLLAMA_BASE_URL", &base),
        ],
    );
    assert_eq!(r.code, 0, "judge: {}", r.stderr);
    let d = data(&r.stdout);
    assert_eq!(d["verdicts"][0]["duplicate"], false);
    assert_eq!(d["rejected"].as_array().expect("rejected").len(), 1);
    assert_eq!(d["applied"].as_array().expect("applied").len(), 0);
    let r = run(&db, &["search", "--json", "duplicate"], &[]);
    assert_eq!(data(&r.stdout).as_array().expect("hits").len(), 2);
    cleanup(&db);
}

#[test]
fn garbage_verdict_fails_closed_with_store_untouched() {
    let db = tmp_db("garbage");
    seed_dup_pair(&db);
    let mut routes = HashMap::new();
    routes.insert(
        "/api/tags".to_string(),
        r#"{"models": [{"name": "test-ollama"}]}"#.to_string(),
    );
    routes.insert(
        "/v1/chat/completions".to_string(),
        chat_body("not json at all"),
    );
    let base = serve(routes);
    let r = run(
        &db,
        &["maintain", "--apply", "--with-llm", "--json"],
        &[
            ("ANAMN_APPLE_FM_BASE_URL", "http://127.0.0.1:1/v1"),
            ("ANAMN_OLLAMA_BASE_URL", &base),
        ],
    );
    assert_ne!(r.code, 0, "garbage verdict must fail");
    assert!(r.stdout.contains("judge"), "got: {}", r.stdout);
    let r = run(&db, &["search", "--json", "duplicate"], &[]);
    assert_eq!(data(&r.stdout).as_array().expect("hits").len(), 2);
    cleanup(&db);
}

#[test]
fn no_provider_errors_with_setup_guidance() {
    let db = tmp_db("noprovider");
    seed_dup_pair(&db);
    let r = run(
        &db,
        &["maintain", "--with-llm", "--json"],
        &[
            ("ANAMN_APPLE_FM_BASE_URL", "http://127.0.0.1:1/v1"),
            ("ANAMN_OLLAMA_BASE_URL", "http://127.0.0.1:1"),
        ],
    );
    assert_ne!(r.code, 0, "must fail with no server");
    assert!(r.stdout.contains("no local provider"), "got: {}", r.stdout);
    cleanup(&db);
}

/// The product side of the bench's verdict temperature (#262 review): the
/// bench fixture reads `judge::JUDGE_TEMPERATURE`, and this pins that
/// `judge_pair` actually sends it. Changing the call site back to `None` left
/// every other suite green, so without this the fixture could describe a value
/// the product stopped sending.
#[test]
fn verdict_requests_carry_the_verdict_temperature() {
    let db = tmp_db("judge-temperature");
    seed_dup_pair(&db);
    let verdict = r#"{"duplicate": true, "reason": "same ledger fact"}"#;
    let mut routes = HashMap::new();
    routes.insert(
        "/api/tags".to_string(),
        r#"{"models": [{"name": "test-ollama"}]}"#.to_string(),
    );
    routes.insert("/v1/chat/completions".to_string(), chat_body(verdict));
    let (base, captured) = serve_capturing(routes);
    let r = run(
        &db,
        &["maintain", "--with-llm", "--json"],
        &[
            ("ANAMN_APPLE_FM_BASE_URL", "http://127.0.0.1:1/v1"),
            ("ANAMN_OLLAMA_BASE_URL", &base),
        ],
    );
    assert_eq!(r.code, 0, "judge: {} {}", r.stdout, r.stderr);

    // The verdict POST is the captured request that carries messages; the
    // discovery probe has none.
    let calls: Vec<serde_json::Value> = captured
        .lock()
        .expect("captured")
        .iter()
        .filter_map(|raw| request_json(raw))
        .filter(|value| value.get("messages").is_some())
        .collect();
    assert_eq!(calls.len(), 1, "one verdict call: {calls:?}");
    assert_eq!(
        calls[0]["temperature"].as_f64(),
        Some(0.0),
        "judge_pair must send its verdict temperature: {calls:?}"
    );
    cleanup(&db);
}

/// #267: the responses arm must carry the verdict temperature exactly as the
/// chat arm does. The judge's determinism argument is temperature 0; dropping
/// it here applies the provider's default instead, so the same pair can get
/// different verdicts between runs.
#[test]
fn responses_verdict_requests_carry_the_verdict_temperature() {
    let db = tmp_db("responses-temperature");
    seed_dup_pair(&db);
    let verdict = r#"{"duplicate": true, "reason": "same ledger fact"}"#;
    let mut routes = HashMap::new();
    routes.insert(
        "/responses".to_string(),
        serde_json::json!({"output_text": verdict}).to_string(),
    );
    let (base, captured) = serve_capturing(routes);
    let r = run(
        &db,
        &[
            "maintain",
            "--with-llm",
            "--provider",
            "opencode-zen",
            "--model",
            "muse-spark-stub",
            "--protocol",
            "responses",
            "--json",
        ],
        &[
            ("OPENCODE_API_KEY", "test-dummy"),
            ("ANAMN_EXTRACT_BASE_URL", &base),
        ],
    );
    assert_eq!(r.code, 0, "judge: {} {}", r.stdout, r.stderr);

    // The verdict POST carries the responses `input`; no discovery probe runs
    // for the opencode-zen preset, so this is the only body of that shape.
    let calls = captured_bodies(&captured, "input");
    assert_eq!(calls.len(), 1, "one verdict call: {calls:?}");
    assert_eq!(
        calls[0]["temperature"].as_f64(),
        Some(0.0),
        "judge_pair must send its verdict temperature over responses: {calls:?}"
    );
    cleanup(&db);
}

/// #267: a caller that supplies no temperature (the `--text` distill path)
/// still sends no `temperature` key on **either** protocol — the field is
/// written only when the caller gave one, so existing bodies stay
/// byte-identical.
#[test]
fn no_temperature_is_sent_when_the_caller_supplies_none() {
    let distilled = "A distilled ledger fact.";
    // chat: the ollama preset defaults to the chat protocol.
    let db = tmp_db("none-chat");
    let mut routes = HashMap::new();
    routes.insert("/v1/chat/completions".to_string(), chat_body(distilled));
    let (base, captured) = serve_capturing(routes);
    let base_v1 = format!("{base}/v1");
    let r = run(
        &db,
        &[
            "extract",
            "--text",
            "some ledger note",
            "--provider",
            "ollama",
            "--model",
            "m",
            "--json",
        ],
        &[("ANAMN_EXTRACT_BASE_URL", base_v1.as_str())],
    );
    assert_eq!(r.code, 0, "extract chat: {} {}", r.stdout, r.stderr);
    let calls = captured_bodies(&captured, "messages");
    assert_eq!(calls.len(), 1, "one extract call: {calls:?}");
    assert!(
        calls[0].get("temperature").is_none(),
        "a None caller must send no temperature: {calls:?}"
    );
    cleanup(&db);

    // responses: the opencode-zen preset resolves to that protocol.
    let db = tmp_db("none-responses");
    let mut routes = HashMap::new();
    routes.insert(
        "/responses".to_string(),
        serde_json::json!({"output_text": distilled}).to_string(),
    );
    let (base, captured) = serve_capturing(routes);
    let r = run(
        &db,
        &[
            "extract",
            "--text",
            "some ledger note",
            "--provider",
            "opencode-zen",
            "--model",
            "muse-spark-stub",
            "--json",
        ],
        &[
            ("OPENCODE_API_KEY", "test-dummy"),
            ("ANAMN_EXTRACT_BASE_URL", &base),
        ],
    );
    assert_eq!(r.code, 0, "extract responses: {} {}", r.stdout, r.stderr);
    let calls = captured_bodies(&captured, "input");
    assert_eq!(calls.len(), 1, "one extract call: {calls:?}");
    assert!(
        calls[0].get("temperature").is_none(),
        "a None caller must send no temperature: {calls:?}"
    );
    cleanup(&db);
}
