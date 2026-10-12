//! WP3 portability tests: encrypted export, plaintext gate, import.
//!
//! These fail if portability is fake: a round-trip into a fresh database
//! must restore searchable memories, the age file must hold no plaintext
//! and resist the wrong passphrase, and re-importing must record conflicts
//! instead of overwriting.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a cargo test`

use anamn_core::portable::{
    EXPORT_PASSPHRASE_ENV, ImportScans, decrypt_export, export_encrypted,
    export_passphrase_candidates, export_plaintext, import_bytes, import_bytes_with, import_json,
    import_json_scrubbed,
};
use anamn_core::scrub::{NoiseMode, ScrubMode};
use anamn_core::store::{Error, Memory, NewMemory, Store, WriteResult};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);
const PASS: &str = "wp3-test-passphrase";

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-wp3-{}-{}-{}.db", std::process::id(), n, tag))
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

fn remember(store: &mut Store, body: &str) -> Memory {
    match store
        .remember(NewMemory {
            body: body.to_string(),
            facets: vec!["project".to_string()],
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(mem) => mem,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

/// Compatibility (P-dep2c, #211): an export written by age 0.11 must
/// stay readable after the 0.12 bump. The fixture was produced by the
/// 0.6.0-era code (age 0.11.5) with the passphrase below and one live
/// memory ("age 0.11 era export fixture").
#[test]
fn age_0_11_export_stays_readable_after_the_major_bump() {
    let bytes = include_bytes!("fixtures/export-age-0.11.age");
    let json = decrypt_export(bytes, "compat-age-key").expect("pre-bump export must decrypt");
    assert!(
        json.contains("age 0.11 era export fixture"),
        "the fixture payload survives: {json}"
    );
    assert!(
        decrypt_export(bytes, "not-the-passphrase").is_err(),
        "the wrong passphrase must still fail on the old file"
    );
}

#[test]
fn roundtrip_into_fresh_db_restores_search() {
    let src = tmp_path("src");
    let dst = tmp_path("dst");
    let mut store = Store::open(&src, "wp3-key-1").expect("open");
    remember(&mut store, "exportable marmalade forklift tango");
    remember(&mut store, "exportable second compass rose amber");
    let bytes = export_encrypted(&store, PASS).expect("export");
    drop(store);

    let mut fresh = Store::open(&dst, "wp3-key-2").expect("open fresh");
    let report = import_bytes(&mut fresh, &bytes, PASS).expect("import");
    assert_eq!(report.imported, 2);
    assert_eq!(report.conflicts, 0);
    let hits = fresh.search("marmalade").expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].body, "exportable marmalade forklift tango");
    let hits = fresh.search("compass").expect("search");
    assert_eq!(hits.len(), 1);
    drop(fresh);
    cleanup(&src);
    cleanup(&dst);
}

#[test]
fn stolen_export_holds_no_plaintext_and_wrong_key_fails() {
    let path = tmp_path("stolen");
    let mut store = Store::open(&path, "wp3-key-3").expect("open");
    remember(&mut store, "clandestine wombat harbor 6e2b9d");
    let bytes = export_encrypted(&store, PASS).expect("export");
    drop(store);

    let needle = b"clandestine wombat harbor";
    assert!(
        !bytes.windows(needle.len()).any(|w| w == needle),
        "plaintext phrase leaked in age export"
    );
    assert!(
        bytes.starts_with(b"age-encryption.org"),
        "export must be an age file"
    );
    assert!(
        matches!(
            decrypt_export(&bytes, "wrong-passphrase"),
            Err(Error::Crypto(_))
        ),
        "wrong passphrase must fail"
    );
    // Right passphrase restores the JSON with the body inside.
    let json = decrypt_export(&bytes, PASS).expect("decrypt");
    assert!(json.contains("clandestine wombat harbor"));
    cleanup(&path);
}

#[test]
fn reimport_records_conflicts_not_overwrites() {
    let path = tmp_path("reimport");
    let mut store = Store::open(&path, "wp3-key-4").expect("open");
    remember(&mut store, "original version indigo foxtrot");
    let bytes = export_encrypted(&store, PASS).expect("export");

    let report = import_bytes(&mut store, &bytes, PASS).expect("reimport");
    assert_eq!(report.imported, 0);
    assert_eq!(report.conflicts, 1);

    // Original untouched: still version 1 with the original body.
    let live = store.list_live().expect("list");
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].body, "original version indigo foxtrot");
    assert_eq!(live[0].version, 1);
    drop(store);
    cleanup(&path);
}

