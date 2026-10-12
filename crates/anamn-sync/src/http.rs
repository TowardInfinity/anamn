//! HTTPS mailbox client (WP6b). Worker sees Bearer token + ciphertext only.

use anamn_core::portable::{decrypt_blob, encrypt_blob};
use anamn_core::store::{now_secs, Error, Store, SyncEvent};
use base64::{
    engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL},
    Engine,
};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Pasteable pairing string. v1 is `anamn-sync:1|<url>|<token>|<key>`;
/// v2 adds a one-time enrollment nonce
/// (`anamn-sync:2|<url>|<token>|<key>|<nonce>`) so an active allowlist can
/// admit a device without letting a revoked one re-enroll itself (#107).
#[derive(Clone, PartialEq, Eq)]
pub struct Invite {
    pub url: String,
    pub token: String,
    pub key: String,
    /// Present on a v2 invite: a keeper-minted, single-use enrollment nonce.
    pub nonce: Option<String>,
}

impl std::fmt::Debug for Invite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Invite")
            .field("url", &self.url)
            .field("token", &"…")
            .field("key", &"…")
            .finish()
    }
}

/// True for `http://` or `https://` mailbox URLs.
pub fn is_http_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// `https://` always. `http://` only if the host is exactly loopback (no
/// prefix tricks, no userinfo). Bearer tokens must not traverse cleartext
/// to a remote host.
pub fn tls_or_loopback(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("https://") {
        return true;
    }
    let Some(rest) = lower.strip_prefix("http://") else {
        return false;
    };
    if rest.contains('@') {
        return false;
    }
    let hostport = rest.split('/').next().unwrap_or("");
    let host = if let Some(inner) = hostport.strip_prefix('[') {
        inner.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// Mint a Bearer token and a payload key: 32 CSPRNG bytes each,
/// base64url-encoded (43 chars). Previous ULID-doubled mints carried
/// predictable timestamp halves; strength here is a full 256 bits.
pub fn mint_secrets() -> (String, String) {
    (mint_token(), mint_token())
}

fn mint_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("mint secrets needs OS randomness");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Format an invite: v2 when a one-time nonce is supplied, else v1.
pub fn format_invite(url: &str, token: &str, key: &str, nonce: Option<&str>) -> String {
    match nonce {
        Some(n) => format!("anamn-sync:2|{url}|{token}|{key}|{n}"),
        None => format!("anamn-sync:1|{url}|{token}|{key}"),
    }
}

/// Parse an invite, v1 or v2. Rejects extra/missing fields.
pub fn parse_invite(s: &str) -> Result<Invite, Error> {
    let (rest, version) = if let Some(r) = s.strip_prefix("anamn-sync:1|") {
        (r, 1u8)
    } else if let Some(r) = s.strip_prefix("anamn-sync:2|") {
        (r, 2u8)
    } else {
        return Err(Error::Invalid(
            "invite must start with anamn-sync:1| or anamn-sync:2|".to_string(),
        ));
    };
    let parts: Vec<&str> = rest.split('|').collect();
    if parts.len() != 3 + (version as usize - 1) {
        return Err(Error::Invalid(format!(
            "invite must be anamn-sync:{version}|<url>|<token>|<key>{}",
            if version == 2 { "|<nonce>" } else { "" }
        )));
    }
    let url = parts[0].trim();
    let token = parts[1].trim();
    let key = parts[2].trim();
    if !is_http_url(url) {
        return Err(Error::SyncBadUrl("invite url must be http(s)".to_string()));
    }
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "invite: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    if token.is_empty() || key.is_empty() {
        return Err(Error::Invalid(
            "invite token/key must not be empty".to_string(),
        ));
    }
    let nonce = if version == 2 {
        let n = parts[3].trim();
        if n.is_empty() {
            return Err(Error::Invalid(
                "v2 invite nonce must not be empty".to_string(),
            ));
        }
        Some(n.to_string())
    } else {
        None
    };
    Ok(Invite {
        url: url.to_string(),
        token: token.to_string(),
        key: key.to_string(),
        nonce,
    })
}

/// HMAC-SHA256 of `<ts>\n<request>`, base64url. The Worker holds the same
/// per-device secret and refuses a write whose signature it cannot verify
/// (#87/#107). `request` is a canonical, newline-joined description of the
/// call — the raw body for a push — so the two sides cannot disagree about
/// what was signed.
fn sign(secret_b64: &str, ts: i64, request: &str) -> Result<String, Error> {
    let key = B64URL
        .decode(secret_b64)
        .map_err(|e| Error::SyncFailed(format!("device secret is not base64url: {e}")))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&key)
        .map_err(|e| Error::SyncFailed(format!("cannot key the signer: {e}")))?;
    mac.update(format!("{ts}\n{request}").as_bytes());
    Ok(B64URL.encode(mac.finalize().into_bytes()))
}

