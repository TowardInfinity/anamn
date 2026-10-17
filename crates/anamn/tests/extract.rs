//! Extract talks to a local stub. remember/search never need LLM env.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::thread;

mod common;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> common::TempPath {
    common::file("anamn-ex")
}

/// `Content-Length` from an HTTP header block. Header names are
/// case-insensitive (RFC 9110 §5.1); callers pass only the header block, so
/// a body line that looks like a header cannot be miscounted.
fn content_length(headers: &str) -> usize {
    headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if !name.eq_ignore_ascii_case("content-length") {
                return None;
            }
            value.trim().parse().ok()
        })
        .unwrap_or(0)
}

/// Read the full request (headers + `Content-Length` body) before
/// answering. Replying while the client is still writing its body can RST
/// the connection, which surfaces client-side as a spurious read error.
fn read_request(s: &mut std::net::TcpStream) {
    let mut req = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = s.read(&mut buf) {
        if n == 0 {
            break;
        }
        req.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&req);
        let done = match text.find("\r\n\r\n") {
            Some(h) => req.len() >= h + 4 + content_length(&text[..h]),
            None => false,
        };
        if done || req.len() > 1_048_576 {
            break;
        }
    }
}

fn serve_json(body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            read_request(&mut s);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    format!("http://{addr}")
}

fn serve_chat() -> String {
    serve_json(r#"{"choices":[{"message":{"content":"Prefer uv over pip in this repo"}}]}"#)
}

fn serve_responses() -> String {
    serve_json(r#"{"output_text":"Prefer uv over pip in this repo"}"#)
}

#[test]
fn extract_against_stub_remembers() {
    let db = tmp_db();
    let url = serve_chat();
    let out = Command::new(bin())
        .args([
            "extract",
            "--json",
            "--provider",
            "openai-compatible",
            "--model",
            "stub-fast",
            "--base-url",
            &url,
            "--text",
            "we should use uv not pip",
        ])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-extract-key")
        .env_remove("ANAMN_KEY")
        .env("ANAMN_LLM_API_KEY", "stub-key")
        .output()
        .expect("extract");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let env: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("json");
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["body"], "Prefer uv over pip in this repo");
    let _ = std::fs::remove_file(&db);
}

#[test]
fn extract_muse_responses_stub_remembers() {
    let db = tmp_db();
    let url = serve_responses();
    let out = Command::new(bin())
        .args([
            "extract",
            "--json",
            "--provider",
            "opencode-zen",
            "--model",
            "muse-spark-1.3-contributor-free",
            "--base-url",
            &url,
            "--text",
            "we should use uv not pip",
        ])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-extract-key")
        .env_remove("ANAMN_KEY")
        .env("OPENCODE_API_KEY", "stub-key")
        .output()
        .expect("extract");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let env: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("json");
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["body"], "Prefer uv over pip in this repo");
    let _ = std::fs::remove_file(&db);
}

#[test]
fn remember_works_without_llm_env() {
    let db = tmp_db();
    let out = Command::new(bin())
        .args(["remember", "--json", "--text", "no llm needed here"])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-extract-key")
        .env_remove("ANAMN_KEY")
        .env_remove("OPENCODE_API_KEY")
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ANAMN_LLM_API_KEY")
        .output()
        .expect("remember");
    assert!(out.status.success());
    let _ = std::fs::remove_file(&db);
}

#[test]
fn config_path_prints_xdg() {
    let cfg = common::dir("anamn-cfg");
    let out = Command::new(bin())
        .args(["config-path", "--json"])
        .env("XDG_CONFIG_HOME", &cfg)
        .output()
        .expect("config-path");
    assert!(out.status.success());
    let env: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("json");
    let path = env["data"]["path"].as_str().unwrap();
    assert!(path.contains("anamn"));
    assert!(path.ends_with("config.toml"));
}

