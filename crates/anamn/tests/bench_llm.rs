//! `anamn bench` against loopback stub servers (#262): the deterministic,
//! network-free half of the LLM bench. The stub answers are deliberately
//! partial, so the quality numbers in `bench-baseline.txt` are below 1.0 and
//! the committed baseline fails if the scorer, the digest gate or a failure
//! classification drifts.
//!
//! The live measurement is opt-in and local, never run here:
//!   anamn bench --provider ollama --model gemma3:4b --base-url http://127.0.0.1:11434
//! Nothing in this file leaves loopback.
//!
//! Re-recording the baseline (local only, refused under CI):
//!   BENCH_RECORD=1 cargo test -p anamn --test bench_llm
//! then review the `git diff` of `bench-baseline.txt` in the same PR.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const BASELINE_FILE: &str = "bench-baseline.txt";

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

/// Per-run XDG roots, so a developer's own `config.toml` can never resolve a
/// different provider under the test's flags.
fn tmp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("anamn-bench-{}-{}-{tag}", std::process::id(), n));
    std::fs::create_dir_all(&path).expect("tmp dir");
    path
}

/// The bench command every scenario shares, with the environment scrubbed so a
/// developer's exported `ANAMN_EXTRACT_*` / harness vars cannot change what the
/// flags resolve to. Callers add `--json` when they want the envelope.
fn bench_cmd(base_url: &str, extra: &[&str]) -> Command {
    let mut cmd = Command::new(bin());
    cmd.args(["bench", "--model", "stub-model"]);
    // A scenario may pick its own provider (the Apple rung does).
    if !extra.contains(&"--provider") {
        cmd.args(["--provider", "ollama"]);
    }
    cmd.args(["--base-url", base_url])
        .args(extra)
        .env("XDG_CONFIG_HOME", tmp_dir("cfg"))
        .env("XDG_DATA_HOME", tmp_dir("data"))
        .env_remove("ANAMN_DB")
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_TEST_KEY")
        .env_remove("ANAMN_EXTRACT_PROVIDER")
        .env_remove("ANAMN_EXTRACT_MODEL")
        .env_remove("ANAMN_EXTRACT_BASE_URL")
        .env_remove("ANAMN_EXTRACT_PROTOCOL")
        .env_remove("ANAMN_LLM_API_KEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION");
    // A stub answers at once; the default 30s only slows a failing test.
    if !extra.contains(&"--timeout-secs") {
        cmd.args(["--timeout-secs", "5"]);
    }
    cmd
}

/// `anamn bench --json` with the flags every scenario shares.
fn bench_output(base_url: &str, extra: &[&str]) -> std::process::Output {
    bench_cmd(base_url, extra)
        .arg("--json")
        .output()
        .expect("run anamn bench")
}

fn bench_data(base_url: &str, extra: &[&str]) -> serde_json::Value {
    let out = bench_output(base_url, extra);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "bench failed: {stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let env: serde_json::Value = serde_json::from_str(&stdout).expect("envelope");
    assert_eq!(env["ok"], true, "{env}");
    env["data"].clone()
}

fn task<'a>(data: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    data["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .find(|t| t["task"] == id)
        .unwrap_or_else(|| panic!("no {id} row in {data}"))
}

// --- loopback stub ----------------------------------------------------------

/// How a served path answers.
enum Reply {
    /// The first scripted content whose needle occurs in the request body,
    /// else `default`.
    Scripted {
        answers: Vec<(&'static str, &'static str)>,
        default: &'static str,
    },
    /// This exact body for any served path (an envelope with no `content`,
    /// a body that is not JSON at all).
    Raw(String),
    /// A non-2xx answer: `{code}` is the whole status line, `body` the body.
    Status { code: &'static str, body: String },
    /// Read the request and never answer, so the client's own timeout fires.
    Hang,
}

struct Stub {
    base_url: String,
    /// Request-body needle → requests carrying it (`""` counts requests that
    /// fell through to `default`).
    hits: Arc<Mutex<HashMap<String, usize>>>,
    /// Every request body in arrival order: what the bench actually posted.
    bodies: Arc<Mutex<Vec<String>>>,
    /// Requests that hit no route: a test that means to exercise a served
    /// path's body asserts this is 0.
    misses: Arc<AtomicUsize>,
}

impl Stub {
    fn hits_for(&self, needle: &str) -> usize {
        *self.hits.lock().expect("hits").get(needle).unwrap_or(&0)
    }

