//! J10 (#348): `anamn doctor` shows, per harness, which jobs (recall,
//! capture, settle, cue, compact) its recipe wires and when each last fired,
//! and whether the `[extract]` LLM answers. Every run is in a throwaway HOME,
//! XDG tree, store and `CLAUDE_CONFIG_DIR`; a fake `claude` stands in for the
//! plugin commands.

mod common;

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const KEY: &str = "test-key-wp1a";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

/// One throwaway machine: HOME, XDG dirs, store and Claude's config dir all
/// under one scratch directory.
struct Box {
    root: common::TempPath,
}

impl Box {
    fn new(tag: &str) -> Self {
        let root = common::dir(&format!("anamn-doctor-matrix-{tag}.d"));
        for sub in ["home", "cfg", "data", "state", "claude", "bin"] {
            std::fs::create_dir_all(root.join(sub)).expect("dir");
        }
        // The plugin commands: this fake accepts them and does nothing.
        let fake = root.join("bin/claude");
        std::fs::write(&fake, "#!/bin/sh\nexit 0\n").expect("fake claude");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("mode");
        }
        Box { root }
    }

    fn run(
        &self,
        harness: Option<&str>,
        env: &[(&str, &str)],
        args: &[&str],
        stdin: &str,
    ) -> (i32, String, String) {
        let r = &self.root;
        let mut cmd = Command::new(bin());
        cmd.args(args)
            .env("HOME", r.join("home"))
            .env("XDG_CONFIG_HOME", r.join("cfg"))
            .env("XDG_DATA_HOME", r.join("data"))
            .env("XDG_STATE_HOME", r.join("state"))
            .env("CLAUDE_CONFIG_DIR", r.join("claude"))
            .env("ANAMN_DB", r.join("a.db"))
            .env("PATH", format!("{}:/usr/bin:/bin", r.join("bin").display()))
            .env("ANAMN_TEST_KEY", KEY)
            .env("ANAMN_TEST_KEYSTORE", "off")
            .env_remove("ANAMN_KEY")
            .env_remove("ANAMN_EXTRACT_PROVIDER")
            .env_remove("ANAMN_EXTRACT_BASE_URL")
            .env_remove("ANAMN_EXTRACT_MODEL")
            .env_remove("PI_CODING_AGENT_DIR")
            .env_remove("HERMES_HOME")
            .env_remove("ANAMN_HARNESS")
            .env_remove("ANAMN_SESSION")
            .env_remove("GROK_HOOK_EVENT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(h) = harness {
            cmd.env("ANAMN_HARNESS", h);
        }
        for (k, v) in env {
            cmd.env(k, v);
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

    fn ok(&self, harness: Option<&str>, args: &[&str], stdin: &str) -> String {
        let (code, out, err) = self.run(harness, &[], args, stdin);
        assert_eq!(code, 0, "{args:?}: {err}{out}");
        out
    }

    fn install(&self, harnesses: &[&str]) {
        for h in harnesses {
            self.ok(None, &["setup", "--install", h], "");
        }
    }

    fn doctor(&self, env: &[(&str, &str)]) -> Value {
        let (code, out, err) = self.run(None, env, &["doctor", "--json"], "");
        assert_eq!(code, 0, "doctor: {err}{out}");
        serde_json::from_str::<Value>(&out).expect("envelope")["data"].clone()
    }
}

fn harness<'a>(data: &'a Value, name: &str) -> &'a Value {
    data["harnesses"]
        .as_array()
        .expect("harnesses")
        .iter()
        .find(|h| h["name"] == name)
        .unwrap_or_else(|| panic!("no {name} in {}", data["harnesses"]))
}

fn wired_jobs(h: &Value) -> Vec<String> {
    ["recall", "capture", "settle", "cue", "compact"]
        .into_iter()
        .filter(|j| h["jobs"][j]["wired"] == true)
        .map(str::to_string)
        .collect()
}

#[test]
fn a_machine_with_nothing_installed_has_an_empty_matrix() {
    let b = Box::new("empty");
    b.ok(None, &["init", "--json"], "");
    let d = b.doctor(&[]);
    assert_eq!(d["harnesses"], json!([]));
    assert!(!b.ok(None, &["doctor"], "").contains("harnesses ("));
}

