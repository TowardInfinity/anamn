//! #60: optional semantic recall arm for `context`.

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

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-sem-{}-{}.db", std::process::id(), n))
}

/// Read the full request (headers + Content-Length body) before answering,
/// so a reply cannot RST while the client is still writing.
fn read_request(s: &mut std::net::TcpStream) -> String {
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
    String::from_utf8_lossy(&req).into_owned()
}

/// Embeddings stub: texts about the topic map to `[1,0]`, others `[0,1]`.
fn serve_embed() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let req = read_request(&mut s);
            let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
            let v: serde_json::Value =
                serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
            let inputs = v["input"].as_array().cloned().unwrap_or_default();
            let data: Vec<serde_json::Value> = inputs
                .iter()
                .map(|t| {
                    let text = t.as_str().unwrap_or("");
                    let emb = if text.contains("redact") || text.contains("secrets") {
                        serde_json::json!([1.0, 0.0])
                    } else {
                        serde_json::json!([0.0, 1.0])
                    };
                    serde_json::json!({ "embedding": emb })
                })
                .collect();
            let resp_body = serde_json::json!({ "data": data }).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    format!("http://{addr}")
}

fn run(db: &std::path::Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-sem-key")
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_SEMANTIC_API_KEY")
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

fn remember(db: &std::path::Path, body: &str) -> String {
    let (code, out) = run(db, &["remember", "--json", "--text", body]);
    assert_eq!(code, 0, "{out}");
    data(&out)["id"].as_str().unwrap().to_string()
}

fn cleanup(db: &std::path::Path) {
    let _ = std::fs::remove_file(db);
    for suffix in ["-wal", "-shm"] {
        let mut os = db.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

#[test]
fn semantic_arm_finds_a_paraphrase_bm25_misses() {
    let db = tmp_db();
    let target = remember(&db, "redact tokens before storing them");
    let _other = remember(&db, "buy oats and milk on the way home");

    // Without the flag, BM25 finds nothing for the paraphrase → abstain.
    let (code, out) = run(
        &db,
        &[
            "context", "--json", "--budget", "4000", "keep", "secrets", "out", "logs",
        ],
    );
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("abstain"), "{out}");

    // With the stub embedder, the semantic arm surfaces the target first.
    let url = serve_embed();
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--budget",
            "4000",
            "--semantic",
            &url,
            "keep",
            "secrets",
            "out",
            "logs",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["semantic"], "ran", "{d}");
    assert_eq!(
        d["items"].as_array().unwrap()[0]["id"].as_str().unwrap(),
        target,
        "semantic arm re-ranks to the paraphrase match: {d}"
    );
    cleanup(&db);
}

#[test]
fn semantic_arm_falls_back_when_endpoint_is_down() {
    let db = tmp_db();
    let _ = remember(&db, "redact tokens before storing them");
    // Nothing listens on port 1 → the arm fails and BM25 still answers.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--budget",
            "4000",
            "--semantic",
            "http://127.0.0.1:1",
            "redact",
            "tokens",
        ],
    );
    assert_eq!(code, 0, "must not fail the recall: {out}");
    let d = data(&out);
    assert_eq!(d["semantic"], "fallback", "{d}");
    assert!(
        !d["items"].as_array().unwrap().is_empty(),
        "BM25 pack returned: {d}"
    );
    cleanup(&db);
}

#[test]
fn plain_context_has_no_semantic_key() {
    let db = tmp_db();
    let _ = remember(&db, "redact tokens before storing them");
    let (code, out) = run(
        &db,
        &["context", "--json", "--budget", "4000", "redact", "tokens"],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert!(
        d.get("semantic").is_none(),
        "no semantic key by default: {d}"
    );
    cleanup(&db);
}

#[test]
fn semantic_arm_honours_as_of_and_does_not_hide_quarantined_rows() {
    let db = tmp_db();
    let _ = remember(&db, "redact tokens before storing them");
    let url = serve_embed();

    // `--as-of` must reach the semantic arm: at t=1 the bank was empty, so
    // the pack abstains instead of ranking today's live set.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--budget",
            "4000",
            "--semantic",
            &url,
            "--as-of",
            "1",
            "keep",
            "secrets",
            "out",
            "logs",
        ],
    );
    assert_ne!(code, 0, "as-of before any write must abstain: {out}");
    assert!(out.contains("abstain"), "{out}");

    // An imported (quarantined) row is down-ranked, never hidden: the stub
    // matches it, so the semantic arm still returns it.
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let vault = std::env::temp_dir().join(format!("anamn-sem-vault-{}-{}", std::process::id(), n));
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("note.md"), "secrets must never reach the log\n").unwrap();
    let vault_s = vault.to_string_lossy().to_string();
    let (code, out) = run(&db, &["import-md", "--json", &vault_s]);
    assert_eq!(code, 0, "{out}");

    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--budget",
            "4000",
            "--semantic",
            &url,
            "keep",
            "secrets",
            "out",
            "logs",
        ],
    );
    assert_eq!(code, 0, "quarantined rows stay visible: {out}");
    let d = data(&out);
    assert_eq!(d["semantic"], "ran", "{d}");
    assert!(
        d["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["provenance"]
                .as_str()
                .is_some_and(|p| p.starts_with("import:"))),
        "imported row down-ranked, not hidden: {d}"
    );

    cleanup(&db);
    let _ = std::fs::remove_dir_all(&vault);
}