#[test]
fn extract_note_file_against_stub_remembers() {
    let db = tmp_db();
    let url = serve_chat();
    let note_dir = common::dir("anamn-ext-note");
    std::fs::create_dir_all(&note_dir).unwrap();
    let note_path = note_dir.join("decision.md");
    std::fs::write(
        &note_path,
        "# Decision\n> TL;DR: use uv\n\nFull details here.\n",
    )
    .unwrap();

    let out = Command::new(bin())
        .args([
            "extract",
            "--json",
            "--provider",
            "openai-compatible",
            "--model",
            "stub-fast",
            "--base-url",
            &url,
            "--file",
            note_path.to_str().unwrap(),
        ])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-extract-key")
        .env_remove("ANAMN_KEY")
        .env("ANAMN_LLM_API_KEY", "stub-key")
        .output()
        .expect("extract note");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let env: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("json");
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["body"], "Prefer uv over pip in this repo");

    // Both --text and --file together is rejected
    let out_err = Command::new(bin())
        .args([
            "extract",
            "--json",
            "--text",
            "some text",
            "--file",
            note_path.to_str().unwrap(),
        ])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-extract-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("extract conflict");
    assert!(!out_err.status.success());

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&note_dir);
}

/// P1a (#182): an LLM call to a cleartext non-loopback base is refused
/// before any request — with or without a key configured. The payload
/// (memory text, user prompt) must not leave the machine in the clear.
fn extract_to(
    db: &std::path::Path,
    base_url: &str,
    key: Option<&str>,
    dry_run: bool,
    text: &str,
) -> std::process::Output {
    let mut cmd = Command::new(bin());
    cmd.args([
        "extract",
        "--json",
        "--provider",
        // `ollama` needs no key, so the keyless path reaches the transport
        // guard instead of stopping at the credential check.
        if key.is_some() {
            "openai-compatible"
        } else {
            "ollama"
        },
        "--model",
        "stub-fast",
        "--base-url",
        base_url,
        "--text",
        text,
    ])
    .env("ANAMN_DB", db)
    .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
    .env("ANAMN_TEST_KEY", "wp-extract-key")
    .env_remove("ANAMN_KEY")
    .env_remove("ANAMN_LLM_API_KEY")
    .env_remove("ANAMN_EXTRACT_ALLOW_HOSTS");
    if dry_run {
        cmd.arg("--dry-run");
    }
    if let Some(k) = key {
        cmd.env("ANAMN_LLM_API_KEY", k);
    }
    cmd.output().expect("extract")
}

/// The input every non-empty case uses.
const EXTRACT_TEXT: &str = "we should use uv not pip";

fn assert_refused_cleartext(base_url: &str, key: Option<&str>) {
    let db = tmp_db();
    let started = std::time::Instant::now();
    let out = extract_to(&db, base_url, key, false, EXTRACT_TEXT);
    let elapsed = started.elapsed();
    assert!(
        !out.status.success(),
        "cleartext remote base must be refused: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    // `--json` puts the failure envelope on stdout (nothing on stderr).
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let env: serde_json::Value = serde_json::from_str(&stdout).expect("error envelope");
    // The shared transport guard fires inside `complete`, so the caller's
    // documented namespace code applies (`extract-error` here; reflect and
    // maintain label their own calls the same way) with exit 1.
    assert_eq!(env["error"]["code"], "extract-error");
    let msg = env["error"]["message"].as_str().expect("message");
    assert!(
        msg.contains("non-loopback"),
        "message names the rule: {msg}"
    );
    assert!(msg.contains("https://"), "message names the fix: {msg}");
    // 198.51.100.7 is TEST-NET-2: a real attempt would sit on the 30s
    // request timeout. The guard must fail fast instead.
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "guard must fail before any request, took {elapsed:?}"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn refuses_non_loopback_http_keyless() {
    assert_refused_cleartext("http://198.51.100.7", None);
}

/// Regression guard: the keyed case was already refused before P1a
/// (`config.rs` rejected cleartext when an API key was set), so this
/// test alone would pass against the unfixed code. The discriminating
/// case is `refuses_non_loopback_http_keyless` below.
#[test]
fn refuses_non_loopback_http_with_key() {
    assert_refused_cleartext("http://198.51.100.7", Some("stub-key"));
}

/// #262: the `--dry-run` preview runs the same transport guard as the real
/// call. Before the fix the preview printed a POST that the call then
/// refused (`extract.rs:48` previewed, `:38` guarded), so a preview of a
/// refused transport promised a payload that must never leave the machine.
/// The parity is asserted on the failure *code and message*, so the preview
/// can only pass by refusing exactly where the call refuses.
#[test]
fn dry_run_refuses_the_transport_the_call_refuses() {
    let db = tmp_db();
    let started = std::time::Instant::now();
    let preview = extract_to(&db, "http://198.51.100.7:11434", None, true, EXTRACT_TEXT);
    let preview_elapsed = started.elapsed();
    assert!(
        !preview.status.success(),
        "a preview of a refused transport must exit non-zero: {}",
        String::from_utf8_lossy(&preview.stdout)
    );
    let preview_env: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&preview.stdout)).expect("error envelope");
    assert_eq!(preview_env["error"]["code"], "extract-error");
    let preview_msg = preview_env["error"]["message"].as_str().expect("message");
    assert!(
        preview_msg.contains("refused"),
        "the refusal names the transport class: {preview_msg}"
    );

    let call = extract_to(&db, "http://198.51.100.7:11434", None, false, EXTRACT_TEXT);
    assert!(!call.status.success(), "the call refuses this transport");
    let call_env: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&call.stdout)).expect("error envelope");
    // Parity, not similarity: same code, same message.
    assert_eq!(
        preview_env["error"]["code"], call_env["error"]["code"],
        "preview and call must report the same code"
    );
    assert_eq!(
        preview_env["error"]["message"], call_env["error"]["message"],
        "preview and call must report the same refusal"
    );
    // The preview must refuse before dialling TEST-NET-2 (a real attempt
    // would sit on the 30s request timeout).
    assert!(
        preview_elapsed < std::time::Duration::from_secs(5),
        "preview must refuse before any request, took {preview_elapsed:?}"
    );
    let _ = std::fs::remove_file(&db);
}

