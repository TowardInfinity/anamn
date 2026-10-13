//! WP22: dead HTTP mailbox and 429 keep the local outbox.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use anamn_core::store::{NewMemory, Store, WriteResult};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The page-cap knob is process-global, so its test serializes itself
/// (P5b, #204).
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

/// `Content-Length` from an HTTP header block. Header names are
/// case-insensitive (RFC 9110 §5.1), so `content-length:` and
/// `CONTENT-LENGTH:` count too. Callers pass only the header block, so a
/// body line that happens to look like a header cannot be miscounted.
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

/// Read a full HTTP request (request line + headers + `Content-Length`
/// body) before answering. Replying while the client is still writing
/// its body can RST the connection, which surfaces client-side as a
/// spurious `Invalid argument (os error 22)` when the JSON body is read.
fn read_request(s: &mut std::net::TcpStream) -> String {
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
    String::from_utf8_lossy(&req).into_owned()
}

/// P5b (#204): the outbound User-Agent is built from the crate manifest.
/// It once drifted to a literal `anamn-sync/0.5.1` while the workspace was
/// 0.6.0, so this pins the source shape (the same style as the install.sh
/// asset check in `update`).
#[test]
fn user_agent_comes_from_the_manifest_not_a_literal() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/http.rs"))
        .expect("read http.rs");
    assert!(
        src.contains("env!(\"CARGO_PKG_VERSION\")"),
        "the user agent must take its version from the manifest"
    );
    assert!(
        !src.contains("anamn-sync/0."),
        "no version literal in the user agent"
    );
}

#[test]
fn content_length_header_is_case_insensitive() {
    assert_eq!(content_length("POST / HTTP/1.1\r\nContent-Length: 12"), 12);
    assert_eq!(content_length("POST / HTTP/1.1\r\ncontent-length: 7"), 7);
    assert_eq!(content_length("POST / HTTP/1.1\r\nCONTENT-LENGTH: 7"), 7);
    assert_eq!(content_length("POST / HTTP/1.1\r\nX-Other: 7"), 0);
    assert_eq!(content_length("Content-Length: not-a-number"), 0);
}

fn serve(status: u16, body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let _ = read_request(&mut s);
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
            let Ok(mut s) = incoming else { continue };
            let req = read_request(&mut s);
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
    use base64::{Engine, engine::general_purpose::STANDARD as B64};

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
        anamn_sync::http_sync_now(&mut store, &url, Some("tok"), "mailbox-key-wp22")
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
        anamn_sync::http_sync_now(&mut store, &url, Some("tok"), "mailbox-key-wp22")
            .expect("second run");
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
    let err = anamn_sync::http_sync_now(
        &mut store,
        "http://127.0.0.1:1",
        Some("tok"),
        "mailbox-key-wp22",
    )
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
    let err = anamn_sync::http_sync_now(&mut store, &url, Some("tok"), "mailbox-key-wp22")
        .expect_err("429");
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
            let req = read_request(&mut s);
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
    use anamn_sync::{MailboxMembership, enroll_device, mailbox_membership, revoke_device};
    // 32 zero bytes, base64url: the Worker only checks the shape.
    let secret = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    // Legacy worker (404): shared-token mode, no registry.
    let legacy = serve_devices("legacy");
    assert_eq!(
        mailbox_membership(&legacy, Some("tok"), "dev-keeper", secret).expect("legacy"),
        MailboxMembership::Legacy
    );
    // Open allowlist: enroll + revoke round-trip.
    let open = serve_devices("open");
    assert_eq!(
        mailbox_membership(&open, Some("tok"), "dev-keeper", secret).expect("open"),
        MailboxMembership::Open
    );
    assert!(enroll_device(&open, Some("tok"), "dev-keeper", secret, None).expect("enroll"));
    let revoked = revoke_device(
        &open,
        Some("tok"),
        "dev-keeper",
        secret,
        "dev-keeper",
        false,
    )
    .expect("revoke");
    assert!(revoked.revoked);
    // Active allowlist: members listed.
    let active = serve_devices("active");
    match mailbox_membership(&active, Some("tok"), "dev-keeper", secret).expect("active") {
        MailboxMembership::Active { members } => assert_eq!(members, vec!["dev-keeper"]),
        other => panic!("expected active, got {other:?}"),
    }
    // 403 push maps to enroll guidance with the outbox kept.
    let path = tmp_db("devices-403");
    let mut store = Store::open(&path, "wp22-key").expect("open");
    remember(&mut store, "devices wisteria kelp");
    let err = anamn_sync::http_sync_now(&mut store, &active, Some("tok"), "mailbox-key-wp22")
        .expect_err("403 push must fail");
    assert!(err.to_string().contains("not enrolled"), "{err}");
    assert_eq!(
        store.outbox_pending().expect("outbox").len(),
        1,
        "outbox kept"
    );
    let _ = std::fs::remove_file(&path);
}