#[test]
fn each_installed_harness_lists_the_jobs_its_recipe_wires() {
    let b = Box::new("wired");
    b.install(&["pi", "omp", "hermes", "opencode", "claude"]);
    let d = b.doctor(&[]);
    let all = ["recall", "capture", "settle", "cue"];
    for pi_like in ["pi", "omp"] {
        assert_eq!(wired_jobs(harness(&d, pi_like)), all, "{pi_like}");
    }
    assert_eq!(
        wired_jobs(harness(&d, "hermes")),
        ["recall", "capture", "settle"]
    );
    assert_eq!(
        wired_jobs(harness(&d, "opencode")),
        ["recall", "capture", "settle", "compact"]
    );
    assert_eq!(
        wired_jobs(harness(&d, "claude")),
        ["recall", "capture", "settle", "compact"]
    );
    // Claude notes its compaction (the SessionStart hook); opencode's
    // compaction runs no process of its own, so nothing can be noted.
    assert_eq!(harness(&d, "claude")["jobs"]["compact"]["tracked"], true);
    assert_eq!(harness(&d, "opencode")["jobs"]["compact"]["tracked"], false);
    // Nothing has run yet.
    for h in d["harnesses"].as_array().unwrap() {
        for (job, j) in h["jobs"].as_object().unwrap() {
            assert_eq!(j["last_at"], Value::Null, "{} {job}", h["name"]);
            assert_eq!(j["count"], 0);
        }
    }
}

#[test]
fn an_uninstalled_harness_is_not_listed_and_uninstall_takes_it_off() {
    let b = Box::new("uninstall");
    b.install(&["pi", "hermes"]);
    let d = b.doctor(&[]);
    assert!(
        d["harnesses"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["name"] != "omp")
    );
    b.ok(None, &["setup", "--uninstall", "hermes"], "");
    let d = b.doctor(&[]);
    assert!(
        d["harnesses"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["name"] != "hermes")
    );
    assert_eq!(
        wired_jobs(harness(&d, "pi")),
        ["recall", "capture", "settle", "cue"]
    );
}

#[test]
fn anamns_claude_hooks_grok_runs_note_nothing() {
    // #420: grok runs anamn's Claude plugin hooks beside its own, and doctor
    // listed `recall claude` and `capture claude` for a grok turn.
    let b = Box::new("grok-imported");
    b.install(&["claude", "grok"]);
    let ask = json!({"sessionId": "g1", "prompt": "which package manager do we use?"});
    let stop = json!({"sessionId": "g1", "reason": "end_turn",
        "prompt": "Always use pnpm for node packages", "lastAssistantMessage": "ok"});
    for h in ["claude", "grok"] {
        for (event, args, stdin) in [
            (
                "user_prompt_submit",
                &["hook", "recall", "--payload"][..],
                &ask,
            ),
            ("stop", &["hook", "capture"][..], &stop),
            ("session_end", &["hook", "settle"][..], &json!({})),
        ] {
            let (code, out, err) = b.run(
                Some(h),
                &[("GROK_HOOK_EVENT", event)],
                args,
                &stdin.to_string(),
            );
            assert_eq!(code, 0, "{h} {args:?}: {err}{out}");
        }
    }
    let d = b.doctor(&[]);
    let claude = harness(&d, "claude");
    for job in ["recall", "capture", "settle"] {
        assert_eq!(
            claude["jobs"][job]["last_at"],
            Value::Null,
            "{job}: {claude}"
        );
    }
    let grok = harness(&d, "grok");
    for job in ["recall", "capture", "settle"] {
        assert!(
            grok["jobs"][job]["last_at"].as_i64().unwrap_or(0) > 0,
            "{job}: {grok}"
        );
    }
}