    fn misses(&self) -> usize {
        self.misses.load(Ordering::SeqCst)
    }

    /// Requests whose body contains `marker`.
    fn bodies_containing(&self, marker: &str) -> Vec<String> {
        self.bodies
            .lock()
            .expect("bodies")
            .iter()
            .filter(|body| body.contains(marker))
            .cloned()
            .collect()
    }
}

/// Read headers + `Content-Length` body from one connection, returning the
/// request path and the raw request text. Draining the body before replying
/// matters: closing with an unread body risks an RST, which flakes under
/// parallel runs (the same reason `maintain_llm.rs` drains).
fn read_request(s: &mut std::net::TcpStream) -> Option<(String, String)> {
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
    let text = String::from_utf8_lossy(&req).to_string();
    let path = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    Some((path, text))
}

fn reply_raw(s: &mut std::net::TcpStream, code: &str, body: &str) {
    let _ = write!(
        s,
        "HTTP/1.1 {code}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.flush();
    let _ = s.shutdown(std::net::Shutdown::Write);
}

/// The chat-completions answer a provider would send for `content`.
fn chat(content: &str) -> String {
    serde_json::json!({"choices": [{"message": {"content": content}}]}).to_string()
}

/// What `fm serve` reports over `/health` (the probe's dialect: models as
/// objects with an `available` flag, not bare strings).
const APPLE_HEALTH: &str =
    r#"{"status": "fm serve is running", "models": [{"name": "system", "available": true}]}"#;

/// Serve `routes` on loopback, one reply per path; every other path is a 404.
fn serve(routes: Vec<(&'static str, Reply)>) -> Stub {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
    let addr = listener.local_addr().expect("stub addr");
    let hits: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let misses = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&hits);
    let posted = Arc::clone(&bodies);
    let missed = Arc::clone(&misses);
    thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut s) = incoming else { continue };
            let Some((path, body)) = read_request(&mut s) else {
                continue;
            };
            posted.lock().expect("bodies").push(body.clone());
            let Some((_, reply)) = routes.iter().find(|(route, _)| *route == path) else {
                missed.fetch_add(1, Ordering::SeqCst);
                reply_raw(&mut s, "404 Not Found", "");
                continue;
            };
            match reply {
                Reply::Hang => {
                    // Hold the socket open with no response: the client's own
                    // timeout classifies this. One thread per connection, so a
                    // hung request never blocks the next.
                    thread::spawn(move || {
                        thread::sleep(Duration::from_secs(60));
                        drop(s);
                    });
                }
                Reply::Raw(text) => reply_raw(&mut s, "200 OK", text),
                Reply::Status { code, body } => reply_raw(&mut s, code, body),
                Reply::Scripted { answers, default } => {
                    let hit = answers.iter().find(|(needle, _)| body.contains(needle));
                    let key = hit.map(|(needle, _)| *needle).unwrap_or("");
                    *seen
                        .lock()
                        .expect("hits")
                        .entry(key.to_string())
                        .or_insert(0) += 1;
                    let content = hit.map(|(_, content)| *content).unwrap_or(*default);
                    reply_raw(&mut s, "200 OK", &chat(content));
                }
            }
        }
    });
    Stub {
        base_url: format!("http://{addr}"),
        hits,
        bodies,
        misses,
    }
}

// --- baseline ---------------------------------------------------------------

fn baseline_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(BASELINE_FILE)
}

