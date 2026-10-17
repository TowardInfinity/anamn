//! A12 of the active-memory plan (#326): `anamn doctor` reports the
//! automatic hooks — their `[hooks]` switches, when each fired for each
//! harness, and the last settle — so an owner can see the wiring work
//! without reading transcripts.

mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const KEY: &str = "test-key-wp1a";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn set_config(db: &Path, body: Option<&str>) {
    let dir = db.with_extension("cfg").join("anamn");
    std::fs::create_dir_all(&dir).expect("config dir");
    let file = dir.join("config.toml");
    match body {
        Some(b) => std::fs::write(&file, b).expect("config"),
        None => {
            let _ = std::fs::remove_file(&file);
        }
    }
}

fn run(db: &Path, harness: Option<&str>, args: &[&str], stdin: &str) -> (i32, String, String) {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", KEY)
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        // The base this suite names is a real tailnet address: never ask it.
        .env("ANAMN_DOCTOR_PROBE", "off")
        .env("HOME", db.with_extension("home"))
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_EXTRACT_PROVIDER")
        .env_remove("ANAMN_EXTRACT_BASE_URL")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(h) = harness {
        cmd.env("ANAMN_HARNESS", h);
    }
    let mut child = cmd.spawn().expect("spawn anamn");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("stdin");
    let out = child.wait_with_output().expect("wait");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn hooks(db: &Path) -> Value {
    let (code, out, err) = run(db, None, &["doctor", "--json"], "");
    assert_eq!(code, 0, "doctor: {err}{out}");
    serde_json::from_str::<Value>(&out).expect("envelope")["data"]["hooks"].clone()
}

fn human(db: &Path) -> String {
    let (code, out, err) = run(db, None, &["doctor"], "");
    assert_eq!(code, 0, "doctor: {err}{out}");
    out.lines()
        .find(|l| l.starts_with("hooks: "))
        .unwrap_or_else(|| panic!("no hooks line in {out}"))
        .to_string()
}

fn fired(h: &Value) -> Vec<(String, String, i64)> {
    h["fired"]
        .as_array()
        .expect("fired")
        .iter()
        .map(|f| {
            (
                f["job"].as_str().unwrap().to_string(),
                f["harness"].as_str().unwrap().to_string(),
                f["count"].as_i64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn a_fresh_store_reports_hooks_on_and_never_fired() {
    let db = common::file("anamn-doctor-hooks-fresh");
    run(&db, None, &["init", "--json"], "");
    let h = hooks(&db);
    assert_eq!(h["switches"], json!({"capture": true, "cue": true}));
    assert_eq!(h["fired"], json!([]));
    assert_eq!(h["settle"], Value::Null);
    assert!(h.get("config_error").is_none(), "{h}");
    assert_eq!(human(&db), "hooks: capture on, cue on; never fired");
}

#[test]
fn each_hook_notes_when_it_fired_for_its_harness() {
    let db = common::file("anamn-doctor-hooks-fired");
    set_config(&db, Some("[hooks]\ncapture = true\ncue = true\n"));
    run(
        &db,
        None,
        &[
            "remember",
            "--text",
            "the gate needs env -u",
            "--cue",
            "cmd:make",
        ],
        "",
    );

    for _ in 0..2 {
        let (code, _, err) = run(&db, Some("pi"), &["hook", "recall", "--", "gate"], "");
        assert_eq!((code, err.as_str()), (0, ""));
    }
    let turn = json!({"session_id": "s", "user": "always use pnpm here", "assistant": "ok"});
    run(&db, Some("claude"), &["hook", "capture"], &turn.to_string());
    run(
        &db,
        Some("claude"),
        &["hook", "cue"],
        &json!({"session_id": "s", "command": "ls"}).to_string(),
    );
    run(&db, Some("hermes"), &["hook", "settle", "--every", "0"], "");
    // An unnamed caller is `unknown`.
    run(&db, None, &["hook", "recall", "--", "gate"], "");

    let h = hooks(&db);
    assert_eq!(h["switches"], json!({"capture": true, "cue": true}));
    assert_eq!(
        fired(&h),
        vec![
            ("capture".into(), "claude".into(), 1),
            ("cue".into(), "claude".into(), 1),
            // Twice within a minute is one note.
            ("recall".into(), "pi".into(), 1),
            ("recall".into(), "unknown".into(), 1),
            ("settle".into(), "hermes".into(), 1),
        ]
    );
    assert!(h["settle"]["last_at"].as_i64().is_some(), "{h}");
    assert_eq!(
        h["settle"]["report"]["sync"]["reason"], "sync-not-on",
        "{h}"
    );
    let line = human(&db);
    assert!(
        line.starts_with("hooks: capture on, cue on; capture claude @"),
        "{line}"
    );
    assert!(
        line.contains("recall pi @") && line.contains(" x1"),
        "{line}"
    );
    assert!(line.ends_with("(sync sync-not-on)"), "{line}");
}

#[test]
fn switched_off_hooks_do_not_count_as_fired() {
    let db = common::file("anamn-doctor-hooks-off");
    run(&db, None, &["init", "--json"], "");
    set_config(&db, Some("[hooks]\ncapture = false\ncue = false\n"));
    let turn = json!({"session_id": "s", "user": "always use pnpm here"});
    run(&db, Some("claude"), &["hook", "capture"], &turn.to_string());
    run(
        &db,
        Some("claude"),
        &["hook", "cue"],
        &json!({"command": "ls"}).to_string(),
    );
    assert_eq!(fired(&hooks(&db)), vec![]);
}

#[test]
fn a_config_that_fails_to_load_is_named_and_leaves_hooks_off() {
    let db = common::file("anamn-doctor-hooks-badcfg");
    run(&db, None, &["init", "--json"], "");
    set_config(&db, Some("[hooks]\ncapture = true\ncaptur = true\n"));
    let h = hooks(&db);
    assert_eq!(h["switches"], json!({"capture": false, "cue": false}));
    assert!(
        h["config_error"]
            .as_str()
            .is_some_and(|e| e.contains("captur")),
        "{h}"
    );
    assert!(human(&db).starts_with("hooks: config.toml does not load ("));
}

#[test]
fn a_rate_limited_settle_is_not_counted() {
    let db = common::file("anamn-doctor-hooks-settle");
    run(&db, None, &["init", "--json"], "");
    let (_, first, _) = run(&db, Some("pi"), &["hook", "settle", "--json"], "");
    let (_, second, _) = run(&db, Some("pi"), &["hook", "settle", "--json"], "");
    let reason =
        |s: &str| serde_json::from_str::<Value>(s).expect("json")["data"]["reason"].clone();
    assert_eq!(reason(&first), Value::Null, "{first}");
    assert_eq!(reason(&second), "rate-limited", "{second}");
    assert_eq!(fired(&hooks(&db)), vec![("settle".into(), "pi".into(), 1)]);
}

#[test]
fn a_harness_that_is_not_a_plain_name_is_unknown() {
    let db = common::file("anamn-doctor-hooks-names");
    run(&db, None, &["init", "--json"], "");
    let long = "p".repeat(65);
    for h in [
        "x\u{1b}]0;pwned\u{7}",
        "two words",
        long.as_str(),
        "omp-2.1_beta",
    ] {
        let (code, out, err) = run(&db, Some(h), &["hook", "recall", "--", "gate"], "");
        assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "{h:?}");
    }
    let names: Vec<String> = fired(&hooks(&db)).into_iter().map(|(_, h, _)| h).collect();
    assert_eq!(
        names,
        vec!["omp-2.1_beta".to_string(), "unknown".to_string()]
    );
    let line = human(&db);
    assert!(!line.contains('\u{1b}'), "{line:?}");
}

/// #340: `doctor` names the LLM endpoint and the transport class the guard
/// gives it, without sending anything: unconfigured, refused (a tailnet base
/// with no `allow_hosts`), and `tailnet` once the host is listed.
#[test]
fn doctor_reports_the_llm_transport() {
    let db = common::file("anamn-doctor-llm");
    let llm = |db: &Path| {
        let (code, out, err) = run(db, None, &["doctor", "--json"], "");
        assert_eq!(code, 0, "doctor: {err}{out}");
        let line = run(db, None, &["doctor"], "")
            .1
            .lines()
            .find(|l| l.starts_with("llm: "))
            .expect("llm line")
            .to_string();
        (
            serde_json::from_str::<Value>(&out).expect("envelope")["data"]["llm"].clone(),
            line,
        )
    };

    set_config(&db, None);
    let (v, line) = llm(&db);
    assert_eq!(v, json!({"configured": false}));
    assert!(line.contains("not configured"), "{line}");

    let base = "[extract]\nprovider = \"ollama\"\nmodel = \"gemma3:4b\"\nbase_url = \"http://100.110.92.31:11434/v1\"\n";
    set_config(&db, Some(base));
    let (v, line) = llm(&db);
    assert_eq!(v["transport"], "refused", "{v}");
    assert!(line.contains("allow_hosts"), "{line}");

    set_config(
        &db,
        Some(&format!("{base}allow_hosts = [\"100.110.92.31\"]\n")),
    );
    let (v, line) = llm(&db);
    assert_eq!(v["transport"], "tailnet", "{v}");
    assert_eq!(v["model"], "gemma3:4b", "{v}");
    assert_eq!(
        line,
        "llm: ollama gemma3:4b at http://100.110.92.31:11434/v1 (tailnet)"
    );
}
