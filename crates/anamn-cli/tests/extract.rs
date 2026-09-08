//! Extract talks to a local stub. remember/search never need LLM env.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-ex-{}-{}.db", std::process::id(), n))
}

fn serve_chat() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let mut buf = [0u8; 8192];
            let _ = s.read(&mut buf);
            let body = r#"{"choices":[{"message":{"content":"Prefer uv over pip in this repo"}}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    format!("http://{addr}")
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
        .env("ANAMN_TEST_KEY", "wp-extract-key")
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
fn remember_works_without_llm_env() {
    let db = tmp_db();
    let out = Command::new(bin())
        .args(["remember", "--json", "--text", "no llm needed here"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp-extract-key")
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
    let cfg = std::env::temp_dir().join(format!("anamn-cfg-{}", std::process::id()));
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
