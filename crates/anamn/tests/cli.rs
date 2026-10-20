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
mod common;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> common::TempPath {
    common::file("anamn")
}

fn run(db: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .env_remove("ANAMN_KEY")
        // Strip harness env so shell-exported ANAMN_HARNESS/ANAMN_SESSION
        // cannot promote bare rows into agent tiers and break tier-order
        // assertions (e.g. export_md_as_of_and_prefer_flags).
        .env_remove("ANAMN_HARNESS")
        .env("ANAMN_DOCTOR_PROBE", "off")
        .env_remove("ANAMN_EXTRACT_PROVIDER")
        .env_remove("ANAMN_EXTRACT_BASE_URL")
        .env_remove("ANAMN_SESSION")
        // sync on reads these; keep the host shell exports out of tests
        // that assert a credential-less mailbox.
        .env_remove("ANAMN_MAILBOX_TOKEN")
        .env_remove("ANAMN_MAILBOX_KEY")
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

/// Stub mailbox answering pull with an empty event page, the device roster
/// with an empty allowlist, and an invite mint with a nonce. Accepts several
/// connections: `accept` probes the roster, enrolls and then probes again,
/// and `sync invite` mints (#272).
fn serve_empty_pull() -> String {
    use std::io::Write;
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        let mut minted = 0u32;
        for incoming in listener.incoming().take(8) {
            let Ok(mut s) = incoming else { continue };
            let req = common::read_request(&mut s);
            let body = if req.starts_with("POST /v1/invites") {
                minted += 1;
                format!(r#"{{"ok":true,"nonce":"stub-nonce-{minted}","expires_at":1}}"#)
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
    format!("http://{addr}")
}

#[test]
fn cli_flow_remember_get_search_conflict_resolve() {
    let db = tmp_db();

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

    // resolve --promote takes the attempt as v2
    let (code, out, _) = run(&db, &["resolve", "--json", &conflict_id, "--promote"]);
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

    // usage error: exit 2. Under --json it is the error envelope
    // (P0a, #187); without --json it stays clap's stderr text.
    let (code, out, err) = run(&db, &["remember", "--json"]);
    assert_eq!(code, 2);
    let env = envelope(&out);
    assert_eq!(env["ok"], false);
    assert_eq!(env["schema"], 1);
    assert_eq!(env["error"]["code"], "invalid");
    assert!(err.is_empty(), "json usage errors print nothing on stderr");

    let _ = std::fs::remove_file(&db);
}

#[test]
fn resolve_keep_and_supersede_validity_windows() {
    // P2c (#132, #151, #161): one explicit direction per flag, and a
    // supersede can set a new validity window.
    let db = tmp_db();
    let (code, out, _) = run(&db, &["remember", "--json", "--text", "p2c first claim"]);
    assert_eq!(code, 0, "{out}");
    let id = envelope(&out)["data"]["id"].as_str().unwrap().to_string();

    // The removed flag is a usage error, not a silent no-op.
    let (code, _, _) = run(&db, &["resolve", "--json", "c1", "--prefer", "c1"]);
    assert_eq!(code, 2, "--prefer is gone; use --promote/--keep");

    // Both directions at once is refused.
    let (code, out, _) = run(&db, &["resolve", "--json", "c1", "--promote", "--keep"]);
    assert_eq!(code, 2, "{out}");

    // supersede --valid-until expires the new version; a later supersede
    // with no flags carries that window over.
    let (code, out, _) = run(
        &db,
        &[
            "supersede",
            "--json",
            &id,
            "--text",
            "p2c second claim",
            "--valid-from",
            "2000000000",
            "--valid-until",
            "2000000100",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["valid_from"], 2_000_000_000i64);
    assert_eq!(env["data"]["valid_to"], 2_000_000_100i64);

    let (code, out, _) = run(
        &db,
        &["supersede", "--json", &id, "--text", "p2c third claim"],
    );
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(
        env["data"]["valid_from"], 2_000_000_000i64,
        "an omitted window carries the previous one over"
    );
    assert_eq!(env["data"]["valid_to"], 2_000_000_100i64);

    // Inverted windows are refused before anything is written.
    let (code, out, _) = run(
        &db,
        &[
            "supersede",
            "--json",
            &id,
            "--text",
            "p2c inverted",
            "--valid-from",
            "3000000000",
            "--valid-until",
            "2000000000",
        ],
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(envelope(&out)["error"]["code"], "invalid");

    let _ = std::fs::remove_file(&db);
}

#[test]
fn maintain_prune_is_dry_run_until_apply() {
    // P2e (#195): the prune window is explicit, previewed by default and
    // only executed with --apply.
    let db = tmp_db();
    let (code, out, _) = run(&db, &["remember", "--json", "--text", "prune cli v0"]);
    assert_eq!(code, 0, "{out}");
    let id = envelope(&out)["data"]["id"].as_str().unwrap().to_string();
    for i in 1..3 {
        let (code, _, _) = run(
            &db,
            &[
                "supersede",
                "--json",
                &id,
                "--text",
                &format!("prune cli v{i}"),
            ],
        );
        assert_eq!(code, 0);
    }

    // Default is a dry run: two trimmable versions, nothing deleted.
    let (code, out, _) = run(
        &db,
        &[
            "maintain",
            "--prune",
            "--json",
            "--keep-versions",
            "1",
            "--older-than",
            "0",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["dry_run"], true, "{env}");
    assert_eq!(env["data"]["versions"], 2, "{env}");
    let (code, out, _) = run(&db, &["history", "--json", &id]);
    assert_eq!(code, 0);
    assert_eq!(
        envelope(&out)["data"]["versions"].as_array().unwrap().len(),
        3,
        "a dry run must not delete"
    );

    // --apply executes; the current version survives.
    let (code, out, _) = run(
        &db,
        &[
            "maintain",
            "--prune",
            "--apply",
            "--json",
            "--keep-versions",
            "1",
            "--older-than",
            "0",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["dry_run"], false);
    assert_eq!(envelope(&out)["data"]["versions"], 2);
    let (_code, out, _) = run(&db, &["history", "--json", &id]);
    assert_eq!(
        envelope(&out)["data"]["versions"].as_array().unwrap().len(),
        1,
        "only the current version remains"
    );

    // doctor now reports where the bytes went.
    let (code, out, _) = run(&db, &["doctor", "--json"]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert!(env["data"]["db_bytes"].as_u64().unwrap() > 0, "{env}");
    assert_eq!(env["data"]["rows"]["versions"], 1, "{env}");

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

/// The body may come without `--text`, the form an agent guesses before it
/// reads the skill (#401); both at once, or neither, is refused.
#[test]
fn remember_takes_the_text_positionally() {
    let db = tmp_db();
    let (code, out, err) = run(
        &db,
        &[
            "remember",
            "--json",
            "Release notes use British English",
            "--facet",
            "preference",
        ],
    );
    assert_eq!(code, 0, "{out}{err}");
    let id = envelope(&out)["data"]["id"].as_str().unwrap().to_string();
    let (code, out, _) = run(&db, &["get", "--json", &id]);
    assert_eq!(code, 0);
    let got = envelope(&out);
    assert_eq!(
        got["data"]["body"], "Release notes use British English",
        "{got}"
    );

    let (code, _, err) = run(&db, &["remember", "one", "--text", "two"]);
    assert_eq!(code, 2, "both forms at once: {err}");
    let (code, _, err) = run(&db, &["remember", "--facet", "preference"]);
    assert_eq!(code, 2, "no text: {err}");
    let _ = std::fs::remove_file(&db);
}

#[test]
fn key_rekey_then_old_key_fails() {
    let db = tmp_db();
    let (code, _, _) = run(&db, &["remember", "--text", "rekey cli magma lantern"]);
    assert_eq!(code, 0);

    let out = Command::new(bin())
        .args(["key", "rekey", "--json"])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .env_remove("ANAMN_KEY")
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
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp1-cli-new")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("search with new key");
    assert!(out.status.success());
    let env = envelope(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"].as_array().unwrap().len(), 1);
    let _ = std::fs::remove_file(&db);
}

#[test]
fn get_marks_tombstoned_memories_and_search_omits_them() {
    // #186: get and search must agree that a dropped row is not live.
    let db = tmp_db();
    let (code, out, _) = run(
        &db,
        &["remember", "--json", "--text", "tombstone probe wisteria"],
    );
    assert_eq!(code, 0, "{out}");
    let id = envelope(&out)["data"]["id"].as_str().unwrap().to_string();
    let (code, out, _) = run(&db, &["review", "--json", "--drop", &id]);
    assert_eq!(code, 0, "{out}");

    let (code, out, _) = run(&db, &["search", "--json", "wisteria"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        envelope(&out)["data"].as_array().unwrap().len(),
        0,
        "search omits the dropped row: {out}"
    );

    let (code, human, _) = run(&db, &["get", &id]);
    assert_eq!(code, 0, "the row still exists in history: {human}");
    assert!(human.contains("(tombstoned"), "marked as dropped: {human}");
    let (code, out, _) = run(&db, &["get", "--json", &id]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["tombstone"], true, "{out}");

    // A live row is never marked.
    let (code, out, _) = run(&db, &["remember", "--json", "--text", "live probe"]);
    assert_eq!(code, 0, "{out}");
    let live = envelope(&out)["data"]["id"].as_str().unwrap().to_string();
    let (code, human, _) = run(&db, &["get", &live]);
    assert_eq!(code, 0, "{human}");
    assert!(!human.contains("(tombstoned"), "{human}");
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
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .env_remove("ANAMN_KEY")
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
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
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
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .env_remove("ANAMN_KEY")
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
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .env_remove("ANAMN_KEY")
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
fn init_sync_refuses_a_typo_without_creating_a_mailbox_dir() {
    // #91/#109: a value that is neither an invite, an https URL, nor a
    // file:// URL must be refused, not joined as a local path (which
    // would look like working sync that never replicates).
    let db = tmp_db();
    let dir = common::dir("anamn-typo");
    let bare = dir.to_string_lossy().to_string();
    let (code, out, _) = run(&db, &["init", "--json", "--sync", &bare]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(envelope(&out)["error"]["code"], "sync-bad-url", "{out}");
    assert!(!dir.exists(), "a typo must not create a mailbox dir: {out}");

    let (code, out, _) = run(&db, &["init", "--json", "--sync", "https:/typo"]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(envelope(&out)["error"]["code"], "sync-bad-url", "{out}");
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
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .env_remove("ANAMN_KEY")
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
fn sync_invite_json_stdout_has_no_invite_string() {
    // P0e (#79, #97): `sync invite --json` must keep the invite
    // (mailbox token + box key) off stdout. Stdout carries a redacted
    // pointer; the live string goes to stderr.
    let db = tmp_db();
    // The mailbox must answer its roster (#272): the invite's shape
    // depends on what it says.
    let url = serve_empty_pull();
    let (code, _, _) = run(&db, &["init", "--json"]);
    assert_eq!(code, 0);
    let (code, _, _) = run(&db, &["sync", "on", url.as_str(), "--json"]);
    assert_eq!(code, 0);
    let (code, out, err) = run(&db, &["sync", "invite", "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let env = envelope(&out);
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["invite"], "redacted: see stderr");
    assert_eq!(env["data"]["url"], url);
    assert!(
        !out.contains("anamn-sync:"),
        "stdout must never carry the invite: {out}"
    );
    let invite = err
        .lines()
        .find(|l| l.contains("anamn-sync:3|"))
        .expect("stderr invite")
        .to_string();
    assert!(invite.contains(&url), "{invite}");
    // v3 is `url|key|nonce`: no credential travels in the string (#272).
    assert_eq!(
        invite.split('|').count(),
        4,
        "a v3 invite is anamn-sync:3|<url>|<key>|<nonce>: {invite}"
    );
    assert!(
        !out.contains(&invite),
        "stdout must never carry the stderr invite"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn sync_invite_human_stdout_has_no_invite_string() {
    // P0e extra path: the human `sync invite` rendering printed the
    // bare invite to stdout via emit. Same channel rule: stderr only.
    let db = tmp_db();
    let url = serve_empty_pull();
    let (code, _, _) = run(&db, &["init", "--json"]);
    assert_eq!(code, 0);
    let (code, _, _) = run(&db, &["sync", "on", url.as_str(), "--json"]);
    assert_eq!(code, 0);
    let (code, out, err) = run(&db, &["sync", "invite"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        !out.contains("anamn-sync:"),
        "stdout must never carry the invite: {out}"
    );
    assert!(
        out.contains("stderr"),
        "stdout should point at stderr: {out}"
    );
    assert!(
        err.lines().any(|l| l.contains("anamn-sync:3|")),
        "stderr must carry the v3 invite: {err}"
    );
    let _ = std::fs::remove_file(&db);
}

/// #272 finding 3a + 6: a device that joins by a v3 invite never holds — or
/// sends — a mailbox bearer. The stub refuses any request carrying one, so
/// both `sync accept` and `sync now` succeeding is the proof.
#[test]
fn sync_accept_stores_no_bearer_for_a_v3_invite() {
    use std::io::Write;
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for incoming in listener.incoming().take(12) {
            let Ok(mut s) = incoming else { continue };
            let req = common::read_request(&mut s);
            let line = req.lines().next().unwrap_or("").to_string();
            let carries_bearer = req
                .lines()
                .any(|l| l.to_ascii_lowercase().starts_with("authorization:"));
            let (status, body) = if carries_bearer {
                (
                    403,
                    r#"{"ok":false,"error":{"code":"bad-signature","message":"a device holds no bearer"}}"#
                        .to_string(),
                )
            } else if line.starts_with("GET /v1/devices") {
                // The joiner is not on the allowlist yet.
                (
                    403,
                    r#"{"ok":false,"error":{"code":"unknown-device"}}"#.to_string(),
                )
            } else if line.starts_with("POST /v1/devices") {
                (
                    200,
                    r#"{"ok":true,"enrolled":true,"device_id":"x"}"#.to_string(),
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
    let db = tmp_db();
    let url = format!("http://{addr}");
    let invite = format!("anamn-sync:3|{url}|payloadkey|stub-nonce-1");
    let (code, out, err) = run(&db, &["sync", "accept", &invite, "--json"]);
    assert_eq!(code, 0, "accept: {out}{err}");
    assert_eq!(envelope(&out)["data"]["enrolled"], true);
    // A later sync sends the per-device signature and no bearer at all.
    let (code, out, err) = run(&db, &["sync", "now", "--json"]);
    assert_eq!(code, 0, "sync now: {out}{err}");
    let env = envelope(&out);
    assert_eq!(env["data"]["pushed"], 0);
    assert_eq!(env["data"]["pulled"], 0);
    let _ = std::fs::remove_file(&db);
}

/// #272 finding 3b: a credential an invite carries is used to enroll and is
/// not kept. The stub refuses a bearer on push, so a `sync now` that succeeds
/// after accepting a v1 invite proves the embedded credential was dropped.
#[test]
fn sync_accept_does_not_keep_a_v1_invites_credential() {
    use std::io::Write;
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for incoming in listener.incoming().take(12) {
            let Ok(mut s) = incoming else { continue };
            let req = common::read_request(&mut s);
            let line = req.lines().next().unwrap_or("").to_string();
            let carries_bearer = req
                .lines()
                .any(|l| l.to_ascii_lowercase().starts_with("authorization:"));
            // Enrollment legitimately carries the bootstrap credential; a
            // push must not, because the device holds its own write key.
            let (status, body) = if carries_bearer && line.starts_with("POST /v1/push") {
                (
                    403,
                    r#"{"ok":false,"error":{"code":"bad-signature","message":"a device sends no bearer"}}"#
                        .to_string(),
                )
            } else if line.starts_with("POST /v1/devices") {
                (
                    200,
                    r#"{"ok":true,"enrolled":true,"device_id":"x"}"#.to_string(),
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
    let db = tmp_db();
    let url = format!("http://{addr}");
    // The pre-#272 bootstrap form: it embeds the credential it was minted with.
    let invite = format!("anamn-sync:1|{url}|bootstrap-credential|payloadkey");
    let (code, out, err) = run(&db, &["sync", "accept", &invite, "--json"]);
    assert_eq!(code, 0, "accept: {out}{err}");
    let (code, out, _) = run(&db, &["remember", "--json", "--text", "credential kelp"]);
    assert_eq!(code, 0, "{out}");
    let (code, out, err) = run(&db, &["sync", "now", "--json"]);
    assert_eq!(
        code, 0,
        "the accepted credential must not be kept and sent as a bearer: {out}{err}"
    );
    assert_eq!(envelope(&out)["data"]["pushed"], 1);
    let _ = std::fs::remove_file(&db);
}

#[test]
fn sync_invite_refuses_when_the_mailbox_does_not_answer() {
    // #272: the invite's shape depends on the mailbox, and the only form
    // that can be minted blind (v1) hands out this device's credential. So
    // `sync invite` refuses instead of leaking it — on both streams.
    let db = tmp_db();
    let (code, _, _) = run(&db, &["init", "--json"]);
    assert_eq!(code, 0);
    let (code, _, _) = run(
        &db,
        &[
            "sync",
            "on",
            "https://anamn-mailbox.example.workers.dev",
            "--json",
        ],
    );
    assert_eq!(code, 0);
    let (code, out, err) = run(&db, &["sync", "invite", "--json"]);
    assert_ne!(code, 0, "an unreachable mailbox must not mint an invite");
    assert!(!out.contains("anamn-sync:"), "no invite on stdout: {out}");
    assert!(!err.contains("anamn-sync:"), "no invite on stderr: {err}");
    let env = envelope(&out);
    assert_eq!(env["ok"], false);
    assert!(
        env["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("roster"),
        "the refusal must say what did not answer: {out}"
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
    assert!(
        envelope(&out)["data"]["body"]
            .as_str()
            .unwrap()
            .contains(secret.as_str())
    );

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

#[test]
fn usage_error_json_emits_envelope() {
    // P0a (#187): usage errors under --json emit exactly one error
    // envelope on stdout with exit 2, in every flag order.
    let db = tmp_db();
    let orders: Vec<Vec<&str>> = vec![
        vec!["--json", "search", "--bad-flag"],
        vec!["search", "--json", "--bad-flag"],
        vec!["search", "--bad-flag", "--json"],
    ];
    for args in &orders {
        let (code, out, err) = run(&db, args);
        assert_eq!(code, 2, "args: {args:?}");
        assert!(
            err.is_empty(),
            "json usage errors print nothing on stderr: {err}"
        );
        assert_eq!(out.lines().count(), 1, "exactly one object: {out}");
        let env = envelope(&out);
        assert_eq!(env["ok"], false, "args: {args:?}");
        assert_eq!(env["schema"], 1, "args: {args:?}");
        assert_eq!(env["error"]["code"], "invalid", "args: {args:?}");
        let msg = env["error"]["message"].as_str().expect("message");
        assert!(!msg.is_empty(), "args: {args:?}");
        assert!(!msg.contains('\n'), "message is a single line");
    }
    let _ = std::fs::remove_file(&db);
}

#[test]
fn usage_error_human_unchanged() {
    // Without --json, usage errors keep clap's stderr text and exit 2.
    let db = tmp_db();
    let (code, out, err) = run(&db, &["search", "--bad-flag"]);
    assert_eq!(code, 2);
    assert!(out.is_empty(), "human usage errors print nothing on stdout");
    assert!(
        err.contains("unexpected argument"),
        "clap text on stderr: {err}"
    );
    let (code, out, _) = run(&db, &["remember"]);
    assert_eq!(code, 2);
    assert!(out.is_empty(), "human usage errors print nothing on stdout");
    let _ = std::fs::remove_file(&db);
}

#[test]
fn json_value_does_not_enable_json_mode() {
    // P0a (#131/#157): `--json` as an option *value* (or past `--`)
    // never enables the envelope. Detection is the parsed flag, and on
    // the usage-error path a standalone token before `--`.
    let db = tmp_db();
    // Success path: the value is stored, output stays human.
    let (code, out, err) = run(&db, &["remember", "--text=--json"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with("remembered "),
        "human output, not an envelope: {out}"
    );
    // Runtime-failure path: `--` makes `--json` a positional id, so the
    // not-found failure stays human (exit 1, stderr, empty stdout).
    let (code, out, err) = run(&db, &["get", "--", "--json"]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.is_empty(),
        "human failure prints nothing on stdout: {out}"
    );
    assert!(
        err.contains("anamn: error [not-found]"),
        "human failure on stderr: {err}"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn json_help_and_version_stay_plain() {
    // Help/version are not errors: never enveloped, even with --json.
    let out = Command::new(bin())
        .args(["--json", "remember", "--help"])
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.contains("--text"));
    assert!(!text.contains("\"schema\""), "help is not an envelope");

    let out = Command::new(bin())
        .args(["--json", "--version"])
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.contains("anamn"), "{text}");
    assert!(!text.contains("\"schema\""), "version is not an envelope");
}

#[test]
fn envelope_top_level_keys_are_documented() {
    // P0a (#99/#82): every --json stdout object carries exactly the
    // documented top-level keys: ok/schema plus data|error, plus the
    // documented extras (search total/truncated, remember --scrub
    // scrubbed). get --linked nests under data.
    let allowed = [
        "ok",
        "schema",
        "data",
        "error",
        "total",
        "truncated",
        "scrubbed",
    ];
    let check = |out: &str| {
        assert_eq!(out.lines().count(), 1, "exactly one object: {out}");
        let env = envelope(out);
        assert_eq!(env["schema"], 1);
        assert!(env["ok"].is_boolean());
        for k in env.as_object().expect("object").keys() {
            assert!(
                allowed.contains(&k.as_str()),
                "undocumented top-level key: {k}"
            );
        }
        assert!(
            env.get("data").is_some() ^ env.get("error").is_some(),
            "exactly one of data|error: {out}"
        );
    };

    let db = tmp_db();
    let (code, out, _) = run(
        &db,
        &["remember", "--json", "--text", "keyset cedar harbor"],
    );
    assert_eq!(code, 0, "{out}");
    check(&out);
    let id = envelope(&out)["data"]["id"]
        .as_str()
        .expect("data.id")
        .to_string();

    let (code, out, _) = run(&db, &["get", "--json", &id]);
    assert_eq!(code, 0, "{out}");
    check(&out);

    // get --linked nests under data (#82): ok/schema present.
    let (code, out, _) = run(&db, &["get", "--linked", "--json", &id]);
    assert_eq!(code, 0, "{out}");
    check(&out);
    assert!(envelope(&out)["data"]["memory"].is_object());
    assert!(envelope(&out)["data"]["linked"].is_array());

    let (code, out, _) = run(&db, &["search", "--json", "cedar"]);
    assert_eq!(code, 0, "{out}");
    check(&out);
    assert!(envelope(&out).get("total").is_some());
    assert!(envelope(&out).get("truncated").is_some());

    let (code, out, _) = run(&db, &["history", "--json", &id]);
    assert_eq!(code, 0, "{out}");
    check(&out);

    // remember --scrub carries the documented top-level `scrubbed`.
    let secret = format!("ghp_{}", "b".repeat(24));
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
    check(&out);
    assert_eq!(envelope(&out)["scrubbed"], serde_json::json!(["github"]));

    let _ = std::fs::remove_file(&db);
}

#[test]
fn sync_failures_carry_stable_codes() {
    // P0b (#148, #168): sync failures branch on error.code, never prose.
    let db = tmp_db();
    let (code, out, err) = run(&db, &["init", "--json"]);
    assert_eq!(code, 0, "{out}{err}");

    // No mailbox stored yet.
    let (code, out, _) = run(&db, &["sync", "now", "--json"]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(envelope(&out)["error"]["code"], "sync-not-on");

    // Cleartext non-loopback mailboxes are refused with a stable code.
    let (code, out, _) = run(&db, &["sync", "on", "http://198.51.100.7", "--json"]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(envelope(&out)["error"]["code"], "sync-bad-url");

    // Configured, then disabled: the stored URL is kept.
    let (code, out, _) = run(
        &db,
        &[
            "sync",
            "on",
            "https://anamn-mailbox.example.workers.dev",
            "--json",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let (code, out, _) = run(&db, &["sync", "off", "--json"]);
    assert_eq!(code, 0, "{out}");
    let (code, out, _) = run(&db, &["sync", "now", "--json"]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(envelope(&out)["error"]["code"], "sync-off");

    let _ = std::fs::remove_file(&db);
}

#[test]
fn feedback_command_records_locally() {
    // P3c (#170): up/down/clear over a local-only signal.
    let db = tmp_db();
    let (code, out, _) = run(&db, &["remember", "--json", "--text", "feedback cli probe"]);
    assert_eq!(code, 0, "{out}");
    let id = envelope(&out)["data"]["id"].as_str().unwrap().to_string();

    let (code, out, _) = run(&db, &["feedback", "--json", &id, "up"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["feedback"], 1, "{out}");

    let (code, out, _) = run(&db, &["feedback", "--json", &id, "down"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["feedback"], 0, "{out}");

    let (code, out, _) = run(&db, &["feedback", "--json", &id, "clear"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["feedback"], 0, "{out}");

    let (code, out, _) = run(&db, &["feedback", "--json", &id, "sideways"]);
    assert_eq!(code, 1, "{out}");
    assert!(
        envelope(&out)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("want up|down|clear"),
        "{out}"
    );

    let _ = std::fs::remove_file(&db);
}

#[test]
fn search_recency_half_life_is_opt_in() {
    // P3d (#178): the flag parses, defaults to off, and returns the same
    // rows either way (the blend itself is pinned in core tests).
    let db = tmp_db();
    for _ in 0..2 {
        let (code, out, _) = run(
            &db,
            &["remember", "--json", "--text", "recency cli probe kelp"],
        );
        assert_eq!(code, 0, "{out}");
    }

    let (code, off, _) = run(&db, &["search", "--json", "recency cli probe"]);
    assert_eq!(code, 0, "{off}");
    assert_eq!(envelope(&off)["total"], 2, "{off}");

    let (code, on, _) = run(
        &db,
        &[
            "search",
            "--json",
            "--recency-half-life",
            "30",
            "recency cli probe",
        ],
    );
    assert_eq!(code, 0, "{on}");
    assert_eq!(envelope(&on)["total"], 2, "{on}");
    assert_eq!(
        envelope(&off)["data"].as_array().unwrap().len(),
        envelope(&on)["data"].as_array().unwrap().len(),
        "the blend reorders, it never drops rows"
    );

    let _ = std::fs::remove_file(&db);
}

#[test]
fn feedback_clear_on_an_unknown_id_is_not_found() {
    // W3 review fix: clearing feedback for a row that does not exist must
    // be an error, not a silent success.
    let db = tmp_db();
    let (code, out, _) = run(&db, &["feedback", "--json", "no-such-id", "clear"]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(envelope(&out)["error"]["code"], "not-found", "{out}");
    let _ = std::fs::remove_file(&db);
}

#[test]
fn empty_search_query_is_rejected_but_star_is_not() {
    // P4d (#127): an empty query is a typo or an unquoted variable, not
    // "everything"; only an explicit * means the whole live set.
    let db = tmp_db();
    let (code, out, _) = run(&db, &["remember", "--json", "--text", "guard probe one"]);
    assert_eq!(code, 0, "{out}");

    let (code, out, _) = run(&db, &["search", "--json", ""]);
    assert_eq!(code, 1, "{out}");
    let env = envelope(&out);
    assert_eq!(env["error"]["code"], "invalid", "{out}");
    assert!(
        env["error"]["message"]
            .as_str()
            .unwrap()
            .contains("empty query"),
        "{out}"
    );

    let (code, out, _) = run(&db, &["search", "--json", "*"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"].as_array().unwrap().len(), 1, "{out}");

    let _ = std::fs::remove_file(&db);
}

#[test]
fn search_star_ignores_paging_by_design() {
    // #108: the whole-live-set dump deliberately ignores --limit/--offset
    // (documented); this pins it as intentional rather than accidental.
    let db = tmp_db();
    for i in 0..3 {
        let (code, out, _) = run(
            &db,
            &["remember", "--json", "--text", &format!("star probe {i}")],
        );
        assert_eq!(code, 0, "{out}");
    }
    let (code, out, _) = run(&db, &["search", "--json", "--limit", "1", "*"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        envelope(&out)["data"].as_array().unwrap().len(),
        3,
        "documented behavior: * ignores --limit: {out}"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn completions_print_a_script_per_shell() {
    // P4c (#89): a completion script for the whole command tree.
    let db = tmp_db();
    for (shell, marker) in [
        ("bash", "complete"),
        ("zsh", "#compdef"),
        ("fish", "complete -c anamn"),
    ] {
        let (code, out, err) = run(&db, &["completions", shell]);
        assert_eq!(code, 0, "{shell}: {err}");
        assert!(out.contains(marker), "{shell} script: {out:.200}");
        assert!(out.contains("anamn"), "{shell} names the binary");
        assert!(out.contains("remember"), "{shell} covers subcommands");
    }

    let (code, out, _) = run(&db, &["completions", "--json", "powershell"]);
    assert_eq!(code, 1, "{out}");
    assert!(
        envelope(&out)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("bash|zsh|fish"),
        "{out}"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn export_md_scrub_is_opt_in() {
    // P4e (#85): the encrypted backup must round-trip faithfully, so only
    // the shared markdown takes an opt-in scrub.
    let db = tmp_db();
    let secret = format!("ghp_{}", "a".repeat(24));
    let (code, out, _) = run(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            &format!("note with {secret} inside"),
        ],
    );
    assert_eq!(code, 0, "{out}");

    // Faithful by default.
    let (code, plain, _) = run(&db, &["export-md"]);
    assert_eq!(code, 0, "{plain}");
    assert!(plain.contains(&secret), "unscrubbed by default");

    // Redact on request, with the label on stderr.
    let (code, redacted, err) = run(&db, &["export-md", "--scrub"]);
    assert_eq!(code, 0, "{err}");
    assert!(!redacted.contains(&secret), "secret redacted");
    assert!(redacted.contains("[redacted:github]"), "{redacted}");
    assert!(err.contains("scrubbed: github"), "{err}");

    // To a file: the written bytes are redacted, and the report says so.
    let dir = common::dir("anamn-mdout");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let shared = dir.join("SHARED.md");
    let (code, out, _) = run(
        &db,
        &[
            "export-md",
            "--json",
            "--out",
            shared.to_str().unwrap(),
            "--scrub",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("\"scrubbed\":[\"github\"]"), "{out}");
    let written = std::fs::read_to_string(&shared).expect("read export");
    assert!(!written.contains(&secret), "file is redacted");

    // Block mode refuses to export at all.
    let blocked = dir.join("BLOCKED.md");
    let (code, out, _) = run(
        &db,
        &[
            "export-md",
            "--json",
            "--out",
            blocked.to_str().unwrap(),
            "--scrub=block",
        ],
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(envelope(&out)["error"]["code"], "scrubbed", "{out}");
    assert!(!blocked.exists(), "blocked export writes nothing");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(&db);
}

#[test]
fn extract_dry_run_previews_without_sending() {
    // P4f (#173): the preview shows the resolved endpoint and protocol,
    // sends nothing, and never prints the key.
    let db = tmp_db();
    let out = Command::new(bin())
        .args([
            "extract",
            "--json",
            "--dry-run",
            "--provider",
            "openai-compatible",
            "--model",
            "stub-model",
            "--base-url",
            "https://127.0.0.1:9/v1",
            "--protocol",
            "responses",
            "--text",
            "hello world",
        ])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .env_remove("ANAMN_KEY")
        .env("ANAMN_LLM_API_KEY", "sk-test-not-a-real-key")
        .output()
        .expect("run extract");
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert_eq!(code, 0, "{stdout}");
    let env = envelope(&stdout);
    assert_eq!(env["data"]["dry_run"], true, "{stdout}");
    assert_eq!(env["data"]["protocol"], "responses");
    assert_eq!(env["data"]["endpoint"], "https://127.0.0.1:9/v1/responses");
    assert_eq!(env["data"]["model"], "stub-model");
    assert_eq!(env["data"]["api_key"], "set");
    assert_eq!(env["data"]["input_chars"], 11);
    assert!(
        !stdout.contains("sk-test-not-a-real-key"),
        "the key is never printed"
    );

    // Chat is the default and the endpoint follows the protocol.
    let out = Command::new(bin())
        .args([
            "extract",
            "--json",
            "--dry-run",
            "--provider",
            "openai-compatible",
            "--model",
            "stub-model",
            "--base-url",
            "https://127.0.0.1:9/v1",
            "--text",
            "hello world",
        ])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .env_remove("ANAMN_KEY")
        .env("ANAMN_LLM_API_KEY", "sk-test-not-a-real-key")
        .output()
        .expect("run extract");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let env = envelope(&stdout);
    assert_eq!(env["data"]["protocol"], "chat", "{stdout}");
    assert_eq!(
        env["data"]["endpoint"],
        "https://127.0.0.1:9/v1/chat/completions"
    );

    // An unknown protocol is a usage error, reported before any call and
    // before the key check.
    let (code, out, _) = run(
        &db,
        &["extract", "--json", "--text", "x", "--protocol", "grpc"],
    );
    assert_eq!(code, 1, "{out}");
    assert!(
        envelope(&out)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("chat|responses"),
        "{out}"
    );

    let _ = std::fs::remove_file(&db);
}
#[test]
fn search_facet_and_tag_filters_are_wired() {
    // P6g (#205): --facet/--tag narrow the page, the total, and the human
    // line that now names them.
    let db = tmp_db();
    for (text, facet, tag) in [
        ("filter cli alpha", "project", "todo"),
        ("filter cli beta", "project", "done"),
    ] {
        let (code, out, _) = run(
            &db,
            &[
                "remember", "--json", "--text", text, "--facet", facet, "--tag", tag,
            ],
        );
        assert_eq!(code, 0, "{out}");
    }

    let (code, out, _) = run(&db, &["search", "--json", "filter cli"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["total"], 2, "{out}");

    let (code, out, _) = run(
        &db,
        &["search", "--json", "--facet", "project", "filter cli"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["total"], 2, "{out}");

    let (code, out, _) = run(&db, &["search", "--json", "--tag", "todo", "filter cli"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["total"], 1, "{out}");

    let (code, out, _) = run(
        &db,
        &[
            "search",
            "--json",
            "--facet",
            "project",
            "--tag",
            "done",
            "filter cli",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["total"], 1, "{out}");

    // --as-of uses a different scan that does not carry the filter, so the
    // combination is refused rather than silently ignored (W6 review).
    let (code, _, err) = run(
        &db,
        &[
            "search",
            "--json",
            "--as-of",
            "1000",
            "--facet",
            "project",
            "filter cli",
        ],
    );
    assert_eq!(code, 2, "clap must refuse --as-of with --facet: {err}");

    let (code, out, _) = run(&db, &["search", "filter cli"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("facets: project"), "{out}");
    assert!(out.contains("tags: todo"), "{out}");

    let _ = std::fs::remove_file(&db);
}

#[test]
fn context_facet_filters_and_conflicts() {
    // W6 review: the context flags were wired but untested; the refusals are
    // part of the contract.
    let db = tmp_db();
    for (text, facet) in [
        ("ctx filter cli alpha", "project"),
        ("ctx filter cli beta", "other"),
    ] {
        let (code, out, _) = run(
            &db,
            &["remember", "--json", "--text", text, "--facet", facet],
        );
        assert_eq!(code, 0, "{out}");
    }

    let (code, out, _) = run(
        &db,
        &["context", "--json", "--facet", "project", "ctx filter cli"],
    );
    assert_eq!(code, 0, "{out}");
    let items = envelope(&out)["data"]["items"].as_array().unwrap().len();
    assert_eq!(items, 1, "only the matching facet packs: {out}");

    // Every selection flag that owns its candidate set is refused with the
    // filter rather than silently ignoring it. `--semantic` is not one of
    // them any more: it takes the filter and narrows the candidate set
    // before embedding (#260).
    for flag in [vec!["--as-of", "1000"], vec!["--entity", "acme"]] {
        let mut args = vec!["context", "--json", "--facet", "project"];
        args.extend(flag.iter().copied());
        args.push("ctx filter cli");
        let (code, _, err) = run(&db, &args);
        assert_eq!(code, 2, "{:?} must conflict: {err}", flag);
    }

    // The endpoint is closed, so the arm falls back to BM25 — the filter
    // must hold there too (#260).
    let (code, out, err) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            "http://127.0.0.1:9",
            "--facet",
            "project",
            "ctx filter cli",
        ],
    );
    assert_eq!(code, 0, "filtered semantic pack: {err}");
    let env = envelope(&out);
    assert_eq!(env["data"]["semantic"], "fallback");
    let items = env["data"]["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "the filter holds on the fallback: {out}");
    assert_eq!(items[0]["body"], "ctx filter cli alpha");

    let _ = std::fs::remove_file(&db);
}

#[test]
fn sync_on_file_mailbox_stores_a_key_without_a_token() {
    // #115 review: setting only ANAMN_MAILBOX_KEY must be enough to
    // encrypt a file:// mailbox (there is no token role there).
    let db = tmp_db();
    let dir = common::dir("anamn-f115");
    let url = format!("file://{}", dir.display());
    let out = Command::new(bin())
        .args(["sync", "on", &url, "--json"])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp1-cli-key")
        .env_remove("ANAMN_KEY")
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env("ANAMN_MAILBOX_KEY", "file-mailbox-key")
        .output()
        .expect("sync on");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (code, out, _) = run(&db, &["sync", "status", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["mailbox_creds"], "stored", "{out}");
    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn link_accepts_typed_temporal_relations() {
    // #201 item 5: extends/derives parse and round-trip; a bogus value
    // names the whole vocabulary.
    let db = tmp_db();
    let (code, out, _) = run(&db, &["remember", "--json", "--text", "typed older cedar"]);
    assert_eq!(code, 0, "{out}");
    let a = envelope(&out)["data"]["id"].as_str().unwrap().to_string();
    let (code, out, _) = run(&db, &["remember", "--json", "--text", "typed newer cedar"]);
    assert_eq!(code, 0, "{out}");
    let b = envelope(&out)["data"]["id"].as_str().unwrap().to_string();

    for rel in ["extends", "derives"] {
        let (code, out, _) = run(&db, &["link", &b, &a, "--as", rel, "--json"]);
        assert_eq!(code, 0, "{out}");
        assert_eq!(envelope(&out)["data"]["relation"], rel, "{out}");
    }
    let (code, out, _) = run(&db, &["link", &b, &a, "--as", "bogus", "--json"]);
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("extends") && out.contains("derives"), "{out}");
    let _ = std::fs::remove_file(&db);
}
#[test]
fn profile_reports_tiers_entities_and_facets() {
    // #201 item 4: a deterministic offline profile object.
    let db = tmp_db();
    for text in ["profile wisteria one", "profile wisteria two"] {
        let (code, out, _) = run(
            &db,
            &[
                "remember",
                "--json",
                "--text",
                text,
                "--facet",
                "project",
                "--tag",
                "entity:alice",
            ],
        );
        assert_eq!(code, 0, "{out}");
    }
    let (code, out, _) = run(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "profile cedar three",
            "--facet",
            "idea",
        ],
    );
    assert_eq!(code, 0, "{out}");

    let (code, out, _) = run(&db, &["profile", "--json"]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["live"], 3, "{out}");
    assert_eq!(env["data"]["by_tier"]["user"], 3, "{out}");
    let ents = env["data"]["repeated_entities"].as_array().unwrap();
    assert!(
        ents.iter().any(|e| e["name"] == "alice" && e["count"] == 2),
        "{out}"
    );
    let facets = env["data"]["facets"].as_array().unwrap();
    assert!(
        facets
            .iter()
            .any(|f| f["facet"] == "project" && f["count"] == 2),
        "{out}"
    );
    assert!(
        facets
            .iter()
            .any(|f| f["facet"] == "idea" && f["count"] == 1),
        "{out}"
    );

    let (code, human, _) = run(&db, &["profile"]);
    assert_eq!(code, 0, "{human}");
    assert!(human.contains("live memories: 3"), "{human}");
    assert!(human.contains("repeated entities: alice (2)"), "{human}");
    let _ = std::fs::remove_file(&db);
}
#[test]
fn sync_status_reports_convergence_counts() {
    // #176: status must answer "is this device converged", not just
    // "is sync on". Every field is local, so it works offline.
    let db = tmp_db();
    let (code, out, _) = run(&db, &["init", "--json"]);
    assert_eq!(code, 0, "{out}");
    let (code, out, _) = run(&db, &["sync", "status", "--json"]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["pending"], 0, "{out}");
    assert_eq!(env["data"]["conflicts_open"], 0, "{out}");
    assert!(env["data"]["last_sync_at"].is_null(), "{out}");
    assert_eq!(env["data"]["diverged_risk"], false, "{out}");

    // A local write is a pending push; reusing the id opens a conflict.
    let (code, out, _) = run(
        &db,
        &["remember", "--json", "--text", "convergence probe wisteria"],
    );
    assert_eq!(code, 0, "{out}");
    let id = envelope(&out)["data"]["id"].as_str().unwrap().to_string();
    let (code, out, _) = run(&db, &["sync", "status", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["pending"], 1, "{out}");
    let (code, out, _) = run(
        &db,
        &["remember", "--json", "--id", &id, "--text", "rival claim"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["status"], "conflict", "{out}");
    let (code, out, _) = run(&db, &["sync", "status", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["conflicts_open"], 1, "{out}");
    assert_eq!(
        envelope(&out)["data"]["diverged_risk"],
        false,
        "an open conflict is not local-only divergence: {out}"
    );

    // Each local-only contributor flips diverged_risk on its own and
    // clears on undo, so no assertion is masked by another contributor
    // (#176 review).
    let diverged = |db: &std::path::Path| -> bool {
        let (code, out, _) = run(db, &["sync", "status", "--json"]);
        assert_eq!(code, 0, "{out}");
        envelope(&out)["data"]["diverged_risk"] == true
    };
    let (code, out, _) = run(&db, &["entity", "--json", "team-x", &id]);
    assert_eq!(code, 0, "{out}");
    assert!(diverged(&db), "a local alias is divergence");
    let (code, out, _) = run(&db, &["entity", "--json", "team-x", &id, "--drop"]);
    assert_eq!(code, 0, "{out}");
    assert!(!diverged(&db), "removing the alias clears it");

    let (code, out, _) = run(&db, &["promote", "--json", &id]);
    assert_eq!(code, 0, "{out}");
    assert!(diverged(&db), "a local promotion is divergence");
    let (code, out, _) = run(&db, &["promote", "--json", &id, "--drop"]);
    assert_eq!(code, 0, "{out}");
    assert!(!diverged(&db), "removing the promotion clears it");

    let (code, out, _) = run(&db, &["review", "--json", "--drop", &id]);
    assert_eq!(code, 0, "{out}");
    assert!(diverged(&db), "a dropped newest version is divergence");

    // The human form carries the three new lines too.
    let (code, human, _) = run(&db, &["sync", "status"]);
    assert_eq!(code, 0, "{human}");
    assert!(human.contains("conflicts:"), "{human}");
    assert!(human.contains("last sync:"), "{human}");
    assert!(human.contains("diverged: yes"), "{human}");
    let _ = std::fs::remove_file(&db);
}
#[test]
fn sync_status_reports_mailbox_cred_state() {
    // W6 review: the credential field had no automated test, and its
    // file:// exception and invite hint are part of the contract.
    let db = tmp_db();
    let (code, out, _) = run(&db, &["init", "--json"]);
    assert_eq!(code, 0, "{out}");

    // No mailbox: nothing to invite, and creds are plainly missing.
    let (code, out, _) = run(&db, &["sync", "status", "--json"]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["enabled"], false, "{out}");
    assert_eq!(env["data"]["mailbox_creds"], "missing", "{out}");
    let (code, human, _) = run(&db, &["sync", "status"]);
    assert_eq!(code, 0, "{human}");
    assert!(
        !human.contains("invite"),
        "no invite hint while sync is off: {human}"
    );

    // An enabled http(s) mailbox with no creds is the one case where an
    // invite from the device that has the store actually helps.
    let url = "https://anamn-mailbox.example.workers.dev";
    let (code, out, _) = run(&db, &["sync", "on", url, "--json"]);
    assert_eq!(code, 0, "{out}");
    let (code, out, _) = run(&db, &["sync", "status", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["mailbox_creds"], "missing", "{out}");
    let (code, human, _) = run(&db, &["sync", "status"]);
    assert_eq!(code, 0, "{human}");
    assert!(
        human.contains("invite"),
        "an http mailbox without creds should point at sync invite: {human}"
    );

    // A file:// mailbox is a shared directory: it uses neither the token
    // nor the key, so "missing" would be wrong and an invite would be a
    // dead end (sync invite refuses file://).
    let dir = common::dir("anamn-mailbox");
    let file_url = format!("file://{}", dir.display());
    let (code, out, _) = run(&db, &["sync", "on", &file_url, "--json"]);
    assert_eq!(code, 0, "{out}");
    let (code, out, _) = run(&db, &["sync", "status", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        envelope(&out)["data"]["mailbox_creds"],
        "not-required",
        "{out}"
    );
    let (code, human, _) = run(&db, &["sync", "status"]);
    assert_eq!(code, 0, "{human}");
    assert!(
        !human.contains("invite"),
        "a file:// mailbox needs no invite: {human}"
    );

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&dir);
}