/// Probe a mailbox with candidate credentials without changing any state.
/// Used by `sync accept` so a bad invite cannot destroy working creds.
pub fn probe_mailbox(url: &str, token: &str) -> Result<(), Error> {
    probe_mailbox_as(url, token, "")
}

/// Like [`probe_mailbox`], identifying as `device_id` (sent as
/// `?device=`). Required after enrolling on an active allowlist, where
/// anonymous pulls are 403.
pub fn probe_mailbox_as(url: &str, token: &str, device_id: &str) -> Result<(), Error> {
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "sync: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    // NB: ureq errors on any non-2xx status, so HTTP failures are
    // mapped here (the `resp` below is always 2xx).
    with_retry(|| {
        sync_agent()
            .get(&format!("{}/v1/pull", url.trim_end_matches('/')))
            .header("Authorization", &format!("Bearer {token}"))
            .query("since", "0")
            .query("limit", "1")
            .query("device", device_id)
            .call()
    })
    .map_err(|e| match http_status(&e) {
            Some(401) => Error::SyncUnauthorized(
                "accept: mailbox probe failed: HTTP 401 (bad token)".to_string(),
            ),
            Some(403) => Error::SyncForbidden(
                "accept: mailbox probe failed: HTTP 403 (device not enrolled or revoked; owner runs `anamn sync enroll`)".to_string(),
            ),
            Some(429) => Error::SyncQuota(
                "accept: mailbox probe failed: HTTP 429 (over quota); retry later".to_string(),
            ),
            Some(status) => {
                Error::SyncFailed(format!("accept: mailbox probe failed: HTTP {status}"))
            }
            None => map_ureq(e),
        })?;
    Ok(())
}
/// Mailbox membership state for P7 adoption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailboxMembership {
    /// Pre-P7 worker (no `/v1/devices` route): legacy shared-token mode.
    Legacy,
    /// P7 worker, allowlist empty: shared-token mode, enroll freely.
    Open,
    /// P7 worker, allowlist active: only members push/pull.
    Active { members: Vec<String> },
}