fn parse_lines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (k, v) = l.split_once('=').expect("bad baseline line");
            (k.trim().to_string(), v.trim().to_string())
        })
        .collect()
}

fn read_baseline() -> Vec<(String, String)> {
    parse_lines(&std::fs::read_to_string(baseline_path()).expect("read bench baseline"))
}

/// The fields the stub matrix commits. Latency is deliberately absent
/// (report-only: a slow CI box must not flake) and the failure counts are all
/// zero here — every failure class has its own scenario below.
fn recorded_lines(data: &serde_json::Value) -> Vec<(String, String)> {
    let mut out = vec![(
        "fixture_digest".to_string(),
        data["fixture_digest"].as_str().expect("digest").to_string(),
    )];
    let mut failures_total = 0u64;
    for row in data["tasks"].as_array().expect("tasks") {
        let id = row["task"].as_str().expect("task id");
        out.push((format!("{id}.cases"), row["cases"].to_string()));
        out.push((format!("{id}.attempts"), row["attempts"].to_string()));
        out.push((format!("{id}.ok"), row["ok"].to_string()));
        out.push((
            format!("{id}.quality"),
            format!("{:.4}", row["quality"].as_f64().expect("quality")),
        ));
        failures_total += row["failures_total"].as_u64().unwrap_or(0);
    }
    out.push(("failures_total".to_string(), failures_total.to_string()));
    out
}

fn render_baseline(lines: &[(String, String)]) -> String {
    let mut out = String::from(
        "# anamn LLM bench baseline (#262). Do not hand-edit: the fixture digest and\n\
         # every number below are compared against a fresh stub-driven run, so a value\n\
         # the run does not reproduce fails the test. Re-record (local only, refused\n\
         # under CI) with\n\
         #   BENCH_RECORD=1 cargo test -p anamn --test bench_llm\n\
         # and review the diff in the same PR. The stub answers are deliberately\n\
         # partial, so every quality is < 1.0: the scorer is exercised, not the stub.\n\
         # Latency is report-only and is not recorded here.\n",
    );
    for (k, v) in lines {
        out.push_str(&format!("{k} = {v}\n"));
    }
    out
}

// --- the fixture answers ----------------------------------------------------

/// The JSON body of a captured request (the capture includes the headers).
fn request_json(raw: &str) -> serde_json::Value {
    let body = raw.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or(raw);
    serde_json::from_str(body.trim()).expect("request body is JSON")
}

/// The eight fixture cases, with the needle that routes each one and the
/// deliberately partial answer the stub gives. Four answers drop one of their
/// two labeled facts: the recorded quality per task is then strictly between 0
/// and 1, so a scorer that always returns 1.0 cannot pass the baseline.
const OK_ANSWERS: &[(&str, &str)] = &[
    // extraction: the key fact dropped (0.5).
    (
        "sync worker stores ciphertext only, and the key never leaves",
        "The sync worker stores ciphertext only.",
    ),
    // extraction: both facts (1.0) -> task quality 0.7500.
    (
        "prefer uv over pip in this repo, and cargo deny runs inside the gate",
        "Prefer uv over pip in this repo, and cargo deny runs inside the gate.",
    ),
    // dedup: the labeled verdict (1.0) and the wrong verdict (0.0) -> 0.5000.
    (
        "we should prefer uv rather than pip",
        r#"{"duplicate": true, "reason": "same tooling preference"}"#,
    ),
    (
        "dash token is minted from 32 CSPRNG bytes",
        r#"{"duplicate": true, "reason": "both mention a local detail"}"#,
    ),
    // reflection: the gate-script fact dropped (0.5) and the manifest fact
    // dropped (0.5) -> 0.5000.
    (
        "the gate runs clippy with -D warnings",
        "The gate runs clippy with -D warnings on every packet.",
    ),
    (
        "published the crates.io tarball",
        "Release 0.7.0 shipped to crates.io.",
    ),
    // rerank: the labeled order (1.0) and one right position of three
    // (0.3333) -> 0.6667.
    ("scripts/validate.sh runs fmt, clippy and tests", "[2,1,3]"),
    ("a pairing offer mints a token", "[2,3,1]"),
];

