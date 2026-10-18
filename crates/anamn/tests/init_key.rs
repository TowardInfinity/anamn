//! `anamn init` key bootstrap: fresh homes get a working key with no
//! prior setup (headless here: no OS store, piped stdin).
//!
//! Each command gets env explicitly (parallel-safe). Temp paths come from
//! `tests/common`. The interactive confirm gate needs a TTY plus
//! a working OS store, so it is unit-pinned (recovery roundtrip) and
//! review-covered; these tests pin every headless path.

mod common;

use std::path::PathBuf;
use std::process::Command;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db(tag: &str) -> common::TempPath {
    common::file(&format!("anamn-init-key-{tag}"))
}

struct Child {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(db: &std::path::Path, args: &[&str], key: Option<&str>) -> Child {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env_remove("ANAMN_TEST_KEY")
        // The preferred production name would otherwise shadow the key this
        // test passes in (W5 review).
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION");
    if let Some(k) = key {
        cmd.env("ANAMN_TEST_KEY", k);
    }
    let out = cmd.output().expect("run anamn");
    Child {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

fn cleanup(db: &std::path::Path) {
    let _ = std::fs::remove_file(db);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = db.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

/// P0e: the headless recovery line lives on stderr, never stdout.
/// Extract the working key from the stderr `export ...` line.
fn export_of_stderr(stderr: &str) -> String {
    let line = stderr
        .lines()
        .find(|l| l.contains("export ANAMN_KEY="))
        .expect("stderr export line");
    line.split('"').nth(1).expect("quoted key").to_string()
}

/// P0e: the `--json` envelope carries a redacted pointer, never the key.
fn assert_envelope_redacted(stdout: &str) {
    let env: serde_json::Value = serde_json::from_str(stdout).expect("envelope");
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["key_source"], "generated-printed");
    assert_eq!(env["data"]["export"], "redacted: see stderr");
}

/// Fresh home, headless: init prints a working export line on stderr
/// (never stdout) and the exported key opens the store
/// (remember + search prove the loop).
#[test]
fn headless_fresh_init_prints_working_export() {
    let db = tmp_db("fresh");
    let r = run(&db, &["init", "--json"], None);
    assert_eq!(r.code, 0, "init: {}", r.stderr);
    assert_envelope_redacted(&r.stdout);
    let key = export_of_stderr(&r.stderr);
    assert!(!r.stdout.contains(&key), "stdout must never carry the key");
    assert!(db.exists(), "store file must exist");
    let r = run(
        &db,
        &["remember", "--text", "bootstrap loop wisteria"],
        Some(&key),
    );
    assert_eq!(r.code, 0, "remember: {}", r.stderr);
    let r = run(&db, &["search", "--json", "wisteria"], Some(&key));
    assert_eq!(r.code, 0, "search: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["data"].as_array().expect("hits").len(), 1);
    cleanup(&db);
}

/// Existing database plus missing key: clear join guidance, no
/// silent re-key, no store wipe.
#[test]
fn existing_db_missing_key_errors_loudly() {
    let db = tmp_db("kept");
    let r = run(&db, &["init", "--json"], None);
    assert_eq!(r.code, 0, "setup init: {}", r.stderr);
    let key = export_of_stderr(&r.stderr);
    let r = run(&db, &["init", "--json"], None);
    assert_ne!(r.code, 0, "second keyless init must fail");
    assert!(r.stdout.contains("key set"), "got: {}", r.stdout);
    // The original key still opens the untouched store.
    let r = run(&db, &["search", "--json", "wisteria"], Some(&key));
    assert_eq!(r.code, 0, "original key must survive: {}", r.stderr);
    cleanup(&db);
}

/// Env-provided keys behave exactly as before: no export field, no
/// recovery display, source reported as env.
#[test]
fn env_key_init_unchanged() {
    let db = tmp_db("env");
    let r = run(&db, &["init", "--json"], Some("wp1-init-key"));
    assert_eq!(r.code, 0, "init: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["data"]["key_source"], "env");
    assert!(
        env["data"].get("export").is_none(),
        "no export for env keys"
    );
    cleanup(&db);
}

/// Human headless output carries the export line on stderr, never
/// stdout (P0e: secrets never on stdout).
#[test]
fn human_headless_prints_export_line() {
    let db = tmp_db("human");
    let r = run(&db, &["init"], None);
    assert_eq!(r.code, 0, "init: {}", r.stderr);
    assert!(
        !r.stdout.contains("export ANAMN_KEY="),
        "stdout must not carry the key: {}",
        r.stdout
    );
    assert!(
        r.stderr.contains("export ANAMN_KEY="),
        "got stderr: {}",
        r.stderr
    );
    cleanup(&db);
}

/// P0e: `init --json` stdout parses as an envelope, carries no
/// recovery substring, and the value is on stderr instead.
#[test]
fn init_json_stdout_has_no_recovery_value() {
    let db = tmp_db("no-recovery");
    let r = run(&db, &["init", "--json"], None);
    assert_eq!(r.code, 0, "init: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["export"], "redacted: see stderr");
    let key = export_of_stderr(&r.stderr);
    assert!(!key.is_empty());
    assert!(
        !r.stdout.contains(&key),
        "stdout must never carry the recovery value"
    );
    // The export marker itself must not appear on stdout either.
    assert!(
        !r.stdout.contains("export ANAMN_KEY="),
        "stdout must not carry the export line"
    );
    cleanup(&db);
}

/// P0e: `key set --json` never echoes key material on stdout. `key set`
/// refuses piped stdin, so the refusal envelope must not parrot the
/// piped bytes back.
#[test]
fn key_set_json_stdout_has_no_key_material() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let db = tmp_db("keyset");
    let fake = "piped-fake-recovery-0123456789abcdef";
    let mut child = Command::new(bin())
        .args(["key", "set", "--json"])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env_remove("ANAMN_TEST_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("key set");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(format!("{fake}\n").as_bytes())
        .expect("write");
    let out = child.wait_with_output().expect("wait");
    assert!(!out.status.success(), "piped stdin must be refused");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let env: serde_json::Value = serde_json::from_str(&stdout).expect("envelope");
    assert_eq!(env["ok"], false);
    assert!(
        !stdout.contains(fake),
        "refusal must not echo key material: {stdout}"
    );
    cleanup(&db);
}

/// P0e blocker: the store file is written before `init` finishes, so a
/// later refusal (`--sync` to a cleartext non-loopback mailbox) must not
/// swallow the generated key — otherwise the DB is orphaned forever.
#[test]
fn init_json_sync_refusal_still_prints_the_recovery_value() {
    let db = tmp_db("sync-fail");
    let r = run(
        &db,
        &["init", "--json", "--sync", "http://198.51.100.7"],
        None,
    );
    assert_ne!(r.code, 0, "cleartext non-loopback sync must be refused");
    assert!(db.exists(), "the store file is written before the refusal");
    let key = export_of_stderr(&r.stderr);
    assert!(!key.is_empty(), "stderr must carry the recovery value");
    let r = run(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "recovered after sync refusal",
        ],
        Some(&key),
    );
    assert_eq!(
        r.code, 0,
        "the printed key must open the store: {}",
        r.stderr
    );
    cleanup(&db);
}
#[test]
fn key_export_recovery_refuses_without_a_tty() {
    // P5d (#203): printing the key needs a terminal and a typed yes, so a
    // script cannot pipe key material out of the store.
    let db = tmp_db("export-recovery");
    let secret = "wp-export-recovery-key";
    let r = run(&db, &["init"], Some(secret));
    assert_eq!(r.code, 0, "{}", r.stderr);

    let r = run(&db, &["key", "export-recovery", "--json"], Some(secret));
    assert_eq!(r.code, 1, "{}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["error"]["code"], "invalid", "{}", r.stdout);
    assert!(
        !r.stdout.contains(secret),
        "the key must never reach stdout: {}",
        r.stdout
    );
    assert!(
        !r.stderr.contains(secret),
        "nor stderr when it refuses: {}",
        r.stderr
    );
    cleanup(&db);
}

/// `run`, with the key in a file named by `ANAMN_KEY_FILE` (#297) and,
/// optionally, a new key for `key rekey`.
fn run_with_file(
    db: &std::path::Path,
    args: &[&str],
    file: &std::path::Path,
    rekey: Option<&str>,
) -> Child {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env("ANAMN_KEY_FILE", file)
        .env_remove("ANAMN_TEST_KEY")
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_REKEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION");
    if let Some(k) = rekey {
        cmd.env("ANAMN_REKEY", k);
    }
    let out = cmd.output().expect("run anamn");
    Child {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

#[cfg(unix)]
fn write_key_file(path: &std::path::Path, body: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, body).expect("write key file");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

/// #297: with no env key and no OS store, a `0600` key file opens the
/// store, `key status` names it, a rekey rewrites it, and a file open to
/// others is refused by path without the key ever printed.
#[cfg(unix)]
#[test]
fn key_file_opens_reports_and_rekeys_the_store() {
    let db = tmp_db("keyfile");
    let file = db.with_extension("key");
    let r = run(&db, &["init", "--json"], Some("kf-old-key-heron"));
    assert_eq!(r.code, 0, "init: {}", r.stderr);
    let r = run(
        &db,
        &["remember", "--text", "key file loop heron"],
        Some("kf-old-key-heron"),
    );
    assert_eq!(r.code, 0, "remember: {}", r.stderr);

    write_key_file(&file, "kf-old-key-heron\n", 0o600);
    let r = run_with_file(&db, &["search", "--json", "heron"], &file, None);
    assert_eq!(r.code, 0, "search with the key file: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["data"].as_array().expect("hits").len(), 1);

    let r = run_with_file(&db, &["key", "status", "--json"], &file, None);
    assert_eq!(r.code, 0, "status: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["data"]["source"], "key-file");
    assert_eq!(env["data"]["file_present"], true);
    assert_eq!(env["data"]["file_path"], file.display().to_string());
    assert!(!r.stdout.contains("kf-old-key-heron"));

    let r = run_with_file(
        &db,
        &["key", "rekey", "--json"],
        &file,
        Some("kf-new-key-egret"),
    );
    assert_eq!(r.code, 0, "rekey: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["data"]["stored_in"], "key-file");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "kf-new-key-egret");
    let r = run_with_file(&db, &["search", "--json", "heron"], &file, None);
    assert_eq!(
        r.code, 0,
        "the rewritten file opens the rekeyed store: {}",
        r.stderr
    );
    let r = run(
        &db,
        &["search", "--json", "heron"],
        Some("kf-old-key-heron"),
    );
    assert_ne!(r.code, 0, "the old key no longer opens it");

    write_key_file(&file, "kf-new-key-egret", 0o644);
    let r = run_with_file(&db, &["search", "--json", "heron"], &file, None);
    assert_ne!(r.code, 0, "a world-readable key file must be refused");
    let all = format!("{}{}", r.stdout, r.stderr);
    assert!(all.contains("chmod 600"), "got: {all}");
    assert!(all.contains(&file.display().to_string()), "got: {all}");
    assert!(!all.contains("kf-new-key-egret"), "the key leaked: {all}");

    let _ = std::fs::remove_file(&file);
    let r = run_with_file(&db, &["search", "--json", "heron"], &file, None);
    assert_ne!(
        r.code, 0,
        "a named key file that is gone is an error, not missing"
    );
    assert!(format!("{}{}", r.stdout, r.stderr).contains(&file.display().to_string()));
    cleanup(&db);
}