/// Ask a mailbox for its device allowlist. `Legacy` on 404 (pre-P7
/// worker). Every keeper holds the Bearer token, so listing is
/// owner-gated the same way pushes are.
pub fn mailbox_membership(url: &str, token: &str) -> Result<MailboxMembership, Error> {
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "sync: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    match sync_agent()
        .get(&format!("{}/v1/devices", url.trim_end_matches('/')))
        .header("Authorization", &format!("Bearer {token}"))
        .call()
    {
        Ok(mut resp) => {
            let value: serde_json::Value = resp
                .body_mut().read_json()
                .map_err(|e| Error::SyncFailed(format!("devices json: {e}")))?;
            let members = value["devices"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter_map(|d| d["device_id"].as_str().map(str::to_string))
                .collect::<Vec<_>>();
            if members.is_empty() {
                Ok(MailboxMembership::Open)
            } else {
                Ok(MailboxMembership::Active { members })
            }
        }
        Err(e) if http_status(&e) == Some(404) => Ok(MailboxMembership::Legacy),
        Err(e) if http_status(&e) == Some(401) => Err(Error::SyncUnauthorized(
            "mailbox refused the token: HTTP 401 (bad token; run `anamn sync accept` again)"
                .to_string(),
        )),
        Err(e) if http_status(&e) == Some(403) => Err(Error::SyncForbidden(
            "mailbox refused the device: HTTP 403 (not enrolled or revoked; owner runs `anamn sync enroll`)".to_string(),
        )),
        Err(e) => Err(map_ureq(e)),
    }
}

/// Enroll one device id and register its write secret, so the Worker can
/// verify this device's signed writes. Returns `true` when newly enrolled,
/// `false` when already a member. Idempotent: safe to repeat per keeper.
pub fn enroll_device(
    url: &str,
    token: &str,
    device_id: &str,
    secret: &str,
    nonce: Option<&str>,
) -> Result<bool, Error> {
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "sync: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    let mut body = serde_json::json!({ "device_id": device_id, "secret": secret });
    if let Some(n) = nonce {
        body["nonce"] = serde_json::json!(n);
    }
    // Sign even a fresh enroll: the Worker ignores it when the id has no
    // key yet, and requires it when an existing keyed device re-registers.
    let ts = now_secs();
    let signature = sign(secret, ts, "POST /v1/devices\n")?;
    // NB: ureq errors on any non-2xx status, so HTTP failures are
    // mapped in the closure (the `resp` below is always 2xx).
    let mut resp = sync_agent()
        .post(&format!("{}/v1/devices", url.trim_end_matches('/')))
        .header("Authorization", &format!("Bearer {token}"))
        .header("X-Device", device_id)
        .header("X-Timestamp", ts.to_string())
        .header("X-Signature", &signature)
        .send_json(body)
        .map_err(|e| match http_status(&e) {
            Some(401) => Error::SyncUnauthorized(
                "mailbox refused the token: HTTP 401 (bad token; run `anamn sync accept` again)"
                    .to_string(),
            ),
            Some(403) => Error::SyncForbidden(
                "sync: enroll refused (the allowlist is active and this device has no valid one-time invite; ask a keeper for `anamn sync invite`)".to_string(),
            ),
            _ => map_ureq(e),
        })?;
    let value: serde_json::Value = resp
        .body_mut()
        .read_json()
        .map_err(|e| Error::SyncFailed(format!("enroll json: {e}")))?;
    Ok(value["enrolled"].as_bool().unwrap_or(true))
}

/// Mint a one-time enrollment nonce from an enrolled, keyed device
/// (#107). Returns `(nonce, expires_at)`; the Worker only answers an
/// enrolled device whose signature it can verify.
pub fn mint_invite(
    url: &str,
    token: &str,
    device_id: &str,
    secret: &str,
) -> Result<(String, i64), Error> {
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "sync: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    let ts = now_secs();
    let signature = sign(secret, ts, "POST /v1/invites\n")?;
    let mut resp = sync_agent()
        .post(&format!("{}/v1/invites", url.trim_end_matches('/')))
        .header("Authorization", &format!("Bearer {token}"))
        .header("X-Device", device_id)
        .header("X-Timestamp", ts.to_string())
        .header("X-Signature", &signature)
        .send("")
        .map_err(|e| match http_status(&e) {
            Some(401) => Error::SyncUnauthorized(
                "mailbox refused the token: HTTP 401 (bad token; run `anamn sync accept` again)"
                    .to_string(),
            ),
            Some(403) => Error::SyncForbidden(
                "invite: only an enrolled device with a registered key can mint one (run `anamn sync enroll`)".to_string(),
            ),
            _ => map_ureq(e),
        })?;
    let value: serde_json::Value = resp
        .body_mut()
        .read_json()
        .map_err(|e| Error::SyncFailed(format!("invite json: {e}")))?;
    let nonce = value["nonce"].as_str().unwrap_or("").to_string();
    if nonce.is_empty() {
        return Err(Error::SyncFailed(
            "invite: the mailbox returned no nonce".to_string(),
        ));
    }
    Ok((nonce, value["expires_at"].as_i64().unwrap_or(0)))
}

/// Revoke one device id. Returns `true` when a row was removed,
/// `false` when it was already absent. Idempotent.
pub fn revoke_device(
    url: &str,
    token: &str,
    caller: &str,
    secret: &str,
    device_id: &str,
) -> Result<bool, Error> {
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "sync: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    // The Worker refuses a keyed caller it cannot verify, so a revoked
    // device cannot pass itself off as a keeper to wipe the allowlist.
    let ts = now_secs();
    let signature = sign(secret, ts, "DELETE /v1/devices\n")?;
    // NB: ureq errors on any non-2xx status (the `resp` below is 2xx).
    let mut resp = sync_agent()
        .delete(&format!("{}/v1/devices", url.trim_end_matches('/')))
        .header("Authorization", &format!("Bearer {token}"))
        .header("X-Device", caller)
        .header("X-Timestamp", ts.to_string())
        .header("X-Signature", &signature)
        .query("device_id", device_id)
        .query("caller", caller)
        .call()
        .map_err(|e| match http_status(&e) {
            Some(401) => Error::SyncUnauthorized(
                "mailbox refused the token: HTTP 401 (bad token; run `anamn sync accept` again)"
                    .to_string(),
            ),
            Some(403) => Error::SyncForbidden(
                "sync: device not enrolled or revoked (owner: `anamn sync enroll`; list: `anamn sync devices`)".to_string(),
            ),
            _ => map_ureq(e),
        })?;
    let value: serde_json::Value = resp
        .body_mut()
        .read_json()
        .map_err(|e| Error::SyncFailed(format!("revoke json: {e}")))?;
    Ok(value["revoked"].as_bool().unwrap_or(true))
}

fn http_status(e: &ureq::Error) -> Option<u16> {
    match e {
        ureq::Error::StatusCode(code) => Some(*code),
        _ => None,
    }
}
/// Push encrypted origin events, ack on 2xx, pull and apply since watermark.
///
/// Undecryptable pull rows are skipped and counted, never fatal: a poisoned
/// or old-epoch row must not wedge the tail (the watermark still advances
/// past it). Returns `(pushed, pulled, applied, skipped)`.
pub fn http_sync_now(
    store: &mut Store,
    url: &str,
    token: &str,
    key: &str,
) -> Result<(usize, usize, usize, usize), Error> {
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "sync: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    let pending = store.outbox_pending()?;
    let device_id = store.device_id()?;
    let device_secret = store.device_secret()?;
    let mut total_pushed = 0usize;

    let total_pending = pending.len();
    let num_chunks = pending.chunks(20).count();
    // Cloudflare D1 hard cap is 47 events per push invocation.
    // Batch outbox events into chunks of 20 (standard batch budget).
    for (idx, chunk) in pending.chunks(20).enumerate() {
        if total_pending > 20 {
            eprintln!(
                "anamn: pushing batch {} of {} ({} events)...",
                idx + 1,
                num_chunks,
                chunk.len()
            );
        }
        let chunk_ids: Vec<String> = chunk.iter().map(|e| e.event_id.clone()).collect();
        let mut events = Vec::with_capacity(chunk.len());
        for ev in chunk {
            let json = serde_json::to_vec(ev)
                .map_err(|e| Error::SyncFailed(format!("cannot encode sync event: {e}")))?;
            let cipher = encrypt_blob(&json, key)?;
            events.push(serde_json::json!({
                "event_id": ev.event_id,
                "device_id": device_id,
                "payload": B64.encode(cipher),
            }));
        }

        let body = serde_json::json!({ "events": events });
        // Sign the exact bytes we send, then send those bytes. `send_json`
        // re-serializes (pretty-printed, as it happens), which would make
        // the Worker verify a different body than the client signed.
        let body_text = serde_json::to_string(&body)
            .map_err(|e| Error::SyncFailed(format!("cannot encode push body: {e}")))?;
        let ts = now_secs();
        let signature = sign(&device_secret, ts, &format!("POST /v1/push\n{body_text}"))?;
        // NB: ureq errors on any non-2xx status, so the `resp` below is
        // always 2xx — HTTP failures are mapped in the closure.
        with_retry(|| {
            sync_agent()
                .post(&format!("{}/v1/push", url.trim_end_matches('/')))
                .header("Authorization", &format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .header("X-Device", &device_id)
                .header("X-Timestamp", ts.to_string())
                .header("X-Signature", &signature)
                .send(body_text.as_str())
        })
        .map_err(|e| match http_status(&e) {
                Some(401) => Error::SyncUnauthorized(
                    "mailbox refused the token: HTTP 401 (bad token; run `anamn sync accept` again)"
                        .to_string(),
                ),
                Some(403) => Error::SyncForbidden(
                    "sync: mailbox refused this device (not enrolled or revoked; a signed write can also be refused for a bad signature); owner: `anamn sync enroll` / `anamn sync devices`".to_string(),
                ),
                Some(429) => Error::SyncQuota(
                    "sync-deferred: quota-exceeded (HTTP 429); retry later, outbox kept".to_string(),
                ),
                _ => map_ureq(e),
            })?;
        store.ack_outbox(&chunk_ids)?;
        total_pushed += chunk_ids.len();
    }

    let (pulled, applied, skipped) = http_pull_apply(store, url, token, key)?;
    Ok((total_pushed, pulled, applied, skipped))
}

/// Hard cap on pull pages in one `sync now`. The server GC ceiling is
/// 50 000 rows at 20 events/page (`docs/sync-selfhost.md`), i.e. ~2 500
/// pages, so this is well above any legitimate tail while still finite:
/// a hostile or broken mailbox cannot spin the client forever (#183).
pub const MAX_PULL_PAGES: usize = 5000;

/// Effective page cap. `ANAMN_TEST_PULL_PAGE_CAP` may *lower* it in debug
/// builds so the bound is testable without 5 000 round trips; a release
/// binary always uses the constant (a stray env var cannot bound sync).
fn pull_page_cap() -> usize {
    if !cfg!(debug_assertions) {
        return MAX_PULL_PAGES;
    }
    std::env::var("ANAMN_TEST_PULL_PAGE_CAP")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(MAX_PULL_PAGES)
}

/// Pull and apply the HTTP mailbox tail since the stored watermark.
/// Returns `(pulled, applied, skipped)`. Undecryptable rows skip and
/// count, never fatal; the watermark still advances past them.
pub fn http_pull_apply(
    store: &mut Store,
    url: &str,
    token: &str,
    key: &str,
) -> Result<(usize, usize, usize), Error> {
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "sync: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    let mut total_pulled = 0usize;
    let mut total_applied = 0usize;
    let mut total_skipped = 0usize;
    let device_id = store.device_id()?;

    let cap = pull_page_cap();
    let mut page = 1;
    loop {
        if page > cap {
            return Err(Error::SyncFailed(format!(
                "sync: stopped after {cap} pull pages without reaching the tail (pulled {total_pulled}, applied {total_applied}, skipped {total_skipped}); re-run `anamn sync now` to resume"
            )));
        }
        let since = store.pull_seq()?;
        // NB: ureq errors on any non-2xx status (the `resp` below is 2xx).
        let mut resp = with_retry(|| {
            sync_agent()
                .get(&format!("{}/v1/pull", url.trim_end_matches('/')))
                .header("Authorization", &format!("Bearer {token}"))
                .query("since", since.to_string())
                .query("limit", "20")
                .query("device", &device_id)
                .call()
        })
        .map_err(|e| match http_status(&e) {
                Some(401) => Error::SyncUnauthorized(
                    "mailbox refused the token: HTTP 401 (bad token; run `anamn sync accept` again)"
                        .to_string(),
                ),
                Some(403) => Error::SyncForbidden(
                    "sync: mailbox refused this device (not enrolled or revoked; a signed write can also be refused for a bad signature); owner: `anamn sync enroll` / `anamn sync devices`".to_string(),
                ),
                Some(429) => Error::SyncQuota(
                    "sync-deferred: quota-exceeded (HTTP 429); retry later, outbox kept".to_string(),
                ),
                _ => map_ureq(e),
            })?;
        let value: serde_json::Value = resp
            .body_mut()
            .read_json()
            .map_err(|e| Error::SyncFailed(format!("pull json: {e}")))?;
        let remote = value["events"].as_array().cloned().unwrap_or_default();
        if remote.is_empty() {
            break;
        }

        let mut max_seq = since;
        for ev in &remote {
            total_pulled += 1;
            if let Some(seq) = ev["seq"].as_i64() {
                if seq > max_seq {
                    max_seq = seq;
                }
            }
            let decoded = ev["payload"]
                .as_str()
                .ok_or(())
                .and_then(|p| B64.decode(p).map_err(|_| ()));
            let plain: Result<Vec<u8>, ()> = match decoded {
                Ok(raw) => decrypt_blob(&raw, key).map_err(|_| ()),
                Err(()) => Err(()),
            };
            let event: SyncEvent = match plain {
                Ok(bytes) => match serde_json::from_slice(&bytes) {
                    Ok(e) => e,
                    Err(_) => {
                        total_skipped += 1;
                        continue;
                    }
                },
                Err(()) => {
                    total_skipped += 1;
                    continue;
                }
            };
            match store.apply_remote_event(&event) {
                Ok(true) => total_applied += 1,
                Ok(false) => {}
                // Invalid shape (decryptable but malformed) skips like poison;
                // storage failures still abort — they may leave partial state.
                Err(anamn_core::store::Error::Invalid(_)) => total_skipped += 1,
                Err(e) => return Err(e),
            }
        }
        if max_seq > since {
            store.set_pull_seq(max_seq)?;
        }
        if remote.len() >= 20 {
            // A full page that did not advance the watermark would be
            // re-requested forever (a server ignoring `since`, or rows
            // with no usable seq): stop and report instead of spinning.
            if max_seq <= since {
                return Err(Error::SyncFailed(format!(
                    "sync: page {page} returned {} events but advanced no watermark (no usable seq); stopping after {total_pulled} pulled, {total_applied} applied, {total_skipped} skipped",
                    remote.len()
                )));
            }
            page += 1;
            eprintln!("anamn: pulling page {}...", page);
        } else {
            break;
        }
    }

    Ok((total_pulled, total_applied, total_skipped))
}

/// HTTP agent with explicit connect and read timeouts (30s).
/// Prevents `sync now` from hanging indefinitely on network stalls.
fn sync_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        // Version from the crate manifest, never a literal: the previous
        // literal said 0.5.1 while the workspace was 0.6.0 (P5b, #204).
        .user_agent(concat!("anamn-sync/", env!("CARGO_PKG_VERSION")))
        // ureq 3 reads proxies from the env by default (ureq 2 did not
        // without its env-proxy feature): keep mailbox traffic direct.
        .proxy(None)
        .timeout_connect(Some(std::time::Duration::from_secs(15)))
        .timeout_global(Some(std::time::Duration::from_secs(30)))
        .build()
        .into()
}

fn map_ureq(e: ureq::Error) -> Error {
    match http_status(&e) {
        // Error::Status only reaches here from call sites without a
        // dedicated arm (e.g. a 429 on pull, a 500 anywhere).
        Some(403) => Error::SyncForbidden(
            "sync: HTTP 403 (device not enrolled or revoked); owner runs `anamn sync enroll`"
                .to_string(),
        ),
        Some(429) => Error::SyncQuota(
            "sync-deferred: quota-exceeded (HTTP 429); retry later, outbox kept".to_string(),
        ),
        Some(_) => Error::SyncFailed(format!("http: {e}")),
        // Transport-level: refused, timeout, DNS. Never the credentials.
        None => Error::SyncNetwork(format!("http: {e}")),
    }
}

/// Attempts for one HTTP request before a transient failure surfaces.
const RETRY_ATTEMPTS: u32 = 3;

/// True when a failed request is worth retrying: a transport error
/// (refused/timeout/DNS) or a 5xx. 4xx is a caller error, and 429 is a
/// quota signal the caller should surface rather than hammer (#204).
fn retryable(e: &ureq::Error) -> bool {
    match http_status(e) {
        None => true,
        Some(c) => (500..600).contains(&c),
    }
}

/// 0..=20 ms of jitter from the clock; no RNG dependency.
fn jitter_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.subsec_nanos() as u64) % 21)
        .unwrap_or(0)
}