#[test]
fn a_hook_run_stamps_last_fired_for_its_harness_and_job() {
    let b = Box::new("fired");
    b.install(&["pi", "claude", "hermes"]);

    // Remember in pi (an explicit instruction through its capture hook).
    let turn = json!({"user": "From now on, always use pnpm for node packages"});
    b.ok(Some("pi"), &["hook", "capture"], &turn.to_string());
    // Recall in claude (UserPromptSubmit payload).
    let ask = json!({"session_id": "s1", "hook_event_name": "UserPromptSubmit",
        "prompt": "which package manager should I use for node packages?"});
    let out = b.ok(
        Some("claude"),
        &["hook", "recall", "--payload"],
        &ask.to_string(),
    );
    assert!(out.contains("pnpm"), "recalled: {out:?}");
    // Claude's post-compaction recall.
    let start = json!({"session_id": "s1", "hook_event_name": "SessionStart",
        "source": "compact", "cwd": "/work/node-packages"});
    b.ok(
        Some("claude"),
        &["hook", "recall", "--payload"],
        &start.to_string(),
    );

    let d = b.doctor(&[]);
    let pi = harness(&d, "pi");
    assert!(
        pi["jobs"]["capture"]["last_at"].as_i64().unwrap() > 0,
        "{pi}"
    );
    assert_eq!(pi["jobs"]["capture"]["count"], 1);
    assert_eq!(
        pi["jobs"]["recall"]["last_at"],
        Value::Null,
        "pi never recalled"
    );
    let claude = harness(&d, "claude");
    assert_eq!(claude["jobs"]["recall"]["count"], 1, "{claude}");
    assert!(claude["jobs"]["recall"]["last_at"].as_i64().unwrap() > 0);
    assert_eq!(claude["jobs"]["compact"]["count"], 1, "{claude}");
    assert_eq!(claude["jobs"]["capture"]["last_at"], Value::Null);
    // Hermes is wired but nothing ran under its name.
    assert_eq!(
        harness(&d, "hermes")["jobs"]["recall"]["last_at"],
        Value::Null
    );

    // The human table: a row per harness, an age where a job ran, `never`
    // where it is wired and has not, `-` where the recipe has no such job.
    let text = b.ok(None, &["doctor"], "");
    let table: Vec<&str> = text
        .lines()
        .skip_while(|l| !l.starts_with("harnesses ("))
        .collect();
    assert!(table[1].trim_start().starts_with("harness"), "{text}");
    let row = |name: &str| {
        table
            .iter()
            .find(|l| l.trim_start().starts_with(name))
            .unwrap_or_else(|| panic!("no {name} row in {text}"))
            .to_string()
    };
    assert!(row("pi").contains("s ago x1"), "{}", row("pi"));
    assert!(row("claude").contains("s ago x1"), "{}", row("claude"));
    assert!(row("hermes").contains("never"), "{}", row("hermes"));
    assert!(row("hermes").contains('-'), "{}", row("hermes"));
}

#[test]
fn a_switched_off_capture_reads_off_in_the_table() {
    let b = Box::new("off");
    b.install(&["pi"]);
    std::fs::create_dir_all(b.root.join("cfg/anamn")).unwrap();
    std::fs::write(
        b.root.join("cfg/anamn/config.toml"),
        "[hooks]\ncapture = false\n",
    )
    .unwrap();
    let d = b.doctor(&[]);
    assert_eq!(harness(&d, "pi")["jobs"]["capture"]["enabled"], false);
    assert_eq!(harness(&d, "pi")["jobs"]["recall"]["enabled"], true);
    let text = b.ok(None, &["doctor"], "");
    assert!(
        text.lines()
            .any(|l| l.trim_start().starts_with("pi") && l.contains("off")),
        "{text}"
    );
}

#[test]
fn no_llm_configured_sends_nothing_and_says_so() {
    let b = Box::new("llm-none");
    b.ok(None, &["init", "--json"], "");
    let d = b.doctor(&[]);
    assert_eq!(d["llm"], json!({"configured": false}));
    assert!(b.ok(None, &["doctor"], "").contains("llm: not configured"));
}

