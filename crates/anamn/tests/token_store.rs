//! Scoped token store tests (issue #273).
//!
//! Tests the token store contract:
//! - create/list/revoke/log
//! - No plaintext token stored in encrypted store (bytes and queried rows)
//! - Scopes hide AND refuse at dispatch in MCP (and only the server can
//!   produce the refusal it emits)
//! - Expiry and daily window enforced per call
//! - Revoke takes effect on the next call for both Dash and MCP
//! - Per-scope allowlist, default deny: a `read` token reaches no writer,
//!   and no mutating command (`key rekey`, `review --drop`, `entity`,
//!   `reflect --provider`, `doctor --rebuild-*`, `context --record`) changes
//!   anything; the same flags do write for an admin credential
//! - Admin scope required for token, sync, maintain --apply, forget --hard
//! - `--ttl` is a duration or an absolute timestamp, never a panic
//! - `/api/shutdown` needs write scope and a refusal leaves the listener up
//! - The Dash `--token` alias is registered bounded, labelled, audited, and
//!   refuses to re-register a revoked secret
//! - A failed audit write leaves no token created or revoked
//! - `forget --hard` purges the serve log for the erased body
//! - The MCP child receives the credential in its environment, not argv

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!(
        "anamn-test-tok-{}-{}-{}.db",
        std::process::id(),
        n,
        tag
    ));
    let _ = std::fs::remove_file(&p);
    p
}

fn env_cmd(db: &Path) -> Command {
    let mut cmd = Command::new(bin());
    cmd.env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "test-key-wp1a")
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION");
    cmd
}

fn run_json(db: &Path, args: &[&str]) -> (i32, Value) {
    let (code, val, _) = run_env(db, args, &[]);
    (code, val)
}

/// Run with extra environment, returning exit code, parsed envelope (Null
/// when stdout is not JSON) and stderr.
fn run_env(db: &Path, args: &[&str], envs: &[(&str, &str)]) -> (i32, Value, String) {
    let mut cmd = env_cmd(db);
    cmd.args(args).arg("--json");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run anamn");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let val: Value = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    (
        out.status.code().unwrap_or(-1),
        val,
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// `--token=<t>`: the flag is `global` with an optional value, so it
/// requires `=` and cannot swallow the next positional.
fn tok_flag(t: &str) -> String {
    format!("--token={t}")
}

fn create_token(db: &Path, name: &str, scope: &str) -> String {
    let (code, res) = run_json(db, &["token", "create", "--name", name, "--scope", scope]);
    assert_eq!(code, 0, "token create {name}: {res}");
    res["data"]["token"]
        .as_str()
        .unwrap_or_else(|| panic!("no plaintext token: {res}"))
        .to_string()
}

/// Raw SQLCipher view of the store, for the state a command claims not to
/// have changed.
fn raw(db: &Path) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(db).expect("raw open");
    conn.pragma_update(None, "key", "test-key-wp1a")
        .expect("sqlcipher key");
    conn
}

fn count(conn: &rusqlite::Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).expect(sql)
}

/// Wait until `child` exits or `limit` passes; `None` means it was still
/// running (it started serving) and has been killed.
fn wait_exit_or_kill(
    child: &mut std::process::Child,
    limit: Duration,
) -> Option<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return Some(status);
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A console that is killed and reaped when the test ends, however it ends:
/// a panicking assertion would otherwise skip the explicit kill and leave a
/// listener running after the run (#409).
struct Console(std::process::Child);

impl std::ops::Deref for Console {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Console {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start `dash` on an ephemeral port and read its listen line. The console
/// stops when the returned guard drops, if nothing stopped it sooner.
fn spawn_dash(db: &Path, extra: &[&str]) -> (Console, String) {
    let mut args = vec!["dash", "--json", "--port", "0"];
    args.extend_from_slice(extra);
    let mut child = env_cmd(db)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("dash spawn");
    let stdout = child.stdout.take().expect("stdout");
    let mut line = String::new();
    BufReader::new(stdout)
        .read_line(&mut line)
        .expect("listen json");
    let env: Value = serde_json::from_str(&line)
        .unwrap_or_else(|e| panic!("dash did not print a listen line: {line:?} ({e})"));
    let url = env["data"]["url"].as_str().expect("listen url").to_string();
    (Console(child), url)
}

/// `host:port` from a listen URL.
fn addr_of(url: &str) -> String {
    url.split('?')
        .next()
        .unwrap()
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_string()
}

#[allow(dead_code)]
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

fn http_post_authed(url_path: &str, addr: &str, token: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).expect("connect dash");
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let req = format!(
        "POST {url_path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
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

/// Serve MCP once for a batch of requests. The token rides in the
/// environment (never argv), which is also the documented form.
fn mcp_serve(db: &Path, token: Option<&str>, requests: &[&str]) -> Vec<Value> {
    mcp_serve_opts(db, token, false, requests)
}

fn mcp_serve_opts(
    db: &Path,
    token: Option<&str>,
    read_only: bool,
    requests: &[&str],
) -> Vec<Value> {
    let mut cmd = env_cmd(db);
    cmd.arg("mcp");
    if read_only {
        cmd.arg("--read-only");
    }
    match token {
        Some(t) => {
            cmd.env("ANAMN_TOKEN", t);
        }
        None => {
            cmd.env_remove("ANAMN_TOKEN");
        }
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn anamn mcp");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        for r in requests {
            writeln!(stdin, "{r}").expect("write request");
        }
    }
    let out = child.wait_with_output().expect("wait");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("bad response line {l}: {e}")))
        .collect()
}

