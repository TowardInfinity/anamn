//! anamn-sync: filesystem sync transport (WP5).
//!
//! Device A writes its origin-device events to an outbox directory
//! (mailbox); device B reads that directory (inbox) and applies them.
//! Only origin-device events are ever pushed: [`Store::remember`],
//! [`Store::supersede`], and promote-[`Store::resolve`] record outbox
//! rows, while [`Store::apply_remote_event`] never does, so replicas
//! apply and never re-upload.
//!
//! Mailbox locations are `file://` URLs pointing at a local directory.
//! Sync is refused on Windows (see [`sync_allowed`]): local-only there.

use std::path::{Path, PathBuf};

use anamn_core::store::{Error, Store, SyncEvent};

pub mod http;
pub use http::{
    format_invite, http_sync_now, is_http_url, mint_secrets, parse_invite, probe_mailbox,
    tls_or_loopback, Invite,
};

/// WP0 smoke helper (kept for compatibility).
pub fn hello() -> &'static str {
    "anamn-sync ok"
}

/// Whether filesystem sync may run on this platform.
///
/// Refused on Windows: `anamn sync on` fails there with error code
/// `unsupported` (local-only in v1).
#[cfg(windows)]
pub fn sync_allowed() -> bool {
    false
}

/// Whether filesystem sync may run on this platform.
///
/// Refused on Windows: `anamn sync on` fails there with error code
/// `unsupported` (local-only in v1).
#[cfg(not(windows))]
pub fn sync_allowed() -> bool {
    true
}

/// Testable core of [`sync_allowed`]: sync is allowed everywhere except
/// Windows. Tests pass the platform flag explicitly so both sides are
/// covered on any host.
pub fn sync_allowed_for(windows: bool) -> bool {
    !windows
}

/// Resolve a `file://` mailbox URL to a local directory path.
/// Anything else is an `invalid` error.
pub fn mailbox_dir_from_url(url: &str) -> Result<PathBuf, Error> {
    let path = url
        .strip_prefix("file://")
        .ok_or_else(|| Error::Invalid(format!("sync url must be a file:// URL, got {url:?}")))?;
    if path.trim().is_empty() {
        return Err(Error::Invalid("sync url has an empty path".to_string()));
    }
    Ok(PathBuf::from(path))
}

/// Push this device's origin-device outbox events to the mailbox dir,
/// one `<event_id>.json` file per event. After the files are written,
/// those event ids are acked so they are not pushed again.
pub fn push(store: &mut Store, dir: &Path) -> Result<usize, Error> {
    std::fs::create_dir_all(dir)?;
    let pending = store.outbox_pending()?;
    let ids: Vec<String> = pending.iter().map(|ev| ev.event_id.clone()).collect();
    for ev in &pending {
        let name = format!("{}.json", sanitize_event_id(&ev.event_id));
        let bytes = serde_json::to_vec_pretty(ev)
            .map_err(|e| Error::Invalid(format!("cannot encode sync event: {e}")))?;
        std::fs::write(dir.join(name), &bytes)?;
    }
    store.ack_outbox(&ids)?;
    Ok(pending.len())
}

/// Read remote events from the mailbox dir and apply them.
/// Returns `(files_seen, applied)`: files that parsed as events vs.
/// events that added a version or conflict (skips our own echo,
/// already-seen, and identical events; unparsable files are ignored).
pub fn pull_apply(store: &mut Store, dir: &Path) -> Result<(usize, usize), Error> {
    if !dir.exists() {
        return Ok((0, 0));
    }
    let mut entries: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            entries.push(path);
        }
    }
    entries.sort();
    let mut seen = 0usize;
    let mut applied = 0usize;
    for path in entries {
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let ev: SyncEvent = match serde_json::from_slice(&bytes) {
            Ok(ev) => ev,
            Err(_) => continue,
        };
        seen += 1;
        if store.apply_remote_event(&ev)? {
            applied += 1;
        }
    }
    Ok((seen, applied))
}

/// Outcome of [`sync_now`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SyncReport {
    pub pushed: usize,
    pub pulled: usize,
    pub applied: usize,
    pub mailbox: String,
}

/// Push origin events, then pull and apply remote ones.
pub fn sync_now(store: &mut Store, dir: &Path) -> Result<SyncReport, Error> {
    let pushed = push(store, dir)?;
    let (pulled, applied) = pull_apply(store, dir)?;
    Ok(SyncReport {
        pushed,
        pulled,
        applied,
        mailbox: dir.display().to_string(),
    })
}

