//! P7 device CLI tests: accept auto-enroll on active allowlists,
//! enroll/devices/revoke round-trip, and 403 guidance on sync now.
//!
//! A stateful stub Worker routes /v1/devices + push/pull. Temp DBs are
//! unique per process; no real network beyond loopback.

use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

mod common;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db(tag: &str) -> common::TempPath {
    common::file(&format!("anamn-devices-{tag}"))
}

/// Stub P7 Worker with an in-memory allowlist. `initial` seeds members.
fn serve_devices(initial: Vec<String>) -> String {
    let members = Arc::new(Mutex::new(initial));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for incoming in listener.incoming().take(32) {
            let Ok(mut s) = incoming else { continue };
            let req = common::read_request(&mut s);
            let line = req.lines().next().unwrap_or("").to_string();
            let body_after = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
            let mut members = members.lock().expect("lock");
            let (status, body) = if line.starts_with("GET /v1/devices") {
                let list = members
                    .iter()
                    .map(|d| format!(r#"{{"device_id":"{d}","approved_at":1}}"#))
                    .collect::<Vec<_>>()
                    .join(",");
                (200, format!(r#"{{"ok":true,"devices":[{list}]}}"#))
            } else if line.starts_with("POST /v1/devices") {
                let id = body_after
                    .split("\"device_id\"")
                    .nth(1)
                    .unwrap_or("")
                    .split('"')
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                if id.is_empty() {
                    (
                        400,
                        r#"{"ok":false,"error":{"code":"invalid"}}"#.to_string(),
                    )
                } else {
                    let fresh = !members.contains(&id);
                    if fresh {
                        members.push(id.clone());
                    }
                    (
                        200,
                        format!(r#"{{"ok":true,"enrolled":{fresh},"device_id":"{id}"}}"#),
                    )
                }
            } else if line.starts_with("DELETE /v1/devices") {
                let id = line
                    .split("device_id=")
                    .nth(1)
                    .unwrap_or("")
                    .split(&[' ', '&'][..])
                    .next()
                    .unwrap_or("")
                    .to_string();
                // Minimal percent-decoding for ULID ids (alphanumeric).
                let before = members.len();
                members.retain(|d| d != &id);
                let removed = members.len() < before;
                (
                    200,
                    format!(r#"{{"ok":true,"revoked":{removed},"device_id":"{id}"}}"#),
                )
            } else if line.starts_with("POST /v1/push") {
                (
                    200,
                    r#"{"ok":true,"accepted":1,"duplicates":0}"#.to_string(),
                )
            } else if line.starts_with("GET /v1/pull") {
                // Membership gate mirrors the real Worker.
                let device = line
                    .split("device=")
                    .nth(1)
                    .unwrap_or("")
                    .split(&[' ', '&'][..])
                    .next()
                    .unwrap_or("");
                if !members.is_empty() && !members.iter().any(|d| d == device) {
                    (
                        403,
                        r#"{"ok":false,"error":{"code":"unknown-device"}}"#.to_string(),
                    )
                } else {
                    (200, r#"{"ok":true,"events":[]}"#.to_string())
                }
            } else {
                (
                    404,
                    r#"{"ok":false,"error":{"code":"not-found"}}"#.to_string(),
                )
            };
            let resp = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    format!("http://{addr}")
}

fn run(db: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-devices-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("run anamn");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

fn envelope(stdout: &str) -> serde_json::Value {
    serde_json::from_str(stdout).expect("stdout must be the JSON envelope")
}

#[test]
fn accept_auto_enrolls_on_active_allowlist() {
    let db = tmp_db("accept");
    // Mailbox already enforcing with an unrelated keeper.
    let url = serve_devices(vec!["dev-other".to_string()]);
    let invite = format!("anamn-sync:1|{url}|toktok|keykeykey");
    let (code, out) = run(&db, &["init", "--sync", &invite, "--json"]);
    // init stores creds without probing; accept does the membership dance.
    assert_eq!(code, 0, "{out}");
    let (code, out) = run(&db, &["sync", "accept", &invite, "--json"]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["enrolled"], true);
    // This device now lists itself alongside the other keeper.
    let (code, out) = run(&db, &["sync", "devices", "--json"]);
    assert_eq!(code, 0, "{out}");
    let members = envelope(&out)["data"]["devices"]
        .as_array()
        .expect("devices")
        .clone();
    assert_eq!(members.len(), 2);
    let _ = std::fs::remove_file(&db);
}

#[test]
fn enroll_revoke_roundtrip_and_403_guidance() {
    let db = tmp_db("roundtrip");
    // A second keeper keeps the allowlist active after self-revoke.
    let url = serve_devices(vec!["dev-other".to_string()]);
    let invite = format!("anamn-sync:1|{url}|toktok|keykeykey");
    let (code, _) = run(&db, &["init", "--sync", &invite, "--json"]);
    assert_eq!(code, 0);
    // Allowlist already active (seeded keeper): this device not yet on it.
    let (code, out) = run(&db, &["sync", "devices", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["mode"], "allowlist");
    // Enroll activates the allowlist.
    let (code, out) = run(&db, &["sync", "enroll", "--json"]);
    assert_eq!(code, 0, "{out}");
    // Idempotent re-enroll.
    let (code, out) = run(&db, &["sync", "enroll", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["enrolled"], false);
    // Revoke self: next pull fails 403 with enroll guidance.
    let device = envelope(&out)["data"]["device_id"]
        .as_str()
        .expect("id")
        .to_string();
    let (code, out) = run(&db, &["sync", "revoke", &device, "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["revoked"], true);
    let (code, out) = run(&db, &["sync", "now", "--json"]);
    assert_ne!(code, 0);
    assert!(out.contains("not enrolled"), "{out}");
    let _ = std::fs::remove_file(&db);
}

/// Stub P7 Worker whose pull serves one encrypted create event.
fn serve_catchup(pull_b64: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for incoming in listener.incoming().take(16) {
            let Ok(mut s) = incoming else { continue };
            let req = common::read_request(&mut s);
            let line = req.lines().next().unwrap_or("").to_string();
            let (status, body) = if line.starts_with("GET /v1/devices") {
                (200, r#"{"ok":true,"devices":[]}"#.to_string())
            } else if line.starts_with("GET /v1/pull") {
                (
                    200,
                    format!(
                        r#"{{"ok":true,"events":[{{"seq":1,"event_id":"evt-cu-1","device_id":"dev-seed","payload":"{pull_b64}"}}]}}"#
                    ),
                )
            } else {
                (
                    404,
                    r#"{"ok":false,"error":{"code":"not-found"}}"#.to_string(),
                )
            };
            let resp = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    format!("http://{addr}")
}

#[test]
fn catch_up_pulls_http_tail_after_snapshot() {
    let seed = tmp_db("cu-seed");
    let fresh = tmp_db("cu-fresh");
    // Seed device with one row; snapshot it.
    let (code, _) = run(&seed, &["init", "--json"]);
    assert_eq!(code, 0);
    let (code, _) = run(
        &seed,
        &["remember", "--json", "--text", "catchup snap wisteria"],
    );
    assert_eq!(code, 0);
    let snap = seed.with_extension("age");
    let (code, _) = run(
        &seed,
        &[
            "sync",
            "snapshot",
            "--json",
            "--out",
            snap.to_str().expect("path"),
        ],
    );
    assert_eq!(code, 0);
    // Encrypted tail event the stub serves (decryptable with the test key).
    let event = serde_json::json!({
        "event_id": "evt-cu-1",
        "memory_id": "mem-cu-tail-1",
        "body": "catchup tail wisteria",
        "facets": ["project"],
        "tags": [],
        "provenance": null,
        "valid_from": null,
        "valid_to": null,
        "origin": "dev-seed",
        "created_at": 1,
        "op": "create",
    });
    let cipher = anamn_core::portable::encrypt_blob(
        &serde_json::to_vec(&event).expect("encode"),
        "wp-devices-key",
    )
    .expect("encrypt");
    use base64::Engine;
    let url = serve_catchup(base64::engine::general_purpose::STANDARD.encode(cipher));
    // Fresh device: creds stored via invite (catch-up reads stored
    // creds, never env), then catch up over HTTP: snapshot import +
    // tail pull converge.
    let invite = format!("anamn-sync:1|{url}|tok|wp-devices-key");
    let (code, _) = run(&fresh, &["init", "--json", "--sync", &invite]);
    assert_eq!(code, 0);
    let out = Command::new(bin())
        .args([
            "sync",
            "catch-up",
            "--json",
            "--from",
            snap.to_str().expect("path"),
            "--mailbox",
            &url,
        ])
        .env("ANAMN_DB", &fresh)
        .env("XDG_CONFIG_HOME", fresh.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-devices-key")
        .env_remove("ANAMN_KEY")
        .env("ANAMN_MAILBOX_TOKEN", "tok")
        .env("ANAMN_MAILBOX_KEY", "wp-devices-key")
        .output()
        .expect("catch-up");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let env = envelope(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(env["data"]["imported"], 1);
    assert_eq!(env["data"]["applied"], 1);
    let (code, out) = run(&fresh, &["search", "--json", "wisteria"]);
    assert_eq!(code, 0);
    assert_eq!(envelope(&out)["data"].as_array().expect("hits").len(), 2);
    for p in [&seed, &fresh] {
        let _ = std::fs::remove_file(p);
    }
    let _ = std::fs::remove_file(&snap);
}

/// #384: `sync accept -` reads the invite from stdin, so the command the
/// dash shows (`… sync accept - < FILE`) never puts the mailbox key in argv.
#[test]
fn accept_reads_the_invite_from_stdin() {
    use std::io::Write as _;
    let db = tmp_db("accept-stdin");
    let url = serve_devices(vec!["dev-other".to_string()]);
    let invite = format!("anamn-sync:1|{url}|toktok|keykeykey");
    let (code, out) = run(&db, &["init", "--json"]);
    assert_eq!(code, 0, "{out}");
    let mut child = Command::new(bin())
        .args(["sync", "accept", "-", "--json"])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-devices-key")
        .env_remove("ANAMN_KEY")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn accept");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{invite}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(envelope(&stdout)["data"]["enrolled"], true);
    let (code, out) = run(&db, &["sync", "status", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["url"], url.as_str());
    let _ = std::fs::remove_file(&db);
}