#[test]
fn token_crud_and_no_plaintext_stored() {
    let db = tmp_db("crud");
    let (code, _res) = run_json(&db, &["init"]);
    assert_eq!(code, 0);

    // Create a read token
    let (code, res) = run_json(
        &db,
        &[
            "token",
            "create",
            "--name",
            "test-tok",
            "--scope",
            "read",
            "--ttl",
            "30d",
            "--harness",
            "test-harness",
        ],
    );
    assert_eq!(code, 0, "token create failed: {res}");
    assert_eq!(res["ok"], true);
    let plaintext_token = res["data"]["token"].as_str().expect("plaintext token");
    assert!(
        plaintext_token.starts_with("tok_"),
        "expected tok_ prefix, got {plaintext_token}"
    );
    assert_eq!(res["data"]["name"], "test-tok");
    assert_eq!(res["data"]["scope"], "read");
    assert_eq!(res["data"]["harness"], "test-harness");
    assert!(res["data"]["expires_at"].as_i64().is_some());

    // 1. The store file and its sidecars carry no plaintext *bytes*. They are
    //    SQLCipher-encrypted, so a value stored in a column can never appear
    //    here — this can only catch a plaintext copy written beside the store
    //    (a file at the same path), never a column value. It stays because it
    //    is cheap and it does pin that the token leaks into no file next to
    //    the store; the row-level scan below is what pins that what is stored
    //    is the hash, not the secret.
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut sidecar = db.as_os_str().to_owned();
        sidecar.push(suffix);
        let Ok(bytes) = std::fs::read(std::path::PathBuf::from(sidecar)) else {
            continue;
        };
        assert!(
            !bytes
                .windows(plaintext_token.len())
                .any(|w| w == plaintext_token.as_bytes()),
            "the plaintext token must not appear in the store file or its sidecars!"
        );
    }

    // 2. Verify plaintext token does NOT appear in queried rows of SQLite tables
    let raw_conn = raw(&db);
    let tables: Vec<String> = raw_conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();

    for table in tables {
        let mut stmt = raw_conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let col_count = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for i in 0..col_count {
                if let Ok(val) = row.get::<_, String>(i) {
                    assert!(
                        !val.contains(plaintext_token),
                        "plaintext token found in table {table} column {i}!"
                    );
                }
            }
        }
    }

    // List tokens
    let (code, list_res) = run_json(&db, &["token", "list"]);
    assert_eq!(code, 0);
    assert_eq!(list_res["ok"], true);
    let list_arr = list_res["data"].as_array().expect("array of tokens");
    assert_eq!(list_arr.len(), 1);
    assert_eq!(list_arr[0]["name"], "test-tok");
    assert_eq!(list_arr[0]["scope"], "read");
    assert_eq!(list_arr[0]["harness"], "test-harness");
    // Ensure plaintext token and hash are NOT leaked in list
    assert!(list_arr[0].get("token").is_none());
    assert!(list_arr[0].get("token_hash").is_none());

    // Check token log
    let (code, log_res) = run_json(&db, &["token", "log"]);
    assert_eq!(code, 0);
    let log_arr = log_res["data"].as_array().expect("array of audit logs");
    assert!(
        log_arr
            .iter()
            .any(|entry| entry["action"] == "create" && entry["name"] == "test-tok"),
        "audit log must record token create: {log_res}"
    );

    // Revoke token
    let (code, rev_res) = run_json(&db, &["token", "revoke", "test-tok"]);
    assert_eq!(code, 0);
    assert_eq!(rev_res["ok"], true);

    // Check list shows revoked
    let (code, list_res2) = run_json(&db, &["token", "list"]);
    assert_eq!(code, 0);
    let list_arr2 = list_res2["data"].as_array().unwrap();
    assert!(
        list_arr2[0]["revoked_at"].as_i64().is_some() || list_arr2[0]["revoked"] == true,
        "token must show as revoked: {list_res2}"
    );

    // Check log shows revoke
    let (code, log_res2) = run_json(&db, &["token", "log"]);
    assert_eq!(code, 0);
    let log_arr2 = log_res2["data"].as_array().unwrap();
    assert!(
        log_arr2
            .iter()
            .any(|entry| entry["action"] == "revoke" && entry["name"] == "test-tok"),
        "audit log must record token revoke: {log_res2}"
    );
}

/// The instructions follow what the token may do, as `tools/list` does: a
/// read token, or one that does not validate, is never told to `remember`
/// (#298).
#[test]
fn mcp_instructions_follow_the_token_scope() {
    let db = tmp_db("mcp-instructions");
    let (code, _) = run_json(&db, &["init"]);
    assert_eq!(code, 0);
    let read_token = create_token(&db, "r-tok", "read");
    let write_token = create_token(&db, "w-tok", "write");
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
    for (token, writes) in [
        (read_token.as_str(), false),
        (write_token.as_str(), true),
        ("not-a-token", false),
    ] {
        let res = mcp_serve(&db, Some(token), &[init]);
        let text = res[0]["result"]["instructions"]
            .as_str()
            .unwrap_or_else(|| panic!("instructions: {}", res[0]));
        assert_eq!(text.contains("`remember`"), writes, "{token}: {text}");
    }
}