/// Bounded retry with exponential backoff and jitter for one request.
/// Safe because sync is at-least-once: push acks a chunk only after a 2xx
/// and the worker dedupes by event id, while pull resumes from the stored
/// watermark, so a retry never duplicates or skips work (#204).
fn with_retry<T>(mut attempt: impl FnMut() -> Result<T, ureq::Error>) -> Result<T, ureq::Error> {
    let mut delay_ms: u64 = 25;
    let mut tries = 0u32;
    loop {
        match attempt() {
            Ok(v) => return Ok(v),
            Err(e) => {
                tries += 1;
                if tries >= RETRY_ATTEMPTS || !retryable(&e) {
                    return Err(e);
                }
                std::thread::sleep(std::time::Duration::from_millis(delay_ms + jitter_ms()));
                delay_ms = (delay_ms * 4).min(400);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_roundtrip() {
        let s = format_invite("https://example.workers.dev", "tok", "keykey", None);
        let inv = parse_invite(&s).unwrap();
        assert_eq!(inv.url, "https://example.workers.dev");
        assert_eq!(inv.token, "tok");
        assert_eq!(inv.key, "keykey");
        assert_eq!(inv.nonce, None, "v1 has no nonce");
        assert!(!format!("{inv:?}").contains("keykey"));
        assert!(parse_invite("nope").is_err());
        assert!(parse_invite("anamn-sync:1|file:///x|t|k").is_err());
        assert!(parse_invite("anamn-sync:1|http://evil.example|t|k").is_err());
        assert!(parse_invite("anamn-sync:1|http://127.0.0.1:9|t|k").is_ok());
    }

    /// v2 carries the one-time enrollment nonce (#107).
    #[test]
    fn invite_v2_roundtrip() {
        let s = format_invite(
            "https://example.workers.dev",
            "tok",
            "keykey",
            Some("nonce123"),
        );
        assert!(s.starts_with("anamn-sync:2|"), "{s}");
        let inv = parse_invite(&s).unwrap();
        assert_eq!(inv.nonce.as_deref(), Some("nonce123"));
        // A v2 invite without the nonce, or a v1 invite with one, is refused.
        assert!(parse_invite("anamn-sync:2|https://example.workers.dev|t|k").is_err());
        assert!(parse_invite("anamn-sync:1|https://example.workers.dev|t|k|n").is_err());
        assert!(parse_invite("anamn-sync:2|https://example.workers.dev|t|k|").is_err());
    }

    /// Known answer: HMAC-SHA256 over "1700000000\nPOST /v1/push\n{}" with a
    /// 32-zero-byte key (base64url "AAAA…"), base64url. Pins the exact wire
    /// format the Worker recomputes (#87/#107).
    #[test]
    fn signature_known_answer() {
        let secret = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let sig = sign(secret, 1_700_000_000, "POST /v1/push\n{}").expect("sign");
        assert_eq!(sig, "3Je5Y7ZL69IJrJsa1pmutAMaVSNICKAV-eytJyiezeU");
    }
}