/// A listener that is bound and never accepts: the connection completes in
/// the kernel's backlog and no byte is ever answered. Dropping the listener
/// would turn this into a refused connection, a different state.
#[test]
fn an_llm_that_never_answers_is_unreachable_within_the_probe_timeout() {
    let b = Box::new("llm-hang");
    b.ok(None, &["init", "--json"], "");
    let stub = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://127.0.0.1:{}/v1", stub.local_addr().unwrap().port());
    let started = std::time::Instant::now();
    let d = b.doctor(&[
        ("ANAMN_EXTRACT_PROVIDER", "ollama"),
        ("ANAMN_EXTRACT_MODEL", "stub"),
        ("ANAMN_EXTRACT_BASE_URL", &url),
    ]);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "doctor must not hang"
    );
    assert_eq!(d["llm"]["configured"], true, "{}", d["llm"]);
    assert_eq!(d["llm"]["transport"], "loopback");
    assert_eq!(d["llm"]["reachable"], false, "{}", d["llm"]);
    assert!(
        d["llm"]["probe"].as_str().unwrap().contains("no answer"),
        "{}",
        d["llm"]
    );
    let (code, out, _) = b.run(
        None,
        &[
            ("ANAMN_EXTRACT_PROVIDER", "ollama"),
            ("ANAMN_EXTRACT_MODEL", "stub"),
            ("ANAMN_EXTRACT_BASE_URL", &url),
        ],
        &["doctor"],
        "",
    );
    assert_eq!(code, 0);
    assert!(out.contains("UNREACHABLE"), "{out}");
    drop(stub);
}

#[test]
fn a_closed_port_is_unreachable_at_once() {
    let b = Box::new("llm-closed");
    b.ok(None, &["init", "--json"], "");
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind");
        l.local_addr().unwrap().port()
    };
    let url = format!("http://127.0.0.1:{port}/v1");
    let d = b.doctor(&[
        ("ANAMN_EXTRACT_PROVIDER", "ollama"),
        ("ANAMN_EXTRACT_MODEL", "stub"),
        ("ANAMN_EXTRACT_BASE_URL", &url),
    ]);
    assert_eq!(d["llm"]["reachable"], false, "{}", d["llm"]);
}

