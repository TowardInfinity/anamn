//! `anamn dash` binds loopback only and serves the live store.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-dash-{}-{}.db", std::process::id(), n))
}

fn http_get(url_path: &str, addr: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).expect("connect dash");
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let req = format!("GET {url_path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).unwrap();
    let mut buf = String::new();
    let _ = s.read_to_string(&mut buf);
    let status = buf
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, buf)
}

#[test]
fn dash_serves_loopback_and_refuses_public_bind() {
    let db = tmp_db();
    let remember = Command::new(bin())
        .args(["remember", "--json", "--text", "dash fixture note"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .output()
        .expect("remember");
    assert!(remember.status.success());

    let mut child = Command::new(bin())
        .args(["dash", "--json", "--port", "0"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("dash spawn");
    let stdout = child.stdout.take().expect("stdout");
    let mut line = String::new();
    BufReader::new(stdout)
        .read_line(&mut line)
        .expect("listen json");
    let env: serde_json::Value = serde_json::from_str(&line).expect("json");
    assert_eq!(env["ok"], true);
    let url = env["data"]["url"].as_str().expect("url");
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    let addr = url.trim_start_matches("http://");

    let (st, body) = http_get("/health", addr);
    assert_eq!(st, 200);
    assert!(body.contains("\"loopback\":true"));
    assert!(body.contains("X-Frame-Options: DENY"));

    let (st, body) = http_get("/api/memories", addr);
    assert_eq!(st, 200);
    assert!(body.contains("dash fixture note"), "{body}");

    let (st, body) = http_get("/", addr);
    assert_eq!(st, 200);
    assert!(body.contains("dash fixture note"), "{body}");

    let mut s = TcpStream::connect(addr).expect("post");
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s.write_all(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut buf = String::new();
    let _ = s.read_to_string(&mut buf);
    assert!(buf.starts_with("HTTP/1.1 405"), "{buf}");

    let _ = child.kill();
    let _ = child.wait();

    let deny = Command::new(bin())
        .args(["dash", "--json", "--bind", "0.0.0.0", "--port", "0"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .output()
        .expect("deny");
    assert!(!deny.status.success());
    let err = String::from_utf8_lossy(&deny.stderr);
    let out = String::from_utf8_lossy(&deny.stdout);
    assert!(
        err.contains("127.0.0.1") || out.contains("127.0.0.1") || out.contains("refused"),
        "stderr={err} stdout={out}"
    );
    let _ = std::fs::remove_file(&db);
}