// --- scenario tests ---------------------------------------------------------

/// The stub matrix is deterministic, so the committed baseline is compared
/// field by field: the digest proves the fixture is the one that was
/// re-recorded, and every number proves the run reproduces what was recorded.
#[test]
fn stub_matrix_matches_the_committed_baseline() {
    let stub = serve(vec![(
        "/chat/completions",
        Reply::Scripted {
            answers: OK_ANSWERS.to_vec(),
            default: "",
        },
    )]);
    let data = bench_data(&stub.base_url, &["--attempts", "2"]);

    // Every fixture case must route to its own scripted answer: a needle that
    // stopped matching would silently score the default instead.
    for (needle, _) in OK_ANSWERS {
        assert_eq!(
            stub.hits_for(needle),
            2,
            "stub did not answer the fixture case `{needle}` twice"
        );
    }
    assert_eq!(
        stub.hits_for(""),
        0,
        "a fixture case fell through to the stub's default answer"
    );

    let recorded = recorded_lines(&data);
    let record = std::env::var("BENCH_RECORD").as_deref() == Ok("1");
    if record {
        if std::env::var("CI").is_ok() {
            panic!("BENCH_RECORD=1 is local-only; refusing under CI");
        }
        std::fs::write(baseline_path(), render_baseline(&recorded)).expect("write baseline");
        println!("bench: baseline re-recorded ({} fields)", recorded.len());
        return;
    }
    let committed = read_baseline();
    assert_eq!(
        committed, recorded,
        "bench baseline drift: re-record with BENCH_RECORD=1 and review the diff"
    );
}

/// #262 oracle: an empty `response` is a failure, not a slow success. The
/// product path already errors on empty content, so this also pins the class
/// name the report uses — remove the classification and the names go away.
#[test]
fn an_empty_response_scores_as_a_failure() {
    for (case, body) in [
        ("empty content", chat("")),
        (
            "no content key at all",
            r#"{"choices": [{"message": {}}]}"#.to_string(),
        ),
    ] {
        let stub = serve(vec![("/chat/completions", Reply::Raw(body))]);
        let data = bench_data(&stub.base_url, &["--task", "extraction"]);
        let row = task(&data, "extraction");
        assert_eq!(row["ok"], 0, "{case}: an empty answer is not ok: {row}");
        assert_eq!(row["quality"], 0.0, "{case}: {row}");
        assert_eq!(
            row["failures"]["empty-response"], row["attempts"],
            "{case}: every attempt is an empty-response: {row}"
        );
    }
}

/// #262 oracle: the wrong path prefix is its own class. Ollama serves
/// `{base}/chat/completions`; OpenAI serves `{base}/v1/chat/completions`. The
/// same stub and the same answer score `ok` once the prefix matches, so the
/// class is the prefix and not the model or the answer.
#[test]
fn a_wrong_path_prefix_is_its_own_class() {
    let stub = serve(vec![(
        "/v1/chat/completions",
        Reply::Scripted {
            answers: Vec::new(),
            default: "The sync worker stores ciphertext only.",
        },
    )]);
    let data = bench_data(&stub.base_url, &["--task", "extraction"]);
    let row = task(&data, "extraction");
    assert_eq!(row["ok"], 0, "{row}");
    assert_eq!(
        row["failures"]["wrong-path-404"], row["attempts"],
        "a 404 on the chat path is the wrong-path class: {row}"
    );
    assert_eq!(
        row["failures"]["http-error"].as_u64().unwrap_or(0),
        0,
        "a 404 is not a generic HTTP error: {row}"
    );

    let prefixed = bench_data(&format!("{}/v1", stub.base_url), &["--task", "extraction"]);
    let row = task(&prefixed, "extraction");
    assert_eq!(
        row["ok"], row["attempts"],
        "the /v1 prefix must reach the same stub: {row}"
    );
    assert_eq!(
        row["failures"]["wrong-path-404"].as_u64().unwrap_or(0),
        0,
        "{row}"
    );
}

