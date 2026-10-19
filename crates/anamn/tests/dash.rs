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
    s.write_all(
        b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )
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
    s.write_all(b"POST /api/shutdown HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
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

/// Send a raw request and return (status, whole response).
fn http_raw(addr: &str, req: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).expect("connect dash");
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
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

fn header<'a>(res: &'a str, name: &str) -> Option<&'a str> {
    let head = res.split("\r\n\r\n").next().unwrap_or("");
    head.lines().find_map(|l| {
        let (n, v) = l.split_once(':')?;
        n.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// True when some HTML tag carries an `on…=` event-handler attribute.
/// Escaped memory text has no `<`, so it never counts.
fn has_inline_handler(html: &str) -> bool {
    html.split('<').skip(1).any(|tag| {
        let tag = tag.split('>').next().unwrap_or("");
        tag.split(|c: char| c.is_ascii_whitespace())
            .skip(1)
            .any(|attr| {
                let a = attr.to_ascii_lowercase();
                a.starts_with("on")
                    && a.split('=').next().is_some_and(|n| {
                        n.len() > 2 && n[2..].chars().all(|c| c.is_ascii_lowercase())
                    })
                    && a.contains('=')
            })
    })
}

fn seed(db: &std::path::Path, text: &str) {
    let out = Command::new(bin())
        .args(["remember", "--json", "--text", text])
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("remember");
    assert!(out.status.success(), "{out:?}");
}

/// #381: memory text reaches the page only as text. A body that closes the
/// inline script, or carries markup, must not become markup or script; the
/// page carries no inline handlers and no `innerHTML` sinks, and a nonce CSP
/// forbids any script the server did not send.
#[test]
fn dash_page_keeps_memory_text_out_of_script() {
    let db = tmp_db();
    seed(&db, "</script><svg onload=alert(1)> 2028\u{2028}");
    seed(&db, "x <img src=x onerror=\"document.title=1337\"> y");
    let (child, url, _) = spawn_console(&db, &[]);
    let _c = Console(child);
    let addr = addr_of(&url);

    let (st, res) = http_get("/", &addr);
    assert_eq!(st, 200, "{res}");
    let body = res.split("\r\n\r\n").nth(1).unwrap_or("");
    assert_eq!(
        body.matches("</script").count(),
        1,
        "only the real closing tag: {body}"
    );
    let script = body.split("<script").nth(1).expect("script");
    assert!(
        !script.contains('\u{2028}'),
        "U+2028 escaped in script JSON"
    );
    assert!(!has_inline_handler(body), "no on*= attributes: {body}");
    assert!(!body.contains("innerHTML"), "no innerHTML sinks");
    assert!(!body.contains("<svg onload"), "{body}");
    assert!(!body.contains("<img src=x"), "{body}");

    let csp = header(&res, "content-security-policy").expect("CSP on the page");
    assert!(csp.contains("default-src 'none'"), "{csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
    let script_src = csp
        .split(';')
        .map(str::trim)
        .find(|d| d.starts_with("script-src"))
        .expect("script-src");
    assert!(!script_src.contains("unsafe-inline"), "{csp}");
    let nonce = script_src
        .split("'nonce-")
        .nth(1)
        .and_then(|s| s.split('\'').next())
        .expect("nonce");
    assert!(nonce.len() >= 16, "{nonce}");
    assert!(
        body.contains(&format!("<script nonce=\"{nonce}\">")),
        "{body}"
    );

    // A fresh nonce per response.
    let (_, res2) = http_get("/", &addr);
    let csp2 = header(&res2, "content-security-policy").expect("CSP");
    assert_ne!(csp, csp2, "nonce must not repeat");

    // JSON routes carry a locked-down policy too.
    let (st, res) = http_get("/api/memories", &addr);
    assert_eq!(st, 200);
    let csp = header(&res, "content-security-policy").expect("CSP on JSON");
    assert!(csp.contains("default-src 'none'"), "{csp}");
    let _ = std::fs::remove_file(&db);
}

/// #381: DNS rebinding. Every route refuses a Host that is not this loopback
/// listener, before any auth logic, so a foreign page cannot read the store.
#[test]
fn dash_refuses_a_foreign_host() {
    let db = tmp_db();
    seed(&db, "rebinding fixture note");
    let (child, url, _) = spawn_console(&db, &[]);
    let _c = Console(child);
    let addr = addr_of(&url);
    let port = addr.rsplit(':').next().unwrap();

    for host in [
        "attacker.example".to_string(),
        format!("attacker.example:{port}"),
        format!("127.0.0.1.attacker.example:{port}"),
        format!("localhost.attacker.example:{port}"),
        "127.0.0.1:1".to_string(),
        format!("127.0.0.1:{port}x"),
    ] {
        for path in ["/", "/api/memories", "/health"] {
            let (st, res) = http_raw(
                &addr,
                &format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
            );
            assert_eq!(st, 403, "Host {host} {path}: {res}");
            assert!(!res.contains("rebinding fixture"), "{res}");
        }
    }
    // No Host at all is refused too: HTTP/1.1 requires one.
    let (st, res) = http_raw(
        &addr,
        "GET /api/memories HTTP/1.1\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(st, 403, "missing Host: {res}");
    for host in [
        format!("127.0.0.1:{port}"),
        format!("LOCALHOST:{port}"),
        format!("localhost:{port}"),
        "localhost".to_string(),
        "127.0.0.1".to_string(),
    ] {
        let (st, res) = http_raw(
            &addr,
            &format!("GET /api/memories HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
        );
        assert_eq!(st, 200, "Host {host}: {res}");
    }
    let _ = std::fs::remove_file(&db);
}

/// #381: a foreign page cannot stop the console or act on the store: shutdown
/// is POST-only and Origin-checked, and an Origin that merely *starts* like a
/// loopback one is foreign.
#[test]
fn dash_refuses_cross_site_shutdown_and_lookalike_origins() {
    let db = tmp_db();
    seed(&db, "shutdown fixture note");
    let (child, url, _) = spawn_console(&db, &[]);
    let _c = Console(child);
    let addr = addr_of(&url);

    // An <img src=…/api/shutdown> is a GET with no Origin.
    let (st, res) = http_get("/api/shutdown", &addr);
    assert_eq!(st, 405, "{res}");

    for origin in [
        "https://attacker.example",
        "http://127.0.0.1.attacker.example",
        "http://localhost.attacker.example:7499",
        "http://127.0.0.1:1@attacker.example",
        "null",
        // Portless is port 80: another origin.
        "http://127.0.0.1",
        "http://localhost",
    ] {
        let extra = format!("Origin: {origin}\r\n");
        let (st, res) = http_post_with("/api/shutdown", &addr, "", &extra);
        assert_eq!(st, 403, "shutdown from {origin}: {res}");
        let (st, res) = http_post_with("/api/action", &addr, "action=drop&id=x", &extra);
        assert_eq!(st, 403, "action from {origin}: {res}");
    }
    let (st, res) = http_post_with("/api/shutdown", &addr, "", "Sec-Fetch-Site: cross-site\r\n");
    assert_eq!(st, 403, "cross-site fetch metadata: {res}");

    let (st, _) = http_get("/health", &addr);
    assert_eq!(st, 200, "console survived");

    // The page's own forms still work: exact origin, same-origin metadata.
    let port = addr.rsplit(':').next().unwrap();
    let own = format!("Origin: http://localhost:{port}\r\nSec-Fetch-Site: same-origin\r\n");
    let (st, res) = http_post_with("/api/action?json", &addr, "action=drop&id=nope", &own);
    assert_ne!(st, 403, "same-origin action must pass the guard: {res}");
    let (st, res) = http_post_with("/api/shutdown?json", &addr, "", &own);
    assert_eq!(st, 200, "same-origin shutdown: {res}");
    let _ = std::fs::remove_file(&db);
}

/// Run the CLI against a throwaway store with a throwaway HOME, so neither
/// the store nor the wiring checks ever see the real machine.
fn anamn(db: &std::path::Path, args: &[&str]) -> std::process::Output {
    let home = db.with_extension("home");
    std::fs::create_dir_all(&home).unwrap();
    Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("anamn")
}

/// 130 memories in one import: 120 `project`, 10 `experience` (a facet the
/// old hard-coded chips omitted), the first one already expired.
fn seed_many(db: &std::path::Path) {
    let rows: Vec<_> = (0..130)
        .map(|i| {
            serde_json::json!({
                "id": format!("01J0000000000000000000{i:04}"),
                "body": format!("bulk row {i}\nsecond line {i}"),
                "facets": [if i < 120 { "project" } else { "experience" }],
                "tags": [],
                "provenance": null,
                "valid_from": null,
                "valid_to": if i == 0 { Some(1) } else { None },
            })
        })
        .collect();
    let file = db.with_extension("import.json");
    std::fs::write(&file, serde_json::to_vec(&rows).unwrap()).unwrap();
    let out = anamn(db, &["import", "--json", file.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
}

fn spawn_home_console(db: &std::path::Path) -> (Console, String) {
    let home = db.with_extension("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut child = Command::new(bin())
        .args([
            "dash",
            "--json",
            "--port",
            "0",
            "--token=dash-v2-secret-value",
        ])
        .env("ANAMN_DB", db)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("XDG_DATA_HOME", home.join("data"))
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
    (Console(child), addr_of(&url))
}

fn body_of(res: &str) -> &str {
    res.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("")
}

const TOK: &str = "dash-v2-secret-value";

/// #382: the list pages through the whole store, the count is the real
/// total, and the facet chips come from the store's own facets.
#[test]
fn dash_pages_past_100_with_real_total_and_store_facets() {
    let db = tmp_db();
    seed_many(&db);
    let (_c, addr) = spawn_home_console(&db);

    let (st, res) = http_get_authed("/api/memories", &addr, TOK);
    assert_eq!(st, 200, "{res}");
    assert_eq!(header(&res, "X-Total-Count"), Some("130"), "{res}");
    let page1: Vec<serde_json::Value> = serde_json::from_str(body_of(&res)).unwrap();
    assert_eq!(page1.len(), 100);
    let (_, res) = http_get_authed("/api/memories?offset=100", &addr, TOK);
    let page2: Vec<serde_json::Value> = serde_json::from_str(body_of(&res)).unwrap();
    assert_eq!(page2.len(), 30);
    let (_, res) = http_get_authed("/api/memories?offset=120&limit=5", &addr, TOK);
    let page3: Vec<serde_json::Value> = serde_json::from_str(body_of(&res)).unwrap();
    assert_eq!(page3.len(), 5);

    let (st, res) = http_get_authed("/api/facets", &addr, TOK);
    assert_eq!(st, 200, "{res}");
    let facets: Vec<serde_json::Value> = serde_json::from_str(body_of(&res)).unwrap();
    assert!(
        facets.contains(&serde_json::json!({"facet": "project", "count": 120})),
        "{facets:?}"
    );
    assert!(
        facets.contains(&serde_json::json!({"facet": "experience", "count": 10})),
        "{facets:?}"
    );

    let (st, html) = http_get_authed("/", &addr, TOK);
    assert_eq!(st, 200);
    assert!(html.contains("Memories (130)"), "tab shows the real total");
    assert!(html.contains("data-facet=\"experience\""), "chip from data");
    assert!(
        !html.contains("data-facet=\"failure\""),
        "no hard-coded chip"
    );
    assert_eq!(html.matches("class=\"memory-card\"").count(), 100);
    assert!(html.contains("href=\"/?page=2\""), "next-page link");

    let (_, html) = http_get_authed("/?page=2", &addr, TOK);
    assert_eq!(html.matches("class=\"memory-card\"").count(), 30);
    assert!(html.contains("href=\"/?page=1\""), "previous-page link");

    // Out-of-range pages clamp; a stray bare pair does not drop the page.
    let (_, html) = http_get_authed("/?page=999", &addr, TOK);
    assert_eq!(html.matches("class=\"memory-card\"").count(), 30);
    let (_, html) = http_get_authed("/?page=0", &addr, TOK);
    assert_eq!(html.matches("class=\"memory-card\"").count(), 100);
    let (_, html) = http_get_authed("/?x&page=2", &addr, TOK);
    assert_eq!(html.matches("class=\"memory-card\"").count(), 30);

    // The facet filters the whole store server-side, not just one page.
    let (_, html) = http_get_authed("/?facet=experience", &addr, TOK);
    assert_eq!(html.matches("class=\"memory-card\"").count(), 10);
    assert!(html.contains("10 of 130"), "filtered count is honest");
}

/// #382: each edge is drawn once, nodes are labelled by their first line, and
/// the review reason is a word, not a Rust `Debug` string.
#[test]
fn dash_graph_draws_each_edge_once_and_review_reason_is_text() {
    let db = tmp_db();
    seed_many(&db);
    // Both ends on one page: the ten `experience` rows fit on one.
    let a = "01J00000000000000000000120";
    let b = "01J00000000000000000000121";
    let out = anamn(&db, &["link", a, b, "--as", "relates"]);
    assert!(out.status.success(), "{out:?}");
    let (_c, addr) = spawn_home_console(&db);

    let (_, html) = http_get_authed("/?facet=experience", &addr, TOK);
    let script = html.split("<script").nth(1).expect("script");
    assert_eq!(script.matches("\"rel\":").count(), 1, "one edge: {script}");
    assert!(script.contains("\"label\":\"bulk row 120\""), "first line");
    assert!(!script.contains("id.substring(0, 8)"), "label, not id");
    let (_, html) = http_get_authed("/", &addr, TOK);
    assert!(html.contains(">expired<"), "reason as a word");
    assert!(!html.contains(">Expired<"), "no Debug formatting");

    let (st, res) = http_get_authed(&format!("/api/graph?id={a}"), &addr, TOK);
    assert_eq!(st, 200, "{res}");
    let g: serde_json::Value = serde_json::from_str(body_of(&res)).unwrap();
    assert_eq!(g["edges"].as_array().unwrap().len(), 1, "{g}");
    assert!(
        g["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n["label"].is_string()),
        "{g}"
    );
}

/// #382: the sync and health panels are local, read-only, and never carry a
/// key or a token.
#[test]
fn dash_sync_and_health_panels_are_local_and_keyless() {
    let db = tmp_db();
    seed(&db, "sync panel fixture");
    let mailbox = db.with_extension("mailbox");
    std::fs::create_dir_all(&mailbox).unwrap();
    let url = format!("file://{}", mailbox.display());
    let out = anamn(&db, &["sync", "on", &url]);
    assert!(out.status.success(), "{out:?}");
    let device = String::from_utf8(anamn(&db, &["sync", "status", "--json"]).stdout).unwrap();
    let device: serde_json::Value = serde_json::from_str(&device).unwrap();
    let device = device["data"]["device_id"].as_str().unwrap().to_string();
    let (_c, addr) = spawn_home_console(&db);

    let (st, res) = http_get_authed("/api/sync", &addr, TOK);
    assert_eq!(st, 200, "{res}");
    let s: serde_json::Value = serde_json::from_str(body_of(&res)).unwrap();
    assert_eq!(s["enabled"], true, "{s}");
    assert_eq!(s["url"], url.as_str(), "{s}");
    assert_eq!(s["device_id"], device.as_str(), "{s}");
    assert!(s["pending"].as_u64().unwrap() >= 1, "{s}");
    assert!(s["last_sync_at"].is_null(), "{s}");
    assert_eq!(
        s["stale"], false,
        "a fresh unpushed write is not stale: {s}"
    );
    assert!(s["oldest_pending_at"].is_i64(), "{s}");
    assert!(s["stale_after_secs"].as_i64().unwrap() > 0, "{s}");
    let seen = s["devices_seen"].as_array().unwrap();
    assert!(
        seen.iter().any(|d| d["device_id"] == device.as_str()
            && d["memories"] == 1
            && d["last_write_at"].is_i64()),
        "{s}"
    );

    let (st, res) = http_get_authed("/api/doctor", &addr, TOK);
    assert_eq!(st, 200, "{res}");
    let d: serde_json::Value = serde_json::from_str(body_of(&res)).unwrap();
    assert!(d["key_source"].is_string(), "{d}");
    assert!(d["harnesses"].is_array(), "{d}");
    assert_eq!(d["memories_live"], 1, "{d}");
    // The panel reads the census by its serialized name.
    assert!(d["lifecycle"]["long-term"].is_u64(), "{d}");
    let (_, page) = http_get_authed("/", &addr, TOK);
    assert!(page.contains("d.lifecycle['long-term']"), "panel key");
    assert_eq!(d["llm"]["probe"], serde_json::Value::Null, "{d}");

    // The mailbox roster is a network call: its own route, never the page.
    // A file:// mailbox has none, and says so instead of failing.
    let (st, res) = http_get_authed("/api/sync/devices", &addr, TOK);
    assert_eq!(st, 200, "{res}");
    let r: serde_json::Value = serde_json::from_str(body_of(&res)).unwrap();
    assert_eq!(r["available"], false, "{r}");
    assert!(r["reason"].is_string(), "{r}");

    let (_, html) = http_get_authed("/", &addr, TOK);
    assert!(html.contains("id=\"tab-health\""), "health tab");
    assert!(html.contains(&device), "own device on the sync tab");
    for res in [&html, &res] {
        assert!(!res.contains(TOK), "token leaked");
        assert!(!res.contains("wp-dash-key"), "store key leaked");
    }
    for route in ["/api/sync", "/api/doctor"] {
        let (_, res) = http_get_authed(route, &addr, TOK);
        assert!(!body_of(&res).contains(TOK), "{route} leaked the token");
        assert!(
            !body_of(&res).contains("wp-dash-key"),
            "{route} leaked the key"
        );
    }
}

/// A chat-completions stub that answers every request with `content`.
fn llm_stub(content: &'static str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            common::read_request(&mut s);
            let reply =
                serde_json::json!({"choices": [{"message": {"content": content}}]}).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    format!("http://{addr}/v1")
}

/// Two captured turns settled into two pending proposals by a stub LLM.
fn seed_proposals(db: &std::path::Path) -> Vec<serde_json::Value> {
    let url =
        llm_stub("ADD c1: Deploys go out on <b>Tuesdays</b>.\nADD c2: The staging host is green.");
    let cfg = db.with_extension("cfg").join("anamn");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("config.toml"),
        format!("[extract]\nprovider = \"ollama\"\nmodel = \"stub\"\nbase_url = \"{url}\"\n"),
    )
    .unwrap();
    let home = db.with_extension("home");
    std::fs::create_dir_all(&home).unwrap();
    let hook = |args: &[&str], stdin: &str| {
        let mut child = Command::new(bin())
            .args(args)
            .env("ANAMN_DB", db)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("ANAMN_TEST_KEY", "wp-dash-key")
            .env("ANAMN_HARNESS", "pi")
            .env("ANAMN_SESSION", "s-dash-v3")
            .env_remove("ANAMN_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    for turn in [
        "always deploy on tuesdays, never on fridays",
        "always use the green staging host from now on",
    ] {
        hook(
            &["hook", "capture", "--json"],
            &serde_json::json!({"user": turn}).to_string(),
        );
    }
    hook(&["hook", "settle", "--json", "--every", "0"], "");
    pending_of(db)
}

fn pending_of(db: &std::path::Path) -> Vec<serde_json::Value> {
    let out = anamn(db, &["maintain", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let env: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    env["data"]["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["kind"] == "distil" || p["kind"] == "supersede")
        .cloned()
        .collect()
}

fn live_rows(db: &std::path::Path) -> serde_json::Value {
    let out = anamn(db, &["export", "--plaintext", "--confirm"]);
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// #383: the Review tab lists pending proposals with a text diff, and
/// accept / reject act on one at a time through `/api/action`, behind the
/// token and the Origin check, each answering with a receipt.
#[test]
fn dash_accepts_and_rejects_one_proposal_with_a_receipt() {
    let db = tmp_db();
    anamn(&db, &["init", "--json"]);
    let props = seed_proposals(&db);
    assert_eq!(props.len(), 2, "{props:?}");
    let (a, b) = (
        props[0]["pending"].as_str().unwrap().to_string(),
        props[1]["pending"].as_str().unwrap().to_string(),
    );
    let (_console, addr) = spawn_home_console(&db);

    let (st, page) = http_get_authed("/", &addr, TOK);
    assert_eq!(st, 200);
    let html = body_of(&page);
    assert!(html.contains("Pending proposals (2)"), "{html}");
    assert!(html.contains(&a) && html.contains(&b));
    assert!(
        html.contains("+ Deploys go out on &lt;b&gt;Tuesdays&lt;/b&gt;."),
        "the fact is an escaped + line"
    );
    assert!(!html.contains("<b>Tuesdays</b>"), "never markup");
    assert!(
        html.contains("- always deploy on tuesdays, never on fridays"),
        "the retired turn is a - line"
    );
    assert!(
        html.contains("data-confirm=\"Write this fact"),
        "accept asks first"
    );
    assert!(
        html.contains("data-confirm=\"Reject proposal"),
        "reject asks first"
    );
    assert!(!has_inline_handler(html));

    // No token: refused, nothing applied.
    let (st, _) = http_post(
        "/api/action?json",
        &addr,
        &format!("action=accept-proposal&id={a}"),
    );
    assert_eq!(st, 401);
    // A foreign Origin with the token: refused, nothing applied.
    let (st, _) = http_post_with(
        "/api/action?json",
        &addr,
        &format!("action=accept-proposal&id={a}"),
        &format!("Authorization: Bearer {TOK}\r\nOrigin: https://evil.example\r\n"),
    );
    assert_eq!(st, 403);
    assert_eq!(pending_of(&db).len(), 2, "refused posts applied nothing");

    let same = format!("Authorization: Bearer {TOK}\r\nOrigin: http://{addr}\r\n");
    let (st, res) = http_post_with(
        "/api/action?json",
        &addr,
        &format!("action=accept-proposal&id={a}"),
        &same,
    );
    assert_eq!(st, 200, "{res}");
    let r: serde_json::Value = serde_json::from_str(body_of(&res)).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["receipt"]["proposal"], a.as_str(), "{r}");
    assert_eq!(r["receipt"]["result"], "distilled", "{r}");
    assert_eq!(r["receipt"]["retired"], props[0]["ids"], "{r}");
    let left = pending_of(&db);
    assert_eq!(left.len(), 1, "accept one of two leaves one: {left:?}");
    assert_eq!(left[0]["pending"], b.as_str());

    let before = live_rows(&db);
    let (st, res) = http_post_with(
        "/api/action?json",
        &addr,
        &format!("action=reject-proposal&id={b}"),
        &same,
    );
    assert_eq!(st, 200, "{res}");
    let r: serde_json::Value = serde_json::from_str(body_of(&res)).unwrap();
    assert_eq!(r["receipt"]["result"], "rejected", "{r}");
    assert_eq!(r["receipt"]["memories_changed"], 0, "{r}");
    assert_eq!(live_rows(&db), before, "reject changed no memory");
    assert!(pending_of(&db).is_empty());

    // Gone now: a clean 404, not a 500.
    let (st, _) = http_post_with(
        "/api/action?json",
        &addr,
        &format!("action=reject-proposal&id={b}"),
        &same,
    );
    assert_eq!(st, 404);
}

/// #394: the redirect that sets the token cookie stays on this console and
/// keeps every query parameter but the token.
#[test]
fn dash_cookie_redirect_stays_on_host_and_keeps_the_view() {
    let db = tmp_db();
    anamn(&db, &["init", "--json"]);
    let (_console, addr) = spawn_home_console(&db);
    let get = |target: &str| {
        http_raw(
            &addr,
            &format!("GET {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
        )
    };
    for (target, want) in [
        (format!("//evil.example/?token={TOK}"), "/"),
        (format!("/\\evil.example/?token={TOK}"), "/"),
        (
            format!("/?token={TOK}&q=deploy&page=2"),
            "/?q=deploy&page=2",
        ),
        (
            format!("/?q=a%20b&token={TOK}&facet=project"),
            "/?q=a%20b&facet=project",
        ),
        (format!("/?token={TOK}"), "/"),
    ] {
        let (st, res) = get(&target);
        assert_eq!(st, 302, "{target}: {res}");
        assert_eq!(header(&res, "location"), Some(want), "{target}");
    }
}

/// A console in the test's own HOME with `args`, and its listen envelope.
fn spawn_home_console_with(
    db: &std::path::Path,
    args: &[&str],
) -> (Console, String, serde_json::Value) {
    let home = db.with_extension("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut all = vec!["dash", "--json", "--port", "0"];
    all.extend_from_slice(args);
    let mut child = Command::new(bin())
        .args(&all)
        .env("ANAMN_DB", db)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("XDG_DATA_HOME", home.join("data"))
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
    (Console(child), url, env)
}

/// A same-origin POST carrying `token` as a Bearer header.
fn admin_post(path: &str, addr: &str, token: &str, body: &str) -> (u16, String) {
    http_post_with(
        path,
        addr,
        body,
        &format!("Authorization: Bearer {token}\r\nOrigin: http://{addr}\r\n"),
    )
}

/// Stub P7 Worker for the admin actions (#384): an allowlist, signed
/// invites that hand back a fixed nonce, revoke that refuses the last
/// device without `reopen=bootstrap` as the real Worker does, and an empty
/// push/pull.
fn serve_admin_worker(
    initial: Vec<String>,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::sync::{Arc, Mutex};
    let members = Arc::new(Mutex::new(initial));
    let shared = Arc::clone(&members);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for incoming in listener.incoming().take(64) {
            let Ok(mut s) = incoming else { continue };
            let req = common::read_request(&mut s);
            let line = req.lines().next().unwrap_or("").to_string();
            let body_after = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
            let mut members = members.lock().expect("lock");
            let query = |key: &str| {
                line.split(&format!("{key}="))
                    .nth(1)
                    .unwrap_or("")
                    .split(&[' ', '&'][..])
                    .next()
                    .unwrap_or("")
                    .to_string()
            };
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
                let fresh = !members.contains(&id);
                if fresh {
                    members.push(id.clone());
                }
                (
                    200,
                    format!(r#"{{"ok":true,"enrolled":{fresh},"device_id":"{id}"}}"#),
                )
            } else if line.starts_with("DELETE /v1/devices") {
                let id = query("device_id");
                if members.len() == 1 && members[0] == id && !line.contains("reopen=bootstrap") {
                    (
                        409,
                        r#"{"ok":false,"error":{"code":"last-device"}}"#.to_string(),
                    )
                } else {
                    let before = members.len();
                    members.retain(|d| d != &id);
                    let removed = members.len() < before;
                    (
                        200,
                        format!(r#"{{"ok":true,"revoked":{removed},"mailbox_mode":"allowlist"}}"#),
                    )
                }
            } else if line.starts_with("POST /v1/invites") {
                (
                    200,
                    r#"{"ok":true,"nonce":"n0nce-dash-384","expires_at":9999999999}"#.to_string(),
                )
            } else if line.starts_with("POST /v1/push") {
                (
                    200,
                    r#"{"ok":true,"accepted":1,"duplicates":0}"#.to_string(),
                )
            } else if line.starts_with("GET /v1/pull") {
                (200, r#"{"ok":true,"events":[]}"#.to_string())
            } else {
                (
                    404,
                    r#"{"ok":false,"error":{"code":"not-found"}}"#.to_string(),
                )
            };
            drop(members);
            let resp = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    (format!("http://{addr}"), shared)
}

/// #384: admin actions need a console started with `--admin`. A token-less
/// console and a write-scope one refuse them; an admin one still refuses a
/// cross-origin POST or a GET, and only it shows the controls.
#[test]
fn dash_admin_actions_need_an_admin_console() {
    let db = tmp_db();
    seed(&db, "admin gate fixture");

    let (_c, url, _) = spawn_home_console_with(&db, &[]);
    let addr = addr_of(&url);
    let (st, res) = http_post_with(
        "/api/sync/now",
        &addr,
        "",
        &format!("Origin: http://{addr}\r\n"),
    );
    assert_eq!(st, 403, "{res}");
    assert!(body_of(&res).contains("--admin"), "{res}");
    drop(_c);

    let (_c, url, env) = spawn_home_console_with(&db, &["--token"]);
    assert_eq!(env["data"]["token_scope"], "write");
    let addr = addr_of(&url);
    let tok = token_of(&url).unwrap();
    let (st, res) = admin_post("/api/sync/now", &addr, &tok, "");
    assert_eq!(st, 403, "{res}");
    assert!(body_of(&res).contains("--admin"), "{res}");
    let (_, page) = http_get_authed("/", &addr, &tok);
    assert!(
        !page.contains("id=\"sync-now-btn\""),
        "no admin controls for write scope"
    );
    drop(_c);
    // Reusing that write-scope value with --admin refuses to start rather
    // than serving a console whose admin actions all 403.
    let home = db.with_extension("home");
    let out = Command::new(bin())
        .args(["dash", "--json", "--port", "0", "--admin"])
        .arg(format!("--token={tok}"))
        .env("ANAMN_DB", &db)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("ANAMN_TEST_KEY", "wp-dash-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("dash run");
    assert!(
        !out.status.success(),
        "--admin with a write token must fail"
    );
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("admin-scope token"), "{all}");

    let (_c, url, env) = spawn_home_console_with(&db, &["--admin"]);
    assert_eq!(env["data"]["auth"], "token");
    assert_eq!(env["data"]["token_scope"], "admin");
    let addr = addr_of(&url);
    let tok = token_of(&url).expect("--admin mints a token");
    let (_, page) = http_get_authed("/", &addr, &tok);
    assert!(page.contains("id=\"sync-now-btn\""), "admin controls shown");
    assert!(!has_inline_handler(&page));
    // Sync is off here: the action runs and reports that, not a 403.
    let (st, res) = admin_post("/api/sync/now", &addr, &tok, "");
    assert_eq!(st, 400, "{res}");
    assert!(body_of(&res).contains("sync"), "{res}");
    let (st, _) = http_post_with(
        "/api/sync/now",
        &addr,
        "",
        &format!("Authorization: Bearer {tok}\r\nOrigin: http://evil.example\r\n"),
    );
    assert_eq!(st, 403, "cross-origin admin POST refused");
    let (st, _) = http_get_authed("/api/sync/now", &addr, &tok);
    assert_eq!(st, 405, "admin actions are POST only");
    drop(_c);
    // The same admin-scope value on a console without --admin unlocks
    // nothing: the flag and the scope are both required.
    let arg = format!("--token={tok}");
    let (_c, url, _) = spawn_home_console_with(&db, &[&arg]);
    let addr = addr_of(&url);
    let (_, page) = http_get_authed("/", &addr, &tok);
    assert!(!page.contains("id=\"sync-now-btn\""), "{page}");
    let (st, res) = admin_post("/api/sync/now", &addr, &tok, "");
    assert_eq!(st, 403, "{res}");
    assert!(body_of(&res).contains("--admin"), "{res}");
    drop(_c);
    let _ = std::fs::remove_file(&db);
}

/// #384: an admin console syncs, writes an invite to a `0600` file and
/// answers with only its path and the command (never the invite, which
/// holds the mailbox key), revokes a device, and still refuses the last
/// one. Roster rows carry the newest write this store has seen from each.
#[cfg(unix)]
#[test]
fn dash_admin_syncs_invites_to_a_file_and_revokes_but_not_the_last() {
    use std::os::unix::fs::PermissionsExt as _;
    let db = tmp_db();
    let (worker, members) = serve_admin_worker(vec!["dev-other".to_string()]);
    let join = format!("anamn-sync:1|{worker}|toktok|mailbox-key-384");
    let out = anamn(&db, &["init", "--sync", &join, "--json"]);
    assert!(out.status.success(), "{out:?}");
    let out = anamn(&db, &["sync", "enroll", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let me: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let me = me["data"]["device_id"].as_str().unwrap().to_string();
    seed(&db, "admin sync fixture");

    let (_c, url, _) = spawn_home_console_with(&db, &["--admin"]);
    let addr = addr_of(&url);
    let tok = token_of(&url).unwrap();

    let (st, res) = admin_post("/api/sync/now", &addr, &tok, "");
    assert_eq!(st, 200, "{res}");
    let r: serde_json::Value = serde_json::from_str(body_of(&res)).unwrap();
    assert!(r["pushed"].as_u64().unwrap() >= 1, "{r}");

    let (st, res) = http_get_authed("/api/sync/devices", &addr, &tok);
    assert_eq!(st, 200, "{res}");
    let r: serde_json::Value = serde_json::from_str(body_of(&res)).unwrap();
    let rows = r["rows"].as_array().expect("rows");
    let mine = rows
        .iter()
        .find(|d| d["device_id"] == me.as_str())
        .expect("own row");
    assert!(mine["last_write_at"].is_i64(), "{r}");
    assert_eq!(mine["this_device"], true);
    let other = rows
        .iter()
        .find(|d| d["device_id"] == "dev-other")
        .expect("other row");
    assert!(
        other["last_write_at"].is_null(),
        "no write seen from it: {r}"
    );

    let (st, res) = admin_post("/api/sync/invite", &addr, &tok, "for=");
    assert_eq!(st, 400, "an invite names the device it is for: {res}");
    let (st, res) = admin_post("/api/sync/invite", &addr, &tok, "for=dev-new");
    assert_eq!(st, 200, "{res}");
    assert!(
        !res.contains("mailbox-key-384"),
        "the mailbox key leaked: {res}"
    );
    assert!(!res.contains("n0nce-dash-384"), "the invite leaked: {res}");
    let r: serde_json::Value = serde_json::from_str(body_of(&res)).unwrap();
    let path = std::path::PathBuf::from(r["path"].as_str().expect("path"));
    assert!(
        r["command"].as_str().unwrap().contains("sync accept -"),
        "{r}"
    );
    let meta = std::fs::metadata(&path).expect("invite file");
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let invite = std::fs::read_to_string(&path).unwrap();
    assert!(invite.contains("mailbox-key-384") && invite.contains("n0nce-dash-384"));
    std::fs::remove_file(&path).unwrap();

    let (st, res) = admin_post("/api/sync/revoke", &addr, &tok, "device_id=dev-other");
    assert_eq!(st, 200, "{res}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body_of(&res)).unwrap()["revoked"],
        true
    );
    let (st, res) = admin_post("/api/sync/revoke", &addr, &tok, &format!("device_id={me}"));
    assert_eq!(st, 409, "the last device stays: {res}");
    assert!(body_of(&res).contains("last device"), "{res}");
    assert_eq!(*members.lock().unwrap(), vec![me.clone()]);
    drop(_c);
    let _ = std::fs::remove_file(&db);
}