/// Snapshot chunk size: age-encrypted snapshots bigger than this are
/// split into raw byte chunks (`<out>.000`, `<out>.001`, ...) so no
/// single snapshot file exceeds the default 128 KiB batch budget.
/// Chunking is a raw byte split; concatenating the chunks in order
/// restores the exact age file.
pub const SNAPSHOT_CHUNK_BYTES: usize = 128 * 1024;

/// Outcome of [`write_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SnapshotReport {
    pub out: String,
    pub bytes: usize,
    pub chunks: usize,
}

/// Write age-encrypted snapshot `bytes` to `out`: a single file when it
/// fits in [`SNAPSHOT_CHUNK_BYTES`], otherwise raw chunks named
/// `<out>.000`, `<out>.001`, ... [`read_snapshot`] reassembles either
/// layout from the same `out` base path.
pub fn write_snapshot(bytes: &[u8], out: &Path) -> Result<SnapshotReport, Error> {
    if bytes.len() <= SNAPSHOT_CHUNK_BYTES {
        std::fs::write(out, bytes)?;
        return Ok(SnapshotReport {
            out: out.display().to_string(),
            bytes: bytes.len(),
            chunks: 1,
        });
    }
    let mut chunks = 0usize;
    for (i, part) in bytes.chunks(SNAPSHOT_CHUNK_BYTES).enumerate() {
        std::fs::write(chunk_path(out, i), part)?;
        chunks += 1;
    }
    Ok(SnapshotReport {
        out: out.display().to_string(),
        bytes: bytes.len(),
        chunks,
    })
}

/// Read a snapshot written by [`write_snapshot`]: chunks `<base>.000`,
/// `<base>.001`, ... concatenated when the first chunk exists, else the
/// single file at `base`.
pub fn read_snapshot(base: &Path) -> Result<Vec<u8>, Error> {
    if !chunk_path(base, 0).exists() {
        return Ok(std::fs::read(base)?);
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    loop {
        let path = chunk_path(base, i);
        if !path.exists() {
            break;
        }
        out.extend(std::fs::read(&path)?);
        i += 1;
    }
    Ok(out)
}

fn chunk_path(base: &Path, i: usize) -> PathBuf {
    PathBuf::from(format!("{}.{i:03}", base.display()))
}

/// Event ids are ULIDs, but keep filenames safe regardless.
fn sanitize_event_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_smoke() {
        assert_eq!(hello(), "anamn-sync ok");
    }

    #[test]
    fn allowed_everywhere_but_windows() {
        assert!(sync_allowed_for(false));
        assert!(!sync_allowed_for(true));
        // On this host the cfg gate must agree with the mock.
        assert_eq!(sync_allowed(), sync_allowed_for(cfg!(windows)));
    }

    #[test]
    fn file_url_parses_and_others_refuse() {
        assert_eq!(
            mailbox_dir_from_url("file:///tmp/x/mailbox").unwrap(),
            PathBuf::from("/tmp/x/mailbox")
        );
        assert!(mailbox_dir_from_url("https://example.com/m").is_err());
        assert!(mailbox_dir_from_url("file://").is_err());
    }

    #[test]
    fn snapshot_roundtrips_single_and_chunked() {
        let dir = std::env::temp_dir().join(format!(
            "anamn-sync-snapunit-{}-{}.d",
            std::process::id(),
            "x"
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // Small payload: single file.
        let small = vec![7u8; 1024];
        let base = dir.join("snap.age");
        let rep = write_snapshot(&small, &base).unwrap();
        assert_eq!(rep.chunks, 1);
        assert!(base.exists());
        assert_eq!(read_snapshot(&base).unwrap(), small);
        // Large payload: raw chunks reassemble exactly.
        let big: Vec<u8> = (0..(SNAPSHOT_CHUNK_BYTES * 2 + 13))
            .map(|i| (i % 251) as u8)
            .collect();
        let base2 = dir.join("big.age");
        let rep2 = write_snapshot(&big, &base2).unwrap();
        assert_eq!(rep2.chunks, 3);
        assert!(!base2.exists());
        assert_eq!(read_snapshot(&base2).unwrap(), big);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