#[test]
fn mcp_scopes_hide_and_refuse() {
    let db = tmp_db("mcp-scope");
    let (code, _) = run_json(&db, &["init"]);
    assert_eq!(code, 0);

    let read_token = create_token(&db, "r-tok", "read");
    let write_token = create_token(&db, "w-tok", "write");

    // 1. With read token: tools/list must HIDE remember
    let list_req = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    let res = mcp_serve(&db, Some(&read_token), &[list_req]);
    assert_eq!(res.len(), 1);
    let tools = res[0]["result"]["tools"].as_array().unwrap();
    assert!(
        !tools.iter().any(|t| t["name"] == "remember"),
        "read token must NOT advertise remember tool"
    );

    // 2. With read token: tools/call for remember must be REFUSED at the
    //    server's own dispatch, before any child runs. The child's refusal
    //    ("write scope required for this command") is a *different*
    //    message, so equality pins which layer refused (#273 review).
    let call_req = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"remember","arguments":{"text":"try write"}}}"#;
    let res = mcp_serve(&db, Some(&read_token), &[call_req]);
    assert_eq!(res.len(), 1);
    assert_eq!(
        res[0]["result"]["isError"], true,
        "read token calling remember must return isError: true"
    );
    let text = res[0]["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        text, "this server is read-only: remember is not exposed",
        "the server itself must refuse, not the re-exec'd child: {text}"
    );

    // 2b. The oracle only a server-side refusal can pass: a *write*-scoped
    //     credential, on a server that was started `--read-only`. The child
    //     would allow the write, so a pass here can only come from the
    //     server's dispatch, and nothing may have been written.
    let res = mcp_serve_opts(&db, Some(&write_token), true, &[list_req]);
    let tools_ro = res[0]["result"]["tools"].as_array().unwrap();
    assert!(
        !tools_ro.iter().any(|t| t["name"] == "remember"),
        "--read-only must hide remember even for a write credential"
    );
    let probe = "read-only-oracle-probe";
    let ro_call = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"remember","arguments":{{"text":"{probe}"}}}}}}"#
    );
    let res = mcp_serve_opts(&db, Some(&write_token), true, &[&ro_call]);
    assert_eq!(res[0]["result"]["isError"], true, "{:?}", res[0]);
    assert_eq!(
        res[0]["result"]["content"][0]["text"].as_str().unwrap(),
        "this server is read-only: remember is not exposed"
    );
    let (code, found) = run_json(&db, &["search", probe]);
    assert_eq!(code, 0, "{found}");
    assert_eq!(
        found["total"], 0,
        "a refused read-only call must not have written anything: {found}"
    );

    // 3. With write token: tools/list advertises remember, tools/call succeeds
    let res_w_list = mcp_serve(&db, Some(&write_token), &[list_req]);
    let tools_w = res_w_list[0]["result"]["tools"].as_array().unwrap();
    assert!(
        tools_w.iter().any(|t| t["name"] == "remember"),
        "write token must advertise remember tool"
    );

    let res_w_call = mcp_serve(&db, Some(&write_token), &[call_req]);
    assert_eq!(res_w_call.len(), 1);
    assert_eq!(
        res_w_call[0]["result"]["isError"], false,
        "write token calling remember must succeed: {:?}",
        res_w_call[0]
    );
}

#[test]
fn expiry_and_window_enforced_per_call() {
    let db = tmp_db("expiry-window");
    let (code, _) = run_json(&db, &["init"]);
    assert_eq!(code, 0);

    // Create an expired token (ttl 0s)
    let (_, exp_res) = run_json(
        &db,
        &[
            "token", "create", "--name", "exp-tok", "--scope", "read", "--ttl", "0s",
        ],
    );
    let exp_token = exp_res["data"]["token"].as_str().unwrap();

    // Call CLI search with expired token -> must refuse
    let exp_flag = tok_flag(exp_token);
    let (code, out) = run_json(&db, &["search", "anything", &exp_flag]);
    assert_ne!(code, 0, "expired token must be refused");
    assert_eq!(out["ok"], false);
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("expired"),
        "error must mention expiry: {out}"
    );

    // Create a token with window that excludes now.
    // Calculate a 1-hour window 12 hours away in UTC.
    let now_secs = anamn_core::store::now_secs();
    let cur_hour = (now_secs.rem_euclid(86400) / 3600) as u32;
    let excluded_start = (cur_hour + 12) % 24;
    let excluded_end = (excluded_start + 1) % 24;
    let window_str = format!("{excluded_start:02}:00-{excluded_end:02}:00");

    let (_, win_res) = run_json(
        &db,
        &[
            "token",
            "create",
            "--name",
            "win-tok",
            "--scope",
            "read",
            "--window",
            &window_str,
        ],
    );
    let win_token = win_res["data"]["token"].as_str().unwrap();

    let win_flag = tok_flag(win_token);
    let (code, out) = run_json(&db, &["search", "anything", &win_flag]);
    assert_ne!(code, 0, "token outside daily window must be refused");
    assert_eq!(out["ok"], false);
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("window"),
        "error must mention window: {out}"
    );
}

