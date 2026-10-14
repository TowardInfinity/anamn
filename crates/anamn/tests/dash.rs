//! `anamn dash` binds loopback only and serves the live store.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> common::TempPath {
    common::file("anamn-dash")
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
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("remember");
    assert!(remember.status.success());

    let mut child = Command::new(bin())
        .args(["dash", "--json", "--port", "0"])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .env_remove("ANAMN_KEY")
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
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .env_remove("ANAMN_KEY")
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

#[test]
fn dash_manager_endpoints_cover_review_conflicts_history_graph() {
    let db = tmp_db();
    let run = |args: &[&str]| -> serde_json::Value {
        let out = Command::new(bin())
            .args(args)
            .env("ANAMN_DB", &db)
            .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
            .env("ANAMN_TEST_KEY", "wp-dash-key")
            .env_remove("ANAMN_KEY")
            .output()
            .expect("run anamn");
        assert!(out.status.success(), "args={args:?}");
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("json")
    };
    let a = run(&[
        "remember",
        "--json",
        "--text",
        "dash manager alpha wisteria",
    ])["data"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let b = run(&["remember", "--json", "--text", "dash manager beta wisteria"])["data"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    run(&["link", &a, &b, "--json"]);

    let mut child = Command::new(bin())
        .args(["dash", "--json", "--port", "0"])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .env_remove("ANAMN_KEY")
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
    let addr = env["data"]["url"]
        .as_str()
        .expect("url")
        .trim_start_matches("http://")
        .to_string();

    // Conflicts: none open, empty array (headers precede the body).
    let (st, body) = http_get("/api/conflicts", &addr);
    assert_eq!(st, 200);
    let payload = body.split("\r\n\r\n").last().unwrap_or("").trim();
    assert_eq!(payload, "[]", "{body}");
    // Review + maintain: valid JSON arrays (empty on a fresh store).
    let (st, body) = http_get("/api/review?older_than=90", &addr);
    assert_eq!(st, 200);
    assert!(body.trim_end().ends_with(']'), "{body}");
    let (st, body) = http_get("/api/maintain", &addr);
    assert_eq!(st, 200);
    assert!(body.trim_end().ends_with(']'), "{body}");
    // History carries versions + conflicts + linked.
    let (st, body) = http_get(&format!("/api/history/{a}"), &addr);
    assert_eq!(st, 200);
    assert!(body.contains(&b), "{body}");
    assert!(body.contains("\"versions\""), "{body}");
    // Unknown history id is 404.
    let (st, _) = http_get("/api/history/no-such-id", &addr);
    assert_eq!(st, 404);
    // Graph: root + one edge to b.
    let (st, body) = http_get(&format!("/api/graph?id={a}"), &addr);
    assert_eq!(st, 200);
    assert!(body.contains(&b), "{body}");
    assert!(body.contains("\"edges\""), "{body}");
    // Graph without id is 400, never a crash.
    let (st, _) = http_get("/api/graph", &addr);
    assert_eq!(st, 400);
    // Index page links the manager surfaces.
    let (st, body) = http_get("/", &addr);
    assert_eq!(st, 200);
    assert!(body.contains("/api/review"), "{body}");
    assert!(body.contains("review queue"), "{body}");
    assert!(body.contains(&format!("/api/graph?id={a}")), "{body}");

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(&db);
}

#[test]
fn dash_shutdown_endpoint_stops_server_cleanly() {
    let db = tmp_db();
    let remember = Command::new(bin())
        .args(["remember", "--json", "--text", "dash shutdown fixture"])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("remember");
    assert!(remember.status.success());

    let mut child = Command::new(bin())
        .args(["dash", "--json", "--port", "0"])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .env_remove("ANAMN_KEY")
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
    let addr = env["data"]["url"]
        .as_str()
        .expect("url")
        .trim_start_matches("http://")
        .to_string();

    // Verify index page has the stop button
    let (st, body) = http_get("/", &addr);
    assert_eq!(st, 200);
    assert!(body.contains("/api/shutdown"), "{body}");
    assert!(body.contains("stop dash"), "{body}");

    // Post to /api/shutdown
    let mut s = TcpStream::connect(&addr).expect("connect shutdown");
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s.write_all(b"POST /api/shutdown HTTP/1.1\r\nHost: loopback\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut buf = String::new();
    let _ = s.read_to_string(&mut buf);
    assert!(buf.starts_with("HTTP/1.1 200"), "{buf}");
    assert!(buf.contains("anamn dash stopped"), "{buf}");

    // Wait for child to exit on its own with status 0
    let status = child.wait().expect("child wait");
    assert!(status.success(), "expected status 0, got {status:?}");
    let _ = std::fs::remove_file(&db);
}
/// The host:port part of the printed URL (which may carry a token path).
fn addr_of(url: &str) -> String {
    url.trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("")
        .to_string()
}

fn token_of(url: &str) -> Option<String> {
    url.split_once("?token=").map(|(_, t)| t.to_string())
}

fn http_get_cookie(url_path: &str, addr: &str, cookie: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).expect("connect dash");
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let req = format!(
        "GET {url_path} HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
    );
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

fn http_get_authed(url_path: &str, addr: &str, token: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).expect("connect dash");
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let req = format!(
        "GET {url_path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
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

fn http_post(url_path: &str, addr: &str, body: &str) -> (u16, String) {
    http_post_with(url_path, addr, body, "")
}

fn http_post_with(url_path: &str, addr: &str, body: &str, extra: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).expect("connect dash");
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let req = format!(
        "POST {url_path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/x-www-form-urlencoded\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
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

fn spawn_dash(db: &std::path::Path, extra: &[&str]) -> (std::process::Child, String) {
    let (child, url, env) = spawn_console(db, extra);
    assert_eq!(env["data"]["auth"], "token");
    (child, url)
}

/// Start a console and read its listen line, whatever its auth mode.
fn spawn_console(
    db: &std::path::Path,
    extra: &[&str],
) -> (std::process::Child, String, serde_json::Value) {
    let mut args = vec!["dash", "--json", "--port", "0"];
    args.extend_from_slice(extra);
    let mut child = Command::new(bin())
        .args(&args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .env_remove("ANAMN_KEY")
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
    let url = env["data"]["url"].as_str().expect("url").to_string();
    (child, url, env)
}

/// A console that kills itself when the test ends, however it ends: a panicking
/// assertion would otherwise skip the explicit kill and leave a listener behind.
struct Console(std::process::Child);

impl Drop for Console {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// #273 round-2 review, finding 1: a console with no configured credential
/// must not *validate* one the browser happens to carry. Cookies are keyed by
/// host, not port (RFC 6265 s8.5), so an `anamn_dash_token` cookie set by an
/// earlier `dash --token` run is replayed to the next run on 127.0.0.1, and a
/// bookmarked `?token=` link outlives the console that minted it; validating
/// either turned the documented "every route allowed" console into 401s for
/// that browser until its cookies were cleared.
#[test]
fn dash_without_a_token_ignores_a_carried_credential() {
    let db = tmp_db();
    let (child, url, env) = spawn_console(&db, &[]);
    let _console = Console(child);
    assert_eq!(env["data"]["auth"], "none");
    let addr = addr_of(&url);
    let stale = "anamn_dash_token=stale-junk-value";

    // No credential.
    let (st, _) = http_get("/api/memories", &addr);
    assert_eq!(st, 200);
    // A cookie from an earlier token-protected run on the same host.
    let (st, body) = http_get_cookie("/api/memories", &addr, stale);
    assert_eq!(st, 200, "a stale cookie must be ignored: {body}");
    // A bookmarked link, each way.
    let (st, body) = http_get("/?token=stale-junk-value", &addr);
    assert_eq!(st, 200, "a stale ?token= link must be ignored: {body}");
    let (st, body) = http_get_cookie("/?token=stale-junk-value", &addr, stale);
    assert_eq!(st, 200, "both at once: {body}");
    // An empty `?token=` is not a credential either.
    let (st, body) = http_get("/?token=", &addr);
    assert_eq!(st, 200, "{body}");
    // The page itself renders.
    let (st, body) = http_get_cookie("/", &addr, stale);
    assert_eq!(st, 200, "{body}");
    assert!(body.contains("anamn dash"), "{body}");

    let _ = std::fs::remove_file(&db);
}

/// The other half of the same rule: a console that *is* protected still
/// refuses every credential that is not the one it registered.
#[test]
fn dash_with_a_token_still_refuses_a_stale_credential() {
    let db = tmp_db();
    let (child, url) = spawn_dash(&db, &["--token=s3cret"]);
    let _console = Console(child);
    let addr = addr_of(&url);

    let (st, _) = http_get("/api/memories", &addr);
    assert_eq!(st, 401, "no credential");
    let (st, _) = http_get_authed("/api/memories", &addr, "wrong");
    assert_eq!(st, 401, "a wrong bearer");
    let (st, body) = http_get_cookie("/api/memories", &addr, "anamn_dash_token=stale-junk-value");
    assert_eq!(st, 401, "a stale cookie: {body}");
    let (st, body) = http_get("/?token=stale-junk-value", &addr);
    assert_eq!(st, 401, "a stale ?token=: {body}");
    let (st, _) = http_get("/api/memories?token=s3cret", &addr);
    assert_eq!(st, 200, "the registered credential still works");

    let _ = std::fs::remove_file(&db);
}

/// W4 (#80): with a token configured, every route needs it — the printed
/// URL carries it so a browser click still works.
#[test]
fn dash_requires_the_token_when_configured() {
    let db = tmp_db();
    let (mut child, url) = spawn_dash(&db, &["--token=s3cret"]);
    let addr = addr_of(&url);
    assert!(url.contains("?token=s3cret"), "{url}");

    let (st, _) = http_get("/health", &addr);
    assert_eq!(st, 401, "no token is refused");
    // The documented script form still works on an API path.
    let (st, body) = http_get("/api/memories?token=s3cret", &addr);
    assert_eq!(st, 200, "{body}");
    let (st, _) = http_get_authed("/health", &addr, "s3cret");
    assert_eq!(st, 200, "the bearer header is accepted");
    let (st, _) = http_get_authed("/health", &addr, "wrong");
    assert_eq!(st, 401, "a wrong token is refused");
    let (st, _) = http_get("/api/shutdown", &addr);
    assert_eq!(st, 401, "shutdown needs the token too");

    // A page load with the token in the URL sets a cookie so the
    // dashboard's own links and fetches keep working (W4 review); the
    // cookie alone is then accepted.
    let (st, page) = http_get("/?token=s3cret", &addr);
    assert_eq!(st, 302, "a page load redirects to set the cookie");
    assert!(
        page.to_lowercase()
            .contains("set-cookie: anamn_dash_token=s3cret"),
        "{page}"
    );
    let (st, _) = http_get_cookie("/api/memories", &addr, "anamn_dash_token=s3cret");
    assert_eq!(st, 200, "the cookie authenticates like the token");
    let (st, _) = http_get_cookie("/api/memories", &addr, "anamn_dash_token=wrong");
    assert_eq!(st, 401, "a wrong cookie is refused");

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(&db);
}

/// The flag with no value mints a real random token.
#[test]
fn dash_mints_a_token_when_the_flag_has_no_value() {
    let db = tmp_db();
    let (mut child, url) = spawn_dash(&db, &["--token"]);
    let token = token_of(&url).expect("minted token in the URL");
    assert!(token.len() >= 20, "a real random token: {token}");
    let addr = addr_of(&url);

    let (st, _) = http_get("/health", &addr);
    assert_eq!(st, 401);
    let (st, _) = http_get(&format!("/api/memories?token={token}"), &addr);
    assert_eq!(st, 200);

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(&db);
}
/// #138: the dashboard can perform the state-changing verbs the CLI can,
/// behind the same token check, and reuses the same store methods.
#[test]
fn dash_post_actions_are_token_gated_and_resolve() {
    let db = tmp_db();
    let run = |args: &[&str]| -> serde_json::Value {
        let out = Command::new(bin())
            .args(args)
            .env("ANAMN_DB", &db)
            .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
            .env("ANAMN_TEST_KEY", "wp-dash-key")
            .env_remove("ANAMN_KEY")
            .output()
            .expect("run anamn");
        assert!(
            out.status.success(),
            "args={args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("json")
    };
    let _ = run(&[
        "remember",
        "--json",
        "--id",
        "dash-conflict",
        "--text",
        "first dash body",
    ]);
    let second = run(&[
        "remember",
        "--json",
        "--id",
        "dash-conflict",
        "--text",
        "second dash body",
    ]);
    assert_eq!(second["data"]["status"], "conflict", "{second}");
    let cid = second["data"]["conflict"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let _ = run(&[
        "remember",
        "--json",
        "--id",
        "dash-drop",
        "--text",
        "drop me dash",
    ]);

    let (mut child, url) = spawn_dash(&db, &["--token=s3cret"]);
    let addr = addr_of(&url);

    // The page renders both resolve directions and the drop action.
    let (st, page) = http_get_cookie("/", &addr, "anamn_dash_token=s3cret");
    assert_eq!(st, 200, "{page}");
    assert!(page.contains("resolve-promote"), "promote form: {page}");
    assert!(page.contains("resolve-keep"), "keep form: {page}");

    // Without the token the action is refused and changes nothing.
    let (st, _) = http_post(
        "/api/action",
        &addr,
        &format!("action=resolve-keep&id={cid}"),
    );
    assert_eq!(st, 401, "actions need the token too");
    let current = run(&["get", "--json", "dash-conflict"]);
    assert_eq!(current["data"]["body"], "first dash body");

    // A cross-origin browser POST is refused even with a valid token, so a
    // malicious page cannot drive the write route.
    let (st, _) = http_post_with(
        "/api/action?token=s3cret&json",
        &addr,
        &format!("action=resolve-keep&id={cid}"),
        "Origin: https://evil.example\r\n",
    );
    assert_eq!(st, 403, "cross-origin refused");
    let current = run(&["get", "--json", "dash-conflict"]);
    assert_eq!(current["data"]["body"], "first dash body");

    // An unknown action is a clean 400.
    let (st, _) = http_post("/api/action?token=s3cret&json", &addr, "action=bogus&id=x");
    assert_eq!(st, 400);

    // Keep current resolves the conflict; the token cookie authenticates a
    // POST the same way it does a GET.
    let (st, body) = http_post_with(
        "/api/action?json",
        &addr,
        &format!("action=resolve-keep&id={cid}"),
        "Cookie: anamn_dash_token=s3cret\r\n",
    );
    assert_eq!(st, 200, "{body}");
    assert!(body.contains("\"ok\":true"), "{body}");
    let (st, conflicts) = http_get("/api/conflicts?token=s3cret", &addr);
    assert_eq!(st, 200, "{conflicts}");
    assert!(!conflicts.contains(&cid), "resolved away: {conflicts}");
    let current = run(&["get", "--json", "dash-conflict"]);
    assert_eq!(current["data"]["body"], "first dash body");

    // Without `?json` the action 303-redirects back to the dashboard.
    let (st, body) = http_post(
        "/api/action?token=s3cret",
        &addr,
        "action=drop&id=dash-drop",
    );
    assert_eq!(st, 303, "{body}");
    assert!(body.contains("Location: /"), "{body}");
    let (st, memories) = http_get("/api/memories?token=s3cret", &addr);
    assert_eq!(st, 200, "{memories}");
    assert!(
        !memories.contains("dash-drop"),
        "dropped from live: {memories}"
    );

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(&db);
}