/// Stub pull server that ignores `since` and answers every GET with the
/// same 20-row page (the "server never advances the client" case).
/// Returns `(url, get_hits)`.
fn serve_fixed_full_page() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let rows: Vec<serde_json::Value> = (1..=20)
        .map(|i| {
            serde_json::json!({
                "seq": i,
                "event_id": format!("evt-fixed-{i}"),
                "device_id": "device-remote",
                "payload": "AAAA",
            })
        })
        .collect();
    let body = serde_json::json!({"events": rows}).to_string();
    thread::spawn(move || {
        for incoming in listener.incoming().take(32) {
            let Ok(mut s) = incoming else { continue };
            let req = read_request(&mut s);
            let (status, body) = if req.starts_with("POST") {
                (200, r#"{"ok":true}"#.to_string())
            } else {
                counter.fetch_add(1, Ordering::SeqCst);
                (200, body.clone())
            };
            let resp = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    (format!("http://{addr}"), hits)
}

/// Stub pull server that ignores `since` and always returns a *full* page
/// with fresh, ever-increasing seq numbers — an endless legitimate-looking
/// tail. Returns `(url, get_hits)`.
fn serve_endless_full_pages() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        for incoming in listener.incoming().take(64) {
            let Ok(mut s) = incoming else { continue };
            let req = read_request(&mut s);
            let (status, body) = if req.starts_with("POST") {
                (200, r#"{"ok":true}"#.to_string())
            } else {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                let base = (n as i64) * 20;
                let rows: Vec<serde_json::Value> = (1..=20)
                    .map(|i| {
                        serde_json::json!({
                            "seq": base + i,
                            "event_id": format!("evt-endless-{}", base + i),
                            "device_id": "device-remote",
                            "payload": "AAAA",
                        })
                    })
                    .collect();
                (200, serde_json::json!({"events": rows}).to_string())
            };
            let resp = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    (format!("http://{addr}"), hits)
}

/// P1d (#183): a full page that does not advance the watermark must stop
/// the loop instead of re-requesting the same page forever.
#[test]
fn pull_stops_when_a_full_page_advances_nothing() {
    let path = tmp_db("no-progress");
    let mut store = Store::open(&path, "wp22-key").expect("open");
    remember(&mut store, "no progress kelp");
    // Pretend we already applied this page: the stub still returns it.
    store.set_pull_seq(20).expect("seq");
    let (url, hits) = serve_fixed_full_page();
    let err = anamn_sync::http_sync_now(&mut store, &url, Some("tok"), "mailbox-key-wp22")
        .expect_err("a non-advancing full page must stop the pull");
    let msg = err.to_string();
    assert!(msg.contains("watermark"), "reason is reported: {msg}");
    assert!(
        hits.load(Ordering::SeqCst) <= 3,
        "must stop immediately, made {} pulls",
        hits.load(Ordering::SeqCst)
    );
    drop(store);
    let _ = std::fs::remove_file(&path);
}

/// P1d (#183): an endless tail is bounded by the page cap (lowered for
/// the test through the debug-only env knob) and reported, not hung.
#[test]
fn pull_stops_after_page_cap() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = tmp_db("cap");
    let mut store = Store::open(&path, "wp22-key").expect("open");
    remember(&mut store, "page cap kelp");
    let (url, hits) = serve_endless_full_pages();
    let saved = std::env::var("ANAMN_TEST_PULL_PAGE_CAP").ok();
    unsafe { std::env::set_var("ANAMN_TEST_PULL_PAGE_CAP", "3") };
    let err = anamn_sync::http_sync_now(&mut store, &url, Some("tok"), "mailbox-key-wp22")
        .expect_err("the cap must stop an endless tail");
    match saved {
        Some(v) => unsafe { std::env::set_var("ANAMN_TEST_PULL_PAGE_CAP", v) },
        None => unsafe { std::env::remove_var("ANAMN_TEST_PULL_PAGE_CAP") },
    }
    let msg = err.to_string();
    assert!(msg.contains("pull pages"), "reason is reported: {msg}");
    assert!(
        hits.load(Ordering::SeqCst) <= 6,
        "cap of 3 must stop within a few requests, made {}",
        hits.load(Ordering::SeqCst)
    );
    drop(store);
    let _ = std::fs::remove_file(&path);
}
/// #204 item 9: a transient 5xx is retried a bounded number of times, so
/// one bad response does not fail the whole sync.
#[test]
fn transient_5xx_is_retried_and_push_succeeds() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_srv = seen.clone();
    thread::spawn(move || {
        for incoming in listener.incoming().take(8) {
            let Ok(mut s) = incoming else { continue };
            let _ = read_request(&mut s);
            let n = seen_srv.fetch_add(1, Ordering::SeqCst);
            let resp = if n < 2 {
                "HTTP/1.1 500 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
            } else {
                let body = r#"{"events":[]}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            let _ = s.write_all(resp.as_bytes());
        }
    });
    let url = format!("http://{addr}");
    let path = tmp_db("retry");
    let mut store = Store::open(&path, "wp22-key").expect("open");
    remember(&mut store, "retry survivor kelp");
    assert_eq!(store.outbox_pending().expect("outbox").len(), 1);

    let (pushed, _, _, _) =
        anamn_sync::http_sync_now(&mut store, &url, Some("tok"), "mailbox-key-wp22")
            .expect("two 500s are retried, then the push lands");
    assert_eq!(pushed, 1);
    assert_eq!(
        store.outbox_pending().expect("outbox").len(),
        0,
        "the chunk is acked only after the retry succeeds"
    );
    assert!(
        seen.load(Ordering::SeqCst) >= 3,
        "two failures then success, saw {}",
        seen.load(Ordering::SeqCst)
    );
    drop(store);
    let _ = std::fs::remove_file(&path);
}

/// A mailbox that records the first POST it sees (the push) and answers the
/// pull with an empty tail. Returns the URL and the captured request.
fn serve_capture_push() -> (String, std::sync::Arc<std::sync::Mutex<Option<String>>>) {
    use std::sync::{Arc, Mutex};
    let captured = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&captured);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        for incoming in listener.incoming().take(4) {
            let Ok(mut s) = incoming else { continue };
            let req = read_request(&mut s);
            let body = if req.starts_with("POST") {
                *sink.lock().unwrap() = Some(req.clone());
                r#"{"ok":true}"#.to_string()
            } else {
                r#"{"events":[]}"#.to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    (format!("http://{addr}"), captured)
}

/// #87/#107: a push carries X-Device plus an HMAC-SHA256 signature over the
/// exact body, keyed by the device's own secret, so the Worker can attribute
/// a write to a device and a revoke can refuse it.
#[test]
fn push_is_signed_with_the_device_secret() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64URL};
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    let path = tmp_db("signed-push");
    let mut store = Store::open(&path, "wp-signed-key").expect("open");
    remember(&mut store, "signed push kelp");
    let secret = store.device_secret().expect("secret");
    let device = store.device_id().expect("device");

    let (url, captured) = serve_capture_push();
    let (pushed, _, _, _) =
        anamn_sync::http_sync_now(&mut store, &url, Some("tok"), "mailbox-key-wp22")
            .expect("push + empty pull");
    assert_eq!(pushed, 1);

    let req = captured.lock().unwrap().clone().expect("a push arrived");
    let (head, body) = req.split_once("\r\n\r\n").expect("headers + body");
    let header = |name: &str| -> Option<String> {
        head.lines()
            .find(|l| l.to_ascii_lowercase().starts_with(&format!("{name}:")))
            .and_then(|l| l.split_once(':'))
            .map(|(_, v)| v.trim().to_string())
    };
    assert_eq!(header("x-device").as_deref(), Some(device.as_str()));
    let ts: i64 = header("x-timestamp")
        .expect("x-timestamp")
        .parse()
        .expect("seconds");
    let sig = header("x-signature").expect("x-signature");

    let key = B64URL.decode(&secret).expect("secret decodes");
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).expect("mac");
    mac.update(format!("{ts}\nPOST /v1/push\n{body}").as_bytes());
    let want = B64URL.encode(mac.finalize().into_bytes());
    assert_eq!(sig, want, "signature must cover the exact body sent");

    drop(store);
    let _ = std::fs::remove_file(&path);
}

/// #272: a pull and a roster read carry the same per-device signature, over
/// `<METHOD> <path>\n`, because on an active allowlist they are the only
/// thing standing between a revoked device and the ciphertext (the Bearer is
/// the owner's credential, not a device's).
#[test]
fn pull_and_roster_are_signed_with_the_device_secret() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64URL};
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    use std::sync::{Arc, Mutex};

    /// Recompute the Worker's check: `<ts>\n<canonical>`, device secret.
    fn assert_signature(head: &str, secret: &str, device: &str, canonical: &str) {
        let header = |name: &str| -> Option<String> {
            head.lines()
                .find(|l| l.to_ascii_lowercase().starts_with(&format!("{name}:")))
                .and_then(|l| l.split_once(':'))
                .map(|(_, v)| v.trim().to_string())
        };
        assert_eq!(header("x-device").as_deref(), Some(device), "X-Device");
        let ts: i64 = header("x-timestamp")
            .expect("x-timestamp")
            .parse()
            .expect("seconds");
        let sig = header("x-signature").expect("x-signature");
        let key = B64URL.decode(secret).expect("secret decodes");
        let mut mac = Hmac::<Sha256>::new_from_slice(&key).expect("mac");
        mac.update(format!("{ts}\n{canonical}").as_bytes());
        let want = B64URL.encode(mac.finalize().into_bytes());
        assert_eq!(sig, want, "signature must cover {canonical:?}");
    }

    // A stub mailbox: the roster answers the empty allowlist, pulls are
    // empty. Both requests are captured.
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&seen);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        for incoming in listener.incoming().take(6) {
            let Ok(mut s) = incoming else { continue };
            let req = read_request(&mut s);
            let line = req.lines().next().unwrap_or("").to_string();
            let body = if line.starts_with("GET /v1/devices") {
                r#"{"ok":true,"devices":[]}"#.to_string()
            } else {
                r#"{"ok":true,"events":[]}"#.to_string()
            };
            sink.lock().unwrap().push(req);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    let url = format!("http://{addr}");

    let path = tmp_db("signed-reads");
    let mut store = Store::open(&path, "wp-signed-reads-key").expect("open");
    remember(&mut store, "signed reads kelp");
    let secret = store.device_secret().expect("secret");
    let device = store.device_id().expect("device");

    assert_eq!(
        anamn_sync::mailbox_membership(&url, Some("tok"), &device, &secret).expect("roster"),
        anamn_sync::MailboxMembership::Open
    );
    let (pulled, applied, skipped) =
        anamn_sync::http_pull_apply(&mut store, &url, Some("tok"), "mailbox-key-wp22")
            .expect("pull");
    assert_eq!((pulled, applied, skipped), (0, 0, 0));

    let reqs = seen.lock().unwrap().clone();
    let roster = reqs
        .iter()
        .find(|r| r.starts_with("GET /v1/devices"))
        .expect("roster request");
    assert_signature(
        roster.split_once("\r\n\r\n").expect("headers").0,
        &secret,
        &device,
        "GET /v1/devices\n",
    );
    let pull = reqs
        .iter()
        .find(|r| r.starts_with("GET /v1/pull"))
        .expect("pull request");
    assert_signature(
        pull.split_once("\r\n\r\n").expect("headers").0,
        &secret,
        &device,
        "GET /v1/pull\n",
    );
    // The pull also names the device it signs for, so the Worker can bind
    // the two (#272).
    assert!(pull.contains(&format!("device={device}")), "{pull}");

    drop(store);
    let _ = std::fs::remove_file(&path);
}