/// A 2xx body that is not the protocol's JSON envelope is its own class: the
/// call reached a server, the server did not answer the protocol.
#[test]
fn a_body_that_is_not_json_is_its_own_class() {
    let stub = serve(vec![(
        "/chat/completions",
        Reply::Raw("{not json".to_string()),
    )]);
    let data = bench_data(&stub.base_url, &["--task", "extraction"]);
    let row = task(&data, "extraction");
    assert_eq!(row["ok"], 0, "{row}");
    assert_eq!(row["failures"]["bad-json"], row["attempts"], "{row}");
}

/// An answer that is text but not the shape the task asked for is a
/// parse-failure: the verdict task parses with the product's own
/// `judge::parse_verdict`, so prose fails closed.
#[test]
fn an_unparseable_verdict_is_a_parse_failure() {
    let stub = serve(vec![(
        "/chat/completions",
        Reply::Scripted {
            answers: Vec::new(),
            default: "both memories are about the same tooling preference",
        },
    )]);
    let data = bench_data(&stub.base_url, &["--task", "dedup"]);
    let row = task(&data, "dedup");
    assert_eq!(row["ok"], 0, "{row}");
    assert_eq!(row["quality"], 0.0, "{row}");
    assert_eq!(row["failures"]["parse-failure"], row["attempts"], "{row}");
}

/// A provider that accepts the request and never answers is a timeout, not an
/// error and not a success. `--timeout-secs 1` keeps the test ~2s.
#[test]
fn a_hanging_provider_times_out() {
    let stub = serve(vec![("/chat/completions", Reply::Hang)]);
    let data = bench_data(
        &stub.base_url,
        &[
            "--task",
            "extraction",
            "--attempts",
            "1",
            "--timeout-secs",
            "1",
        ],
    );
    let row = task(&data, "extraction");
    assert_eq!(row["attempts"], 2, "the extraction fixture has two cases");
    assert_eq!(row["ok"], 0, "{row}");
    assert_eq!(row["failures"]["timeout"], 2, "{row}");
}

/// The bench is local by construction: a cleartext non-loopback base is
/// refused before any dial, naming the transport class.
#[test]
fn a_cleartext_remote_base_is_refused_before_any_call() {
    let out = bench_output("http://198.51.100.7:11434", &["--task", "extraction"]);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(!out.status.success(), "must refuse: {stdout}");
    let env: serde_json::Value = serde_json::from_str(&stdout).expect("error envelope");
    let message = env["error"]["message"].as_str().expect("message");
    assert!(
        message.contains("refused"),
        "the refusal names the transport class: {message}"
    );
}

/// The human output is what a live run is read from (and pasted into a pull
/// request), so its shape is pinned: the resolved call, one row per task and
/// the fixture digest that says which fixture produced the numbers.
#[test]
fn human_run_prints_the_matrix_and_the_digest() {
    let stub = serve(vec![(
        "/chat/completions",
        Reply::Scripted {
            answers: OK_ANSWERS.to_vec(),
            default: "",
        },
    )]);
    let mut cmd = bench_cmd(
        &stub.base_url,
        &[
            "--task",
            "extraction",
            "--task",
            "rerank",
            "--attempts",
            "1",
        ],
    );
    let out = cmd.output().expect("run anamn bench");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{stdout}");
    assert!(
        stdout.contains("transport=loopback"),
        "the header names the transport class: {stdout}"
    );
    assert!(stdout.contains("timeout=5s"), "{stdout}");
    assert!(stdout.contains("fixture digest"), "{stdout}");
    for id in ["extraction", "rerank"] {
        assert!(stdout.contains(id), "{id} row missing: {stdout}");
    }
    assert!(!stdout.contains("dedup"), "--task must select: {stdout}");
    assert!(
        stdout.contains("0.7500") && stdout.contains("0.6667"),
        "the human table carries the quality: {stdout}"
    );
}

