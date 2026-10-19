//! `anamn sync ...` (P5a slice 4): status/on/off/now/invite/accept/enroll/
//! devices/revoke/snapshot/catch-up. Moved verbatim from `main.rs` (#103).

use anamn_core::portable;
use anamn_core::store::{Error, Store};

use crate::{Failure, SyncAction, emit, http_mailbox_creds};

/// Mailbox key for a `file://` mailbox: the stored key, else
/// `ANAMN_MAILBOX_KEY` so a runtime-only key encrypts too (#115).
fn file_mailbox_key(store: &Store) -> Result<Option<String>, Failure> {
    if let Some(k) = store.mailbox_key().map_err(Failure::new)? {
        return Ok(Some(k));
    }
    Ok(std::env::var("ANAMN_MAILBOX_KEY")
        .ok()
        .filter(|s| !s.is_empty()))
}

/// The `sync status --json` report, shared with the dash sync panel (#382).
/// Whether the mailbox credentials are present - never their values.
/// `sync on <url>` succeeds with no creds and only fails at the first sync,
/// so the state has to be visible here (P6g, #205).
pub(crate) fn status_report(store: &Store) -> Result<serde_json::Value, Failure> {
    let has_token = store.mailbox_token().map_err(Failure::new)?.is_some();
    let has_key = store.mailbox_key().map_err(Failure::new)?.is_some();
    let enabled = store.sync_enabled().map_err(Failure::new)?;
    let url = store.sync_url().map_err(Failure::new)?;
    // A file:// mailbox is a shared directory: it uses neither the
    // token nor the key, so "missing" would be misleading there.
    let creds = if url.as_deref().is_some_and(|u| u.starts_with("file://")) {
        // file:// needs no creds to work; a stored mailbox key just
        // encrypts the events it writes (#115).
        if has_key { "stored" } else { "not-required" }
    } else {
        // The payload key is what a device needs; the mailbox
        // bearer is the owner's credential and is optional (#272).
        match (has_token, has_key) {
            (_, true) => "stored",
            (true, false) => "partial",
            (false, false) => "missing",
        }
    };
    // Convergence, not just enablement (#176): every field is
    // local, so `sync status` still works offline.
    let conflicts_open = store.open_conflict_count().map_err(Failure::new)?;
    let last_sync_at = store.last_applied_at().map_err(Failure::new)?;
    let diverged_risk = store.local_only_change_count().map_err(Failure::new)? > 0;
    Ok(serde_json::json!({
        "device_id": store.device_id().map_err(Failure::new)?,
        "enabled": enabled,
        "url": url,
        "pending": store.outbox_pending().map_err(Failure::new)?.len(),
        "mailbox_creds": creds,
        "conflicts_open": conflicts_open,
        "last_sync_at": last_sync_at,
        "diverged_risk": diverged_risk,
    }))
}

/// The `sync devices --json` report, shared with the dash (#382): the
/// mailbox allowlist, which is a signed network call to the Worker. The note
/// is the human line for a mailbox in shared-token mode, empty otherwise.
pub(crate) fn roster_report(store: &Store) -> Result<(serde_json::Value, &'static str), Failure> {
    let (url, token) = http_mailbox_creds(store)?;
    let device = store.device_id().map_err(Failure::new)?;
    let secret = store.device_secret().map_err(Failure::new)?;
    Ok(
        match anamn_sync::mailbox_membership(&url, token.as_deref(), &device, &secret)
            .map_err(Failure::new)?
        {
            anamn_sync::MailboxMembership::Legacy => (
                serde_json::json!({"mode": "shared-token", "devices": []}),
                "shared-token mode (pre-P7 worker or empty allowlist)",
            ),
            anamn_sync::MailboxMembership::Open => (
                serde_json::json!({"mode": "shared-token", "devices": []}),
                "shared-token mode (allowlist empty; enroll to activate)",
            ),
            anamn_sync::MailboxMembership::Active { members } => (
                serde_json::json!({"mode": "allowlist", "devices": members}),
                "",
            ),
        },
    )
}