#[test]
fn revocation_takes_effect_for_dash_and_mcp() {
    let db = tmp_db("revocation");
    let (code, _) = run_json(&db, &["init"]);
    assert_eq!(code, 0);

    let dyn_token = create_token(&db, "dyn-tok", "admin");

    // Start Dash with a minted admin token (bare --token).
    let (mut child, url) = spawn_dash(&db, &["--token"]);
    let addr = addr_of(&url);

    // Dash call with dyn_token succeeds
    let (st, _) = http_get_authed("/api/memories", &addr, &dyn_token);
    assert_eq!(st, 200, "dyn_token should authenticate on dash");

    // MCP call with dyn_token succeeds
    let ping_req = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let mcp_res = mcp_serve(&db, Some(&dyn_token), &[ping_req]);
    assert_eq!(mcp_res.len(), 1);
    assert!(mcp_res[0].get("error").is_none());

    // Revoke dyn_token
    let (code, _) = run_json(&db, &["token", "revoke", "dyn-tok"]);
    assert_eq!(code, 0);

    // On NEXT call: Dash rejects
    let (st2, body2) = http_get_authed("/api/memories", &addr, &dyn_token);
    assert_eq!(
        st2, 401,
        "revoked token must be rejected by dash on next call: {body2}"
    );

    // On NEXT call: MCP rejects
    let mcp_res2 = mcp_serve(&db, Some(&dyn_token), &[ping_req]);
    assert_eq!(mcp_res2.len(), 1);
    assert!(
        mcp_res2[0].get("error").is_some() || mcp_res2[0]["result"]["isError"] == true,
        "revoked token must be rejected by mcp on next call: {:?}",
        mcp_res2[0]
    );

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn admin_required_for_token_sync_maintain_apply_and_forget_hard() {
    let db = tmp_db("admin-req");
    let (code, _) = run_json(&db, &["init"]);
    assert_eq!(code, 0);

    let write_tok = create_token(&db, "w-tok", "write");
    let admin_tok = create_token(&db, "a-tok", "admin");
    let w = tok_flag(&write_tok);
    let a = tok_flag(&admin_tok);

    // 1. token command requires admin
    let (code, err) = run_json(&db, &["token", "list", &w]);
    assert_ne!(code, 0, "token list must refuse write token");
    assert_eq!(err["ok"], false);
    assert!(
        err["error"]["message"].as_str().unwrap().contains("admin"),
        "error must mention admin: {err}"
    );

    let (code, ok) = run_json(&db, &["token", "list", &a]);
    assert_eq!(code, 0, "token list must accept admin token: {ok}");

    // 2. sync command requires admin
    let (code, err) = run_json(&db, &["sync", "now", &w]);
    assert_ne!(code, 0, "sync now must refuse write token");
    assert_eq!(err["ok"], false);
    assert!(
        err["error"]["message"].as_str().unwrap().contains("admin"),
        "error must mention admin: {err}"
    );

    // 3. maintain --apply requires admin (maintain without --apply does not need admin)
    let (code, err) = run_json(&db, &["maintain", "--apply", &w]);
    assert_ne!(code, 0, "maintain --apply must refuse write token");
    assert_eq!(err["ok"], false);
    assert!(
        err["error"]["message"].as_str().unwrap().contains("admin"),
        "error must mention admin: {err}"
    );

    let (code, ok) = run_json(&db, &["maintain", &w]);
    assert_eq!(code, 0, "maintain dry-run should not require admin: {ok}");

    let (code, ok) = run_json(&db, &["maintain", "--apply", &a]);
    assert_eq!(code, 0, "maintain --apply must accept admin token: {ok}");

    // 4. forget --hard requires admin
    let (_, mem) = run_json(&db, &["remember", "--text", "to forget", &a]);
    let mid = mem["data"]["id"].as_str().unwrap();

    let (code, err) = run_json(&db, &["forget", mid, "--hard", &w]);
    assert_ne!(code, 0, "forget --hard must refuse write token");
    assert_eq!(err["ok"], false);
    assert!(
        err["error"]["message"].as_str().unwrap().contains("admin"),
        "error must mention admin: {err}"
    );

    let (code, ok) = run_json(&db, &["forget", mid, "--hard", &a]);
    assert_eq!(code, 0, "forget --hard must accept admin token: {ok}");
}

/// Finding 1 of the review: a `read` credential must not reach the store
/// key. Beyond the refusal, the key itself must be untouched — the store
/// still opens with the operator's key and not with the attacker's.
#[test]
fn read_token_cannot_rekey_the_store() {
    let db = tmp_db("rekey");
    assert_eq!(run_json(&db, &["init"]).0, 0);
    let read = create_token(&db, "r-tok", "read");
    let flag = tok_flag(&read);
    let attacker = "attacker-chosen-key-1a";

    let (code, res, stderr) = run_env(&db, &["key", "rekey", &flag], &[("ANAMN_REKEY", attacker)]);
    assert_ne!(
        code, 0,
        "a read token must not rekey the store: {res} {stderr}"
    );
    assert_eq!(res["ok"], false);
    assert!(
        res["error"]["message"].as_str().unwrap().contains("admin"),
        "refusal must name the scope: {res}"
    );

    // The store still opens with the key it had...
    let (code, res) = run_json(&db, &["remember", "--text", "still open"]);
    assert_eq!(code, 0, "the store key must be unchanged: {res}");
    // ...and not with the key the refused call named.
    let (code, _res, stderr) = run_env(&db, &["search", "still open"], &[("ANAMN_KEY", attacker)]);
    assert_ne!(
        code, 0,
        "the attacker's key must not open the store: {stderr}"
    );
}

/// Finding 2: the five write-shaped commands the old denylist forgot. Each
/// must be refused for a `read` credential, and each must leave the state
/// it would have written exactly as it was.
#[test]
fn read_token_cannot_mutate_or_soft_delete() {
    let db = tmp_db("read-writes");
    assert_eq!(run_json(&db, &["init"]).0, 0);
    let read = create_token(&db, "r-tok", "read");
    let flag = tok_flag(&read);

    let (_, a) = run_json(&db, &["remember", "--text", "alpha drop probe"]);
    let drop_id = a["data"]["id"].as_str().unwrap().to_string();
    let (_, b) = run_json(&db, &["remember", "--text", "beta alias probe"]);
    let alias_id = b["data"]["id"].as_str().unwrap().to_string();

    // (a) review --drop tombstones a memory.
    let (code, res) = run_json(&db, &["review", "--drop", &drop_id, &flag]);
    assert_ne!(code, 0, "review --drop must refuse a read token: {res}");
    assert!(
        res["error"]["message"].as_str().unwrap().contains("write"),
        "refusal must name the scope: {res}"
    );
    let (code, got) = run_json(&db, &["get", &drop_id]);
    assert_eq!(code, 0, "the memory must still be live: {got}");
    assert_ne!(got["data"]["tombstone"], true, "{got}");

    // (b) entity <name> <id> writes an alias.
    let (code, res) = run_json(&db, &["entity", "ScopeAliasProbe", &alias_id, &flag]);
    assert_ne!(code, 0, "entity must refuse a read token: {res}");
    let (code, entities) = run_json(&db, &["entity"]);
    assert_eq!(code, 0);
    assert!(
        !entities.to_string().contains("ScopeAliasProbe"),
        "no alias may have been written: {entities}"
    );

    // (c) reflect --provider writes a quarantined observation. The refusal
    // must land before any provider call (none is reachable here).
    let (code, res) = run_json(&db, &["reflect", "--provider", "ollama", "anything", &flag]);
    assert_ne!(
        code, 0,
        "reflect --provider must refuse a read token: {res}"
    );
    let (code, listed) = run_json(&db, &["search", "observation"]);
    assert_eq!(code, 0);
    assert_eq!(
        listed["total"], 0,
        "nothing may have been written: {listed}"
    );

    // (d) doctor --rebuild-fts / --rebuild-sketches rewrite index state.
    let conn = raw(&db);
    conn.execute_batch("DELETE FROM memories_fts; DELETE FROM memory_sketches;")
        .unwrap();
    for flag_name in ["--rebuild-fts", "--rebuild-sketches"] {
        let (code, res) = run_json(&db, &["doctor", flag_name, &flag]);
        assert_ne!(
            code, 0,
            "doctor {flag_name} must refuse a read token: {res}"
        );
    }
    assert_eq!(
        count(&conn, "SELECT count(*) FROM memories_fts"),
        0,
        "the fts index must not have been rebuilt"
    );
    assert_eq!(
        count(&conn, "SELECT count(*) FROM memory_sketches"),
        0,
        "no sketch may have been written"
    );

    // (e) context --record writes the local serve log. (d) emptied the index
    // it packs from, so put it back first with a credential that may: on a
    // store where the pack abstains, the refusal below would hold whether or
    // not the write is permitted and would pin nothing (#273 round-2 review,
    // finding 2).
    let admin = create_token(&db, "a-tok", "admin");
    let a = tok_flag(&admin);
    for flag_name in ["--rebuild-fts", "--rebuild-sketches"] {
        let (code, res) = run_json(&db, &["doctor", flag_name, &a]);
        assert_eq!(code, 0, "an admin token may rebuild: {res}");
    }
    assert!(
        count(&conn, "SELECT count(*) FROM memories_fts") > 0,
        "the index the pack reads must be back"
    );
    let (code, res) = run_json(&db, &["context", "--record", "alpha drop probe", &flag]);
    assert_ne!(code, 0, "context --record must refuse a read token: {res}");
    assert!(
        res["error"]["message"].as_str().unwrap().contains("write"),
        "the refusal must name the scope: {res}"
    );
    assert_ne!(
        res["error"]["code"], "abstained",
        "the refusal must be the scope, not a weak pack: {res}"
    );
    assert_eq!(
        count(&conn, "SELECT count(*) FROM serve_log"),
        0,
        "the serve log must be untouched"
    );
    // The pack the refusal pre-empted is real: the same call with the admin
    // credential records it, so the assertion above is about the scope.
    let (code, res) = run_json(&db, &["context", "--record", "alpha drop probe", &a]);
    assert_eq!(code, 0, "an admin token may record: {res}");
    assert!(
        count(&conn, "SELECT count(*) FROM serve_log") >= 1,
        "the same call must record for an admin token: {res}"
    );

    // The refusal is about the scope, not about the commands: the same
    // flags do write with an admin credential.
    let (code, res) = run_json(&db, &["review", "--drop", &drop_id, &a]);
    assert_eq!(code, 0, "an admin token may drop: {res}");
    let (code, res) = run_json(&db, &["entity", "ScopeAliasProbe", &alias_id, &a]);
    assert_eq!(code, 0, "an admin token may alias: {res}");
}

/// Finding 5: `/api/shutdown` was scope-unchecked, so a `read` credential
/// could stop the operator's console. The refusal must not take the
/// listener down with it.
#[test]
fn dash_shutdown_needs_write_scope() {
    let db = tmp_db("shutdown");
    assert_eq!(run_json(&db, &["init"]).0, 0);
    let read = create_token(&db, "r-tok", "read");
    let admin = create_token(&db, "a-tok", "admin");

    // The console runs on the read credential (registration finds the row
    // that already exists; it does not raise its scope).
    let (mut child, url) = spawn_dash(&db, &[&tok_flag(&read)]);
    let addr = addr_of(&url);
    let (st, _) = http_get_authed("/health", &addr, &read);
    assert_eq!(st, 200, "a read credential may read the console");

    let (st, body) = http_post_authed("/api/shutdown?json", &addr, &read);
    assert_eq!(
        st, 403,
        "a read credential must not stop the console: {body}"
    );
    let (st, _) = http_get_authed("/health", &addr, &read);
    assert_eq!(st, 200, "the listener must survive a refused shutdown");

    // A write-or-better credential stops it.
    let (st, body) = http_post_authed("/api/shutdown?json", &addr, &admin);
    assert_eq!(st, 200, "{body}");
    let _ = child.wait();
}

/// Finding 4 and the token half of finding 6: `--ttl` follows the repo's
/// one time convention (`parse_when`: absolute unix seconds, or a duration
/// from now) and never panics on a non-ASCII value.
#[test]
fn token_ttl_is_absolute_seconds_or_a_duration() {
    let db = tmp_db("ttl");
    assert_eq!(run_json(&db, &["init"]).0, 0);

    // Absolute unix seconds: the form the docs and `--valid-until` use.
    let (code, res) = run_json(
        &db,
        &[
            "token",
            "create",
            "--name",
            "abs",
            "--scope",
            "read",
            "--ttl",
            "1794500000",
        ],
    );
    assert_eq!(code, 0, "{res}");
    assert_eq!(
        res["data"]["expires_at"], 1_794_500_000_i64,
        "--ttl <integer> is a unix timestamp, not seconds-from-now: {res}"
    );

    // A duration is from now.
    let before = anamn_core::store::now_secs();
    let (code, res) = run_json(
        &db,
        &[
            "token", "create", "--name", "dur", "--scope", "read", "--ttl", "30d",
        ],
    );
    assert_eq!(code, 0, "{res}");
    let exp = res["data"]["expires_at"].as_i64().expect("expires_at");
    assert!(
        (before + 2_592_000..=anamn_core::store::now_secs() + 2_592_000).contains(&exp),
        "--ttl 30d is 30 days from now, got {exp}"
    );

    // So an absolute timestamp in the past is already expired, and refused.
    let (code, res) = run_json(
        &db,
        &[
            "token",
            "create",
            "--name",
            "past",
            "--scope",
            "read",
            "--ttl",
            "1000000000",
        ],
    );
    assert_eq!(code, 0, "{res}");
    let past = res["data"]["token"].as_str().unwrap().to_string();
    let (code, out) = run_json(&db, &["search", "anything", &tok_flag(&past)]);
    assert_ne!(code, 0, "an expired token must be refused: {out}");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("expired"),
        "{out}"
    );
}

