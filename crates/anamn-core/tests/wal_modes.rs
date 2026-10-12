//! P5c (#142): SQLite creates the WAL and SHM sidecars lazily, after
//! Store::open ran its chmod. They hold plaintext memory pages, so the
//! store owns the process umask and they must be owner-only.

#[cfg(unix)]
mod unix {
    use anamn_core::store::{NewMemory, Store, WriteResult};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    // SAFETY: `umask` is a libc call with no preconditions; the block is
    // `unsafe extern` because a declaration that does not match the C
    // symbol is UB, and Rust 2024 requires the marker (#211).
    unsafe extern "C" {
        fn umask(mask: u32) -> u32;
    }

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn sidecar(path: &Path, suffix: &str) -> PathBuf {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        PathBuf::from(os)
    }

    fn mode_of(path: &Path) -> u32 {
        std::fs::metadata(path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            .permissions()
            .mode()
            & 0o777
    }

    fn cleanup(path: &Path) {
        for candidate in [
            path.to_path_buf(),
            sidecar(path, "-wal"),
            sidecar(path, "-shm"),
        ] {
            let _ = std::fs::remove_file(candidate);
        }
    }

    #[test]
    fn sidecars_created_after_open_are_owner_only() {
        let path = std::env::temp_dir().join(format!(
            "anamn-wal-{}-{}.db",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        cleanup(&path);

        // The state a permissive shell hands the process. Store::open must
        // take ownership of it before SQLite creates any file.
        let previous = unsafe { umask(0o022) };
        let mut store = Store::open(&path, "wp-wal-key").expect("open");
        match store
            .remember(NewMemory {
                body: "wal mode probe".to_string(),
                ..Default::default()
            })
            .expect("remember")
        {
            WriteResult::Created(_) => {}
            WriteResult::Conflict(_) => panic!("unexpected conflict"),
        }

        assert_eq!(mode_of(&path), 0o600, "the database file");
        let wal = sidecar(&path, "-wal");
        assert!(wal.exists(), "a write must have created the WAL");
        assert_eq!(mode_of(&wal), 0o600, "the WAL sidecar");
        let shm = sidecar(&path, "-shm");
        if shm.exists() {
            assert_eq!(mode_of(&shm), 0o600, "the SHM sidecar");
        }

        drop(store);
        unsafe {
            umask(previous);
        }
        cleanup(&path);
    }
}
