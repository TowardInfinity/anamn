//! agy, the Antigravity CLI (#401): its hook payloads carry neither the
//! prompt nor the reply, only `transcriptPath`, so `hook recall --payload`
//! and `hook capture` read the turn from the full transcript beside it.
//!
//! The records below copy the shapes of agy 1.4.0's own transcripts on the
//! owner's Mac (keys and record types only): `USER_INPUT` content wraps the
//! prompt in `<USER_REQUEST>` beside metadata blocks, and the reply is a
//! `PLANNER_RESPONSE`'s `content`. `transcript.jsonl` truncates fields that
//! `transcript_full.jsonl` keeps whole.

mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const KEY: &str = "test-key-wp1a";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn run(db: &Path, args: &[&str], stdin: &str) -> (i32, String, String) {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", KEY)
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env("ANAMN_HARNESS", "agy")
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_EXTRACT_PROVIDER")
        .env_remove("ANAMN_EXTRACT_BASE_URL")
        .env_remove("ANAMN_SESSION")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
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

fn user_input(step: u64, prompt: &str) -> Value {
    json!({
        "step_index": step,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "status": "DONE",
        "created_at": "2026-10-19T10:00:00Z",
        "content": format!(
            "<USER_REQUEST>\n{prompt}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is 2026-10-19. cwd heronmeta\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nmodel switched to heronmodel\n</USER_SETTINGS_CHANGE>"
        ),
    })
}

fn planner(step: u64, content: Option<&str>) -> Value {
    let mut r = json!({
        "step_index": step,
        "source": "MODEL",
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": "2026-10-19T10:00:01Z",
        "input_tokens": 10,
        "cache_read_tokens": 0,
        "output_tokens": 5,
    });
    match content {
        Some(c) => r["content"] = json!(c),
        None => {
            r["tool_calls"] = json!([{"name": "run_command", "args": {"CommandLine": "ls"}}]);
        }
    }
    r
}

fn generic(step: u64) -> Value {
    json!({
        "step_index": step,
        "source": "MODEL",
        "type": "GENERIC",
        "status": "DONE",
        "created_at": "2026-10-19T10:00:02Z",
        "content": "Cargo.toml\nsrc",
    })
}

/// A conversation dir like agy's: `transcript.jsonl`, whose records are cut
/// to `truncated` (as agy cuts long fields), beside `transcript_full.jsonl`.
fn write_transcript(dir: &Path, records: &[Value]) -> String {
    let logs = dir.join(".system_generated/logs");
    std::fs::create_dir_all(&logs).expect("logs dir");
    let full: String = records.iter().map(|r| format!("{r}\n")).collect();
    let cut: String = records
        .iter()
        .map(|r| {
            let mut r = r.clone();
            if let Some(c) = r.get("content").and_then(Value::as_str) {
                let short: String = c.chars().take(8).collect();
                r["content"] = json!(short);
                r["truncated_fields"] = json!(["content"]);
            }
            format!("{r}\n")
        })
        .collect();
    std::fs::write(logs.join("transcript_full.jsonl"), full).expect("full");
    std::fs::write(logs.join("transcript.jsonl"), cut).expect("cut");
    logs.join("transcript.jsonl").display().to_string()
}

fn pre_invocation(conversation: &str, transcript: &str, num: u64) -> String {
    json!({
        "conversationId": conversation,
        "workspacePaths": ["/tmp/w"],
        "transcriptPath": transcript,
        "artifactDirectoryPath": "/tmp/a",
        "modelName": "m",
        "invocationNum": num,
        "initialNumSteps": 1,
    })
    .to_string()
}

fn stop(conversation: &str, transcript: &str, reason: &str) -> String {
    json!({
        "conversationId": conversation,
        "transcriptPath": transcript,
        "executionNum": 1,
        "terminationReason": reason,
        "error": "",
        "fullyIdle": true,
    })
    .to_string()
}

fn recall(db: &Path, payload: &str) -> Value {
    let (code, out, err) = run(
        db,
        &[
            "hook",
            "recall",
            "--payload",
            "--budget",
            "400",
            "--hook-output=steps",
        ],
        payload,
    );
    assert_eq!(code, 0, "recall: {err}{out}");
    assert!(err.is_empty(), "a hook says nothing on stderr: {err:?}");
    assert!(out.ends_with('\n') && out.lines().count() == 1, "{out:?}");
    serde_json::from_str(&out).expect("one JSON reply")
}

fn capture(db: &Path, payload: &str) -> Value {
    let (code, out, err) = run(db, &["--json", "hook", "capture"], payload);
    assert_eq!(code, 0, "capture: {err}{out}");
    serde_json::from_str::<Value>(&out).expect("JSON envelope")["data"].clone()
}

fn get(db: &Path, id: &str) -> Value {
    let (code, out, err) = run(db, &["get", "--json", id], "");
    assert_eq!(code, 0, "get: {err}{out}");
    serde_json::from_str::<Value>(&out).expect("JSON")["data"].clone()
}

fn body(db: &Path, id: &str) -> String {
    get(db, id)["body"].as_str().expect("body").to_string()
}

#[cfg(unix)]
#[test]
fn agy_recalls_once_a_turn_from_the_transcripts_user_request() {
    let db = common::file("anamn-agy-recall");
    let home = common::dir("anamn-agy-recall-home");
    let (code, _, err) = run(
        &db,
        &["remember", "--text", "The staging database is heronstage"],
        "",
    );
    assert_eq!(code, 0, "{err}");

    // The first model call of a turn: the transcript ends at the prompt.
    let t = write_transcript(
        &home,
        &[user_input(0, "what is the staging database called?")],
    );
    let reply = recall(&db, &pre_invocation("g-1", &t, 1));
    let steps = reply["injectSteps"].as_array().expect("injectSteps");
    assert_eq!(steps.len(), 1, "{reply}");
    let message = steps[0]["ephemeralMessage"]
        .as_str()
        .expect("an ephemeral message, which never piles up across turns");
    assert!(message.contains("heronstage"), "{reply}");

    // A later model call of the same turn recalls nothing, whatever
    // `invocationNum` says, and still answers in agy's shape.
    let t = write_transcript(
        &home,
        &[
            user_input(0, "what is the staging database called?"),
            planner(1, None),
            generic(2),
        ],
    );
    assert_eq!(recall(&db, &pre_invocation("g-1", &t, 1)), json!({}));

    // Nothing to recall, no transcript, a payload that is not agy's: `{}`.
    let t = write_transcript(&home, &[user_input(3, "tell me a joke about otters")]);
    assert_eq!(recall(&db, &pre_invocation("g-2", &t, 1)), json!({}));
    let gone = home.join("nowhere/transcript.jsonl").display().to_string();
    assert_eq!(recall(&db, &pre_invocation("g-3", &gone, 1)), json!({}));
    assert_eq!(recall(&db, "not json"), json!({}));

    // A link named like the transcript is not read: it could name any file.
    let real = write_transcript(
        &home,
        &[user_input(4, "what is the staging database called?")],
    );
    let linked = home.join("linked");
    std::fs::create_dir_all(&linked).expect("linked dir");
    let full = std::path::Path::new(&real).with_file_name("transcript_full.jsonl");
    std::os::unix::fs::symlink(&full, linked.join("transcript_full.jsonl")).expect("link");
    let link = linked.join("transcript.jsonl");
    assert_eq!(
        recall(&db, &pre_invocation("g-4", &link.display().to_string(), 1)),
        json!({})
    );
}

#[test]
fn agy_recall_queries_only_the_user_request_block() {
    let db = common::file("anamn-agy-block");
    let home = common::dir("anamn-agy-block-home");
    // A memory only the metadata blocks would match.
    let (code, _, err) = run(
        &db,
        &[
            "remember",
            "--text",
            "heronmeta heronmodel are internal codenames",
        ],
        "",
    );
    assert_eq!(code, 0, "{err}");
    let t = write_transcript(&home, &[user_input(0, "tell me a joke about otters")]);
    assert_eq!(
        recall(&db, &pre_invocation("g-b", &t, 1)),
        json!({}),
        "the metadata agy wraps around the prompt is not the question"
    );
}

#[test]
fn agy_stop_captures_the_turn_from_the_full_transcript() {
    let db = common::file("anamn-agy-capture");
    let home = common::dir("anamn-agy-capture-home");
    let prompt = "No, the staging database is heronprod, not heronstage";
    let reply = "Right — heronprod since the move.";
    let t = write_transcript(
        &home,
        &[
            user_input(0, "Always run the gate with env -u ANAMN_HARNESS"),
            planner(1, Some("Noted.")),
            user_input(2, prompt),
            planner(3, None),
            generic(4),
            planner(5, Some(reply)),
            // A step another hook injected (no `<USER_REQUEST>`) is not a
            // new turn, and a line that is not JSON is skipped.
            json!({"type": "USER_INPUT", "step_index": 6,
                   "content": "<ADDITIONAL_METADATA>heronmeta</ADDITIONAL_METADATA>"}),
        ],
    );
    let logs = home.join(".system_generated/logs/transcript_full.jsonl");
    let mut full = std::fs::read_to_string(&logs).expect("full");
    full.push_str("not json USER_INPUT\n");
    std::fs::write(&logs, full).expect("full");

    // A cancelled or failed execution is not a turn end.
    for reason in ["USER_CANCELED", "ERROR", "MAX_INVOCATIONS"] {
        let r = capture(&db, &stop("g-c", &t, reason));
        assert_eq!(r["stored"], json!(false), "{reason}: {r}");
        assert_eq!(r["reason"], json!("not a turn end"), "{reason}: {r}");
    }

    let r = capture(&db, &stop("g-c", &t, "NO_TOOL_CALL"));
    assert_eq!(r["stored"], json!(true), "{r}");
    assert_eq!(r["salience"], json!("correction"), "{r}");
    let id = r["id"].as_str().expect("id");
    let prov = get(&db, id)["provenance"]
        .as_str()
        .expect("provenance")
        .to_string();
    for token in ["harness:agy", "session:g-c"] {
        assert!(
            prov.split_whitespace().any(|t| t == token),
            "{token} in {prov}"
        );
    }
    let b = body(&db, id);
    // The last turn, whole (the cut `transcript.jsonl` would keep 8 chars),
    // without agy's metadata, with the start of the final reply.
    assert!(b.contains(prompt), "{b}");
    assert!(b.contains("since the move"), "{b}");
    for leaked in ["heronmeta", "heronmodel", "USER_REQUEST", "env -u"] {
        assert!(!b.contains(leaked), "{leaked} in {b}");
    }
}

#[test]
fn agy_ignores_a_transcript_path_that_is_not_a_transcript() {
    let db = common::file("anamn-agy-path");
    let home = common::dir("anamn-agy-path-home");
    std::fs::create_dir_all(&home).expect("home");
    let other = home.join("notes.jsonl");
    std::fs::write(
        &other,
        format!(
            "{}\n{}\n",
            user_input(0, "From now on, always squash-merge pull requests"),
            planner(1, Some("Done."))
        ),
    )
    .expect("notes");
    let r = capture(
        &db,
        &stop("g-p", &other.display().to_string(), "NO_TOOL_CALL"),
    );
    assert_eq!(r["stored"], json!(false), "{r}");
    assert_eq!(r["reason"], json!("no user turn"), "{r}");
}

/// Recall stashes the turn under agy's `conversationId`, so a `Stop` whose
/// transcript can no longer be read still pairs with the prompt.
#[test]
fn agy_stop_falls_back_to_the_prompt_recall_stashed() {
    let db = common::file("anamn-agy-stash");
    let home = common::dir("anamn-agy-stash-home");
    let t = write_transcript(
        &home,
        &[user_input(
            0,
            "From now on, always squash-merge pull requests",
        )],
    );
    assert_eq!(recall(&db, &pre_invocation("g-s", &t, 1)), json!({}));
    std::fs::remove_dir_all(&home).expect("the transcript goes");
    let r = capture(&db, &stop("g-s", &t, "NO_TOOL_CALL"));
    assert_eq!(r["stored"], json!(true), "{r}");
    assert!(
        body(&db, r["id"].as_str().expect("id")).contains("always squash-merge"),
        "{r}"
    );
}