/// Finding 6: a value whose last character is not ASCII must be an error,
/// never a panic on a byte index. Both the new `--ttl` site and the
/// pre-existing `--valid-until` site.
#[test]
fn non_ascii_time_values_are_refused_not_panicked() {
    let db = tmp_db("non-ascii");
    assert_eq!(run_json(&db, &["init"]).0, 0);

    let (code, res, stderr) = run_env(
        &db,
        &[
            "token", "create", "--name", "bad", "--scope", "read", "--ttl", "3é",
        ],
        &[],
    );
    assert_eq!(code, 1, "a bad ttl is an `invalid` failure: {res} {stderr}");
    assert!(!stderr.contains("panicked"), "must not panic: {stderr}");
    assert_eq!(res["ok"], false, "{res}");

    let (code, res, stderr) = run_env(
        &db,
        &["remember", "--text", "x", "--valid-until", "3é"],
        &[],
    );
    assert_eq!(code, 1, "a bad --valid-until is a failure: {res} {stderr}");
    assert!(!stderr.contains("panicked"), "must not panic: {stderr}");
    assert_eq!(res["ok"], false, "{res}");

    // Also for a leading non-digit and a bare non-ASCII character.
    for spec in ["é", "1١", "2é"] {
        let (code, res, stderr) = run_env(
            &db,
            &["remember", "--text", "x", "--valid-until", spec],
            &[],
        );
        assert_eq!(code, 1, "{spec:?} must be refused: {res} {stderr}");
        assert!(!stderr.contains("panicked"), "{spec:?} must not panic");
    }
}