#[test]
fn export_skips_replaced_versions() {
    let path = tmp_path("replaced");
    let mut store = Store::open(&path, "wp3-key-5").expect("open");
    let mem = remember(&mut store, "first draft apricot beacon");
    store
        .supersede(&mem.id, "second draft apricot beacon", None, None)
        .expect("supersede");
    let json = export_plaintext(&store).expect("plaintext export");
    assert!(
        !json.contains("first draft apricot beacon"),
        "replaced version must not export"
    );
    assert!(json.contains("second draft apricot beacon"));
    // ... and the envelope parses with one memory.
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse");
    assert_eq!(parsed["schema"], 1);
    assert_eq!(parsed["memories"].as_array().unwrap().len(), 1);
    drop(store);
    cleanup(&path);
}

#[test]
fn empty_passphrase_is_refused() {
    let path = tmp_path("nopass");
    let store = Store::open(&path, "wp3-key-6").expect("open");
    assert!(matches!(export_encrypted(&store, ""), Err(Error::EmptyKey)));
    drop(store);
    cleanup(&path);
}
/// P5d (#203): an import takes a candidate list, so a backup written
/// before the export passphrase was separated still opens afterwards.
#[test]
fn import_tries_each_candidate_and_reports_the_last_failure() {
    let path = tmp_path("candidates");
    let mut store = Store::open(&path, PASS).expect("open");
    remember(&mut store, "candidate probe memory");
    let bytes = export_encrypted(&store, PASS).expect("export");

    let fresh_path = tmp_path("candidates-fresh");
    let mut fresh = Store::open(&fresh_path, PASS).expect("open");
    let report = import_bytes_with(
        &mut fresh,
        &bytes,
        &["definitely-wrong".to_string(), PASS.to_string()],
    )
    .expect("the second candidate must open it");
    assert_eq!(report.imported, 1);

    let none_path = tmp_path("candidates-none");
    let mut none = Store::open(&none_path, PASS).expect("open");
    let err = import_bytes_with(&mut none, &bytes, &["definitely-wrong".to_string()])
        .expect_err("no candidate matches");
    assert!(matches!(err, Error::Crypto(_)), "{err:?}");

    // A single-passphrase call still behaves exactly as before.
    let one_path = tmp_path("candidates-one");
    let mut one = Store::open(&one_path, PASS).expect("open");
    assert_eq!(
        import_bytes(&mut one, &bytes, PASS)
            .expect("single passphrase")
            .imported,
        1
    );

    drop(store);
    drop(fresh);
    drop(none);
    drop(one);
    for p in [&path, &fresh_path, &none_path, &one_path] {
        cleanup(p);
    }
}

