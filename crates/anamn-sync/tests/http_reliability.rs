//! WP22: dead HTTP mailbox and 429 keep the local outbox.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use anamn_core::store::{NewMemory, Store, WriteResult};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_db(tag: &str) -> std::path::PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-http-{}-{}-{}.db",
        std::process::id(),
        n,
        tag
    ))
}

fn remember(store: &mut Store, body: &str) {
    match store
        .remember(NewMemory {
            body: body.to_string(),
            facets: vec!["project".to_string()],
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(_) => {}
        WriteResult::Conflict(_) => panic!("conflict"),
    }
}

fn serve(status: u16, body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    format!("http://{addr}")
}

/// Stub mailbox routing by path: push ok, pull returns one poison row then
/// one good row. Serves unlimited sequential connections.
fn serve_poison_pull(pull_body: String) -> String {
    use std::sync::Arc;
    let pull_body = Arc::new(pull_body);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        for incoming in listener.incoming().take(8) {
            let Ok(s) = incoming else { continue };
            let mut s = s;
            // Read the full request (headers + Content-Length body) so
            // large push bodies don't RST before we answer.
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
            let body = if req.starts_with("POST") {
                r#"{"ok":true}"#.to_string()
            } else {
                // Honor since= like the real Worker: only rows past it.
                let path = req.split_whitespace().nth(1).unwrap_or("");
                let since: i64 = path
                    .split("since=")
                    .nth(1)
                    .unwrap_or("0")
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse()
                    .unwrap_or(0);
                let all: serde_json::Value = serde_json::from_str(&pull_body).expect("pull json");
                let events: Vec<serde_json::Value> = all["events"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|e| e["seq"].as_i64().unwrap_or(0) > since)
                    .collect();
                serde_json::json!({"events": events}).to_string()
            };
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
fn poison_row_is_skipped_and_watermark_advances() {
    use anamn_core::portable::encrypt_blob;
    use anamn_core::store::SyncEvent;
    use base64::{engine::general_purpose::STANDARD as B64, Engine};

    let path = tmp_db("poison");
    let mut store = Store::open(&path, "wp22-key").expect("open");
    remember(&mut store, "poison survivor local kelp");

    let good = SyncEvent {
        event_id: "evt-good-1".to_string(),
        memory_id: "mem-remote-1".to_string(),
        body: "remote note poison survivor kelp".to_string(),
        facets: vec![],
        tags: vec![],
        provenance: None,
        valid_from: None,
        valid_to: None,
        origin: "device-remote".to_string(),
        created_at: 1,
        op: "create".to_string(),
        link_to: None,
        link_relation: None,
    };
    let cipher = encrypt_blob(
        &serde_json::to_vec(&good).expect("encode"),
        "mailbox-key-wp22",
    )
    .expect("encrypt");
    let misshapen = encrypt_blob(br#"{"foo":1}"#, "mailbox-key-wp22").expect("encrypt");
    let pull = serde_json::json!({
        "events": [
            {"seq": 1, "event_id": "evt-poison-1", "device_id": "device-evil",
             "payload": B64.encode(b"not age ciphertext")},
            {"seq": 2, "event_id": "evt-good-1", "device_id": "device-remote",
             "payload": B64.encode(cipher)},
            {"seq": 3, "event_id": "evt-shape-1", "device_id": "device-evil",
             "payload": B64.encode(misshapen)},
        ]
    })
    .to_string();
    let url = serve_poison_pull(pull);

    let (pushed, pulled, applied, skipped) =
        anamn_sync::http_sync_now(&mut store, &url, "tok", "mailbox-key-wp22")
            .expect("poison must not wedge sync");
    assert_eq!((pushed, pulled, applied, skipped), (1, 3, 1, 2));
    assert_eq!(store.pull_seq().expect("seq"), 3);
    assert!(
        store
            .search("poison survivor kelp")
            .expect("search")
            .iter()
            .any(|m| m.id == "mem-remote-1"),
        "good row behind poison must apply"
    );
    // Second run converges instead of re-hitting the poison row.
    let (pushed2, pulled2, applied2, skipped2) =
        anamn_sync::http_sync_now(&mut store, &url, "tok", "mailbox-key-wp22").expect("second run");
    assert_eq!((pushed2, applied2, skipped2), (0, 0, 0));
    assert!(pulled2 <= 2);
    drop(store);
    let _ = std::fs::remove_file(&path);
}
#[test]
fn dead_url_keeps_outbox() {
    let path = tmp_db("dead");
    let mut store = Store::open(&path, "wp22-key").expect("open");
    remember(&mut store, "dead url keeps outbox kelp");
    assert_eq!(store.outbox_pending().unwrap().len(), 1);
    let err =
        anamn_sync::http_sync_now(&mut store, "http://127.0.0.1:1", "tok", "mailbox-key-wp22")
            .expect_err("dead url");
    assert!(err.to_string().contains("http"), "{err}");
    assert_eq!(store.outbox_pending().unwrap().len(), 1);
    drop(store);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn http_429_keeps_outbox() {
    let path = tmp_db("429");
    let mut store = Store::open(&path, "wp22-key").expect("open");
    remember(&mut store, "quota exceeded keeps outbox");
    let url = serve(
        429,
        r#"{"ok":false,"error":{"code":"quota-exceeded","message":"x"}}"#,
    );
    let err =
        anamn_sync::http_sync_now(&mut store, &url, "tok", "mailbox-key-wp22").expect_err("429");
    assert!(
        err.to_string().contains("quota")
            || err.to_string().contains("429")
            || err.to_string().contains("sync-deferred"),
        "{err}"
    );
    assert_eq!(store.outbox_pending().unwrap().len(), 1);
    drop(store);
    let _ = std::fs::remove_file(&path);
}

/// P7 device registry against a routing stub: membership states,
/// enroll/revoke round-trips, and 403 mapping on push/pull.
fn serve_devices(mode: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        for incoming in listener.incoming().take(16) {
            let Ok(mut s) = incoming else { continue };
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf);
            let req = String::from_utf8_lossy(&buf).into_owned();
            let line = req.lines().next().unwrap_or("");
            let (status, body) = if line.starts_with("GET /v1/devices") {
                match mode {
                    // Pre-P7 worker: unknown route.
                    "legacy" => (
                        404,
                        r#"{"ok":false,"error":{"code":"not-found"}}"#.to_string(),
                    ),
                    "open" => (200, r#"{"ok":true,"devices":[]}"#.to_string()),
                    _ => (
                        200,
                        r#"{"ok":true,"devices":[{"device_id":"dev-keeper","approved_at":1}]}"#
                            .to_string(),
                    ),
                }
            } else if line.starts_with("POST /v1/devices") {
                (
                    200,
                    r#"{"ok":true,"enrolled":true,"device_id":"dev-keeper"}"#.to_string(),
                )
            } else if line.starts_with("DELETE /v1/devices") {
                (
                    200,
                    r#"{"ok":true,"revoked":true,"device_id":"dev-keeper"}"#.to_string(),
                )
            } else if line.starts_with("POST /v1/push") {
                (
                    403,
                    r#"{"ok":false,"error":{"code":"unknown-device"}}"#.to_string(),
                )
            } else {
                (200, r#"{"ok":true,"events":[]}"#.to_string())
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
fn device_registry_membership_enroll_revoke_and_403() {
    use anamn_sync::{enroll_device, mailbox_membership, revoke_device, MailboxMembership};
    // Legacy worker (404): shared-token mode, no registry.
    let legacy = serve_devices("legacy");
    assert_eq!(
        mailbox_membership(&legacy, "tok").expect("legacy"),
        MailboxMembership::Legacy
    );
    // Open allowlist: enroll + revoke round-trip.
    let open = serve_devices("open");
    assert_eq!(
        mailbox_membership(&open, "tok").expect("open"),
        MailboxMembership::Open
    );
    assert!(enroll_device(&open, "tok", "dev-keeper").expect("enroll"));
    assert!(revoke_device(&open, "tok", "dev-keeper").expect("revoke"));
    // Active allowlist: members listed.
    let active = serve_devices("active");
    match mailbox_membership(&active, "tok").expect("active") {
        MailboxMembership::Active { members } => assert_eq!(members, vec!["dev-keeper"]),
        other => panic!("expected active, got {other:?}"),
    }
    // 403 push maps to enroll guidance with the outbox kept.
    let path = tmp_db("devices-403");
    let mut store = Store::open(&path, "wp22-key").expect("open");
    remember(&mut store, "devices wisteria kelp");
    let err = anamn_sync::http_sync_now(&mut store, &active, "tok", "mailbox-key-wp22")
        .expect_err("403 push must fail");
    assert!(err.to_string().contains("not enrolled"), "{err}");
    assert_eq!(
        store.outbox_pending().expect("outbox").len(),
        1,
        "outbox kept"
    );
    let _ = std::fs::remove_file(&path);
}
