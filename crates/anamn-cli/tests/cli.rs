//! WP1 CLI tests: JSON envelope, exit codes, and the full
//! remember/get/search/conflict/resolve flow against a temp DB.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a cargo test -p anamn-cli`
//!
//! NOTE: `cli_flow` mutates process env, so it is the only test here that
//! touches `ANAMN_DB` / `ANAMN_TEST_KEY`.

use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-cli-{}-{}.db", std::process::id(), n))
}

fn run(db: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .output()
        .expect("run anamn");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn envelope(stdout: &str) -> serde_json::Value {
    serde_json::from_str(stdout).expect("stdout must be the JSON envelope")
}

/// Stub mailbox answering pull with an empty event page. Accepts two
/// connections (accept probe, then sync now).
fn serve_empty_pull() -> String {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for incoming in listener.incoming().take(4) {
            let Ok(mut s) = incoming else { continue };
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf);
            let body = r#"{"events":[]}"#;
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
fn cli_flow_remember_get_search_conflict_resolve() {
    let db = tmp_db();
    let saved_db = std::env::var("ANAMN_DB").ok();
    let saved_key = std::env::var("ANAMN_TEST_KEY").ok();

    // remember with two facets
    let (code, out, _) = run(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "cli flow wisteria quartet",
            "--facet",
            "project",
            "--facet",
            "tech",
        ],
    );
    assert_eq!(code, 0, "remember must exit 0");
    let env = envelope(&out);
    assert_eq!(env["ok"], true);
    assert_eq!(env["schema"], 1);
    let id = env["data"]["id"].as_str().expect("data.id").to_string();

    // get shows both facets
    let (code, out, _) = run(&db, &["get", "--json", &id]);
    assert_eq!(code, 0);
    let env = envelope(&out);
    assert_eq!(
        env["data"]["facets"],
        serde_json::json!(["project", "tech"])
    );

    // search finds it via FTS
    let (code, out, _) = run(&db, &["search", "--json", "wisteria"]);
    assert_eq!(code, 0);
    let env = envelope(&out);
    assert_eq!(env["data"].as_array().unwrap().len(), 1);

    // second write, same id: conflict payload, still exit 0, no overwrite
    let (code, out, _) = run(
        &db,
        &[
            "remember",
            "--json",
            "--id",
            &id,
            "--text",
            "rival claim from cli",
        ],
    );
    assert_eq!(code, 0);
    let env = envelope(&out);
    assert_eq!(env["data"]["status"], "conflict");
    let conflict_id = env["data"]["conflict"]["id"]
        .as_str()
        .expect("conflict id")
        .to_string();

    let (code, out, _) = run(&db, &["get", "--json", &id]);
    assert_eq!(code, 0);
    assert_eq!(envelope(&out)["data"]["body"], "cli flow wisteria quartet");

    // resolve preferring the attempt promotes it to v2
    let (code, out, _) = run(
        &db,
        &["resolve", "--json", &conflict_id, "--prefer", &conflict_id],
    );
    assert_eq!(code, 0);
    let env = envelope(&out);
    assert_eq!(env["data"]["version"], 2);
    assert_eq!(env["data"]["body"], "rival claim from cli");

    // history shows both versions
    let (code, out, _) = run(&db, &["history", "--json", &id]);
    assert_eq!(code, 0);
    assert_eq!(
        envelope(&out)["data"]["versions"].as_array().unwrap().len(),
        2
    );

    // get on a missing id: exit 1 with not-found envelope
    let (code, out, _) = run(&db, &["get", "--json", "no-such-id"]);
    assert_eq!(code, 1);
    let env = envelope(&out);
    assert_eq!(env["ok"], false);
    assert_eq!(env["schema"], 1);
    assert_eq!(env["error"]["code"], "not-found");

    // usage error: exit 2
    let (code, _, _) = run(&db, &["remember", "--json"]);
    assert_eq!(code, 2);

    match saved_db {
        Some(v) => std::env::set_var("ANAMN_DB", v),
        None => std::env::remove_var("ANAMN_DB"),
    }
    match saved_key {
        Some(v) => std::env::set_var("ANAMN_TEST_KEY", v),
        None => std::env::remove_var("ANAMN_TEST_KEY"),
    }
    let _ = std::fs::remove_file(&db);
}

#[test]
fn remember_help_works() {
    let out = Command::new(bin())
        .args(["remember", "--help"])
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.contains("--text"));
    assert!(text.contains("--facet"));
}

