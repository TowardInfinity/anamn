//! P7 device CLI tests: accept auto-enroll on active allowlists,
//! enroll/devices/revoke round-trip, and 403 guidance on sync now.
//!
//! A stateful stub Worker routes /v1/devices + push/pull. Temp DBs are
//! unique per process; no real network beyond loopback.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-devices-{}-{}-{}.db",
        std::process::id(),
        n,
        tag
    ))
}

/// Stub P7 Worker with an in-memory allowlist. `initial` seeds members.
fn serve_devices(initial: Vec<String>) -> String {
    let members = Arc::new(Mutex::new(initial));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for incoming in listener.incoming().take(32) {
            let Ok(mut s) = incoming else { continue };
            // Read headers + Content-Length body (POST bodies can split).
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&req);
                let done = match text.find("\r\n\r\n") {
                    Some(h) => {
                        let len: usize = text
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("Content-Length:")
                                    .or_else(|| l.strip_prefix("content-length:"))
                                    .and_then(|v| v.trim().parse().ok())
                            })
                            .unwrap_or(0);
                        req.len() >= h + 4 + len
                    }
                    None => false,
                };
                if done || req.len() > 1_048_576 {
                    break;
                }
            }
            let req = String::from_utf8_lossy(&req).into_owned();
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

fn run(db: &PathBuf, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", "wp-devices-key")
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
