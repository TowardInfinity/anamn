//! #61: explicit reflect, off the hot path.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-refl-{}-{}-{tag}", std::process::id(), n))
}

/// Read the full request (headers + Content-Length body) before answering,
/// so a reply cannot RST while the client is still writing its body.
fn read_request(s: &mut std::net::TcpStream) {
    let mut req = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = s.read(&mut buf) {
        if n == 0 {
            break;
        }
        req.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&req);
        let done = match text.find("\r\n\r\n") {
            Some(h) => {
                let len: usize = text
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("Content-Length:")
                            .or_else(|| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                    })
                    .unwrap_or(0);
                req.len() >= h + 4 + len
            }
            None => false,
        };
        if done || req.len() > 1_048_576 {
            break;
        }
    }
}

fn serve_json(body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            read_request(&mut s);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    format!("http://{addr}")
}

/// Run with an isolated HOME (no config.toml) and no extract env, so
/// "no provider" is deterministic.
fn run(home: &std::path::Path, db: &std::path::Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-refl-key")
        .env_remove("ANAMN_KEY")
        .env("ANAMN_LLM_API_KEY", "stub-key")
        .env("HOME", home)
        .env_remove("ANAMN_EXTRACT_PROVIDER")
        .env_remove("ANAMN_EXTRACT_MODEL")
        .env_remove("ANAMN_EXTRACT_BASE_URL")
        .env_remove("ANAMN_EXTRACT_API_KEY_ENV")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
        .output()
        .expect("run anamn");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

fn data(stdout: &str) -> serde_json::Value {
    let env: serde_json::Value = serde_json::from_str(stdout).expect("envelope");
    assert_eq!(env["ok"], true, "{stdout}");
    env["data"].clone()
}

fn remember(home: &std::path::Path, db: &std::path::Path, body: &str) -> String {
    let (code, out) = run(home, db, &["remember", "--json", "--text", body]);
    assert_eq!(code, 0, "{out}");
    data(&out)["id"].as_str().unwrap().to_string()
}

fn cleanup(home: &std::path::Path, db: &std::path::Path) {
    let _ = std::fs::remove_file(db);
    for suffix in ["-wal", "-shm"] {
        let mut os = db.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn reflect_without_provider_prints_pack_and_writes_nothing() {
    let home = tmp("home");
    std::fs::create_dir_all(&home).unwrap();
    let db = tmp("db");
    let a = remember(&home, &db, "alpha wisteria fact");

    let (code, out) = run(&home, &db, &["reflect", "--json", "--ids", &a]);
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["wrote"], false, "{d}");
    assert_eq!(d["ids"], serde_json::json!([a]));
    assert!(
        d["pack"].as_str().unwrap().contains("alpha wisteria"),
        "{d}"
    );

    // No new row was written.
    let (_c, out) = run(&home, &db, &["search", "--json", "*"]);
    assert_eq!(data(&out).as_array().unwrap().len(), 1);
    cleanup(&home, &db);
}

#[test]
fn reflect_with_stub_writes_quarantined_observation_linked_to_sources() {
    let home = tmp("home2");
    std::fs::create_dir_all(&home).unwrap();
    let db = tmp("db2");
    let a = remember(&home, &db, "alpha wisteria decision");
    let b = remember(&home, &db, "beta wisteria decision");

    let url =
        serve_json(r#"{"choices":[{"message":{"content":"Prefer wisteria for the release"}}]}"#);
    let ids = format!("{a},{b}");
    let (code, out) = run(
        &home,
        &db,
        &[
            "reflect",
            "--json",
            "--ids",
            &ids,
            "--provider",
            "openai-compatible",
            "--model",
            "stub-fast",
            "--base-url",
            &url,
        ],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["wrote"], true, "{d}");
    let obs = d["id"].as_str().unwrap().to_string();

    // One quarantined observation.
    let (_c, out) = run(&home, &db, &["get", "--json", &obs]);
    let mem = data(&out);
    assert!(
        mem["provenance"]
            .as_str()
            .unwrap()
            .starts_with("import:reflect"),
        "quarantined: {mem}"
    );
    assert_eq!(mem["facets"], serde_json::json!(["observation"]));

    // Linked `relates` to both sources.
    let (_c, out) = run(&home, &db, &["get", "--linked", &obs]);
    assert!(out.contains(&format!("linked {a} [relates:out]")), "{out}");
    assert!(out.contains(&format!("linked {b} [relates:out]")), "{out}");
    cleanup(&home, &db);
}

/// #201 item 1: `--consolidate` refines an existing observation instead of
/// minting an isolated one, and the proof count is its supporting sources.
#[test]
fn reflect_consolidate_refines_an_existing_observation() {
    let home = tmp("home-cons");
    std::fs::create_dir_all(&home).unwrap();
    let db = tmp("db-cons");
    let a = remember(&home, &db, "alpha wisteria decision");
    let b = remember(&home, &db, "beta wisteria decision");
    let c = remember(&home, &db, "gamma wisteria decision");

    let canned = r#"{"choices":[{"message":{"content":"Prefer wisteria for the release"}}]}"#;
    let ids_ab = format!("{a},{b}");
    let url = serve_json(canned);
    let (code, out) = run(
        &home,
        &db,
        &[
            "reflect",
            "--json",
            "--consolidate",
            "--ids",
            &ids_ab,
            "--provider",
            "openai-compatible",
            "--model",
            "stub-fast",
            "--base-url",
            &url,
        ],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["wrote"], true, "{d}");
    assert_eq!(d["proof"], 2, "{d}");
    let obs = d["id"].as_str().unwrap().to_string();

    // A later verdict that reads the same refines that belief: no new row,
    // the new source joins its evidence, and the body is untouched.
    let url = serve_json(canned);
    let (code, out) = run(
        &home,
        &db,
        &[
            "reflect",
            "--json",
            "--consolidate",
            "--ids",
            &c,
            "--provider",
            "openai-compatible",
            "--model",
            "stub-fast",
            "--base-url",
            &url,
        ],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["wrote"], false, "{d}");
    assert_eq!(d["consolidated"], true, "{d}");
    assert_eq!(d["id"], serde_json::json!(obs), "{d}");
    assert_eq!(d["proof"], 3, "{d}");

    let (_c, out) = run(&home, &db, &["get", "--json", &obs]);
    assert_eq!(data(&out)["body"], "Prefer wisteria for the release");
    let (_c, out) = run(&home, &db, &["get", "--linked", &obs]);
    assert!(out.contains(&format!("linked {c} [relates:out]")), "{out}");

    // The belief can be in the source pack (a question reflect packs live
    // observations too). That must not become a self-link failure.
    let self_ids = format!("{obs},{a}");
    let url = serve_json(canned);
    let (code, out) = run(
        &home,
        &db,
        &[
            "reflect",
            "--json",
            "--consolidate",
            "--ids",
            &self_ids,
            "--provider",
            "openai-compatible",
            "--model",
            "stub-fast",
            "--base-url",
            &url,
        ],
    );
    assert_eq!(code, 0, "self-link must be skipped: {out}");
    let d = data(&out);
    assert_eq!(d["consolidated"], true, "{d}");
    assert_eq!(d["id"], serde_json::json!(obs), "{d}");
    // obs -> a already existed, and obs -> obs is skipped, so proof stays 3.
    assert_eq!(d["proof"], 3, "{d}");

    // Without the flag the same verdict mints a second observation.
    let url = serve_json(canned);
    let (code, out) = run(
        &home,
        &db,
        &[
            "reflect",
            "--json",
            "--ids",
            &a,
            "--provider",
            "openai-compatible",
            "--model",
            "stub-fast",
            "--base-url",
            &url,
        ],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["wrote"], true, "{d}");
    assert_ne!(d["id"], serde_json::json!(obs), "{d}");

    cleanup(&home, &db);
}

/// P2d (#122): the evidence block is opt-in, and when present it names the
/// sources the verdict was built from (ids, versions, sizes, a quote).
#[test]
fn reflect_evidence_is_opt_in_and_names_sources() {
    let home = tmp("home-ev");
    std::fs::create_dir_all(&home).unwrap();
    let db = tmp("db-ev");
    let a = remember(&home, &db, "evidence alpha wisteria");
    let b = remember(&home, &db, "evidence beta wisteria");

    // Default: no evidence key, so today's output is unchanged.
    let (code, out) = run(&home, &db, &["reflect", "--json", "--ids", &a, "--ids", &b]);
    assert_eq!(code, 0, "{out}");
    assert!(
        data(&out).get("evidence").is_none(),
        "default output must not grow an evidence block"
    );

    // Opt-in: ids, versions, sizes and a quote per source.
    let (code, out) = run(
        &home,
        &db,
        &["reflect", "--json", "--evidence", "--ids", &a, "--ids", &b],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    let ev = d.get("evidence").expect("evidence block");
    assert_eq!(ev["count"], 2, "{ev}");
    let ids: Vec<&str> = ev["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert!(
        ids.contains(&a.as_str()) && ids.contains(&b.as_str()),
        "{ev}"
    );
    for s in ev["sources"].as_array().unwrap() {
        assert_eq!(s["version"], 1, "{ev}");
        assert!(s["chars"].as_u64().unwrap() > 0, "{ev}");
        assert!(s["quote"].as_str().unwrap().contains("evidence"), "{ev}");
    }
    // The verdict still round-trips its source ids.
    assert_eq!(d["ids"], serde_json::json!([a, b]));
    cleanup(&home, &db);
}