/// Finding 7 and 8: a secret supplied to `dash --token <secret>` is
/// *registered* — bounded, labelled, and audited — not silently minted as a
/// permanent admin credential, and its label publishes nothing invertible
/// about the secret.
#[test]
fn dash_token_alias_is_registered_bounded_and_labelled() {
    let db = tmp_db("dash-alias");
    assert_eq!(run_json(&db, &["init"]).0, 0);

    // Bare --token mints a real random admin token.
    let (mut child, url) = spawn_dash(&db, &["--token"]);
    let minted = url.split("?token=").nth(1).expect("token in url");
    assert!(minted.len() >= 20, "a real random token: {minted}");
    let addr = addr_of(&url);
    let (st, _) = http_get_authed("/health", &addr, minted);
    assert_eq!(st, 200);
    let _ = child.kill();
    let _ = child.wait();

    // A supplied secret works too, and is registered as a bounded console
    // credential.
    let secret = "legacy-console-secret-1";
    let (mut child2, url2) = spawn_dash(&db, &[&tok_flag(secret)]);
    let addr2 = addr_of(&url2);
    let (st, _) = http_get_authed("/health", &addr2, secret);
    assert_eq!(st, 200);
    let _ = child2.kill();
    let _ = child2.wait();

    let (code, list) = run_json(&db, &["token", "list"]);
    assert_eq!(code, 0, "{list}");
    let items = list["data"].as_array().expect("token list");
    let alias = items
        .iter()
        .find(|t| t["name"].as_str().unwrap_or("").starts_with("dash-token"))
        .unwrap_or_else(|| panic!("the supplied token must be registered: {list}"));
    assert_eq!(
        alias["scope"], "write",
        "the console credential must not be a CLI admin credential: {alias}"
    );
    let exp = alias["expires_at"]
        .as_i64()
        .unwrap_or_else(|| panic!("the registration must expire: {alias}"));
    let now = anamn_core::store::now_secs();
    assert!(
        exp > now && exp <= now + 7 * 86_400,
        "the registration must be bounded (got {exp}, now {now})"
    );
    assert_eq!(alias["revoked"], false, "{alias}");

    // Finding 8: the label must not publish a hash prefix of the secret.
    let digest_prefix = &anamn_core::store::token::hash_token(secret)[..8];
    assert!(
        !alias["name"].as_str().unwrap().contains(digest_prefix),
        "the label must not leak a digest prefix: {alias}"
    );

    // The registration is audited.
    let (code, log) = run_json(&db, &["token", "log"]);
    assert_eq!(code, 0);
    assert!(
        log["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "create" && e["name"] == alias["name"]),
        "the registration must be audited: {log}"
    );
}

/// #273 round-2 review, finding 5: the ALIAS label must not collide with a
/// name the user created. The old counter counted every `dash-token*` row, so
/// a user's own `dash-token`/`dash-token-3` made the next registration fail on
/// the UNIQUE name and the console never served.
#[test]
fn dash_alias_label_steps_over_a_taken_name() {
    let db = tmp_db("dash-label");
    assert_eq!(run_json(&db, &["init"]).0, 0);
    for name in ["dash-token", "dash-token-3"] {
        let (code, res) = run_json(&db, &["token", "create", "--name", name, "--scope", "read"]);
        assert_eq!(code, 0, "seeding {name}: {res}");
    }

    // A console with a fresh supplied secret registers and serves.
    let secret = "fresh-console-secret-1";
    let (mut child, url) = spawn_dash(&db, &[&tok_flag(secret)]);
    let addr = addr_of(&url);
    let (st, _) = http_get_authed("/health", &addr, secret);
    assert_eq!(st, 200, "the console must serve");
    let _ = child.kill();
    let _ = child.wait();

    // It took the first label that was actually free.
    let (_, list) = run_json(&db, &["token", "list"]);
    let names: Vec<String> = list["data"]
        .as_array()
        .expect("token list")
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        names.iter().any(|n| n == "dash-token-2"),
        "the registration takes the first free label: {names:?}"
    );
}