/// Run a sync action. The action arrives by value, exactly as the
/// dispatch arm owned it, so no borrow semantics change in the move.
pub fn run(store: &mut Store, action: SyncAction, json: bool) -> Result<(), Failure> {
    match action {
        SyncAction::Status => {
            let report = status_report(store)?;
            emit(json, &report, |r| {
                // Point at `sync invite` only where it can actually help:
                // an enabled http(s) mailbox with credentials missing.
                // `sync invite` refuses a file:// URL, and with no mailbox
                // there is nothing to invite.
                let needs_invite = r["enabled"] == true
                    && (r["mailbox_creds"] == "missing" || r["mailbox_creds"] == "partial")
                    && r["url"].as_str().is_some_and(|u| u.starts_with("http"));
                let hint = if needs_invite {
                    " (run `anamn sync invite` on the device that has the store)".to_string()
                } else {
                    String::new()
                };
                format!(
                    "device: {}\nenabled: {}\nurl: {}\npending: {}\nmailbox creds: {}{}\nconflicts: {}\nlast sync: {}\ndiverged: {}",
                    r["device_id"].as_str().unwrap_or("?"),
                    r["enabled"],
                    r["url"].as_str().unwrap_or("(none)"),
                    r["pending"],
                    r["mailbox_creds"].as_str().unwrap_or("?"),
                    hint,
                    r["conflicts_open"],
                    if r["last_sync_at"].is_null() {
                        "never".to_string()
                    } else {
                        r["last_sync_at"].to_string()
                    },
                    if r["diverged_risk"] == true {
                        "yes"
                    } else {
                        "no"
                    }
                )
            });
        }
        SyncAction::On { url } => {
            if !anamn_sync::sync_allowed() {
                return Err(Failure {
                    code: "unsupported".to_string(),
                    message: "unsupported: sync on is refused on Windows (local-only there)"
                        .to_string(),
                });
            }
            if anamn_sync::is_http_url(&url) {
                if !anamn_sync::tls_or_loopback(&url) {
                    return Err(Failure::new(Error::SyncBadUrl(
                        "refuse HTTP (non-loopback); use https://".to_string(),
                    )));
                }
                let token = std::env::var("ANAMN_MAILBOX_TOKEN")
                    .ok()
                    .filter(|s| !s.is_empty());
                let key = std::env::var("ANAMN_MAILBOX_KEY")
                    .ok()
                    .filter(|s| !s.is_empty());
                match (&token, &key) {
                    (Some(_), Some(_)) | (None, None) => {}
                    _ => {
                        return Err(Failure::new(Error::SyncCredentials(
                            "set both ANAMN_MAILBOX_TOKEN and ANAMN_MAILBOX_KEY, or neither"
                                .to_string(),
                        )));
                    }
                }
                store.set_sync_url(&url).map_err(Failure::new)?;
                if let (Some(t), Some(k)) = (token, key) {
                    store.set_mailbox_creds(&t, &k).map_err(Failure::new)?;
                }
            } else {
                let dir = anamn_sync::mailbox_dir_from_url(&url).map_err(Failure::new)?;
                std::fs::create_dir_all(&dir)
                    .map_err(Error::from)
                    .map_err(Failure::new)?;
                // A file:// mailbox needs no credentials to work, but a
                // mailbox key encrypts the events it writes (#115). There
                // is no token role here, so the key alone is enough.
                if let Some(k) = std::env::var("ANAMN_MAILBOX_KEY")
                    .ok()
                    .filter(|s| !s.is_empty())
                {
                    store.set_mailbox_key(&k).map_err(Failure::new)?;
                }
                store.set_sync_url(&url).map_err(Failure::new)?;
            }
            store.set_sync_enabled(true).map_err(Failure::new)?;
            let report = serde_json::json!({"enabled": true, "url": url});
            emit(json, &report, |_| format!("sync on {url}"));
        }
        SyncAction::Off => {
            store.set_sync_enabled(false).map_err(Failure::new)?;
            let report = serde_json::json!({
                "enabled": false,
                "url": store.sync_url().map_err(Failure::new)?,
            });
            emit(json, &report, |_| "sync off".to_string());
        }
        SyncAction::Now => match sync_once(store, &mut |w| eprintln!("anamn: warning: {w}"))? {
            SyncRound::Http(report) => emit(json, &report, |r| {
                format!(
                    "sync now: pushed {} pulled {} applied {} skipped {} ({})",
                    r["pushed"],
                    r["pulled"],
                    r["applied"],
                    r["skipped"],
                    r["mailbox"].as_str().unwrap_or_default()
                )
            }),
            SyncRound::File(report) => emit(json, &report, |r| {
                format!(
                    "sync now: pushed {} pulled {} applied {} skipped_over_budget {} undecryptable {} ({})",
                    r.pushed,
                    r.pulled,
                    r.applied,
                    r.skipped_over_budget,
                    r.skipped_undecryptable,
                    r.mailbox
                )
            }),
        },
        SyncAction::Invite { for_device } => {
            let (invite, url) = mint_invite_string(store, for_device.as_deref())?;
            // Secret channel (#79, #97): the invite carries the mailbox
            // key (the payload key — never a credential since #272), so it
            // goes to stderr (visible in a terminal, never in a piped log).
            // Stdout keeps a redacted pointer under the existing `invite`
            // key.
            eprintln!("{invite}");
            let report = serde_json::json!({"invite": "redacted: see stderr", "url": url});
            emit(json, &report, |r| {
                format!(
                    "invite for {} written to stderr (never stdout)",
                    r["url"].as_str().unwrap_or("?")
                )
            });
        }
        SyncAction::Accept { invite } => {
            if !anamn_sync::sync_allowed() {
                return Err(Failure {
                    code: "unsupported".to_string(),
                    message: "unsupported: sync is refused on Windows".to_string(),
                });
            }
            // `-` reads it from stdin (#384), so `accept - < FILE` keeps the
            // mailbox key out of argv, where other local users can see it.
            let invite = if invite == "-" {
                let mut line = String::new();
                std::io::stdin().read_line(&mut line).map_err(|e| Failure {
                    code: "io-error".to_string(),
                    message: format!("io error: reading the invite from stdin: {e}"),
                })?;
                line.trim().to_string()
            } else {
                invite
            };
            let inv = anamn_sync::parse_invite(&invite).map_err(Failure::new)?;
            let own = store.device_id().map_err(Failure::new)?;
            let secret = store.device_secret().map_err(Failure::new)?;
            // A v3 invite carries no credential (that is the point of #272):
            // the nonce is what admits this device, and it then signs with
            // the write key it generates itself. A legacy v1/v2 string still
            // embeds the credential it was minted with, and that is what
            // enrolls on an empty allowlist.
            let bearer = inv.token.as_deref();
            // Enroll first, then probe. On an active allowlist the roster and
            // the probe both need this device's signature, which it cannot
            // give until it is enrolled — so a pre-flight membership check
            // would just 403. Enrolling touches no local state, so a bad
            // invite still destroys nothing (a 404 here means a pre-P7
            // Worker: shared-token mode, nothing to enroll).
            let mut enrolled_now = false;
            match anamn_sync::mailbox_membership(&inv.url, bearer, &own, &secret) {
                // Pre-P7 worker: no registry route at all.
                Ok(anamn_sync::MailboxMembership::Legacy) => {}
                Ok(_) => {
                    enrolled_now = anamn_sync::enroll_device(
                        &inv.url,
                        bearer,
                        &own,
                        &secret,
                        inv.nonce.as_deref(),
                    )
                    .map_err(Failure::new)?;
                }
                // An active allowlist refuses the roster to a device it does
                // not know (403): that is exactly the joiner's case, and the
                // enroll below is what fixes it.
                Err(Error::SyncForbidden(_)) => {
                    enrolled_now = anamn_sync::enroll_device(
                        &inv.url,
                        bearer,
                        &own,
                        &secret,
                        inv.nonce.as_deref(),
                    )
                    .map_err(Failure::new)?;
                }
                // Preserve the structured sync code (401/429/network map to
                // sync-* via error_code()).
                Err(e) => {
                    return Err(Failure::new(e));
                }
            }
            // Probe first: a bad invite must not destroy working creds.
            // Identify and sign as this device: an active allowlist refuses
            // an unsigned pull.
            anamn_sync::probe_mailbox_as(&inv.url, bearer, &own, &secret).map_err(Failure::new)?;
            // silently skip the new mailbox's early rows.
            let epoch_changed = store.sync_url().map_err(Failure::new)?.as_deref()
                != Some(inv.url.as_str())
                || store.mailbox_key().map_err(Failure::new)?.as_deref() != Some(inv.key.as_str());
            store.set_sync_url(&inv.url).map_err(Failure::new)?;
            match store.mailbox_token().map_err(Failure::new)? {
                // A credential this store already held is the owner's (its own
                // box, or `sync on` with ANAMN_MAILBOX_TOKEN): keep it.
                Some(t) => store
                    .set_mailbox_creds(&t, &inv.key)
                    .map_err(Failure::new)?,
                // Otherwise store the mailbox key only. A credential an invite
                // carried was used to enroll above and is **not** kept: from
                // here this device's credential is its own write key, which is
                // never stored as — or sent as — a bearer (#272 findings 3b/6).
                None => store.set_mailbox_key(&inv.key).map_err(Failure::new)?,
            }
            if epoch_changed {
                store.set_pull_seq(0).map_err(Failure::new)?;
            }
            store.set_sync_enabled(true).map_err(Failure::new)?;
            let report = serde_json::json!({
                "enabled": true,
                "url": inv.url,
                "watermark_reset": epoch_changed,
                "enrolled": enrolled_now,
            });
            emit(json, &report, |_| format!("sync accepted {}", inv.url));
        }
        SyncAction::Enroll => {
            let (url, token) = http_mailbox_creds(store)?;
            let device = store.device_id().map_err(Failure::new)?;
            let secret = store.device_secret().map_err(Failure::new)?;
            // On an empty allowlist the Bearer bootstraps this device; once
            // the allowlist is active the Worker wants this device's own
            // signature, and a keyless device is told to get an invite
            // (#272).
            let fresh = anamn_sync::enroll_device(&url, token.as_deref(), &device, &secret, None)
                .map_err(Failure::new)?;
            let report = serde_json::json!({"device_id": device, "enrolled": fresh});
            emit(json, &report, |_| {
                if fresh {
                    format!("enrolled {device} (allowlist now enforced)")
                } else {
                    format!("{device} already enrolled")
                }
            });
        }
        SyncAction::Devices => {
            let (report, note) = roster_report(store)?;
            emit(json, &report, |r| {
                if !note.is_empty() {
                    return note.to_string();
                }
                r["devices"]
                    .as_array()
                    .map(|ds| {
                        ds.iter()
                            .filter_map(|d| d.as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default()
            });
        }
        SyncAction::Revoke {
            device_id,
            reopen_bootstrap,
        } => {
            let (report, done) = revoke_report(store, &device_id, reopen_bootstrap)?;
            emit(json, &report, |_| {
                let mut line = if done.revoked {
                    format!("revoked {device_id}")
                } else {
                    format!("{device_id} was not enrolled")
                };
                // Retiring the last device reopens the mailbox for any
                // Bearer; say so in the Worker's own words (#272).
                if let Some(note) = &done.note {
                    line.push('\n');
                    line.push_str(note);
                } else if done.mailbox_mode.as_deref() == Some("bootstrap") {
                    line.push_str("\nthe allowlist is empty: the mailbox is back to legacy bearer-only mode (any Bearer can read and prune); enroll a device to activate enforcement again");
                }
                line
            });
        }
        SyncAction::Snapshot { out } => {
            let passphrase = portable::export_passphrase().map_err(Failure::new)?;
            let bytes = portable::export_encrypted(store, &passphrase).map_err(Failure::new)?;
            let report = anamn_sync::write_snapshot(&bytes, &out).map_err(Failure::new)?;
            emit(json, &report, |r| {
                format!(
                    "snapshot {} ({} bytes, {} chunk{})",
                    r.out,
                    r.bytes,
                    r.chunks,
                    if r.chunks == 1 { "" } else { "s" }
                )
            });
        }
        SyncAction::CatchUp { from, mailbox } => {
            // Snapshot OUR queued rows before the import: import_bytes
            // replays through remember (queueing borrowed rows), so ack
            // only the rows the import added — never our own earlier
            // rows, which still need pushing.
            let before: std::collections::HashSet<String> = store
                .outbox_pending()
                .map_err(Failure::new)?
                .into_iter()
                .map(|ev| ev.event_id)
                .collect();
            let bytes = anamn_sync::read_snapshot(&from).map_err(Failure::new)?;
            // Snapshots are always age-encrypted; accept the dedicated
            // export passphrase or the DB key, so a snapshot written
            // before the domains were separated still opens (P5d).
            let import = portable::import_bytes_with(
                store,
                &bytes,
                &portable::export_passphrase_candidates(),
            )
            .map_err(Failure::new)?;
            let borrowed: Vec<String> = store
                .outbox_pending()
                .map_err(Failure::new)?
                .into_iter()
                .map(|ev| ev.event_id)
                .filter(|id| !before.contains(id))
                .collect();
            store.ack_outbox(&borrowed).map_err(Failure::new)?;
            if let Some(url) = mailbox {
                if anamn_sync::is_http_url(&url) {
                    if !anamn_sync::tls_or_loopback(&url) {
                        return Err(Failure::new(Error::SyncBadUrl(
                            "refuse HTTP (non-loopback); use https://".to_string(),
                        )));
                    }
                    store.set_sync_url(&url).map_err(Failure::new)?;
                    store.set_sync_enabled(true).map_err(Failure::new)?;
                    // Same trust as accept: the bearer token is in hand
                    // (stored or env), so join active allowlists before
                    // the import — a later 403 would leave a half
                    // catch-up that conflicts on retry.
                    let token = store
                        .mailbox_token()
                        .map_err(Failure::new)?
                        .ok_or_else(|| {
                            Failure::new(Error::SyncCredentials(
                                "missing mailbox token (sync accept or ANAMN_MAILBOX_TOKEN)"
                                    .to_string(),
                            ))
                        })?;
                    let device = store.device_id().map_err(Failure::new)?;
                    let secret = store.device_secret().map_err(Failure::new)?;
                    if matches!(
                        anamn_sync::mailbox_membership(&url, Some(&token), &device, &secret)
                            .map_err(Failure::new)?,
                        anamn_sync::MailboxMembership::Active { .. }
                    ) {
                        anamn_sync::enroll_device(&url, Some(&token), &device, &secret, None)
                            .map_err(Failure::new)?;
                    }
                } else {
                    let dir = anamn_sync::mailbox_dir_from_url(&url).map_err(Failure::new)?;
                    std::fs::create_dir_all(&dir)
                        .map_err(Error::from)
                        .map_err(Failure::new)?;
                    store.set_sync_url(&url).map_err(Failure::new)?;
                    store.set_sync_enabled(true).map_err(Failure::new)?;
                }
            }
            // Mailbox tail: stored URL when sync is on, else nothing.
            // HTTP tails need the mailbox key (invite-accept first, or
            // ANAMN_MAILBOX_KEY); without it we stop after the import
            // instead of failing the whole catch-up.
            let pull = match store.sync_url().map_err(Failure::new)? {
                Some(url)
                    if store.sync_enabled().map_err(Failure::new)?
                        && anamn_sync::is_http_url(&url) =>
                {
                    let token = store
                        .mailbox_token()
                        .map_err(Failure::new)?
                        .ok_or_else(|| {
                            Failure::new(Error::SyncCredentials(
                                "missing mailbox token (sync accept or ANAMN_MAILBOX_TOKEN)"
                                    .to_string(),
                            ))
                        })?;
                    let key = store.mailbox_key().map_err(Failure::new)?.ok_or_else(|| {
                        Failure::new(Error::SyncCredentials(
                            "missing mailbox key (sync accept or ANAMN_MAILBOX_KEY)".to_string(),
                        ))
                    })?;
                    let (pulled, applied, skipped) =
                        anamn_sync::http_pull_apply(store, &url, Some(&token), &key)
                            .map_err(Failure::new)?;
                    anamn_sync::PullReport {
                        seen: pulled,
                        applied,
                        skipped_over_budget: 0,
                        skipped_undecryptable: skipped,
                        skipped_invalid: 0,
                    }
                }
                Some(url) if store.sync_enabled().map_err(Failure::new)? => {
                    let dir = anamn_sync::mailbox_dir_from_url(&url).map_err(Failure::new)?;
                    let key = file_mailbox_key(store)?;
                    anamn_sync::pull_apply_with_key(store, &dir, key.as_deref())
                        .map_err(Failure::new)?
                }
                _ => anamn_sync::PullReport {
                    seen: 0,
                    applied: 0,
                    skipped_over_budget: 0,
                    skipped_undecryptable: 0,
                    skipped_invalid: 0,
                },
            };
            if pull.skipped_over_budget > 0 {
                eprintln!(
                    "anamn: warning: {} tail row(s) skipped for exceeding {} bytes",
                    pull.skipped_over_budget,
                    anamn_sync::MAX_MAILBOX_FILE_BYTES
                );
            }
            if pull.skipped_undecryptable > 0 {
                eprintln!(
                    "anamn: warning: {} tail row(s) did not decrypt; every device needs the same ANAMN_MAILBOX_KEY (#115)",
                    pull.skipped_undecryptable
                );
            }
            let report = serde_json::json!({
                "imported": import.imported,
                "conflicts": import.conflicts,
                "pulled": pull.seen,
                "applied": pull.applied,
                "skipped_over_budget": pull.skipped_over_budget,
            });
            emit(json, &report, |_| {
                format!(
                    "catch-up: imported {} conflicts {} pulled {} applied {} skipped_over_budget {}",
                    import.imported,
                    import.conflicts,
                    pull.seen,
                    pull.applied,
                    pull.skipped_over_budget
                )
            });
        }
    }
    Ok(())
}

/// What one `sync now` round reports: the HTTP mailbox's counts, or the
/// file mailbox's own report.
pub(crate) enum SyncRound {
    Http(serde_json::Value),
    File(anamn_sync::SyncReport),
}

impl SyncRound {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        match self {
            SyncRound::Http(v) => v.clone(),
            SyncRound::File(r) => serde_json::json!(r),
        }
    }
}

/// One push/pull round with the configured mailbox, handing each warning
/// to `warn` when it arises. `sync now` prints them; `hook settle` (A4)
/// keeps them in its report.
pub(crate) fn sync_once(
    store: &mut Store,
    warn: &mut dyn FnMut(String),
) -> Result<SyncRound, Failure> {
    let url = store.sync_url().map_err(Failure::new)?;
    let Some(url) = url else {
        return Err(Failure::new(Error::SyncNotOn(
            "sync is not on (run: anamn sync on … or sync accept)".to_string(),
        )));
    };
    if !store.sync_enabled().map_err(Failure::new)? {
        return Err(Failure::new(Error::SyncOff("sync is off".to_string())));
    }
    if anamn_sync::is_http_url(&url) {
        // A device's own write key signs every request; the bearer
        // is optional and only the owner's (#272).
        let token = store.mailbox_token().map_err(Failure::new)?;
        let key = store.mailbox_key().map_err(Failure::new)?.ok_or_else(|| {
            Failure::new(Error::SyncCredentials(
                "missing mailbox key (sync accept or ANAMN_MAILBOX_KEY)".to_string(),
            ))
        })?;
        let (pushed, pulled, applied, skipped) =
            anamn_sync::http_sync_now(store, &url, token.as_deref(), &key).map_err(Failure::new)?;
        return Ok(SyncRound::Http(serde_json::json!({
            "pushed": pushed,
            "pulled": pulled,
            "applied": applied,
            "skipped": skipped,
            "mailbox": url,
        })));
    }
    let dir = anamn_sync::mailbox_dir_from_url(&url).map_err(Failure::new)?;
    let key = file_mailbox_key(store)?;
    if key.is_none() {
        warn(
            "file:// mailbox events are unencrypted on disk; set ANAMN_MAILBOX_KEY on every device to encrypt them (#115)"
                .to_string(),
        );
    }
    let report =
        anamn_sync::sync_now_with_key(store, &dir, key.as_deref()).map_err(Failure::new)?;
    if report.skipped_over_budget > 0 {
        warn(format!(
            "{} mailbox file(s) skipped for exceeding {} bytes",
            report.skipped_over_budget,
            anamn_sync::MAX_MAILBOX_FILE_BYTES
        ));
    }
    if report.skipped_undecryptable > 0 {
        warn(format!(
            "{} mailbox file(s) did not decrypt; every device needs the same ANAMN_MAILBOX_KEY (#115)",
            report.skipped_undecryptable
        ));
    }
    if report.skipped_invalid > 0 {
        warn(format!(
            "{} mailbox event(s) skipped as malformed (bad id, unknown op, or empty body)",
            report.skipped_invalid
        ));
    }
    Ok(SyncRound::File(report))
}

/// Mint an invite for `for_device` (empty: any device) and return it with
/// the mailbox URL. The string holds the mailbox key: callers send it to
/// stderr (`sync invite`) or a `0600` file (the dash, #384), never stdout.
pub(crate) fn mint_invite_string(
    store: &mut Store,
    for_device: Option<&str>,
) -> Result<(String, String), Failure> {
    let url = store.sync_url().map_err(Failure::new)?.ok_or_else(|| {
        Failure::new(Error::SyncNotOn(
            "set a Worker URL first (anamn sync on https://…)".to_string(),
        ))
    })?;
    if !anamn_sync::is_http_url(&url) {
        return Err(Failure::new(Error::SyncBadUrl(
            "invite requires an http(s) mailbox URL".to_string(),
        )));
    }
    let (token, key) = match (
        store.mailbox_token().map_err(Failure::new)?,
        store.mailbox_key().map_err(Failure::new)?,
    ) {
        (Some(t), Some(k)) => (t, k),
        _ => {
            let (t, k) = anamn_sync::mint_secrets();
            store.set_mailbox_creds(&t, &k).map_err(Failure::new)?;
            (t, k)
        }
    };
    let device = store.device_id().map_err(Failure::new)?;
    let secret = store.device_secret().map_err(Failure::new)?;
    // The invite is always the v3 form: url, mailbox key and a
    // one-time nonce, and **no credential** (#272). A v1/v2 string
    // would hand this device's bearer — the owner credential on an
    // empty allowlist — to whoever receives it.
    let target = for_device.filter(|t| !t.is_empty());
    let nonce = match anamn_sync::mailbox_membership(&url, Some(&token), &device, &secret) {
        // This device is a keeper: it mints on its own signature, so
        // a revoked device cannot invite itself back in.
        Ok(anamn_sync::MailboxMembership::Active { members })
            if members.iter().any(|m| m == &device) =>
        {
            anamn_sync::mint_invite(&url, &device, &secret, target)
                .map_err(Failure::new)?
                .0
        }
        // A pre-P7 Worker has no invites route at all: nothing can be
        // minted, and handing out a credential instead is not an
        // option (#272 finding 3a).
        Ok(anamn_sync::MailboxMembership::Legacy) => {
            return Err(Failure {
                code: "sync-forbidden".to_string(),
                message: "invite: this mailbox is a pre-P7 Worker with no invite route; deploy the current `sync-worker/`, then re-run".to_string(),
            });
        }
        // An active allowlist this device is not on (or a member
        // with no key it can sign with), or an empty allowlist: mint
        // with the owner credential. On an empty mailbox that is the
        // only credential there is, and it is what makes the first
        // invite possible without putting a credential in the string.
        Ok(_) | Err(Error::SyncForbidden(_)) => {
            anamn_sync::mint_invite_admin(&url, &token, target)
                .map_err(Failure::new)?
                .0
        }
        // Unreachable, or a refusal that is not about this device:
        // no invite can be minted, and a credential must not be
        // printed blind.
        Err(e) => {
            return Err(Failure {
                code: anamn_core::store::error_code(&e).to_string(),
                message: format!(
                    "invite: the mailbox did not answer its device roster ({e}); re-run once it answers"
                ),
            });
        }
    };
    Ok((anamn_sync::format_invite_nonce(&url, &key, &nonce), url))
}

/// Revoke `device_id` from the mailbox allowlist, shared with the dash
/// (#384). Without `reopen` the Worker refuses to remove the last device.
pub(crate) fn revoke_report(
    store: &Store,
    device_id: &str,
    reopen: bool,
) -> Result<(serde_json::Value, anamn_sync::RevokeReport), Failure> {
    let (url, token) = http_mailbox_creds(store)?;
    let caller = store.device_id().map_err(Failure::new)?;
    let secret = store.device_secret().map_err(Failure::new)?;
    let done =
        anamn_sync::revoke_device(&url, token.as_deref(), &caller, &secret, device_id, reopen)
            .map_err(Failure::new)?;
    let report = serde_json::json!({
        "device_id": device_id,
        "revoked": done.revoked,
        "mailbox_mode": done.mailbox_mode,
    });
    Ok((report, done))
}