/// An unknown task kind is refused by name, so a typo cannot silently measure
/// nothing.
#[test]
fn an_unknown_task_is_refused() {
    let stub = serve(vec![("/chat/completions", Reply::Raw("{}".to_string()))]);
    let out = bench_output(&stub.base_url, &["--task", "extract"]);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(!out.status.success(), "{stdout}");
    let env: serde_json::Value = serde_json::from_str(&stdout).expect("error envelope");
    let message = env["error"]["message"].as_str().expect("message");
    assert!(
        message.contains("extraction") && message.contains("rerank"),
        "the error names the task set: {message}"
    );
}

/// `--provider apple-fm` resolves through the product's own Apple probe, so
/// the bench measures that rung — and the probe's dialect is pinned here
/// against a stub (`models` as objects with an `available` flag, model
/// literal `system`), not assumed.
#[test]
fn apple_fm_resolves_through_the_product_probe() {
    let stub = serve(vec![
        ("/health", Reply::Raw(APPLE_HEALTH.to_string())),
        (
            "/v1/chat/completions",
            Reply::Scripted {
                answers: OK_ANSWERS.to_vec(),
                default: "",
            },
        ),
    ]);
    let out = Command::new(bin())
        .args([
            "bench",
            "--json",
            "--provider",
            "apple-fm",
            "--model",
            "system",
            "--task",
            "extraction",
            "--attempts",
            "1",
            "--timeout-secs",
            "5",
        ])
        .env("ANAMN_APPLE_FM_BASE_URL", format!("{}/v1", stub.base_url))
        .env("XDG_CONFIG_HOME", tmp_dir("cfg-apple"))
        .env_remove("ANAMN_EXTRACT_BASE_URL")
        .output()
        .expect("run anamn bench");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{stdout}");
    let env: serde_json::Value = serde_json::from_str(&stdout).expect("envelope");
    let data = &env["data"];
    assert_eq!(data["provider"], "apple-fm");
    assert_eq!(data["model"], "system");
    assert_eq!(data["transport"], "loopback");
    assert_eq!(
        data["endpoint"],
        format!("{}/v1/chat/completions", stub.base_url)
    );
    let row = task(data, "extraction");
    assert_eq!(row["ok"], row["attempts"], "{row}");
}

/// An ignored flag is worse than a refusal: `apple-fm` resolves its own base,
/// so passing `--base-url` says the measurement would land somewhere it will
/// not.
#[test]
fn apple_fm_refuses_an_explicit_base_url() {
    let out = bench_output(
        "http://127.0.0.1:1976/v1",
        &["--provider", "apple-fm", "--task", "extraction"],
    );
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let env: serde_json::Value = serde_json::from_str(&stdout).expect("error envelope");
    let message = env["error"]["message"].as_str().expect("message");
    assert!(
        message.contains("apple-fm") && message.contains("--base-url"),
        "{message}"
    );
}

