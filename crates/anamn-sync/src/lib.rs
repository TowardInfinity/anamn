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

use anamn_core::fs::write_private_file;
use anamn_core::portable::{decrypt_blob, encrypt_blob};
use anamn_core::store::{Error, Store, SyncEvent};

pub mod http;
pub use http::{
    Invite, MailboxMembership, RevokeReport, enroll_device, format_invite, format_invite_nonce,
    http_pull_apply, http_sync_now, is_http_url, mailbox_membership, mint_invite,
    mint_invite_admin, mint_secrets, parse_invite, probe_mailbox_as, revoke_device,
    tls_or_loopback,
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

/// Ingest budgets for mailbox pulls: a hostile mailbox dir must not OOM
/// the puller. Deliberately roomier than `import_md` (256 KiB / 8 MiB):
/// event files embed full memory bodies and bodies are unbounded by
/// design, so the per-file cap only excludes the absurd.
pub const MAX_MAILBOX_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_MAILBOX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Resolve a `file://` mailbox URL to a local directory path.
/// Anything else is an `invalid` error. An existing leaf dir is
/// canonicalized and must not itself be a symlink: a swapped-in link
/// would redirect our writes or feed us outside files.
///
/// Known residual (documented, not fixed): symlinks in *parent*
/// components are not walked — refusing them would also refuse the
/// stock macOS `/tmp` → `/private/tmp` (and `/var`) links and break
/// every macOS mailbox under a temp dir. Likewise the resolve→use gap
/// is TOCTOU against a local racer; closing it needs dirfd-relative
/// plumbing. Both require a local attacker; same-user malware is
/// outside the threat model.
pub fn mailbox_dir_from_url(url: &str) -> Result<PathBuf, Error> {
    let path = url
        .strip_prefix("file://")
        .ok_or_else(|| Error::SyncBadUrl(format!("sync url must be a file:// URL, got {url:?}")))?;
    if path.trim().is_empty() {
        return Err(Error::SyncBadUrl("sync url has an empty path".to_string()));
    }
    let path = PathBuf::from(path);
    if path.exists() {
        refuse_symlink(&path, "mailbox")?;
        return path.canonicalize().map_err(Error::from);
    }
    Ok(path)
}

/// Refuse symlinks (files or dirs): hostile dirs use them to redirect
/// reads/writes outside the mailbox.
fn refuse_symlink(path: &Path, what: &str) -> Result<(), Error> {
    let meta = std::fs::symlink_metadata(path).map_err(Error::from)?;
    if meta.file_type().is_symlink() {
        return Err(Error::Invalid(format!(
            "{what} must not be a symlink: {}",
            path.display()
        )));
    }
    Ok(())
}

/// Push this device's origin-device outbox events to the mailbox dir,
/// one `<event_id>.json` file per event. After the files are written,
/// those event ids are acked so they are not pushed again.
///
/// Loud at write time: an event over [`MAX_MAILBOX_FILE_BYTES`] is a
/// hard error (it stays queued), never written-and-acked, because the
/// puller would skip it — acking it would stall sync silently.
pub fn push(store: &mut Store, dir: &Path) -> Result<usize, Error> {
    push_with_key(store, dir, None)
}

/// Like [`push`], but age-encrypt each event when `key` is set (#115).
/// The HTTP transport already encrypts every event; a `file://` mailbox
/// is otherwise readable with `cat`.
pub fn push_with_key(store: &mut Store, dir: &Path, key: Option<&str>) -> Result<usize, Error> {
    std::fs::create_dir_all(dir)?;
    let pending = store.outbox_pending()?;
    let ids: Vec<String> = pending.iter().map(|ev| ev.event_id.clone()).collect();
    for ev in &pending {
        let name = format!("{}.json", sanitize_event_id(&ev.event_id));
        let plain = serde_json::to_vec_pretty(ev)
            .map_err(|e| Error::Invalid(format!("cannot encode sync event: {e}")))?;
        let bytes = match key {
            Some(k) => encrypt_blob(&plain, k)?,
            None => plain,
        };
        if bytes.len() as u64 > MAX_MAILBOX_FILE_BYTES {
            return Err(Error::Invalid(format!(
                "sync event exceeds {MAX_MAILBOX_FILE_BYTES} bytes; shrink the memory body"
            )));
        }
        write_private_file(&dir.join(name), &bytes)?;
    }
    store.ack_outbox(&ids)?;
    Ok(pending.len())
}

/// Outcome of [`pull_apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct PullReport {
    pub seen: usize,
    pub applied: usize,
    /// Files skipped for exceeding [`MAX_MAILBOX_FILE_BYTES`]. Counted,
    /// never silent: with the push-side guard above, a nonzero count
    /// means a foreign or hand-planted file, and the CLI warns.
    pub skipped_over_budget: usize,
    /// Files that are not plaintext JSON and did not decrypt with the
    /// configured key (wrong key, or corruption). Counted so a wrong key
    /// is visible instead of silently skipping the whole mailbox (#115).
    pub skipped_undecryptable: usize,
    /// Events that decoded but failed validation (bad id, unknown op,
    /// empty body): skipped as poison and counted (#381).
    pub skipped_invalid: usize,
}