/// #272 finding 4: the enroll signature covers the exact JSON body, and the
/// revoke signature covers the target id — so a captured signature cannot be
/// replayed with a different secret or onto another device.
#[test]
fn enroll_and_revoke_signatures_bind_their_fields() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64URL};
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    use std::sync::{Arc, Mutex};

    /// Recompute the Worker's check: `<ts>\n<canonical>`, device secret.
    fn assert_signature(head: &str, secret: &str, device: &str, canonical: &str) {
        let header = |name: &str| -> Option<String> {
            head.lines()
                .find(|l| l.to_ascii_lowercase().starts_with(&format!("{name}:")))
                .and_then(|l| l.split_once(':'))
                .map(|(_, v)| v.trim().to_string())
        };
        assert_eq!(header("x-device").as_deref(), Some(device), "X-Device");
        let ts: i64 = header("x-timestamp")
            .expect("x-timestamp")
            .parse()
            .expect("seconds");
        let sig = header("x-signature").expect("x-signature");
        let key = B64URL.decode(secret).expect("secret decodes");
        let mut mac = Hmac::<Sha256>::new_from_slice(&key).expect("mac");
        mac.update(format!("{ts}\n{canonical}").as_bytes());
        let want = B64URL.encode(mac.finalize().into_bytes());
        assert_eq!(sig, want, "signature must cover {canonical:?}");
    }

    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&seen);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        for incoming in listener.incoming().take(6) {
            let Ok(mut s) = incoming else { continue };
            let req = read_request(&mut s);
            let line = req.lines().next().unwrap_or("").to_string();
            let body = if line.starts_with("POST /v1/devices") {
                r#"{"ok":true,"enrolled":true,"device_id":"dev-keeper"}"#.to_string()
            } else {
                r#"{"ok":true,"revoked":true,"device_id":"dev-target","mailbox_mode":"allowlist"}"#
                    .to_string()
            };
            sink.lock().unwrap().push(req);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    let url = format!("http://{addr}");

    // 32 zero bytes, base64url: the Worker only checks the shape.
    let secret = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    assert!(
        anamn_sync::enroll_device(&url, Some("tok"), "dev-keeper", secret, None).expect("enroll")
    );
    let report =
        anamn_sync::revoke_device(&url, Some("tok"), "dev-keeper", secret, "dev-target", false)
            .expect("revoke");
    assert!(report.revoked);
    // The owner's explicit reopen is what may empty the allowlist, and it is
    // asked for on the wire (#272 finding 3c).
    let reopened =
        anamn_sync::revoke_device(&url, Some("tok"), "dev-keeper", secret, "dev-target", true)
            .expect("reopen");
    assert!(reopened.revoked);

    let reqs = seen.lock().unwrap().clone();
    let enroll = reqs
        .iter()
        .find(|r| r.starts_with("POST /v1/devices"))
        .expect("enroll request");
    let (head, body) = enroll.split_once("\r\n\r\n").expect("headers + body");
    // The canonical is the route plus the bytes actually sent.
    assert_signature(
        head,
        secret,
        "dev-keeper",
        &format!("POST /v1/devices\n{body}"),
    );
    let revoke = reqs
        .iter()
        .find(|r| r.starts_with("DELETE /v1/devices"))
        .expect("revoke request");
    let head = revoke.split_once("\r\n\r\n").expect("headers").0;
    assert_signature(head, secret, "dev-keeper", "DELETE /v1/devices\ndev-target");
    assert!(revoke.contains("device_id=dev-target"), "{revoke}");
    assert!(
        !revoke.contains("reopen="),
        "a plain revoke asks for no reopen: {revoke}"
    );
    let reopened = reqs
        .iter()
        .filter(|r| r.starts_with("DELETE /v1/devices"))
        .nth(1)
        .expect("reopen request");
    assert!(
        reopened.contains("reopen=bootstrap"),
        "the owner's explicit reopen must reach the Worker: {reopened}"
    );
}