#[test]
fn a_loopback_llm_that_answers_is_reachable() {
    let b = Box::new("llm-up");
    b.ok(None, &["init", "--json"], "");
    let stub = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://127.0.0.1:{}/v1", stub.local_addr().unwrap().port());
    let server = std::thread::spawn(move || {
        // Bounded: a doctor that never connects fails the test, not hangs it.
        stub.set_nonblocking(true).expect("nonblocking");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let mut conn = loop {
            match stub.accept() {
                Ok((conn, _)) => break conn,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => panic!("doctor never connected: {e}"),
            }
        };
        conn.set_nonblocking(false).expect("blocking");
        conn.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("timeout");
        let mut buf = [0u8; 2048];
        let n = conn.read(&mut buf).expect("read");
        let request = String::from_utf8_lossy(&buf[..n]).to_string();
        let body = r#"{"data":[]}"#;
        write!(
            conn,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .expect("write");
        request
    });
    let d = b.doctor(&[
        ("ANAMN_EXTRACT_PROVIDER", "ollama"),
        ("ANAMN_EXTRACT_MODEL", "stub"),
        ("ANAMN_EXTRACT_BASE_URL", &url),
    ]);
    assert_eq!(d["llm"]["reachable"], true, "{}", d["llm"]);
    let request = server.join().expect("stub");
    // Only a model listing is asked for: no memory text, no completion.
    assert!(request.starts_with("GET /v1/models "), "{request}");
}

#[test]
fn a_base_the_guard_refuses_is_not_contacted() {
    let b = Box::new("llm-refused");
    b.ok(None, &["init", "--json"], "");
    let d = b.doctor(&[
        ("ANAMN_EXTRACT_PROVIDER", "ollama"),
        ("ANAMN_EXTRACT_MODEL", "stub"),
        ("ANAMN_EXTRACT_BASE_URL", "http://203.0.113.9/v1"),
    ]);
    assert_eq!(d["llm"]["transport"], "refused");
    assert_eq!(d["llm"]["reachable"], false);
    assert!(
        d["llm"]["probe"].as_str().unwrap().contains("guard"),
        "{}",
        d["llm"]
    );
}

#[test]
fn the_probe_can_be_switched_off_and_then_sends_nothing() {
    let b = Box::new("llm-off");
    b.ok(None, &["init", "--json"], "");
    let stub = TcpListener::bind("127.0.0.1:0").expect("bind");
    stub.set_nonblocking(true).expect("nonblocking");
    let url = format!("http://127.0.0.1:{}/v1", stub.local_addr().unwrap().port());
    let d = b.doctor(&[
        ("ANAMN_EXTRACT_PROVIDER", "ollama"),
        ("ANAMN_EXTRACT_MODEL", "stub"),
        ("ANAMN_EXTRACT_BASE_URL", &url),
        ("ANAMN_DOCTOR_PROBE", "off"),
    ]);
    assert_eq!(d["llm"]["configured"], true, "{}", d["llm"]);
    assert!(d["llm"].get("reachable").is_none(), "{}", d["llm"]);
    assert!(
        stub.accept().is_err(),
        "no connection reached the stub: the probe was skipped"
    );
}

#[test]
fn a_remote_base_is_not_probed_unless_asked() {
    let b = Box::new("llm-remote");
    b.ok(None, &["init", "--json"], "");
    // `.invalid` never resolves: if doctor tried, it would say so.
    let env = [
        ("ANAMN_EXTRACT_PROVIDER", "openai-compatible"),
        ("ANAMN_EXTRACT_MODEL", "stub"),
        ("ANAMN_EXTRACT_BASE_URL", "https://llm.example.invalid/v1"),
        ("ANAMN_LLM_API_KEY", "x"),
    ];
    let d = b.doctor(&env);
    assert_eq!(d["llm"]["transport"], "public-tls", "{}", d["llm"]);
    assert_eq!(d["llm"]["probe"], "skipped-remote", "{}", d["llm"]);
    assert!(d["llm"].get("reachable").is_none(), "{}", d["llm"]);
    let (code, out, _) = b.run(None, &env, &["doctor"], "");
    assert_eq!(code, 0);
    assert!(
        out.contains("not probed (remote; run doctor --probe)"),
        "{out}"
    );

    // `--probe` asks; the name does not resolve, so it is unreachable.
    let (code, out, err) = b.run(None, &env, &["doctor", "--json", "--probe"], "");
    assert_eq!(code, 0, "{err}");
    let d: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(d["data"]["llm"]["reachable"], false, "{out}");

    // The env opt-out beats the flag.
    let mut off = env.to_vec();
    off.push(("ANAMN_DOCTOR_PROBE", "off"));
    let (_, out, _) = b.run(None, &off, &["doctor", "--json", "--probe"], "");
    let d: Value = serde_json::from_str(&out).unwrap();
    assert!(d["data"]["llm"].get("reachable").is_none(), "{out}");
}

#[test]
fn only_a_compaction_session_start_is_the_compact_job() {
    let b = Box::new("compact-source");
    b.install(&["claude"]);
    let start = |source: Option<&str>| {
        let mut p = json!({"session_id": "s", "hook_event_name": "SessionStart",
            "cwd": "/work/node-packages"});
        if let Some(s) = source {
            p["source"] = json!(s);
        }
        b.ok(
            Some("claude"),
            &["hook", "recall", "--payload"],
            &p.to_string(),
        );
    };
    start(Some("startup"));
    start(Some("resume"));
    let d = b.doctor(&[]);
    assert_eq!(harness(&d, "claude")["jobs"]["compact"]["count"], 0);
    assert_eq!(harness(&d, "claude")["jobs"]["recall"]["count"], 1);
    // An older payload with no `source` is taken for a compaction.
    start(None);
    // (Rate-limited to one note a minute per job: compact is a new job.)
    let d = b.doctor(&[]);
    assert_eq!(harness(&d, "claude")["jobs"]["compact"]["count"], 1);
    start(Some("compact"));
    let d = b.doctor(&[]);
    // A second note inside the gap is not counted, but the job is fired.
    assert!(harness(&d, "claude")["jobs"]["compact"]["last_at"].is_i64());
}
