//! WP3 portability tests: encrypted export, plaintext gate, import.
//!
//! These fail if portability is fake: a round-trip into a fresh database
//! must restore searchable memories, the age file must hold no plaintext
//! and resist the wrong passphrase, and re-importing must record conflicts
//! instead of overwriting.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a cargo test`

use anamn_core::portable::{decrypt_export, export_encrypted, export_plaintext, import_bytes};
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
    // ... and the JSON parses as an array of one.
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse");
    assert_eq!(parsed.as_array().unwrap().len(), 1);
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