/// Read remote events from the mailbox dir and apply them. Skips our
/// own echo, already-seen, identical, symlinked, and over-budget
/// files; unparsable files are ignored.
pub fn pull_apply(store: &mut Store, dir: &Path) -> Result<PullReport, Error> {
    pull_apply_with_key(store, dir, None)
}

/// Like [`pull_apply`], but decrypt each event with `key` when set. A file
/// that does not decrypt is retried as plaintext JSON, so a mailbox written
/// before encryption still opens (#115).
pub fn pull_apply_with_key(
    store: &mut Store,
    dir: &Path,
    key: Option<&str>,
) -> Result<PullReport, Error> {
    let mut report = PullReport {
        seen: 0,
        applied: 0,
        skipped_over_budget: 0,
        skipped_undecryptable: 0,
        skipped_invalid: 0,
    };
    if !dir.exists() {
        return Ok(report);
    }
    let mut entries: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        // Never follow a swapped-in link out of the mailbox (fail
        // closed when metadata itself fails).
        if std::fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(true)
        {
            continue;
        }
        entries.push(path);
    }
    entries.sort();
    let mut total: u64 = 0;
    for path in entries {
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => continue,
        };
        if bytes.len() as u64 > MAX_MAILBOX_FILE_BYTES {
            report.skipped_over_budget += 1;
            continue;
        }
        total += bytes.len() as u64;
        if total > MAX_MAILBOX_TOTAL_BYTES {
            return Err(Error::Invalid(format!(
                "mailbox exceeds {MAX_MAILBOX_TOTAL_BYTES} bytes"
            )));
        }
        // A configured key applies to new files; a legacy plaintext event
        // still parses. Anything that is neither is counted, so a wrong key
        // cannot silently skip the whole mailbox.
        let plain = match key {
            Some(k) => match decrypt_blob(&bytes, k) {
                Ok(p) => Some(p),
                Err(_) if serde_json::from_slice::<SyncEvent>(&bytes).is_ok() => None,
                Err(_) => {
                    report.skipped_undecryptable += 1;
                    continue;
                }
            },
            None => None,
        };
        let json = plain.as_deref().unwrap_or(&bytes);
        let ev: SyncEvent = match serde_json::from_slice(json) {
            Ok(ev) => ev,
            Err(_) => continue,
        };
        report.seen += 1;
        match store.apply_remote_event(&ev) {
            Ok(true) => report.applied += 1,
            Ok(false) => {}
            // A malformed event skips as poison, as on the HTTP transport,
            // instead of wedging every later file behind it (#381);
            // storage failures still abort.
            Err(Error::Invalid(_)) => report.skipped_invalid += 1,
            Err(e) => return Err(e),
        }
    }
    Ok(report)
}

/// Outcome of [`sync_now`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SyncReport {
    pub pushed: usize,
    pub pulled: usize,
    pub applied: usize,
    pub skipped_over_budget: usize,
    pub skipped_undecryptable: usize,
    pub skipped_invalid: usize,
    pub mailbox: String,
}

/// Push origin events, then pull and apply remote ones.
pub fn sync_now(store: &mut Store, dir: &Path) -> Result<SyncReport, Error> {
    sync_now_with_key(store, dir, None)
}