/// #340: a tailnet host named in `[extract] allow_hosts` is accepted over
/// cleartext as `tailnet`; an unlisted one is refused as before, and an entry
/// outside 100.64.0.0/10 is a config error rather than a silent widening. The
/// preview never dials (TEST-NET-free: the dry run sends nothing).
#[test]
fn allow_hosts_admits_a_listed_tailnet_host() {
    let db = tmp_db();
    let cfg = db.with_extension("cfg").join("anamn");
    std::fs::create_dir_all(&cfg).expect("cfg dir");
    let toml = cfg.join("config.toml");
    std::fs::write(&toml, "[extract]\nallow_hosts = [\"100.110.92.31\"]\n").expect("config");

    let out = extract_to(
        &db,
        "http://100.110.92.31:11434/v1",
        None,
        true,
        EXTRACT_TEXT,
    );
    let env: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("envelope");
    assert!(out.status.success(), "{env}");
    assert_eq!(env["data"]["transport"], "tailnet", "{env}");

    let out = extract_to(
        &db,
        "http://100.110.92.32:11434/v1",
        None,
        true,
        EXTRACT_TEXT,
    );
    assert!(!out.status.success(), "an unlisted tailnet host is refused");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("transport: refused"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    std::fs::write(&toml, "[extract]\nallow_hosts = [\"198.51.100.7\"]\n").expect("config");
    let out = extract_to(&db, "http://198.51.100.7/v1", None, true, EXTRACT_TEXT);
    assert!(!out.status.success(), "a public host is never allowed");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("not a tailnet address"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let _ = std::fs::remove_dir_all(db.with_extension("cfg"));
    let _ = std::fs::remove_file(&db);
}

/// #340: `ANAMN_EXTRACT_ALLOW_HOSTS` replaces the file's list (comma
/// separated, spaces trimmed), and a bad entry there is the same config error.
#[test]
fn allow_hosts_env_replaces_the_file_list() {
    let db = tmp_db();
    let cfg = db.with_extension("cfg").join("anamn");
    std::fs::create_dir_all(&cfg).expect("cfg dir");
    std::fs::write(
        cfg.join("config.toml"),
        "[extract]\nallow_hosts = [\"100.64.0.9\"]\n",
    )
    .expect("config");
    let preview = |base: &str, env: &str| {
        let out = Command::new(bin())
            .args([
                "extract",
                "--json",
                "--dry-run",
                "--provider",
                "ollama",
                "--model",
                "m",
                "--base-url",
                base,
                "--text",
                EXTRACT_TEXT,
            ])
            .env("ANAMN_DB", &db)
            .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
            .env("ANAMN_TEST_KEY", "wp-extract-key")
            .env("ANAMN_EXTRACT_ALLOW_HOSTS", env)
            .env_remove("ANAMN_KEY")
            .env_remove("ANAMN_LLM_API_KEY")
            .output()
            .expect("extract");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
        )
    };
    let (ok, out) = preview("http://100.110.92.31/v1", " 100.110.92.31 , 100.64.0.1,");
    assert!(ok && out.contains("\"tailnet\""), "{out}");
    let (ok, out) = preview("http://100.64.0.9/v1", "100.110.92.31");
    assert!(
        !ok && out.contains("transport: refused"),
        "the env list replaces the file's: {out}"
    );
    let (ok, out) = preview("http://100.64.0.9/v1", "");
    assert!(
        ok && out.contains("\"tailnet\""),
        "an empty env value falls back to the file: {out}"
    );
    let (ok, out) = preview("https://api.example.com/v1", "mac-1");
    assert!(!ok && out.contains("not a tailnet address"), "{out}");
    let _ = std::fs::remove_dir_all(db.with_extension("cfg"));
    let _ = std::fs::remove_file(&db);
}

/// #262: the preview names the transport class it would use. `http://`
/// loopback and public `https://` are the two classes the guard accepts;
/// the loopback case must not dial (port 9 is closed, and a call would
/// fail there while the preview succeeds).
#[test]
fn dry_run_reports_the_transport_class_of_an_accepted_base() {
    let db = tmp_db();
    for (base_url, class) in [
        ("http://127.0.0.1:9/v1", "loopback"),
        ("https://api.example.com/v1", "public-tls"),
    ] {
        let out = extract_to(&db, base_url, None, true, EXTRACT_TEXT);
        assert!(
            out.status.success(),
            "{base_url}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let env: serde_json::Value =
            serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("envelope");
        assert_eq!(env["data"]["dry_run"], true);
        assert_eq!(
            env["data"]["transport"], class,
            "{base_url} must report its transport class"
        );
        assert_eq!(env["data"]["base_url"], base_url);
    }

    // The human line carries the same class, so a reader sees why the POST
    // is allowed without `--json`.
    let human = Command::new(bin())
        .args([
            "extract",
            "--dry-run",
            "--provider",
            "ollama",
            "--model",
            "stub-fast",
            "--base-url",
            "http://127.0.0.1:9/v1",
            "--text",
            "we should use uv not pip",
        ])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp-extract-key")
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_LLM_API_KEY")
        .output()
        .expect("extract preview");
    assert!(human.status.success());
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(
        stdout.contains("transport=loopback"),
        "human preview names the class: {stdout}"
    );
    assert!(
        stdout.contains("nothing sent"),
        "human preview still promises nothing is sent: {stdout}"
    );
    let _ = std::fs::remove_file(&db);
}

/// #262 review: an empty input is refused on both paths. The preview used to
/// print `input_chars: 0` and exit 0 ("nothing sent") while the same command
/// without `--dry-run` exited 1 — a second preview that promised work the call
/// never does. The base is a closed loopback port, so this also pins that the
/// emptiness check precedes any request.
#[test]
fn dry_run_refuses_an_empty_input_like_the_call() {
    let db = tmp_db();
    let preview = extract_to(&db, "http://127.0.0.1:9/v1", None, true, "   ");
    assert!(
        !preview.status.success(),
        "the preview must refuse an empty input: {}",
        String::from_utf8_lossy(&preview.stdout)
    );
    let preview_env: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&preview.stdout)).expect("error envelope");

    let call = extract_to(&db, "http://127.0.0.1:9/v1", None, false, "   ");
    assert!(!call.status.success(), "the call refuses an empty input");
    let call_env: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&call.stdout)).expect("error envelope");

    assert_eq!(
        preview_env["error"]["code"], call_env["error"]["code"],
        "preview and call must report the same code"
    );
    assert_eq!(
        preview_env["error"]["message"], call_env["error"]["message"],
        "preview and call must report the same refusal"
    );
    let message = preview_env["error"]["message"].as_str().expect("message");
    assert!(
        message.contains("must not be empty"),
        "the refusal names the rule: {message}"
    );
    let _ = std::fs::remove_file(&db);
}
