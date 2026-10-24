//! #431: `hook recall` injects only what the prompt is about, once per
//! session. A vague prompt that `context` would pack for injects nothing; a
//! memory a session was served is not served to it again until a
//! compaction drops it from the conversation; agy, whose injection is
//! ephemeral, is never deduplicated.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const KEY: &str = "recall-gate-key";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn run(db: &Path, env: &[(&str, &str)], args: &[&str], stdin: &str) -> (i32, String, String) {
    use std::io::Write as _;
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", KEY)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn anamn");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn remember(db: &Path, text: &str) {
    let (code, _, err) = run(db, &[], &["remember", "--text", text], "");
    assert_eq!(code, 0, "{err}");
}

/// What Claude's `UserPromptSubmit` hook prints for `prompt` in `session`.
fn recall_payload(db: &Path, session: &str, prompt: &str) -> String {
    let payload =
        json!({"session_id": session, "hook_event_name": "UserPromptSubmit", "prompt": prompt});
    let (code, out, err) = run(
        db,
        &[("ANAMN_HARNESS", "claude")],
        &["hook", "recall", "--payload"],
        &payload.to_string(),
    );
    assert_eq!(code, 0, "{err}");
    out
}

const PROMPT: &str = "what is the staging database called?";
const FACT: &str = "The staging database is heronstage on port 6543";

#[test]
fn a_vague_prompt_injects_nothing_where_context_packs() {
    let db = common::file("anamn-gate-vague");
    remember(&db, "A bug in the parser dropped trailing commas");
    remember(&db, "The code is formatted by rustfmt on save");
    remember(&db, "Log level defaults to info");
    let vague = "how to fix it some bug in code level i feel";
    let (code, out, err) = run(&db, &[], &["--json", "context", "--", vague], "");
    assert_eq!(code, 0, "context packs the one-word hits: {err}");
    let pack: Value = serde_json::from_str(&out).expect("json");
    assert!(
        !pack["data"]["items"].as_array().expect("items").is_empty(),
        "{pack}"
    );
    let (code, out, err) = run(&db, &[], &["hook", "recall", "--", vague], "");
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "", "the hook injects none of them");
}

#[test]
fn a_session_is_served_a_memory_once_until_it_compacts() {
    let db = common::file("anamn-gate-session");
    remember(&db, FACT);
    assert!(recall_payload(&db, "s1", PROMPT).contains("heronstage"));
    assert_eq!(
        recall_payload(&db, "s1", PROMPT),
        "",
        "the session already holds it"
    );
    assert!(
        recall_payload(&db, "s2", PROMPT).contains("heronstage"),
        "another session is served"
    );

    // `/compact` drops the injected text: the session may be served again.
    let compact = json!({"session_id": "s1", "hook_event_name": "SessionStart",
        "source": "compact", "cwd": "/work/heron"});
    let (code, _, err) = run(
        &db,
        &[("ANAMN_HARNESS", "claude")],
        &["hook", "recall", "--payload"],
        &compact.to_string(),
    );
    assert_eq!(code, 0, "{err}");
    assert!(recall_payload(&db, "s1", PROMPT).contains("heronstage"));
}

#[test]
fn the_session_comes_from_the_environment_too() {
    let db = common::file("anamn-gate-env");
    remember(&db, FACT);
    let recall = |session: &str| {
        let (code, out, err) = run(
            &db,
            &[("ANAMN_HARNESS", "hermes"), ("ANAMN_SESSION", session)],
            &["hook", "recall", "--budget", "1200", "--", PROMPT],
            "",
        );
        assert_eq!(code, 0, "{err}");
        out
    };
    let first = recall("h1");
    assert!(first.contains("heronstage"), "{first}");
    assert!(first.starts_with("<anamn-context>\n"), "framed: {first}");
    assert_eq!(recall("h1"), "");
    // Without a session nothing is remembered between calls.
    let (_, out, _) = run(&db, &[], &["hook", "recall", "--", PROMPT], "");
    assert!(out.contains("heronstage"));
    let (_, out, _) = run(&db, &[], &["hook", "recall", "--", PROMPT], "");
    assert!(out.contains("heronstage"));
}

#[test]
fn agy_is_never_deduplicated_because_its_injection_is_ephemeral() {
    let db = common::file("anamn-gate-agy");
    remember(&db, FACT);
    for _ in 0..2 {
        let (code, out, err) = run(
            &db,
            &[("ANAMN_HARNESS", "agy"), ("ANAMN_SESSION", "g1")],
            &["hook", "recall", "--hook-output=steps", "--", PROMPT],
            "",
        );
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("heronstage"), "{out}");
    }
}

#[test]
fn harnesses_whose_session_never_holds_the_block_are_never_deduplicated() {
    // opencode's plugin rebuilds the system prompt each run; grok drops the
    // hook's output. Marking a memory served there would lose it.
    let db = common::file("anamn-gate-unheld");
    remember(&db, FACT);
    for harness in ["opencode", "grok"] {
        for _ in 0..2 {
            let (code, out, err) = run(
                &db,
                &[("ANAMN_HARNESS", harness), ("ANAMN_SESSION", "u1")],
                &["hook", "recall", "--", PROMPT],
                "",
            );
            assert_eq!(code, 0, "{err}");
            assert!(out.contains("heronstage"), "{harness}: {out}");
        }
    }
}

#[test]
fn the_pi_extensions_compaction_call_clears_the_sessions_marks() {
    // #436: the pi/omp extension passes the session through the env and,
    // on compaction, sends the compaction payload with `--budget 0`.
    let db = common::file("anamn-gate-pi");
    remember(&db, FACT);
    let recall = || {
        let (code, out, err) = run(
            &db,
            &[("ANAMN_HARNESS", "pi"), ("ANAMN_SESSION", "p1")],
            &["--json", "hook", "recall", "--budget", "1200", "--", PROMPT],
            "",
        );
        assert_eq!(code, 0, "{err}");
        out
    };
    assert!(recall().contains("heronstage"));
    assert!(
        !recall().contains("heronstage"),
        "a resumed session is not served it again"
    );
    // A run from `/` has no directory name to ask about, and its
    // compaction still clears the marks.
    for cwd in ["/work/heron", "/"] {
        assert!(!recall().contains("heronstage"), "{cwd}: still marked");
        let compact = json!({"session_id": "p1", "hook_event_name": "SessionStart",
            "source": "compact", "cwd": cwd});
        let (code, out, err) = run(
            &db,
            &[("ANAMN_HARNESS", "pi"), ("ANAMN_SESSION", "p1")],
            &["hook", "recall", "--budget", "0", "--payload"],
            &compact.to_string(),
        );
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, "", "budget 0 packs nothing");
        assert!(
            recall().contains("heronstage"),
            "{cwd}: the compaction cleared the mark"
        );
    }
}
