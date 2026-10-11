//! WP19: remember/search p95 < 50 ms with 10k live rows.

use anamn_core::store::{NewMemory, Store, WriteResult};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-lat-{}-{}.db", std::process::id(), n))
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

fn p95_ms(samples: &mut [u128]) -> u128 {
    samples.sort_unstable();
    let i = ((samples.len() as f64) * 0.95).ceil() as usize;
    samples[i.saturating_sub(1).min(samples.len() - 1)]
}

#[test]
#[ignore = "timing gate: passes locally at 10k (remember/search p95 < 50ms, full run ~3s); kept out of the default suite so shared CI runners never gate on wall-clock"]
fn p95_remember_search_under_50ms_at_10k() {
    let path = tmp_path();
    let mut store = Store::open(&path, "wp19-key").expect("open");
    for i in 0..10_000 {
        match store
            .remember(NewMemory {
                body: format!("latency fixture row {i} bramblewick lantern"),
                facets: vec!["tech".to_string()],
                ..Default::default()
            })
            .expect("remember seed")
        {
            WriteResult::Created(_) => {}
            WriteResult::Conflict(_) => panic!("seed conflict"),
        }
    }

    let mut remember_ms = Vec::with_capacity(20);
    for i in 0..20 {
        let t = Instant::now();
        store
            .remember(NewMemory {
                body: format!("post-seed remember {i} unique-term-{i}"),
                facets: vec!["tech".to_string()],
                ..Default::default()
            })
            .expect("remember sample");
        remember_ms.push(t.elapsed().as_millis());
    }

    let mut search_ms = Vec::with_capacity(20);
    for _ in 0..20 {
        let t = Instant::now();
        // The CLI default path: a ranked 50-hit page over a 10k-row bank,
        // with the full match count. Every fixture row carries the term, so
        // `total` proves the count is not a short circuit.
        let page = store
            .search_ranked_preferring_page("bramblewick", None, 50, 0)
            .expect("search");
        assert_eq!(page.hits.len(), 50, "default page size");
        assert_eq!(page.total, 10_000, "every fixture row matches");
        search_ms.push(t.elapsed().as_millis());
    }

    let rp = p95_ms(&mut remember_ms);
    let sp = p95_ms(&mut search_ms);
    // Published for `--nocapture` runs (bank size, not result size); see
    // CHANGELOG and #159.
    eprintln!("10k rows: remember p95 {rp} ms, search p95 {sp} ms (limit 50)");
    assert!(rp < 50, "remember p95 {rp} ms (samples {remember_ms:?})");
    assert!(sp < 50, "search p95 {sp} ms (samples {search_ms:?})");
    drop(store);
    cleanup(&path);
}
