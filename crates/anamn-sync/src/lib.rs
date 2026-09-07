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
    let path = url.strip_prefix("file://").ok_or_else(|| {
        Error::Invalid(format!("sync url must be a file:// URL, got {url:?}"))
    })?;
    if path.trim().is_empty() {
        return Err(Error::Invalid("sync url has an empty path".to_string()));
    }
    Ok(PathBuf::from(path))
}

/// Push this device's origin-device outbox events to the mailbox dir,
/// one `<event_id>.json` file per event. Idempotent: re-pushing the
/// same events rewrites identical files. Returns files written.
pub fn push(store: &Store, dir: &Path) -> Result<usize, Error> {
    std::fs::create_dir_all(dir)?;
    let pending = store.outbox_pending()?;
    for ev in &pending {
        let name = format!("{}.json", sanitize_event_id(&ev.event_id));
        let bytes = serde_json::to_vec_pretty(ev)
            .map_err(|e| Error::Invalid(format!("cannot encode sync event: {e}")))?;
        std::fs::write(dir.join(name), &bytes)?;
    }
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
}
