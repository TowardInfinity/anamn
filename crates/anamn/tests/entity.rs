//! #64: explicit entity aliases and `context --entity`.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-ent-{}-{}.db", std::process::id(), n))
}

fn run(db: &std::path::Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-ent-key")
        .env_remove("ANAMN_KEY")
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

fn remember(db: &std::path::Path, args: &[&str]) -> String {
    let (code, out) = run(db, args);
    assert_eq!(code, 0, "{out}");
    data(&out)["id"].as_str().unwrap().to_string()
}

#[test]
fn entity_requires_both_name_and_id() {
    // #154: a one-sided call is a usage error, not a silent list or alias.
    let db = tmp_db();
    let (code, out) = run(&db, &["entity", "--json", "alice"]);
    assert_eq!(code, 2, "name without id must be a usage error: {out}");
    let (code, out) = run(&db, &["entity", "--json", "some-id"]);
    assert_eq!(code, 2, "id without name must be a usage error: {out}");
    cleanup(&db);
}
fn item_ids(out: &str) -> Vec<String> {
    data(out)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect()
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
fn context_entity_packs_tagged_memories_and_abstains_elsewhere() {
    let db = tmp_db();
    let a = remember(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "alice ships the wisteria release",
            "--tag",
            "entity:alice",
        ],
    );
    let b = remember(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "alice reviews the zephyr pull request",
            "--tag",
            "entity:alice",
        ],
    );
    let c = remember(
        &db,
        &["remember", "--json", "--text", "unrelated cobalt note"],
    );

    let (code, out) = run(
        &db,
        &["context", "--json", "--budget", "4000", "--entity", "alice"],
    );
    assert_eq!(code, 0, "{out}");
    let ids = item_ids(&out);
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert!(ids.contains(&a) && ids.contains(&b));
    assert!(!ids.contains(&c), "unaliased memory must not pack: {ids:?}");

    // Unknown entity abstains.
    let (code, out) = run(
        &db,
        &[
            "context", "--json", "--budget", "4000", "--entity", "nobody",
        ],
    );
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("abstain"), "{out}");
    cleanup(&db);
}

#[test]
fn entity_lists_and_explicit_alias_roundtrips() {
    let db = tmp_db();
    let a = remember(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "alice tagged note",
            "--tag",
            "entity:alice",
        ],
    );
    let c = remember(
        &db,
        &["remember", "--json", "--text", "bob unrelated cobalt"],
    );

    // Listing derives `alice` from the tag.
    let (code, out) = run(&db, &["entity", "--json"]);
    assert_eq!(code, 0, "{out}");
    let ents = data(&out)["entities"].as_array().unwrap().clone();
    assert!(
        ents.iter().any(|e| e["name"] == "alice" && e["count"] == 1),
        "{ents:?}"
    );

    // The same memory explicitly aliased to the name it is already tagged
    // with stays one member, not two.
    let (code, out) = run(&db, &["entity", "--json", "alice", &a]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out)["aliased"], true);
    let (code, out) = run(&db, &["entity", "--json"]);
    assert_eq!(code, 0, "{out}");
    let ents = data(&out)["entities"].as_array().unwrap().clone();
    assert!(
        ents.iter().any(|e| e["name"] == "alice" && e["count"] == 1),
        "tagged + aliased must count once: {ents:?}"
    );

    // Explicit alias maps the unrelated memory to a new entity.
    let (code, out) = run(&db, &["entity", "--json", "team-bob", &c]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out)["aliased"], true);
    let (code, out) = run(
        &db,
        &[
            "context", "--json", "--budget", "4000", "--entity", "team-bob",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(item_ids(&out), vec![c.clone()]);

    // Unknown id is refused (never silently aliased).
    let (code, out) = run(&db, &["entity", "--json", "ghost", "no-such-id"]);
    assert_ne!(code, 0, "{out}");

    // Drop removes it; the entity then abstains.
    let (code, out) = run(&db, &["entity", "--json", "team-bob", &c, "--drop"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out)["removed"], true);
    let (code, out) = run(
        &db,
        &[
            "context", "--json", "--budget", "4000", "--entity", "team-bob",
        ],
    );
    assert_ne!(code, 0, "must abstain after drop: {out}");
    cleanup(&db);
}

#[test]
fn maintain_does_not_create_aliases() {
    let db = tmp_db();
    let _ = remember(&db, &["remember", "--json", "--text", "one wisteria fact"]);
    let _ = remember(&db, &["remember", "--json", "--text", "two wisteria fact"]);
    let (code, out) = run(&db, &["maintain", "--json"]);
    assert_eq!(code, 0, "{out}");
    let (code, out) = run(&db, &["entity", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        data(&out)["entities"].as_array().unwrap().len(),
        0,
        "maintain must not create aliases"
    );
    cleanup(&db);
}
/// P4d (#160): --entity packs a curated set, so the ranking flags are
/// refused rather than silently ignored.
#[test]
fn entity_context_refuses_ranking_flags() {
    let db = tmp_db();
    remember(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "entity flag probe",
            "--tag",
            "entity:acme",
        ],
    );

    for (flag, value) in [
        ("--as-of", "1000"),
        ("--prefer-harness", "claude"),
        ("--semantic", "http://127.0.0.1:9"),
    ] {
        let (code, out) = run(
            &db,
            &[
                "context",
                "--json",
                "--entity",
                "acme",
                flag,
                value,
                "ignored question",
            ],
        );
        assert_eq!(code, 1, "{flag}: {out}");
        let env: serde_json::Value = serde_json::from_str(&out).expect("envelope");
        assert_eq!(env["error"]["code"], "invalid", "{flag}: {out}");
        assert!(
            env["error"]["message"].as_str().unwrap().contains(flag),
            "{flag} must be named in the message: {out}"
        );
    }

    // Plain --entity is unchanged.
    let (code, out) = run(&db, &["context", "--json", "--entity", "acme"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out)["items"].as_array().unwrap().len(), 1, "{out}");

    let _ = std::fs::remove_file(&db);
}
