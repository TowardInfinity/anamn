//! P5d (#141): at-rest crypto is whatever the pinned provider defaults to,
//! so the parameters are asserted here. A dependency bump that weakens the
//! KDF, lowers the page size, or changes the format must fail loudly
//! instead of silently shipping weaker encryption.

mod common;

use anamn_core::store::Store;
use std::path::PathBuf;

fn cleanup(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

#[test]
fn sqlcipher_version_and_kdf_match_the_pinned_provider() {
    let path = common::file("anamn-cipher");
    cleanup(&path);
    let store = Store::open(&path, "cipher-smoke-key").expect("open");

    let version = store.cipher_version().expect("cipher_version");
    assert!(
        version.starts_with("4."),
        "the store writes SQLCipher 4 format; provider reports {version:?}"
    );

    let (iter, page) = store.cipher_settings().expect("cipher_settings");
    assert_eq!(
        iter, 256_000,
        "SQLCipher 4 default KDF iterations; lowering this must be a deliberate, reviewed change (#141)"
    );
    assert_eq!(page, 4096, "cipher page size");

    drop(store);
    cleanup(&path);
}
