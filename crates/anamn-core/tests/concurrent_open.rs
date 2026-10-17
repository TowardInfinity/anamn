//! First-use race: concurrent opens in a fresh process all succeed.
//!
//! `sqlite3_initialize` marks SQLite initialised *before* it runs SQLCipher's
//! extra init (which seeds OpenSSL's RNG on Linux, slowly), so a second
//! thread can see "initialised", return early, and fail `PRAGMA key` with
//! "sqlcipher not initialized". It surfaced as a ~1-in-40 flake of
//! `link_edges_converge_then_unlink` on the a1 runner. This file is its own
//! test binary so the opens below are the process's first SQLite use.

mod common;

use anamn_core::store::Store;
use std::sync::{Arc, Barrier};

const KEY: &str = "test-key-wp1a";
const THREADS: usize = 16;

#[test]
fn first_opens_race_and_all_succeed() {
    let barrier = Arc::new(Barrier::new(THREADS));
    let handles: Vec<_> = (0..THREADS)
        .map(|i| {
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let path = common::file(&format!("anamn-first-open-{i}"));
                barrier.wait();
                Store::open(&path, KEY)
                    .map(drop)
                    .map_err(|e| format!("open {i}: {e}"))
            })
        })
        .collect();
    let failures: Vec<String> = handles
        .into_iter()
        .filter_map(|h| h.join().expect("thread").err())
        .collect();
    assert!(
        failures.is_empty(),
        "concurrent first opens failed: {failures:?}"
    );
}
