//! WP1a spike tests: encrypted FTS must be real.
//!
//! - FTS MATCH finds an inserted unique phrase.
//! - The database files on disk do NOT contain that phrase as UTF-8
//!   (stolen-file: ciphertext only).
//! - Wrong/empty keys error; missing `ANAMN_TEST_KEY` errors.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a cargo test`

use anamn_core::store::{Error, NewMemory, Store, WriteResult, error_code};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The process environment is shared by every test in this binary, so the
/// env-touching test serializes itself instead of forcing the whole suite
/// onto one thread (P5b, #204).
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

/// P1f (#192): the wrong-key failure must name the recovery path and
/// keep a stable, documented code.
#[test]
fn wrong_key_error_names_recovery() {
    let path = tmp_path("wrongkey-msg");
    {
        let mut store = Store::open(&path, "wp1a-right-key").expect("open");
        created(&mut store, PHRASE);
    }
    let err = match Store::open(&path, "wp1a-WRONG-key") {
        Ok(_) => panic!("wrong key must fail"),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(msg.contains("key status"), "names key status: {msg}");
    assert!(msg.contains("ANAMN_TEST_KEY"), "names the env key: {msg}");
    assert!(msg.contains("key set"), "names key set: {msg}");
    assert_eq!(error_code(&err), "crypto-error");
    cleanup(&path);
}

/// A file that is not an SQLCipher store at all must not be blamed on a
/// wrong key (P1f #192).
#[test]
fn non_store_file_is_not_reported_as_a_wrong_key() {
    let path = tmp_path("garbage");
    std::fs::write(&path, b"this is not a database at all").expect("write");
    let err = match Store::open(&path, "any-key") {
        Ok(_) => panic!("garbage must fail"),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(
        !msg.contains("wrong key for"),
        "must not claim a wrong key: {msg}"
    );
    assert!(msg.contains("not a usable anamn store"), "{msg}");
    assert_eq!(error_code(&err), "crypto-error");

    // A plaintext SQLite file (the standard header) is called out as such.
    let plain = tmp_path("plaintext");
    std::fs::write(&plain, b"SQLite format 3\0rest-of-a-plain-sqlite-file").expect("write");
    let err = match Store::open(&plain, "any-key") {
        Ok(_) => panic!("plaintext sqlite must fail"),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(msg.contains("plaintext SQLite database"), "{msg}");
    assert_eq!(error_code(&err), "crypto-error");

    cleanup(&path);
    cleanup(&plain);
}

#[test]
fn env_key_roundtrip_and_missing() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = tmp_path("envkey");
    let saved = std::env::var(anamn_core::store::TEST_KEY_ENV).ok();
    let saved_preferred = std::env::var(anamn_core::store::KEY_ENV).ok();

    // Missing key -> error, nothing created. The production name wins when
    // set, so clear both before asserting absence (P5d, #203).
    // SAFETY: this test is the only env writer in the binary and it holds
    // `ENV_LOCK` for its whole body, so no thread reads the environment
    // while these calls run (#211).
    unsafe {
        std::env::remove_var(anamn_core::store::KEY_ENV);
        std::env::remove_var(anamn_core::store::TEST_KEY_ENV);
    }
    assert!(
        matches!(Store::open_with_env_key(&path), Err(Error::MissingKey)),
        "missing env key must error"
    );
    // Empty key -> error as well.
    // SAFETY: as above — the sole env writer in this binary, under `ENV_LOCK`.
    unsafe { std::env::set_var(anamn_core::store::TEST_KEY_ENV, "") };
    assert!(
        matches!(Store::open_with_env_key(&path), Err(Error::MissingKey)),
        "empty env key must error"
    );

    // Present key -> full roundtrip through the env-only path.
    // SAFETY: as above — the sole env writer in this binary, under `ENV_LOCK`.
    unsafe { std::env::set_var(anamn_core::store::TEST_KEY_ENV, "wp1a-env-key") };
    let mut store = Store::open_with_env_key(&path).expect("env open");
    created(&mut store, PHRASE);
    let hits = store.search("vulpine").expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].body, PHRASE);
    drop(store);

    // SAFETY: as above — the sole env writer in this binary, under `ENV_LOCK`.
    unsafe {
        match saved {
            Some(v) => std::env::set_var(anamn_core::store::TEST_KEY_ENV, v),
            None => std::env::remove_var(anamn_core::store::TEST_KEY_ENV),
        }
    }
    // SAFETY: as above — the sole env writer in this binary, under `ENV_LOCK`.
    unsafe {
        match saved_preferred {
            Some(v) => std::env::set_var(anamn_core::store::KEY_ENV, v),
            None => std::env::remove_var(anamn_core::store::KEY_ENV),
        }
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