/// The dedicated export passphrase is preferred and the DB key stays a
/// fallback candidate; the list is deduplicated, so the common
/// single-secret case is one attempt (P5d, #203).
#[test]
fn export_passphrase_prefers_the_dedicated_variable() {
    use anamn_core::store::{KEY_ENV, TEST_KEY_ENV, key_from_env};

    let saved_export = std::env::var(EXPORT_PASSPHRASE_ENV).ok();
    let saved_new = std::env::var(KEY_ENV).ok();
    let saved_old = std::env::var(TEST_KEY_ENV).ok();
    let restore = |name: &str, saved: Option<String>| unsafe {
        match saved {
            Some(v) => std::env::set_var(name, v),
            None => std::env::remove_var(name),
        }
    };

    unsafe {
        std::env::remove_var(EXPORT_PASSPHRASE_ENV);
        std::env::remove_var(KEY_ENV);
        std::env::remove_var(TEST_KEY_ENV);
    }
    assert!(
        export_passphrase_candidates().is_empty(),
        "nothing configured"
    );

    unsafe { std::env::set_var(TEST_KEY_ENV, "db-key") };
    assert_eq!(export_passphrase_candidates(), vec!["db-key".to_string()]);
    assert_eq!(key_from_env().as_deref(), Some("db-key"));

    unsafe { std::env::set_var(EXPORT_PASSPHRASE_ENV, "export-pass") };
    assert_eq!(
        export_passphrase_candidates(),
        vec!["export-pass".to_string(), "db-key".to_string()],
        "the dedicated passphrase comes first, the DB key stays a fallback"
    );

    // Same secret in both roles: one candidate, not two.
    unsafe {
        std::env::set_var(KEY_ENV, "export-pass");
        std::env::remove_var(TEST_KEY_ENV);
    }
    assert_eq!(
        export_passphrase_candidates(),
        vec!["export-pass".to_string()]
    );

    restore(EXPORT_PASSPHRASE_ENV, saved_export);
    restore(KEY_ENV, saved_new);
    restore(TEST_KEY_ENV, saved_old);
}
/// #85: an export can carry secrets, so import can scrub on request.
#[test]
fn import_can_scrub_redact_and_block() {
    let secret = format!("ghp_{}", "a".repeat(24));
    let json = serde_json::json!([
        {
            "id": "s1",
            "body": format!("token {secret} here"),
            "facets": [],
            "tags": [],
            "provenance": null,
            "valid_from": null,
            "valid_to": null
        },
        {
            "id": "s2",
            "body": "plain larkspur",
            "facets": [],
            "tags": [],
            "provenance": null,
            "valid_from": null,
            "valid_to": null
        }
    ])
    .to_string();

    // Redact: both land, the secret is rewritten and the label recorded.
    let path = tmp_path("scrub-redact");
    let mut store = Store::open(&path, PASS).expect("open");
    let report = import_json_scrubbed(
        &mut store,
        &json,
        ImportScans {
            secrets: Some(ScrubMode::Redact),
            ..Default::default()
        },
    )
    .expect("redact import");
    assert_eq!(report.imported, 2);
    assert_eq!(report.scrubbed, vec!["github".to_string()]);
    let body = store.get("s1").expect("s1").body;
    assert!(body.contains("[redacted:github]"), "{body}");
    assert!(!body.contains(&secret), "{body}");

    // Block: the offending entry is skipped and named; the clean one lands.
    let path_b = tmp_path("scrub-block");
    let mut b = Store::open(&path_b, PASS).expect("open");
    let report = import_json_scrubbed(
        &mut b,
        &json,
        ImportScans {
            secrets: Some(ScrubMode::Block),
            ..Default::default()
        },
    )
    .expect("block import");
    assert_eq!(report.imported, 1);
    assert_eq!(report.blocked, vec!["s1".to_string()]);
    assert!(b.get("s1").is_err(), "blocked entry must not be written");
    assert_eq!(b.get("s2").expect("s2").body, "plain larkspur");

    // No mode: unchanged behavior, a secret lands as-is.
    let path_c = tmp_path("scrub-none");
    let mut c = Store::open(&path_c, PASS).expect("open");
    let report = import_json_scrubbed(&mut c, &json, ImportScans::default()).expect("plain import");
    assert_eq!(report.imported, 2);
    assert!(report.scrubbed.is_empty());
    assert!(report.blocked.is_empty());
    assert!(c.get("s1").expect("s1").body.contains(&secret));

    for p in [&path, &path_b, &path_c] {
        cleanup(p);
    }
}

/// #201 item 3: a body of pure noise is skipped outright, inline noise is
/// rewritten with its own marker, and real text survives.
#[test]
fn import_can_scrub_noise_class() {
    let json = serde_json::json!([
        {
            "id": "n1",
            "body": "HEARTBEAT",
            "facets": [],
            "tags": [],
            "provenance": null,
            "valid_from": null,
            "valid_to": null
        },
        {
            "id": "n2",
            "body": "the build failed\nNO_REPLY",
            "facets": [],
            "tags": [],
            "provenance": null,
            "valid_from": null,
            "valid_to": null
        },
        {
            "id": "n3",
            "body": "a real note",
            "facets": [],
            "tags": [],
            "provenance": null,
            "valid_from": null,
            "valid_to": null
        }
    ])
    .to_string();

    // Redact: the chatter-only entry is dropped, the mixed one is rewritten.
    let path = tmp_path("noise-redact");
    let mut store = Store::open(&path, PASS).expect("open");
    let report = import_json_scrubbed(
        &mut store,
        &json,
        ImportScans {
            noise: Some(NoiseMode::Redact),
            ..Default::default()
        },
    )
    .expect("noise import");
    assert_eq!(report.imported, 2, "the pure-noise entry is not stored");
    assert_eq!(report.skipped_noise, vec!["n1".to_string()]);
    assert_eq!(report.noise, vec!["no-reply".to_string()]);
    assert!(store.get("n1").is_err());
    assert_eq!(
        store.get("n2").expect("n2").body,
        "the build failed\n[noise:no-reply]"
    );
    assert_eq!(store.get("n3").expect("n3").body, "a real note");

    // With no noise mode the chatter lands verbatim: opt-in only.
    let path_b = tmp_path("noise-off");
    let mut b = Store::open(&path_b, PASS).expect("open");
    let report = import_json_scrubbed(&mut b, &json, ImportScans::default()).expect("plain import");
    assert_eq!(report.imported, 3);
    assert!(report.skipped_noise.is_empty());
    assert!(report.noise.is_empty());
    assert_eq!(b.get("n1").expect("n1").body, "HEARTBEAT");

    for p in [&path, &path_b] {
        cleanup(p);
    }
}