/// The dedup row must post the product's own call, temperature included:
/// `judge::judge_pair` sends `temperature: 0.0` (`judge.rs`), and
/// `complete_classified` writes the field only when it is given. A verdict that
/// only parses at 0.0 would otherwise be recorded here as a failure while
/// `anamn maintain --with-llm` passes in production — and dedup is the task the
/// routing table exists for. Extraction and reflection keep the product's own
/// bodies, which send no temperature at all.
#[test]
fn dedup_posts_the_products_temperature() {
    let stub = serve(vec![(
        "/chat/completions",
        Reply::Scripted {
            answers: OK_ANSWERS.to_vec(),
            default: "",
        },
    )]);
    let data = bench_data(&stub.base_url, &["--attempts", "1"]);
    let row = task(&data, "dedup");
    assert_eq!(row["ok"], row["attempts"], "{row}");

    const JUDGE: &str = "judge whether two memories are true duplicates";
    const EXTRACT: &str = "Extract durable facts worth remembering";
    const REFLECT: &str = "several stored memories";
    let judge_bodies = stub.bodies_containing(JUDGE);
    assert_eq!(judge_bodies.len(), 2, "the dedup fixture has two cases");
    for body in &judge_bodies {
        assert_eq!(
            request_json(body)["temperature"].as_f64(),
            Some(0.0),
            "the dedup call must carry the judge's temperature: {body}"
        );
    }
    // The other tasks' bodies must not: a temperature the product does not
    // send would make the measurement describe a different call.
    for (task, marker) in [("extraction", EXTRACT), ("reflection", REFLECT)] {
        let bodies = stub.bodies_containing(marker);
        assert_eq!(bodies.len(), 2, "{task}");
        for body in &bodies {
            assert!(
                request_json(body).get("temperature").is_none(),
                "{task} must not send a temperature: {body}"
            );
        }
    }
}

/// A 404 that names a missing model is not a wrong path. Ollama answers
/// `{"error":{"message":"model 'x' not found","type":"not_found_error"}}` on
/// both base shapes, and its native `/api/chat` answers
/// `{"error":"model 'x' not found"}` — classifying by status alone told an
/// operator to fix the URL when the model was the problem.
#[test]
fn a_404_that_names_a_missing_model_is_its_own_class() {
    for (dialect, body) in [
        (
            "openai-compatible error object",
            r#"{"error":{"message":"model 'definitely-not-pulled-xyz' not found, try pulling it first","type":"not_found_error"}}"#,
        ),
        (
            "native error string",
            r#"{"error":"model 'definitely-not-pulled-xyz' not found"}"#,
        ),
    ] {
        let stub = serve(vec![(
            "/v1/chat/completions",
            Reply::Status {
                code: "404 Not Found",
                body: body.to_string(),
            },
        )]);
        // The correct preset base: the path is served, only the model is missing.
        let data = bench_data(&format!("{}/v1", stub.base_url), &["--task", "extraction"]);
        let row = task(&data, "extraction");
        assert_eq!(row["ok"], 0, "{dialect}: {row}");
        assert_eq!(
            row["failures"]["missing-model"], row["attempts"],
            "{dialect}: a named missing model is its own class: {row}"
        );
        assert_eq!(
            row["failures"]["wrong-path-404"].as_u64().unwrap_or(0),
            0,
            "{dialect}: the path was served: {row}"
        );
    }
}

/// The other branch keeps its class: a 404 whose body does not name a model is
/// the path prefix. The stub serves the path the bench asks for and answers
/// with Go's plain 404 page, so this is the wrong path *and* the wrong-path
/// body, not a route miss with an empty body.
#[test]
fn a_plain_404_stays_the_wrong_path_class() {
    let stub = serve(vec![(
        "/chat/completions",
        Reply::Status {
            code: "404 Not Found",
            body: "404 page not found\n".to_string(),
        },
    )]);
    // The base without `/v1`: the bench posts `/chat/completions`, the stub
    // answers 404 with that body, and the class must stay the path's.
    let data = bench_data(&stub.base_url, &["--task", "extraction"]);
    let row = task(&data, "extraction");
    assert_eq!(
        row["failures"]["wrong-path-404"], row["attempts"],
        "a bare 404 stays the wrong-path class: {row}"
    );
    assert_eq!(
        row["failures"]["missing-model"].as_u64().unwrap_or(0),
        0,
        "{row}"
    );
    // The plain-text body came from the served route, not a route miss: the
    // stub's miss counter stayed at zero, so the classifier really saw it.
    assert_eq!(stub.misses(), 0, "the 404 body must come from the route");
}
