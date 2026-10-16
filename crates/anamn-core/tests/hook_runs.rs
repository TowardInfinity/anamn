//! A4 (#316): the hook job log claims a rate-limited slot atomically, and
//! keeps the report of the run that claimed it.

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
fn a_job_is_claimed_once_per_window_and_keeps_its_report() {
    let path = common::file("anamn-hook-runs");
    cleanup(&path);
    let mut store = Store::open(&path, "hook-runs-key").expect("open");

    assert_eq!(store.hook_run("settle").unwrap(), None, "never ran");
    assert_eq!(store.claim_hook_run("settle", 1_000, 600).unwrap(), None);
    store.finish_hook_run("settle", "{\"n\":1}").unwrap();
    assert_eq!(
        store.hook_run("settle").unwrap(),
        Some((1_000, Some("{\"n\":1}".to_string())))
    );

    // Inside the window: refused, and the holder's time is reported.
    assert_eq!(
        store.claim_hook_run("settle", 1_599, 600).unwrap(),
        Some(1_000)
    );
    // A second process sharing the file sees the same claim.
    let mut other = Store::open(&path, "hook-runs-key").expect("open twice");
    assert_eq!(
        other.claim_hook_run("settle", 1_300, 600).unwrap(),
        Some(1_000)
    );
    // Another job has its own window.
    assert_eq!(other.claim_hook_run("cue", 1_300, 600).unwrap(), None);

    // At the window's end the slot is claimed again and the old report
    // cleared until the new run finishes.
    assert_eq!(store.claim_hook_run("settle", 1_600, 600).unwrap(), None);
    assert_eq!(store.hook_run("settle").unwrap(), Some((1_600, None)));
    drop((store, other));
    cleanup(&path);
}