#[test]
fn key_rekey_then_old_key_fails() {
    let db = tmp_db();
    let (code, _, _) = run(&db, &["remember", "--text", "rekey cli magma lantern"]);
    assert_eq!(code, 0);

    let out = Command::new(bin())
        .args(["key", "rekey", "--json"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .env("ANAMN_REKEY", "wp1-cli-new")
        .output()
        .expect("key rekey");
    assert!(
        out.status.success(),
        "rekey stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        !stdout.contains("wp1-cli-new"),
        "must never print the new key"
    );
    let env = envelope(&stdout);
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["rekeyed"], true);

    let (code, _, _) = run(&db, &["search", "--json", "magma"]);
    assert_ne!(code, 0, "old ANAMN_TEST_KEY must fail after rekey");

    let out = Command::new(bin())
        .args(["search", "--json", "magma"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp1-cli-new")
        .output()
        .expect("search with new key");
    assert!(out.status.success());
    let env = envelope(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"].as_array().unwrap().len(), 1);
    let _ = std::fs::remove_file(&db);
}

#[test]
fn doctor_reports_resolved_env_key_source() {
    let db = tmp_db();
    let (code, out, _) = run(&db, &["doctor", "--json"]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["key_source"], serde_json::json!("env"));
    let _ = std::fs::remove_file(&db);
}

#[test]
fn key_status_reports_env_source_without_values() {
    let db = tmp_db();
    let out = Command::new(bin())
        .args(["key", "status", "--json"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .output()
        .expect("key status");
    assert!(out.status.success());
    let env = envelope(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["env_present"], true);
    assert_eq!(env["data"]["source"], serde_json::json!("env"));
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("wp1-cli-key"),
        "status must never print the key"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn key_status_missing_without_env_or_store() {
    let db = tmp_db();
    let out = Command::new(bin())
        .args(["key", "status", "--json"])
        .env("ANAMN_DB", &db)
        .env_remove("ANAMN_TEST_KEY")
        .output()
        .expect("key status");
    // status never fails: it reports missing instead.
    assert!(out.status.success());
    let env = envelope(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(env["data"]["source"], serde_json::json!("missing"));
    let _ = std::fs::remove_file(&db);
}

#[test]
fn key_set_refuses_piped_stdin() {
    let db = tmp_db();
    let mut child = Command::new(bin())
        .args(["key", "set", "--json"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("key set");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"piped-key\n")
        .expect("write");
    let out = child.wait_with_output().expect("wait");
    assert!(!out.status.success());
    let env = envelope(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(env["ok"], false);
    assert_eq!(env["error"]["code"], serde_json::json!("invalid"));
    let _ = std::fs::remove_file(&db);
}

#[test]
fn sync_accept_probes_then_stores_invite() {
    let db = tmp_db();
    let url = serve_empty_pull();
    let invite = format!("anamn-sync:1|{url}|tokentoken|payloadkey");
    let out = Command::new(bin())
        .args(["sync", "accept", &invite, "--json"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .output()
        .expect("sync accept");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let env = envelope(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["enabled"], true);
    assert_eq!(env["data"]["url"], url);
    assert_eq!(env["data"]["watermark_reset"], true);
    let (code, out, _) = run(&db, &["sync", "status", "--json"]);
    assert_eq!(code, 0);
    let env = envelope(&out);
    assert_eq!(env["data"]["enabled"], true);
    let _ = std::fs::remove_file(&db);
}

#[test]
fn sync_accept_bad_invite_keeps_old_creds() {
    let db = tmp_db();
    let url = serve_empty_pull();
    let good = format!("anamn-sync:1|{url}|tokentoken|payloadkey");
    let (code, _, _) = run(&db, &["sync", "accept", &good, "--json"]);
    assert_eq!(code, 0);
    let bad = "anamn-sync:1|http://127.0.0.1:1|tokentoken|payloadkey";
    let (code, out, _) = run(&db, &["sync", "accept", bad, "--json"]);
    assert_ne!(code, 0, "dead mailbox probe must fail");
    let env = envelope(&out);
    assert_eq!(env["ok"], false);
    let (code, out, _) = run(&db, &["sync", "status", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(envelope(&out)["data"]["url"], url);
    let _ = std::fs::remove_file(&db);
}

#[test]
fn init_without_sync_stays_local() {
    let db = tmp_db();
    let (code, out, _) = run(&db, &["init", "--json"]);
    assert_eq!(code, 0, "init must exit 0");
    let env = envelope(&out);
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["sync_enabled"], false);
    assert!(env["data"]["device_id"].as_str().unwrap().len() > 8);
    let _ = std::fs::remove_file(&db);
}

#[test]
fn init_with_invite_enables_sync() {
    let db = tmp_db();
    let invite = "anamn-sync:1|https://anamn-mailbox.example.workers.dev|tokentoken|payloadkey";
    let out = Command::new(bin())
        .args(["init", "--sync", invite, "--json"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .output()
        .expect("init --sync");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let env = envelope(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(env["data"]["sync_enabled"], true);
    assert_eq!(
        env["data"]["url"],
        "https://anamn-mailbox.example.workers.dev"
    );
    let _ = std::fs::remove_file(&db);
}