/// #272 finding 6: a device paired by a v3 invite holds no mailbox bearer, so
/// a pull sends the per-device signature and no `Authorization` header — the
/// write key never travels as a bearer a log could capture.
#[test]
fn a_tokenless_device_sends_no_bearer() {
    use std::sync::{Arc, Mutex};

    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&seen);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        for incoming in listener.incoming().take(4) {
            let Ok(mut s) = incoming else { continue };
            let req = read_request(&mut s);
            sink.lock().unwrap().push(req);
            let body = r#"{"ok":true,"events":[]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    let url = format!("http://{addr}");

    let path = tmp_db("tokenless");
    let mut store = Store::open(&path, "wp-tokenless-key").expect("open");
    let (pulled, applied, skipped) =
        anamn_sync::http_pull_apply(&mut store, &url, None, "mailbox-key-wp22").expect("pull");
    assert_eq!((pulled, applied, skipped), (0, 0, 0));

    let reqs = seen.lock().unwrap().clone();
    let pull = reqs
        .iter()
        .find(|r| r.starts_with("GET /v1/pull"))
        .expect("pull request");
    assert!(
        !pull.to_ascii_lowercase().contains("\nauthorization:"),
        "a tokenless device must send no bearer: {pull}"
    );
    assert!(
        pull.to_ascii_lowercase().contains("\nx-signature:"),
        "it authenticates with its own signature: {pull}"
    );

    drop(store);
    let _ = std::fs::remove_file(&path);
}
