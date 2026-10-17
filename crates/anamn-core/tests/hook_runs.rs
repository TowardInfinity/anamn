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

#[test]
fn a_zero_window_always_claims_and_a_future_run_never_holds_one() {
    let path = common::file("anamn-hook-runs-edges");
    cleanup(&path);
    let mut store = Store::open(&path, "hook-runs-key").expect("open");
    assert_eq!(store.claim_hook_run("settle", 1_000, 0).unwrap(), None);
    assert_eq!(store.claim_hook_run("settle", 1_000, 0).unwrap(), None);
    // The clock stepped back: the run "at 5000" must not lock the job out.
    assert_eq!(store.claim_hook_run("settle", 5_000, 600).unwrap(), None);
    assert_eq!(store.claim_hook_run("settle", 100, 600).unwrap(), None);
    assert_eq!(store.claim_hook_run("settle", 200, 600).unwrap(), Some(100));
    // A window too large to subtract saturates instead of overflowing.
    assert_eq!(
        store.claim_hook_run("settle", 300, i64::MAX).unwrap(),
        Some(100)
    );
    drop(store);
    cleanup(&path);
}

#[test]
fn racing_processes_claim_one_window_once() {
    let path = common::file("anamn-hook-runs-race");
    cleanup(&path);
    // Create the schema before the race, as an installed store would be.
    drop(Store::open(&path, "hook-runs-key").expect("open"));
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let path = path.to_path_buf();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let mut store = Store::open(&path, "hook-runs-key").expect("open");
                barrier.wait();
                store.claim_hook_run("settle", 1_000, 600).expect("claim")
            })
        })
        .collect();
    let claims = handles
        .into_iter()
        .map(|h| h.join().expect("thread"))
        .filter(Option::is_none)
        .count();
    assert_eq!(claims, 1, "exactly one racer wins the window");
    cleanup(&path);
}

#[test]
fn a_run_that_never_finished_frees_its_window() {
    let path = common::file("anamn-hook-runs-dead");
    cleanup(&path);
    let mut store = Store::open(&path, "hook-runs-key").expect("open");
    let dead = anamn_core::store::UNFINISHED_CLAIM_SECS;
    // Claimed, then killed before it recorded a report.
    assert_eq!(store.claim_hook_run("settle", 1_000, 3_600).unwrap(), None);
    assert_eq!(
        store
            .claim_hook_run("settle", 1_000 + dead - 1, 3_600)
            .unwrap(),
        Some(1_000),
        "a run may still be working"
    );
    assert_eq!(
        store.claim_hook_run("settle", 1_000 + dead, 3_600).unwrap(),
        None,
        "past the grace a dead run no longer holds the window"
    );
    // A finished run holds its whole window.
    store.finish_hook_run("settle", "{}").unwrap();
    assert_eq!(
        store
            .claim_hook_run("settle", 1_000 + dead * 2, 3_600)
            .unwrap(),
        Some(1_000 + dead)
    );
    drop(store);
    cleanup(&path);
}

#[test]
fn the_hook_matrix_keeps_one_row_per_job_and_harness() {
    let path = common::file("anamn-hook-fired");
    cleanup(&path);
    let mut store = Store::open(&path, "hook-runs-key").expect("open");
    assert!(store.hook_fired().unwrap().is_empty());
    store.note_hook_fired("recall", "pi", 100, 0).unwrap();
    store.note_hook_fired("recall", "pi", 200, 0).unwrap();
    // A clock stepped back keeps the later time but still counts.
    store.note_hook_fired("recall", "pi", 150, 0).unwrap();
    store.note_hook_fired("capture", "claude", 300, 0).unwrap();
    let rows: Vec<(String, String, i64, i64)> = store
        .hook_fired()
        .unwrap()
        .into_iter()
        .map(|r| (r.job, r.harness, r.last_at, r.count))
        .collect();
    assert_eq!(
        rows,
        vec![
            ("capture".into(), "claude".into(), 300, 1),
            ("recall".into(), "pi".into(), 200, 3),
        ]
    );
    cleanup(&path);
}

#[test]
fn a_note_inside_the_gap_writes_nothing_and_a_late_one_counts() {
    let path = common::file("anamn-hook-fired-gap");
    cleanup(&path);
    let mut store = Store::open(&path, "hook-runs-key").expect("open");
    assert!(store.note_hook_fired("cue", "pi", 1_000, 60).unwrap());
    assert!(!store.note_hook_fired("cue", "pi", 1_059, 60).unwrap());
    assert!(store.note_hook_fired("cue", "pi", 1_060, 60).unwrap());
    // A clock stepped back is noted (keeping the later time), not skipped.
    assert!(store.note_hook_fired("cue", "pi", 500, 60).unwrap());
    let row = &store.hook_fired().unwrap()[0];
    assert_eq!((row.last_at, row.count), (1_060, 3));
    cleanup(&path);
}

#[test]
fn past_the_harness_cap_a_new_harness_is_noted_as_other() {
    let path = common::file("anamn-hook-fired-cap");
    cleanup(&path);
    let mut store = Store::open(&path, "hook-runs-key").expect("open");
    for i in 0..anamn_core::store::HOOK_FIRED_MAX_HARNESSES {
        store
            .note_hook_fired("recall", &format!("h{i:02}"), 1, 0)
            .unwrap();
    }
    store.note_hook_fired("recall", "fresh", 2, 0).unwrap();
    store.note_hook_fired("recall", "fresher", 3, 0).unwrap();
    // A harness already in the matrix keeps its own row for a new job.
    store.note_hook_fired("cue", "h00", 4, 0).unwrap();
    let rows = store.hook_fired().unwrap();
    let other = rows.iter().find(|r| r.harness == "other").expect("other");
    assert_eq!((other.job.as_str(), other.count), ("recall", 2));
    assert!(rows.iter().any(|r| r.job == "cue" && r.harness == "h00"));
    assert!(!rows.iter().any(|r| r.harness.starts_with("fresh")));
    cleanup(&path);
}
