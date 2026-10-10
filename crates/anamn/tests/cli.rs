//! WP1 CLI tests: JSON envelope, exit codes, and the full
//! remember/get/search/conflict/resolve flow against a temp DB.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a cargo test -p anamn`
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
    std::env::temp_dir().join(format!("anamn-{}-{}.db", std::process::id(), n))
}

fn run(db: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        // Strip harness env so shell-exported ANAMN_HARNESS/ANAMN_SESSION
        // cannot promote bare rows into agent tiers and break tier-order
        // assertions (e.g. export_md_as_of_and_prefer_flags).
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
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
        // Isolate from the real login keychain: without this, a genuine
        // `anamn`/`default` entry reports source=os-keystore, not missing.
        .env("ANAMN_TEST_KEYSTORE", "off")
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

#[test]
fn export_md_as_of_and_prefer_flags() {
    let db = tmp_db();
    // Seed: one bare row, one claude row.
    let (code, out, _) = run(
        &db,
        &["remember", "--json", "--text", "t2cli alpha wisteria"],
    );
    assert_eq!(code, 0);
    let a = envelope(&out)["data"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let (code, out, _) = run(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "t2cli beta wisteria",
            "--harness",
            "claude",
        ],
    );
    assert_eq!(code, 0);
    let b = envelope(&out)["data"]["id"]
        .as_str()
        .expect("id")
        .to_string();

    // export-md to stdout contains both bodies, id-ordered.
    let (code, out, _) = run(&db, &["export-md"]);
    assert_eq!(code, 0);
    assert!(out.contains("t2cli alpha wisteria"), "{out}");
    assert!(out.contains("t2cli beta wisteria"), "{out}");
    let mut ids = [a.clone(), b.clone()];
    ids.sort();
    assert!(
        out.find(&ids[0]).expect("first") < out.find(&ids[1]).expect("second"),
        "ORDER BY id"
    );
    // --json needs --out, like encrypted export.
    let (code, out, _) = run(&db, &["export-md", "--json"]);
    assert_ne!(code, 0);
    assert!(out.contains("--json needs --out"), "{out}");
    // --out writes a file and reports.
    let md_path = db.with_extension("md");
    let (code, out, _) = run(
        &db,
        &[
            "export-md",
            "--json",
            "--out",
            md_path.to_str().expect("path"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["format"], "memory-md");
    assert_eq!(env["data"]["memories"], 2);
    let text = std::fs::read_to_string(&md_path).expect("read md");

    // Link the pair; the projection shows the edge.
    let (code, _, _) = run(&db, &["link", &a, &b, "--json"]);
    assert_eq!(code, 0);
    let (code, out, _) = run(&db, &["export-md"]);
    assert_eq!(code, 0);
    assert!(out.contains(&format!("linked: {b} [relates:out]")), "{out}");

    // search --as-of before the link-era still works (time filter, not edge filter).
    let (code, out, _) = run(&db, &["search", "--json", "t2cli"]);
    assert_eq!(code, 0);
    assert_eq!(envelope(&out)["data"].as_array().expect("hits").len(), 2);
    // Far-past as-of finds nothing (both rows younger).
    let (code, out, _) = run(&db, &["search", "--json", "--as-of", "1", "t2cli"]);
    assert_eq!(code, 0);
    assert_eq!(envelope(&out)["data"].as_array().expect("hits").len(), 0);
    // history --as-of far past is not-found.
    let (code, out, _) = run(&db, &["history", "--json", "--as-of", "1", &a]);
    assert_ne!(code, 0);
    assert!(out.contains("not-found"), "{out}");
    // --prefer-harness keeps tiers: bare user row first, claude preferred within agent tier.
    let (code, out, _) = run(
        &db,
        &["search", "--json", "--prefer-harness", "claude", "t2cli"],
    );
    assert_eq!(code, 0);
    let hits = envelope(&out)["data"].as_array().expect("hits").clone();
    assert_eq!(hits[0]["id"], a);
    assert!(text.contains("t2cli alpha wisteria"), "md file content");
    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_file(&md_path);
}

#[test]
fn search_json_reports_total_and_truncation_and_pages() {
    // #65: the 50-row cap was silent. The envelope must expose the full
    // match count and a truncation flag, and --limit/--offset must page.
    let db = tmp_db();
    for i in 0..60 {
        let (code, out, err) = run(
            &db,
            &[
                "remember",
                "--json",
                "--text",
                &format!("truncprobe token {i}"),
            ],
        );
        assert_eq!(code, 0, "remember {i}: {out}{err}");
    }

    // Default page: capped at 50, but the envelope reports 60 total.
    let (code, out, _) = run(&db, &["search", "--json", "truncprobe"]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"].as_array().expect("hits").len(), 50);
    assert_eq!(env["total"], serde_json::json!(60));
    assert_eq!(env["truncated"], serde_json::json!(true));

    // --offset pages past the cap and reaches the remaining rows.
    let (code, out, _) = run(&db, &["search", "--json", "--offset", "50", "truncprobe"]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"].as_array().expect("hits").len(), 10);
    assert_eq!(env["total"], serde_json::json!(60));
    assert_eq!(env["truncated"], serde_json::json!(false));

    // --limit narrows the page without losing the total.
    let (code, out, _) = run(&db, &["search", "--json", "--limit", "3", "truncprobe"]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"].as_array().expect("hits").len(), 3);
    assert_eq!(env["total"], serde_json::json!(60));
    assert_eq!(env["truncated"], serde_json::json!(true));

    // `search *` keeps returning the whole live set (unchanged contract).
    let (code, out, _) = run(&db, &["search", "--json", "*"]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"].as_array().expect("hits").len(), 60);
    assert_eq!(env["total"], serde_json::json!(60));
    assert_eq!(env["truncated"], serde_json::json!(false));

    // Human output carries the same contract, not just the JSON envelope.
    let (code, out, _) = run(&db, &["search", "truncprobe"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("(showing 50 of 60; page with --offset/--limit)"),
        "{out}"
    );

    // A complete final page prints no notice.
    let (code, out, _) = run(&db, &["search", "--offset", "50", "truncprobe"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        out.lines().filter(|l| l.contains("token")).count(),
        10,
        "{out}"
    );
    assert!(!out.contains("showing"), "{out}");

    // Past the end: still say how many matches exist in total.
    let (code, out, _) = run(&db, &["search", "--offset", "60", "truncprobe"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("no matches"), "{out}");
    assert!(
        out.contains("(no rows at offset 60; 60 matches total; page with --offset/--limit)"),
        "{out}"
    );

    let _ = std::fs::remove_file(&db);
}

#[test]
fn remember_scrub_redacts_blocks_and_is_off_by_default() {
    let db = tmp_db();
    let secret = format!("ghp_{}", "a".repeat(24));

    // No flag: stored verbatim, no scrubbed key.
    let (code, out, _) = run(
        &db,
        &["remember", "--json", "--text", &format!("key {secret} end")],
    );
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert!(env.get("scrubbed").is_none(), "no flag => no scrubbed key");
    let id = env["data"]["id"].as_str().unwrap().to_string();
    let (code, out, _) = run(&db, &["get", "--json", &id]);
    assert_eq!(code, 0);
    assert!(envelope(&out)["data"]["body"]
        .as_str()
        .unwrap()
        .contains(secret.as_str()));

    // --scrub (default redact): marker stored, raw secret gone, label reported.
    let (code, out, _) = run(
        &db,
        &[
            "remember",
            "--json",
            "--scrub",
            "--text",
            &format!("key {secret} end"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["scrubbed"], serde_json::json!(["github"]));
    let id2 = env["data"]["id"].as_str().unwrap().to_string();
    let (code, out, _) = run(&db, &["get", "--json", &id2]);
    assert_eq!(code, 0);
    let body = envelope(&out)["data"]["body"].as_str().unwrap().to_string();
    assert!(body.contains("[redacted:github]"), "{body}");
    assert!(!body.contains(secret.as_str()), "{body}");

    // --scrub=block: non-zero, nothing written, label not secret.
    let (code, out, _) = run(
        &db,
        &[
            "remember",
            "--json",
            "--scrub=block",
            "--text",
            &format!("key {secret} x"),
        ],
    );
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("github"), "{out}");
    assert!(
        !out.contains(secret.as_str()),
        "must not echo the secret: {out}"
    );

    // The refused write and the bad mode both left the store untouched:
    // exactly the verbatim row and the redacted row exist.
    let (code, out, _) = run(&db, &["search", "--json", "*"]);
    assert_eq!(code, 0, "{out}");
    let rows = envelope(&out)["data"].as_array().expect("rows").len();
    assert_eq!(rows, 2, "block must write nothing: {out}");

    // Unknown mode is a clean usage error.
    let (code, _, _) = run(&db, &["remember", "--json", "--scrub=bogus", "--text", "x"]);
    assert_ne!(code, 0);

    let _ = std::fs::remove_file(&db);
}