/// Finding 9: re-registering a *revoked* secret must fail loudly instead of
/// printing a URL whose own credential 401s. An expired registration is
/// refreshed rather than refused, so a documented restart keeps working.
#[test]
fn re_registering_a_revoked_dash_alias_fails_loudly() {
    let db = tmp_db("dash-revoked");
    assert_eq!(run_json(&db, &["init"]).0, 0);
    let secret = "revoked-console-secret-1";

    let (mut child, url) = spawn_dash(&db, &[&tok_flag(secret)]);
    let addr = addr_of(&url);
    let (st, _) = http_get_authed("/health", &addr, secret);
    assert_eq!(st, 200);
    let _ = child.kill();
    let _ = child.wait();

    let (code, res) = run_json(&db, &["token", "revoke", "dash-token"]);
    assert_eq!(code, 0, "{res}");

    // Refusing means exiting promptly with the reason; serving means the bug
    // is back (a printed URL whose own credential 401s), which this detects
    // instead of waiting forever for a process that never exits.
    let mut child = env_cmd(&db)
        .args(["dash", "--json", "--port", "0", &tok_flag(secret)])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("dash spawn");
    let status = wait_exit_or_kill(&mut child, Duration::from_secs(10));
    let out = child.wait_with_output().expect("dash output");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let status = status.unwrap_or_else(|| {
        panic!("dash served a revoked --token instead of refusing it: {stdout} {stderr}")
    });
    assert!(
        !status.success(),
        "re-registering a revoked secret must fail loudly: {stdout} {stderr}"
    );
    assert!(
        stdout.contains("revoked") || stderr.contains("revoked"),
        "the failure must say why: {stdout} {stderr}"
    );
    // Nothing was resurrected.
    let (_, list) = run_json(&db, &["token", "list"]);
    assert_eq!(
        list["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["revoked"] == true)
            .count(),
        1,
        "the revoked row must stay revoked: {list}"
    );

    // An expired registration (not revoked) is refreshed: dash starts and
    // the row's expiry moves forward.
    let (_, created) = run_json(
        &db,
        &[
            "token", "create", "--name", "stale", "--scope", "write", "--ttl", "0s",
        ],
    );
    let stale = created["data"]["token"].as_str().unwrap().to_string();
    let (mut child2, url2) = spawn_dash(&db, &[&tok_flag(&stale)]);
    let addr2 = addr_of(&url2);
    let (st, _) = http_get_authed("/health", &addr2, &stale);
    assert_eq!(st, 200, "an expired-but-known secret is refreshed");
    let _ = child2.kill();
    let _ = child2.wait();
    let (_, list) = run_json(&db, &["token", "list"]);
    let row = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "stale")
        .expect("stale row");
    assert!(
        row["expires_at"].as_i64().unwrap() > anamn_core::store::now_secs(),
        "the refresh must be recorded: {row}"
    );
}

