//! Private file writes for secrets-adjacent files (database file,
//! exports, snapshots).
//!
//! Unix: created (or tightened) to mode 0600 regardless of umask.
//! Elsewhere: plain write (Windows ACL lockdown is a documented gap).

/// Write `bytes` to `path` (create or truncate), owner-only on Unix.
pub fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        // Tighten BEFORE writing: `mode()` applies at creation only, so
        // overwriting a pre-existing wider file would otherwise expose
        // the new bytes until the post-write chmod.
        let mut perms = f.metadata()?.permissions();
        perms.set_mode(0o600);
        f.set_permissions(perms)?;
        (&f).write_all(bytes)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode_of(path: &std::path::Path) -> u32 {
        std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
    }

    #[test]
    fn private_write_creates_owner_only() {
        let dir =
            std::env::temp_dir().join(format!("anamn-fs-{}-{}.d", std::process::id(), "create"));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("secret.age");
        write_private_file(&path, b"ciphertext").expect("write");
        assert_eq!(mode_of(&path), 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_write_tightens_preexisting_wide_file() {
        let dir =
            std::env::temp_dir().join(format!("anamn-fs-{}-{}.d", std::process::id(), "tighten"));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("old.txt");
        std::fs::write(&path, b"wide").expect("seed");
        let mut perms = std::fs::metadata(&path).expect("stat").permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&path, perms).expect("widen");
        write_private_file(&path, b"narrow").expect("write");
        assert_eq!(mode_of(&path), 0o600);
        assert_eq!(std::fs::read(&path).expect("read"), b"narrow");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
