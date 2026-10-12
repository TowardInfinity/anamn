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

/// Run a sync action. The action arrives by value, exactly as the
/// dispatch arm owned it, so no borrow semantics change in the move.
pub fn run(store: &mut Store, action: SyncAction, json: bool) -> Result<(), Failure> {
    match action {
        SyncAction::Status => {
            // Whether the mailbox credentials are present - never their
            // values. `sync on <url>` succeeds with no creds and only fails
            // at the first sync, so the state has to be visible here
            // (P6g, #205).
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
                match (has_token, has_key) {
                    (true, true) => "stored",
                    (false, false) => "missing",
                    _ => "partial",
                }
            };
            // Convergence, not just enablement (#176): every field is
            // local, so `sync status` still works offline.
            let conflicts_open = store.open_conflict_count().map_err(Failure::new)?;
            let last_sync_at = store.last_applied_at().map_err(Failure::new)?;
            let diverged_risk = store.local_only_change_count().map_err(Failure::new)? > 0;
            let report = serde_json::json!({
                "device_id": store.device_id().map_err(Failure::new)?,
                "enabled": enabled,
                "url": url,
                "pending": store.outbox_pending().map_err(Failure::new)?.len(),
                "mailbox_creds": creds,
                "conflicts_open": conflicts_open,
                "last_sync_at": last_sync_at,
                "diverged_risk": diverged_risk,
            });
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
        SyncAction::Now => {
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
                let (pushed, pulled, applied, skipped) =
                    anamn_sync::http_sync_now(store, &url, &token, &key).map_err(Failure::new)?;
                let report = serde_json::json!({
                    "pushed": pushed,
                    "pulled": pulled,
                    "applied": applied,
                    "skipped": skipped,
                    "mailbox": url,
                });
                emit(json, &report, |r| {
                    format!(
                        "sync now: pushed {} pulled {} applied {} skipped {} ({})",
                        r["pushed"], r["pulled"], r["applied"], r["skipped"], url
                    )
                });
            } else {
                let dir = anamn_sync::mailbox_dir_from_url(&url).map_err(Failure::new)?;
                let key = file_mailbox_key(store)?;
                if key.is_none() {
                    eprintln!(
                        "anamn: warning: file:// mailbox events are unencrypted on disk; set ANAMN_MAILBOX_KEY on every device to encrypt them (#115)"
                    );
                }
                let report = anamn_sync::sync_now_with_key(store, &dir, key.as_deref())
                    .map_err(Failure::new)?;
                if report.skipped_over_budget > 0 {
                    eprintln!(
                        "anamn: warning: {} mailbox file(s) skipped for exceeding {} bytes",
                        report.skipped_over_budget,
                        anamn_sync::MAX_MAILBOX_FILE_BYTES
                    );
                }
                if report.skipped_undecryptable > 0 {
                    eprintln!(
                        "anamn: warning: {} mailbox file(s) did not decrypt; every device needs the same ANAMN_MAILBOX_KEY (#115)",
                        report.skipped_undecryptable
                    );
                }
                emit(json, &report, |r| {
                    format!(
                        "sync now: pushed {} pulled {} applied {} skipped_over_budget {} undecryptable {} ({})",
                        r.pushed,
                        r.pulled,
                        r.applied,
                        r.skipped_over_budget,
                        r.skipped_undecryptable,
                        r.mailbox
                    )
                });
            }
        }
        SyncAction::Invite => {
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
            // On an active allowlist an invite carries a one-time nonce
            // minted by this (enrolled) device, so a revoked device cannot
            // re-enroll itself. On an empty one the joiner self-enrolls,
            // so a v1 invite is enough (#107).
            let nonce = match anamn_sync::mailbox_membership(&url, &token) {
                Ok(anamn_sync::MailboxMembership::Active { members }) => {
                    let device = store.device_id().map_err(Failure::new)?;
                    if !members.iter().any(|m| m == &device) {
                        return Err(Failure::new(Error::SyncForbidden(
                            "invite: this device is not enrolled on an active allowlist; ask a keeper for one"
                                .to_string(),
                        )));
                    }
                    let secret = store.device_secret().map_err(Failure::new)?;
                    let (nonce, _expires) = anamn_sync::mint_invite(&url, &token, &device, &secret)
                        .map_err(Failure::new)?;
                    Some(nonce)
                }
                Ok(_) => None,
                // Unreachable or pre-P7 mailbox: fall back to a v1 invite
                // so an offline handoff still works, and warn — a joiner on
                // an active allowlist will need a keeper invite instead.
                Err(_) => {
                    eprintln!(
                        "anamn: warning: mailbox unreachable; printing a v1 invite (on an active allowlist the joiner will be refused; re-run when the mailbox answers)"
                    );
                    None
                }
            };
            let invite = anamn_sync::format_invite(&url, &token, &key, nonce.as_deref());
            // Secret channel (#79, #97): the invite carries the
            // mailbox token + box key, so it goes to stderr (visible
            // in a terminal, never in a piped log). Stdout keeps a
            // redacted pointer under the existing `invite` key.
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
            let inv = anamn_sync::parse_invite(&invite).map_err(Failure::new)?;
            // Membership first (404-tolerant for pre-P7 workers): on an
            // active allowlist the probe pull would 403, so enroll this
            // device (token in hand = owner trust) before probing.
            // Enrolling touches no local state: a bad invite still
            // destroys nothing.
            let mut enrolled_now = false;
            match anamn_sync::mailbox_membership(&inv.url, &inv.token) {
                Ok(anamn_sync::MailboxMembership::Active { members }) => {
                    let device = store.device_id().map_err(Failure::new)?;
                    if !members.iter().any(|m| m == &device) {
                        let secret = store.device_secret().map_err(Failure::new)?;
                        anamn_sync::enroll_device(
                            &inv.url,
                            &inv.token,
                            &device,
                            &secret,
                            inv.nonce.as_deref(),
                        )
                        .map_err(Failure::new)?;
                        enrolled_now = true;
                    }
                }
                Ok(_) => {}
                // Preserve the structured sync code (401/403/429/
                // network map to sync-* via error_code()).
                Err(e) => {
                    return Err(Failure::new(e));
                }
            }
            // Probe first: a bad invite must not destroy working creds.
            // Identify as this device: anonymous pulls 403 on active
            // allowlists (we enrolled above when needed).
            let own = store.device_id().map_err(Failure::new)?;
            anamn_sync::probe_mailbox_as(&inv.url, &inv.token, &own).map_err(Failure::new)?;
            // silently skip the new mailbox's early rows.
            let epoch_changed = store.sync_url().map_err(Failure::new)?.as_deref()
                != Some(inv.url.as_str())
                || store.mailbox_key().map_err(Failure::new)?.as_deref() != Some(inv.key.as_str());
            store.set_sync_url(&inv.url).map_err(Failure::new)?;
            store
                .set_mailbox_creds(&inv.token, &inv.key)
                .map_err(Failure::new)?;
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
            let fresh = anamn_sync::enroll_device(&url, &token, &device, &secret, None)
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
            let (url, token) = http_mailbox_creds(store)?;
            match anamn_sync::mailbox_membership(&url, &token).map_err(Failure::new)? {
                anamn_sync::MailboxMembership::Legacy => {
                    let report = serde_json::json!({"mode": "shared-token", "devices": []});
                    emit(json, &report, |_| {
                        "shared-token mode (pre-P7 worker or empty allowlist)".to_string()
                    });
                }
                anamn_sync::MailboxMembership::Open => {
                    let report = serde_json::json!({"mode": "shared-token", "devices": []});
                    emit(json, &report, |_| {
                        "shared-token mode (allowlist empty; enroll to activate)".to_string()
                    });
                }
                anamn_sync::MailboxMembership::Active { members } => {
                    let report = serde_json::json!({"mode": "allowlist", "devices": members});
                    emit(json, &report, |r| {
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
            }
        }
        SyncAction::Revoke { device_id } => {
            let (url, token) = http_mailbox_creds(store)?;
            let caller = store.device_id().map_err(Failure::new)?;
            let secret = store.device_secret().map_err(Failure::new)?;
            let removed = anamn_sync::revoke_device(&url, &token, &caller, &secret, &device_id)
                .map_err(Failure::new)?;
            let report = serde_json::json!({"device_id": device_id, "revoked": removed});
            emit(json, &report, |_| {
                if removed {
                    format!("revoked {device_id}")
                } else {
                    format!("{device_id} was not enrolled")
                }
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
                    if matches!(
                        anamn_sync::mailbox_membership(&url, &token).map_err(Failure::new)?,
                        anamn_sync::MailboxMembership::Active { .. }
                    ) {
                        let device = store.device_id().map_err(Failure::new)?;
                        let secret = store.device_secret().map_err(Failure::new)?;
                        anamn_sync::enroll_device(&url, &token, &device, &secret, None)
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
                        anamn_sync::http_pull_apply(store, &url, &token, &key)
                            .map_err(Failure::new)?;
                    anamn_sync::PullReport {
                        seen: pulled,
                        applied,
                        skipped_over_budget: 0,
                        skipped_undecryptable: skipped,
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