/// Like [`sync_now`], threading an optional mailbox key so a `file://`
/// mailbox can be encrypted (#115).
pub fn sync_now_with_key(
    store: &mut Store,
    dir: &Path,
    key: Option<&str>,
) -> Result<SyncReport, Error> {
    let pushed = push_with_key(store, dir, key)?;
    let pull = pull_apply_with_key(store, dir, key)?;
    Ok(SyncReport {
        pushed,
        pulled: pull.seen,
        applied: pull.applied,
        skipped_over_budget: pull.skipped_over_budget,
        skipped_undecryptable: pull.skipped_undecryptable,
        skipped_invalid: pull.skipped_invalid,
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

/// Reassembly bound: a hostile snapshot dir must not OOM the reader.
/// Whole-DB snapshots are legitimately large, so this is generous.
pub const MAX_SNAPSHOT_BYTES: u64 = 256 * 1024 * 1024;

/// Write age-encrypted snapshot `bytes` to `out`: a single file when it
/// fits in [`SNAPSHOT_CHUNK_BYTES`], otherwise raw chunks named
/// `<out>.000`, `<out>.001`, ... [`read_snapshot`] reassembles either
/// layout from the same `out` base path.
///
/// `out` must be a plain file name: `..` components are refused so
/// chunks cannot escape the target dir. Switching layouts cleans up
/// the other layout's stale files (a smaller re-snapshot must not
/// leave chunks that corrupt the next reassembly).
pub fn write_snapshot(bytes: &[u8], out: &Path) -> Result<SnapshotReport, Error> {
    if out
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(Error::Invalid(format!(
            "snapshot --out must not contain `..`: {}",
            out.display()
        )));
    }
    if bytes.len() <= SNAPSHOT_CHUNK_BYTES {
        write_private_file(out, bytes)?;
        // A previous chunked layout would shadow this file on read.
        remove_chunks_from(out, 0);
        return Ok(SnapshotReport {
            out: out.display().to_string(),
            bytes: bytes.len(),
            chunks: 1,
        });
    }
    let mut chunks = 0usize;
    for (i, part) in bytes.chunks(SNAPSHOT_CHUNK_BYTES).enumerate() {
        write_private_file(&chunk_path(out, i), part)?;
        chunks += 1;
    }
    // A previous larger snapshot may have left higher chunks behind.
    remove_chunks_from(out, chunks);
    if out.exists() {
        let _ = std::fs::remove_file(out);
    }
    Ok(SnapshotReport {
        out: out.display().to_string(),
        bytes: bytes.len(),
        chunks,
    })
}

/// Delete `<base>.{n:03}` for n >= `from`, stopping at the first gap.
/// Only removes files no larger than a chunk we could have written:
/// a bigger same-named file is the user's, not stale layout.
fn remove_chunks_from(base: &Path, from: usize) {
    for i in from..from.saturating_add(1_000_000) {
        let path = chunk_path(base, i);
        let size = match std::fs::metadata(&path) {
            Ok(m) => m.len(),
            Err(_) => break,
        };
        if size as usize > SNAPSHOT_CHUNK_BYTES {
            break;
        }
        if std::fs::remove_file(&path).is_err() {
            break;
        }
    }
}

/// Read a snapshot written by [`write_snapshot`]: chunks `<base>.000`,
/// `<base>.001`, ... concatenated when the first chunk exists, else the
/// single file at `base`. Total size is capped at
/// [`MAX_SNAPSHOT_BYTES`].
pub fn read_snapshot(base: &Path) -> Result<Vec<u8>, Error> {
    if !chunk_path(base, 0).exists() {
        let meta = std::fs::metadata(base).map_err(Error::from)?;
        if meta.len() > MAX_SNAPSHOT_BYTES {
            return Err(Error::Invalid(format!(
                "snapshot exceeds {MAX_SNAPSHOT_BYTES} bytes"
            )));
        }
        return Ok(std::fs::read(base)?);
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    loop {
        let path = chunk_path(base, i);
        if !path.exists() {
            break;
        }
        let part = std::fs::read(&path)?;
        if out.len() as u64 + part.len() as u64 > MAX_SNAPSHOT_BYTES {
            return Err(Error::Invalid(format!(
                "snapshot exceeds {MAX_SNAPSHOT_BYTES} bytes"
            )));
        }
        out.extend(part);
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

    #[test]
    fn mint_secrets_are_256bit_random() {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
        let (t1, k1) = mint_secrets();
        let (t2, k2) = mint_secrets();
        for s in [&t1, &k1, &t2, &k2] {
            let bytes = B64.decode(s).expect("base64url token");
            assert_eq!(bytes.len(), 32, "each secret is 256 bits");
        }
        assert_ne!(t1, t2, "mints must differ");
        assert_ne!(k1, k2, "mints must differ");
    }

    #[test]
    fn snapshot_layout_switch_cleans_stale_files() {
        let dir = std::env::temp_dir().join(format!(
            "anamn-sync-snapstale-{}-{}.d",
            std::process::id(),
            "x"
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("snap.age");
        // Chunked first, then single: stale chunks must not shadow.
        let big: Vec<u8> = (0..(SNAPSHOT_CHUNK_BYTES + 7))
            .map(|i| (i % 251) as u8)
            .collect();
        assert_eq!(write_snapshot(&big, &base).unwrap().chunks, 2);
        let small = vec![9u8; 64];
        assert_eq!(write_snapshot(&small, &base).unwrap().chunks, 1);
        assert_eq!(read_snapshot(&base).unwrap(), small);
        // Back to chunked: the single file must not linger.
        assert_eq!(write_snapshot(&big, &base).unwrap().chunks, 2);
        assert!(!base.exists());
        assert_eq!(read_snapshot(&base).unwrap(), big);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn snapshot_out_refuses_parent_dir() {
        let evil = std::path::Path::new("/tmp/anamn-x/../evil.age");
        let err = write_snapshot(&[1u8; 8], evil).expect_err(".. must refuse");
        assert!(matches!(err, Error::Invalid(_)), "unexpected: {err}");
        assert!(!std::path::Path::new("/tmp/evil.age").exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_mailbox_dir_is_refused() {
        let dir = std::env::temp_dir().join(format!(
            "anamn-sync-symmail-{}-{}.d",
            std::process::id(),
            "x"
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let url = format!("file://{}", link.display());
        let err = mailbox_dir_from_url(&url).expect_err("symlink must refuse");
        assert!(matches!(err, Error::Invalid(_)), "unexpected: {err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