/// Finding 10: the row and its audit record are one transaction. A failing
/// audit insert (a full disk, modelled as a trigger that aborts) must leave
/// no token created and no token revoked.
#[test]
fn a_failed_audit_write_changes_nothing() {
    let db = tmp_db("audit-atomic");
    assert_eq!(run_json(&db, &["init"]).0, 0);
    let conn = raw(&db);

    // Create: the audit insert aborts, so no row may survive.
    conn.execute_batch(
        "CREATE TRIGGER audit_down BEFORE INSERT ON token_audit_log
         BEGIN SELECT RAISE(ABORT, 'audit down'); END;",
    )
    .unwrap();
    let (code, res) = run_json(
        &db,
        &["token", "create", "--name", "no-audit", "--scope", "read"],
    );
    assert_ne!(code, 0, "the audit failure must surface: {res}");
    assert_eq!(
        count(&conn, "SELECT count(*) FROM auth_tokens"),
        0,
        "a token whose audit record failed must not exist"
    );

    // Revoke: same transaction, so the row must stay un-revoked.
    conn.execute_batch("DROP TRIGGER audit_down").unwrap();
    let doomed = create_token(&db, "doomed", "read");
    conn.execute_batch(
        "CREATE TRIGGER audit_down BEFORE INSERT ON token_audit_log
         BEGIN SELECT RAISE(ABORT, 'audit down'); END;",
    )
    .unwrap();
    let (code, res) = run_json(&db, &["token", "revoke", "doomed"]);
    assert_ne!(code, 0, "the audit failure must surface: {res}");
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM auth_tokens WHERE revoked_at IS NOT NULL"
        ),
        0,
        "a revocation whose audit record failed must not stand"
    );
    // The credential still works, which is what "no change" means here.
    let (code, out) = run_json(&db, &["search", "anything", &tok_flag(&doomed)]);
    assert_eq!(code, 0, "the token must still be live: {out}");
}

/// Finding 11: `forget --hard` is permanent erasure, so the served-body log
/// must go with it — otherwise the erased body can never be re-imported
/// (`import --skip-served` would call it "already served" with no memory
/// behind it).
#[test]
fn hard_delete_purges_the_serve_log() {
    let db = tmp_db("hard-del-serve");
    assert_eq!(run_json(&db, &["init"]).0, 0);
    let body = "the packed decision about otters";
    let (_, mem) = run_json(&db, &["remember", "--text", body]);
    let id = mem["data"]["id"].as_str().unwrap().to_string();

    let (code, res) = run_json(&db, &["context", "--record", body]);
    assert_eq!(code, 0, "{res}");
    assert_eq!(res["data"]["recorded"], 1, "{res}");

    let plain = db.with_extension("plain.json");
    let (code, res) = run_json(
        &db,
        &[
            "export",
            "--plaintext",
            "--confirm",
            "--out",
            plain.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{res}");

    // While the memory lives, the served body is refused on re-import.
    let (code, res) = run_json(&db, &["import", "--skip-served", plain.to_str().unwrap()]);
    assert_eq!(code, 0, "{res}");
    assert_eq!(
        res["data"]["skipped_served"],
        serde_json::json!([id]),
        "{res}"
    );

    // Permanent erasure takes the serve-log row with it...
    let (code, res) = run_json(&db, &["forget", &id, "--hard"]);
    assert_eq!(code, 0, "{res}");
    let conn = raw(&db);
    assert_eq!(
        count(&conn, "SELECT count(*) FROM serve_log"),
        0,
        "the serve log must be purged with the memory"
    );

    // ...so the body can be imported again.
    let (code, res) = run_json(&db, &["import", "--skip-served", plain.to_str().unwrap()]);
    assert_eq!(code, 0, "{res}");
    assert_eq!(
        res["data"]["imported"], 1,
        "an erased body must be importable again: {res}"
    );
    let _ = std::fs::remove_file(&plain);
}

/// The review's clean-list item: no child process may carry the credential
/// in its argv. The token reaches the re-exec'd CLI through the
/// environment, which is also the documented form (`ANAMN_TOKEN`).
#[test]
fn mcp_child_runs_without_the_token_in_argv() {
    let db = tmp_db("mcp-argv");
    assert_eq!(run_json(&db, &["init"]).0, 0);
    let write_tok = create_token(&db, "w-tok", "write");
    let probe = "argv-probe-body";
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"remember","arguments":{{"text":"{probe}"}}}}}}"#
    );

    // The write goes through: the child is authorized, and it can only have
    // received the credential from the environment.
    let res = mcp_serve(&db, Some(&write_tok), &[&call]);
    assert_eq!(res[0]["result"]["isError"], false, "{:?}", res[0]);
    let (code, found) = run_json(&db, &["search", probe]);
    assert_eq!(code, 0);
    assert_eq!(found["total"], 1, "the child wrote the memory: {found}");

    // And no live process anywhere carries the credential in its argv. The
    // exact instrument is `tool_child_never_puts_the_token_in_argv` in
    // `commands/mcp.rs`; this is the end-to-end half.
    let ps = Command::new("ps")
        .args(["-Ao", "command="])
        .output()
        .expect("ps");
    let table = String::from_utf8_lossy(&ps.stdout).to_string();
    assert!(
        !table.contains(write_tok.as_str()),
        "the token must not appear in any process table"
    );
}
