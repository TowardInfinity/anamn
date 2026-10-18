//! Scratch paths for this crate's integration tests.
//!
//! Every suite used to name its artifact `$TMPDIR/<prefix>-<pid>-<n>`, and a
//! pid is unique among *live* processes only: the counter wraps, so a later run
//! can be handed a pid an earlier run used and find that run's file still
//! there. #274 was exactly that (a stale store took a second copy of the
//! fixture, doubling every count, and a store written by a newer binary was
//! refused outright), and two suites even built the same name as each other.
//! The name now cannot collide:
//!
//! * the suffix comes from the OS randomness `std` already seeds itself with,
//!   so two runs cannot pick the same name even on the same pid;
//! * anything already at the name is cleared before it is handed out, since a
//!   crashed run is how the leftovers got there in the first place;
//! * what the guard named is removed when it drops, so a suite drains its own
//!   residue instead of leaving it for the next run to find.
//!
//! The file is duplicated per crate's test tree: the workspace has no
//! cross-crate test helper, and each crate has to stay self-contained for
//! `cargo publish`.

#![allow(dead_code)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Calls within one process differ by the counter; the tag keeps two processes
/// apart even when the OS hands them the same pid.
static COUNTER: AtomicU64 = AtomicU64::new(0);
static TAG: LazyLock<u64> = LazyLock::new(|| {
    // `RandomState` seeds itself from the OS on first use — std's own
    // randomness, no new dependency. It only has to differ between runs;
    // nothing here is a secret.
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(u64::from(std::process::id()));
    hasher.finish()
});

fn unique(prefix: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("{prefix}-{:016x}-{n}", *TAG))
}

/// A scratch path that no earlier run can already hold, cleared before use and
/// removed when it goes out of scope. Derefs to `Path`.
///
/// `prefix` names the artifact for a human reading `$TMPDIR`; uniqueness does
/// not come from it.
pub struct TempPath {
    path: PathBuf,
}

impl TempPath {
    /// The path itself, for the call sites that want `&Path` explicitly.
    pub fn as_path(&self) -> &Path {
        &self.path
    }
}

impl std::ops::Deref for TempPath {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TempPath {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<OsStr> for TempPath {
    fn as_ref(&self) -> &OsStr {
        self.path.as_os_str()
    }
}

impl std::fmt::Debug for TempPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.path.fmt(f)
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        clear(&self.path);
    }
}

/// A store path for `prefix`.
pub fn file(prefix: &str) -> TempPath {
    at(unique(prefix))
}

/// A directory path for `prefix` (the caller creates the directory).
pub fn dir(prefix: &str) -> TempPath {
    at(unique(prefix))
}

/// A short string unique to this run — the tag the scratch names carry — for a
/// fixture that must prove a stored row is its own rather than another run's.
/// It replaces the pid those fixtures used to reach for, which a re-used pid
/// can repeat.
pub fn run_tag() -> String {
    format!("{:016x}", *TAG)
}

/// A path the guard owns: cleared here, removed on drop.
fn at(path: PathBuf) -> TempPath {
    clear(&path);
    TempPath { path }
}

/// [`file`] with a suffix the caller picks. Nothing in the suites needs it:
/// the property tests here rebuild one name on purpose, to pin the pre-use
/// clear without waiting for a pid to come round again.
pub fn file_with(prefix: &str, suffix: &str) -> TempPath {
    at(std::env::temp_dir().join(format!("{prefix}-{suffix}")))
}

/// Clear whatever sits at `path`: the artifact, SQLite's sidecars, and a
/// directory fixture's contents. Best effort — a path we cannot remove is still
/// a path the test can try to use.
fn clear(path: &Path) {
    if path.is_dir() {
        let _ = std::fs::remove_dir_all(path);
    }
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(sidecar(path, suffix));
    }
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// One whole HTTP request from a test's stub server: the headers and the
/// `Content-Length` body. A stub that answers after a single `read` can drop
/// the socket with the body still unread; the kernel then resets the
/// connection, and macOS fails the client's next socket call with `EINVAL`
/// (#373), which reads as a product failure in a test that has none.
pub fn read_request(s: &mut impl std::io::Read) -> String {
    let mut req = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = s.read(&mut buf) {
        if n == 0 {
            break;
        }
        req.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&req);
        let done = text.find("\r\n\r\n").is_some_and(|h| {
            let len: usize = text[..h]
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse().ok())
                        .flatten()
                })
                .unwrap_or(0);
            req.len() >= h + 4 + len
        });
        if done || req.len() > 1_048_576 {
            break;
        }
    }
    String::from_utf8_lossy(&req).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// The property the old scheme broke: a name an earlier run could have
    /// taken is never handed out, and a fresh path is always empty.
    #[test]
    fn a_name_from_pid_plus_counter_is_never_handed_out() {
        let pid = std::process::id();
        // The scheme every suite used before #274: pid plus a counter from
        // zero. Plant a store at each name the first calls of such a process
        // would take, then check none of them can come back.
        let stale: Vec<PathBuf> = (0..64)
            .map(|n| std::env::temp_dir().join(format!("anamn-probe-{pid}-{n}.db")))
            .collect();
        for path in &stale {
            std::fs::write(path, b"a store an earlier run left behind").expect("plant");
        }
        let fresh: Vec<TempPath> = (0..64).map(|_| file("anamn-probe")).collect();
        let distinct: HashSet<&Path> = fresh.iter().map(TempPath::as_path).collect();
        assert_eq!(distinct.len(), fresh.len(), "two calls shared a name");
        for path in &fresh {
            let name = path
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .to_string();
            let tail = name.strip_prefix("anamn-probe-").expect("prefix");
            assert!(
                !tail.starts_with(&format!("{pid}-")),
                "a pid+counter name was handed out: {name}"
            );
            assert!(
                !path.exists(),
                "a fresh path must not already hold a store: {path:?}"
            );
        }
        for path in &stale {
            let _ = std::fs::remove_file(path);
        }
    }

    /// A name a *crashed* run left behind is cleared before it is reused.
    #[test]
    fn a_store_left_at_a_reused_name_is_cleared_before_use() {
        let first = file_with("anamn-probe", "reused.db");
        std::fs::write(first.as_path(), b"a store an earlier run left behind").expect("write");
        assert!(first.exists());
        let second = file_with("anamn-probe", "reused.db");
        assert!(
            !second.exists(),
            "the name must be cleared before it is handed out: {second:?}"
        );
    }

    /// What the guard named is gone once it drops — file or directory.
    #[test]
    fn the_guard_removes_what_it_named() {
        let file_path;
        let dir_path;
        {
            let store = file("anamn-probe");
            file_path = store.as_path().to_path_buf();
            std::fs::write(&file_path, b"store").expect("write");
            let fixture = dir("anamn-probe");
            dir_path = fixture.as_path().to_path_buf();
            std::fs::create_dir_all(&dir_path).expect("create_dir_all");
            std::fs::write(dir_path.join("note.md"), b"fixture").expect("write");
        }
        assert!(!file_path.exists(), "the store outlived its guard");
        assert!(!dir_path.exists(), "the fixture outlived its guard");
    }
}