/// #201 item 2: a body a previous `context` pack served is refused by an
/// opt-in import, and the recorded id/hash round-trips.
#[test]
fn import_can_skip_bodies_a_pack_served() {
    let json = serde_json::json!([
        {
            "id": "srv",
            "body": "the packed decision",
            "facets": [],
            "tags": [],
            "provenance": null,
            "valid_from": null,
            "valid_to": null
        },
        {
            "id": "new",
            "body": "a fresh note",
            "facets": [],
            "tags": [],
            "provenance": null,
            "valid_from": null,
            "valid_to": null
        }
    ])
    .to_string();

    let path = tmp_path("served-skip");
    let mut store = Store::open(&path, PASS).expect("open");
    let served = [("mem-1".to_string(), "the packed decision".to_string())];
    assert_eq!(store.record_served(&served, 7).expect("record"), 1);
    assert!(
        store
            .served_hashes()
            .expect("hashes")
            .contains(&anamn_core::store::body_hash("the packed decision"))
    );

    let report = import_json_scrubbed(
        &mut store,
        &json,
        ImportScans {
            skip_served: true,
            ..Default::default()
        },
    )
    .expect("import");
    assert_eq!(report.imported, 1);
    assert_eq!(report.skipped_served, vec!["srv".to_string()]);
    assert!(store.get("srv").is_err(), "the served body must not land");
    assert_eq!(store.get("new").expect("new").body, "a fresh note");

    // Re-serving refreshes the row instead of growing the table.
    assert_eq!(store.record_served(&served, 9).expect("re-record"), 1);
    assert_eq!(store.served_hashes().expect("hashes").len(), 1);

    // Off by default: the same import lands both.
    let path_b = tmp_path("served-off");
    let mut b = Store::open(&path_b, PASS).expect("open");
    let report = import_json_scrubbed(&mut b, &json, ImportScans::default()).expect("import");
    assert_eq!(report.imported, 2);
    assert!(report.skipped_served.is_empty());

    for p in [&path, &path_b] {
        cleanup(p);
    }
}
/// Item 8 / #201: the export carries a schema; a newer major is refused
/// and the legacy bare array still imports.
#[test]
fn import_refuses_a_newer_export_schema_and_accepts_the_legacy_array() {
    let path = tmp_path("schema");
    let mut store = Store::open(&path, PASS).expect("open");

    let newer = serde_json::json!({"schema": 2, "memories": []}).to_string();
    let err = import_json(&mut store, &newer).expect_err("newer schema refused");
    assert!(err.to_string().contains("newer"), "{err}");

    let legacy = serde_json::json!([{
        "id": "legacy-1",
        "body": "legacy array row",
        "facets": [],
        "tags": [],
        "provenance": null,
        "valid_from": null,
        "valid_to": null
    }])
    .to_string();
    let report = import_json(&mut store, &legacy).expect("legacy import");
    assert_eq!(report.imported, 1);

    // The current envelope exports and re-imports.
    let exported = export_plaintext(&store).expect("export");
    let parsed: serde_json::Value = serde_json::from_str(&exported).expect("parse");
    assert_eq!(parsed["schema"], 1);
    assert_eq!(parsed["memories"].as_array().unwrap().len(), 1);

    drop(store);
    cleanup(&path);
}
