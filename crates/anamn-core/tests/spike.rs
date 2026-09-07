//! WP1a spike tests: encrypted FTS must be real.
//!
//! - FTS MATCH finds an inserted unique phrase.
//! - The database files on disk do NOT contain that phrase as UTF-8
//!   (stolen-file: ciphertext only).
//! - Wrong/empty keys error; missing `ANAMN_TEST_KEY` errors.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a cargo test`

use anamn_core::store::{Error, NewMemory, Store, WriteResult};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Distinctive phrase unlikely to appear anywhere else on disk.
const PHRASE: &str = "zephyrmantle quandary vulpine 7f3a9c21";

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-wp1a-{}-{}-{}.db",
        std::process::id(),
        n,
        tag
    ))
}

fn related_files(path: &Path) -> Vec<PathBuf> {
    let mut files = vec![path.to_path_buf()];
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let sidecar = PathBuf::from(os);
        if sidecar.exists() {
            files.push(sidecar);
        }
    }
    files
}

fn cleanup(path: &Path) {
    for f in related_files(path) {
        let _ = std::fs::remove_file(f);
    }
}

fn fresh(body: &str) -> NewMemory {
    NewMemory {
        body: body.to_string(),
        ..Default::default()
    }
}

fn created(store: &mut Store, body: &str) -> anamn_core::store::Memory {
    match store.remember(fresh(body)).expect("remember") {
        WriteResult::Created(mem) => mem,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

#[test]
fn fts_match_finds_inserted_phrase() {
    let path = tmp_path("fts");
    let mut store = Store::open(&path, "wp1a-fts-key").expect("open");
    let mem = created(&mut store, PHRASE);
    let hits = store.search("zephyrmantle").expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, mem.id);
    assert_eq!(hits[0].body, PHRASE);
    // A token that was never stored finds nothing.
    assert!(store.search("noenttokenxyz").expect("search").is_empty());
    drop(store);
    cleanup(&path);
}

#[test]
fn stolen_file_has_no_plaintext_phrase() {
    let path = tmp_path("stolen");
    let mut store = Store::open(&path, "wp1a-stolen-key").expect("open");
    created(&mut store, PHRASE);
    drop(store); // flush/close before reading raw bytes
    let needle = PHRASE.as_bytes();
    let files = related_files(&path);
    assert!(!files.is_empty());
    for f in &files {
        let bytes = std::fs::read(f).expect("read db file bytes");
        assert!(
            !bytes.windows(needle.len()).any(|w| w == needle),
            "plaintext phrase leaked in {}",
            f.display()
        );
    }
    cleanup(&path);
}

#[test]
fn wrong_and_empty_keys_error() {
    let path = tmp_path("wrongkey");
    let mut store = Store::open(&path, "wp1a-right-key").expect("open");
    created(&mut store, PHRASE);
    drop(store);

    let wrong = Store::open(&path, "wp1a-WRONG-key");
    assert!(
        wrong.is_err(),
        "opening with the wrong key must fail, got ok"
    );

    let empty = Store::open(&path, "");
    assert!(
        matches!(empty, Err(Error::EmptyKey)),
        "empty key must be refused, got {:?}",
        empty.map(|_| ())
    );
    cleanup(&path);
}

#[test]
fn env_key_roundtrip_and_missing() {
    let path = tmp_path("envkey");
    let saved = std::env::var(anamn_core::store::TEST_KEY_ENV).ok();

    // Missing key -> error, nothing created.
    std::env::remove_var(anamn_core::store::TEST_KEY_ENV);
    assert!(
        matches!(Store::open_with_env_key(&path), Err(Error::MissingKey)),
        "missing env key must error"
    );
    // Empty key -> error as well.
    std::env::set_var(anamn_core::store::TEST_KEY_ENV, "");
    assert!(
        matches!(Store::open_with_env_key(&path), Err(Error::MissingKey)),
        "empty env key must error"
    );

    // Present key -> full roundtrip through the env-only path.
    std::env::set_var(anamn_core::store::TEST_KEY_ENV, "wp1a-env-key");
    let mut store = Store::open_with_env_key(&path).expect("env open");
    created(&mut store, PHRASE);
    let hits = store.search("vulpine").expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].body, PHRASE);
    drop(store);

    match saved {
        Some(v) => std::env::set_var(anamn_core::store::TEST_KEY_ENV, v),
        None => std::env::remove_var(anamn_core::store::TEST_KEY_ENV),
    }
    cleanup(&path);
}

#[test]
#[cfg(unix)]
fn db_file_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let path = tmp_path("mode");
    let mut store = Store::open(&path, "wp1a-mode-key").expect("open");
    created(&mut store, PHRASE);
    drop(store);
    let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "db file mode must be 0600, got {:o}", mode);
    cleanup(&path);
}
