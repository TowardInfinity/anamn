//! HTTPS mailbox client (WP6b). The Worker sees a per-device credential
//! plus ciphertext, never plaintext (see docs/sync-selfhost.md).

use anamn_core::portable::{decrypt_blob, encrypt_blob};
use anamn_core::store::{Error, Store, SyncEvent, now_secs};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL},
};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Pasteable pairing string (#272):
/// - v1 `anamn-sync:1|<url>|<token>|<key>`: the bootstrap invite. It carries
///   the mailbox credential because an empty allowlist has only the owner's,
///   and the joiner bootstraps itself with it.
/// - v2 `anamn-sync:2|<url>|<token>|<key>|<nonce>`: the pre-#272 form of an
///   active-allowlist invite, still parsed so a pending string keeps working.
/// - v3 `anamn-sync:3|<url>|<key>|<nonce>`: what is minted on an active
///   allowlist now. It carries **no** credential: the nonce authorizes one
///   enrollment and the device then signs with the key it generates itself,
///   so a paired device never holds the owner's credential.
#[derive(Clone, PartialEq, Eq)]
pub struct Invite {
    pub url: String,
    /// The credential the joiner should present. `None` on a v3 invite.
    pub token: Option<String>,
    pub key: String,
    /// Present on a v2/v3 invite: a keeper-minted, single-use enrollment
    /// nonce.
    pub nonce: Option<String>,
}

impl std::fmt::Debug for Invite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Invite")
            .field("url", &self.url)
            .field(
                "token",
                &if self.token.is_some() {
                    "…"
                } else {
                    "(none)"
                },
            )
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

/// Format the bootstrap (v1) invite: the empty-allowlist handoff, where the
/// mailbox credential is the only one that exists.
pub fn format_invite(url: &str, token: &str, key: &str) -> String {
    format!("anamn-sync:1|{url}|{token}|{key}")
}

/// Format the active-allowlist (v3) invite: url, mailbox key and the
/// one-time nonce, and no credential at all (#272).
pub fn format_invite_nonce(url: &str, key: &str, nonce: &str) -> String {
    format!("anamn-sync:3|{url}|{key}|{nonce}")
}

/// Parse an invite, v1/v2/v3. Rejects extra/missing fields.
pub fn parse_invite(s: &str) -> Result<Invite, Error> {
    let (rest, version) = if let Some(r) = s.strip_prefix("anamn-sync:1|") {
        (r, 1u8)
    } else if let Some(r) = s.strip_prefix("anamn-sync:2|") {
        (r, 2u8)
    } else if let Some(r) = s.strip_prefix("anamn-sync:3|") {
        (r, 3u8)
    } else {
        return Err(Error::Invalid(
            "invite must start with anamn-sync:1|, anamn-sync:2| or anamn-sync:3|".to_string(),
        ));
    };
    let parts: Vec<&str> = rest.split('|').collect();
    // v1: url|token|key. v2: url|token|key|nonce. v3: url|key|nonce.
    let expected = match version {
        1 => 3,
        2 => 4,
        _ => 3,
    };
    if parts.len() != expected {
        let shape = match version {
            1 => "<url>|<token>|<key>".to_string(),
            2 => "<url>|<token>|<key>|<nonce>".to_string(),
            _ => "<url>|<key>|<nonce>".to_string(),
        };
        return Err(Error::Invalid(format!(
            "invite must be anamn-sync:{version}|{shape}"
        )));
    }
    let url = parts[0].trim();
    let (token, key, nonce_field) = match version {
        3 => (None, parts[1].trim(), Some(parts[2].trim())),
        _ => (Some(parts[1].trim()), parts[2].trim(), None),
    };
    if !is_http_url(url) {
        return Err(Error::SyncBadUrl("invite url must be http(s)".to_string()));
    }
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "invite: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    if key.is_empty() {
        return Err(Error::Invalid("invite key must not be empty".to_string()));
    }
    if token.is_some_and(str::is_empty) {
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
    } else if version == 3 {
        let n = nonce_field.unwrap_or("");
        if n.is_empty() {
            return Err(Error::Invalid(
                "v3 invite nonce must not be empty".to_string(),
            ));
        }
        Some(n.to_string())
    } else {
        None
    };
    Ok(Invite {
        url: url.to_string(),
        token: token.map(str::to_string),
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
/// Identifies as `device_id` and signs, because a pull on an active
/// allowlist needs that device's own key (#272).
pub fn probe_mailbox_as(
    url: &str,
    token: Option<&str>,
    device_id: &str,
    secret: &str,
) -> Result<(), Error> {
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "sync: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    let ts = now_secs();
    let signature = sign(secret, ts, "GET /v1/pull\n")?;
    // NB: ureq errors on any non-2xx status, so HTTP failures are
    // mapped here (the `resp` below is always 2xx).
    with_retry(|| {
        let mut req = sync_agent()
            .get(&format!("{}/v1/pull", url.trim_end_matches('/')))
            .header("X-Device", device_id)
            .header("X-Timestamp", ts.to_string())
            .header("X-Signature", &signature)
            .query("since", "0")
            .query("limit", "1")
            .query("device", device_id);
        if let Some(t) = token {
            req = req.header("Authorization", &format!("Bearer {t}"));
        }
        req.call()
    })
    .map_err(|e| match http_status(&e) {
            Some(401) => Error::SyncUnauthorized(
                "accept: mailbox probe failed: HTTP 401 (bad token)".to_string(),
            ),
            Some(403) => Error::SyncForbidden(
                "accept: mailbox probe failed: HTTP 403 (this device is not enrolled, or it has no registered write key; owner runs `anamn sync enroll`)".to_string(),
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
/// worker). Once an allowlist exists the roster needs an enrolled device's
/// signature (#272), so the caller identifies itself and signs; on an empty
/// allowlist the Bearer alone is enough and the signature is ignored.
pub fn mailbox_membership(
    url: &str,
    token: Option<&str>,
    device_id: &str,
    secret: &str,
) -> Result<MailboxMembership, Error> {
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "sync: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    let ts = now_secs();
    let signature = sign(secret, ts, "GET /v1/devices\n")?;
    let mut req = sync_agent()
        .get(&format!("{}/v1/devices", url.trim_end_matches('/')))
        .header("X-Device", device_id)
        .header("X-Timestamp", ts.to_string())
        .header("X-Signature", &signature);
    if let Some(t) = token {
        req = req.header("Authorization", &format!("Bearer {t}"));
    }
    match req.call()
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
            "mailbox refused the device: HTTP 403 (not enrolled, revoked, or enrolled without a registered write key; owner runs `anamn sync enroll`, and a keyless device needs `anamn sync invite` + `sync accept`)".to_string(),
        )),
        Err(e) => Err(map_ureq(e)),
    }
}

/// Enroll one device id and register its write secret, so the Worker can
/// verify this device's signed writes. Returns `true` when newly enrolled,
/// `false` when already a member. Idempotent: safe to repeat per keeper.
///
/// `token` is the credential to present as a Bearer; `None` sends none. The
/// Worker needs it only while the allowlist is empty (nothing is enrolled,
/// so the owner credential is the only one there is) or when the enrollment
/// runs on the owner path; on an active allowlist a valid nonce, or this
/// device's own signature, is the credential (#272).
///
/// The signature covers the exact JSON body sent (not just the route), so a
/// captured signature cannot be replayed with a different secret.
pub fn enroll_device(
    url: &str,
    token: Option<&str>,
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
    // Sign the exact bytes we send, then send those bytes.
    let body_text = serde_json::to_string(&body)
        .map_err(|e| Error::SyncFailed(format!("cannot encode enroll body: {e}")))?;
    // Sign even a fresh enroll: the Worker ignores it when the id has no key
    // yet, and requires it when an existing keyed device re-registers.
    let ts = now_secs();
    let signature = sign(secret, ts, &format!("POST /v1/devices\n{body_text}"))?;
    // NB: ureq errors on any non-2xx status, so HTTP failures are
    // mapped in the closure (the `resp` below is always 2xx).
    let mut builder = sync_agent()
        .post(&format!("{}/v1/devices", url.trim_end_matches('/')))
        .header("Content-Type", "application/json")
        .header("X-Device", device_id)
        .header("X-Timestamp", ts.to_string())
        .header("X-Signature", &signature);
    if let Some(t) = token {
        builder = builder.header("Authorization", &format!("Bearer {t}"));
    }
    let mut resp = builder
        .send(body_text.as_str())
        .map_err(|e| match http_status(&e) {
            Some(401) => Error::SyncUnauthorized(
                "mailbox refused the token: HTTP 401 (bad token; run `anamn sync accept` again)"
                    .to_string(),
            ),
            Some(403) => Error::SyncForbidden(
                "sync: enroll refused (an active allowlist needs a one-time invite for this id: `anamn sync invite`; a device that already holds a key rotates it with that key)".to_string(),
            ),
            _ => map_ureq(e),
        })?;
    let value: serde_json::Value = resp
        .body_mut()
        .read_json()
        .map_err(|e| Error::SyncFailed(format!("enroll json: {e}")))?;
    Ok(value["enrolled"].as_bool().unwrap_or(true))
}

/// Mint a one-time enrollment nonce for a *keeper's* invite (#107/#272):
/// the Worker answers an enrolled keyed device whose signature it can
/// verify. `target` binds the nonce to one device id (the enroll it
/// authorizes must present that id, and revoking that id deletes it); the
/// signed canonical covers it. Returns `(nonce, expires_at)`.
pub fn mint_invite(
    url: &str,
    device_id: &str,
    secret: &str,
    target: Option<&str>,
) -> Result<(String, i64), Error> {
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "sync: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    let bound = target.unwrap_or("");
    let ts = now_secs();
    let signature = sign(secret, ts, &format!("POST /v1/invites\n{bound}"))?;
    let mut req = sync_agent()
        .post(&format!("{}/v1/invites", url.trim_end_matches('/')))
        .header("X-Device", device_id)
        .header("X-Timestamp", ts.to_string())
        .header("X-Signature", &signature);
    if !bound.is_empty() {
        req = req.query("device_id", bound);
    }
    let mut resp = req
        .send("")
        .map_err(|e| match http_status(&e) {
            Some(401) => Error::SyncUnauthorized(
                "mailbox refused the token: HTTP 401 (bad token; run `anamn sync accept` again)"
                    .to_string(),
            ),
            Some(403) => Error::SyncForbidden(
                "invite: only an enrolled device with a registered write key can mint one this way (run `anamn sync enroll`, or mint with the owner credential on a keyless-only mailbox)".to_string(),
            ),
            _ => map_ureq(e),
        })?;
    let value: serde_json::Value = resp
        .body_mut()
        .read_json()
        .map_err(|e| Error::SyncFailed(format!("invite json: {e}")))?;
    read_nonce(value)
}

/// Mint a one-time enrollment nonce with the **owner** credential (#272),
/// no device identity and no signature. This is the recovery path when no
/// device on the allowlist can sign (every member is keyless), and the only
/// path on an empty allowlist, where nothing is enrolled yet.
pub fn mint_invite_admin(
    url: &str,
    token: &str,
    target: Option<&str>,
) -> Result<(String, i64), Error> {
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "sync: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    let mut req = sync_agent()
        .post(&format!("{}/v1/invites", url.trim_end_matches('/')))
        .header("Authorization", &format!("Bearer {token}"));
    if let Some(t) = target.filter(|t| !t.is_empty()) {
        req = req.query("device_id", t);
    }
    let mut resp = req
        .send("")
        .map_err(|e| match http_status(&e) {
            Some(401) => Error::SyncUnauthorized(
                "invite: the mailbox refused this credential as its owner credential (HTTP 401)".to_string(),
            ),
            Some(403) => Error::SyncForbidden(
                "invite: the mailbox refused (HTTP 403); this device is not enrolled and the credential is not the owner's".to_string(),
            ),
            Some(409) => Error::SyncForbidden(
                "invite: this mailbox is an older Worker that refuses to mint while the allowlist is empty; deploy the current `sync-worker/`, or enroll this device first".to_string(),
            ),
            _ => map_ureq(e),
        })?;
    let value: serde_json::Value = resp
        .body_mut()
        .read_json()
        .map_err(|e| Error::SyncFailed(format!("invite json: {e}")))?;
    read_nonce(value)
}

fn read_nonce(value: serde_json::Value) -> Result<(String, i64), Error> {
    let nonce = value["nonce"].as_str().unwrap_or("").to_string();
    if nonce.is_empty() {
        return Err(Error::SyncFailed(
            "invite: the mailbox returned no nonce".to_string(),
        ));
    }
    Ok((nonce, value["expires_at"].as_i64().unwrap_or(0)))
}

/// What a revoke did, and what it means for the mailbox (#272).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeReport {
    /// True when a membership row was removed (false when already absent).
    pub revoked: bool,
    /// The Worker's word for the resulting mode: `Some("bootstrap")` when
    /// the allowlist is now empty (the mailbox is back to legacy
    /// bearer-only mode), `Some("allowlist")` while devices remain, `None`
    /// when the Worker did not say (a pre-#272 worker).
    pub mailbox_mode: Option<String>,
    /// The Worker's own wording, when it sent one.
    pub note: Option<String>,
}

/// Revoke one device id. Idempotent. On an active allowlist the Worker
/// wants the caller's own signature over the target id (#272 finding 4).
/// `reopen` is the owner's explicit acknowledgement that retiring the last
/// device returns the mailbox to legacy bearer-only mode; without it the
/// Worker refuses to empty the allowlist.
pub fn revoke_device(
    url: &str,
    token: Option<&str>,
    caller: &str,
    secret: &str,
    device_id: &str,
    reopen: bool,
) -> Result<RevokeReport, Error> {
    if !tls_or_loopback(url) {
        return Err(Error::SyncBadUrl(
            "sync: refuse HTTP (non-loopback); use https://".to_string(),
        ));
    }
    // The Worker refuses a caller it cannot verify, so a revoked device
    // cannot pass itself off as a keeper to wipe the allowlist.
    let ts = now_secs();
    let signature = sign(secret, ts, &format!("DELETE /v1/devices\n{device_id}"))?;
    // NB: ureq errors on any non-2xx status (the `resp` below is 2xx).
    let mut req = sync_agent()
        .delete(&format!("{}/v1/devices", url.trim_end_matches('/')))
        .header("X-Device", caller)
        .header("X-Timestamp", ts.to_string())
        .header("X-Signature", &signature)
        .query("device_id", device_id)
        .query("caller", caller);
    if let Some(t) = token {
        req = req.header("Authorization", &format!("Bearer {t}"));
    }
    if reopen {
        req = req.query("reopen", "bootstrap");
    }
    let mut resp = req
        .call()
        .map_err(|e| match http_status(&e) {
            Some(401) => Error::SyncUnauthorized(
                "mailbox refused the token: HTTP 401 (bad token; run `anamn sync accept` again)"
                    .to_string(),
            ),
            Some(403) => Error::SyncForbidden(
                "sync: device not enrolled or revoked (owner: `anamn sync enroll`; list: `anamn sync devices`)".to_string(),
            ),
            Some(409) => Error::SyncForbidden(
                "sync: refusing to revoke the last device: an empty allowlist returns the mailbox to legacy bearer-only mode, where any Bearer can read and prune. The owner may do it deliberately with `anamn sync revoke <id> --reopen-bootstrap`.".to_string(),
            ),
            _ => map_ureq(e),
        })?;
    let value: serde_json::Value = resp
        .body_mut()
        .read_json()
        .map_err(|e| Error::SyncFailed(format!("revoke json: {e}")))?;
    Ok(RevokeReport {
        revoked: value["revoked"].as_bool().unwrap_or(true),
        mailbox_mode: value["mailbox_mode"].as_str().map(str::to_string),
        note: value["note"].as_str().map(str::to_string),
    })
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
    token: Option<&str>,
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
            let mut req = sync_agent()
                .post(&format!("{}/v1/push", url.trim_end_matches('/')))
                .header("Content-Type", "application/json")
                .header("X-Device", &device_id)
                .header("X-Timestamp", ts.to_string())
                .header("X-Signature", &signature);
            if let Some(t) = token {
                req = req.header("Authorization", &format!("Bearer {t}"));
            }
            req.send(body_text.as_str())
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
    token: Option<&str>,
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
    // On an active allowlist a pull needs this device's own signature, so a
    // revoked device cannot read by naming a surviving keeper (#272). The
    // canonical string is the route alone: the pages the same device is
    // entitled to pull are the only thing a replay inside the 10 minute
    // window could re-request.
    let device_secret = store.device_secret()?;

    let cap = pull_page_cap();
    let mut page = 1;
    loop {
        if page > cap {
            return Err(Error::SyncFailed(format!(
                "sync: stopped after {cap} pull pages without reaching the tail (pulled {total_pulled}, applied {total_applied}, skipped {total_skipped}); re-run `anamn sync now` to resume"
            )));
        }
        let since = store.pull_seq()?;
        let ts = now_secs();
        let signature = sign(&device_secret, ts, "GET /v1/pull\n")?;
        // NB: ureq errors on any non-2xx status (the `resp` below is 2xx).
        let mut resp = with_retry(|| {
            let mut req = sync_agent()
                .get(&format!("{}/v1/pull", url.trim_end_matches('/')))
                .header("X-Device", &device_id)
                .header("X-Timestamp", ts.to_string())
                .header("X-Signature", &signature)
                .query("since", since.to_string())
                .query("limit", "20")
                .query("device", &device_id);
            if let Some(t) = token {
                req = req.header("Authorization", &format!("Bearer {t}"));
            }
            req.call()
        })
        .map_err(|e| match http_status(&e) {
                Some(401) => Error::SyncUnauthorized(
                    "mailbox refused the token: HTTP 401 (bad token; run `anamn sync accept` again)"
                        .to_string(),
                ),
                Some(403) => Error::SyncForbidden(
                    "sync: mailbox refused this device (not enrolled, revoked, or enrolled without a registered write key; a signed write can also be refused for a bad signature); owner: `anamn sync enroll` / `anamn sync devices`".to_string(),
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
            if let Some(seq) = ev["seq"].as_i64()
                && seq > max_seq
            {
                max_seq = seq;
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
        let s = format_invite("https://example.workers.dev", "tok", "keykey");
        let inv = parse_invite(&s).unwrap();
        assert_eq!(inv.url, "https://example.workers.dev");
        assert_eq!(inv.token.as_deref(), Some("tok"));
        assert_eq!(inv.key, "keykey");
        assert_eq!(inv.nonce, None, "v1 has no nonce");
        assert!(!format!("{inv:?}").contains("keykey"));
        assert!(parse_invite("nope").is_err());
        assert!(parse_invite("anamn-sync:1|file:///x|t|k").is_err());
        assert!(parse_invite("anamn-sync:1|http://evil.example|t|k").is_err());
        assert!(parse_invite("anamn-sync:1|http://127.0.0.1:9|t|k").is_ok());
    }

    /// v2 carries the one-time enrollment nonce and still parses (#107).
    #[test]
    fn invite_v2_roundtrip() {
        let s = "anamn-sync:2|https://example.workers.dev|tok|keykey|nonce123";
        let inv = parse_invite(s).unwrap();
        assert_eq!(inv.token.as_deref(), Some("tok"));
        assert_eq!(inv.nonce.as_deref(), Some("nonce123"));
        // A v2 invite without the nonce, or a v1 invite with one, is refused.
        assert!(parse_invite("anamn-sync:2|https://example.workers.dev|t|k").is_err());
        assert!(parse_invite("anamn-sync:1|https://example.workers.dev|t|k|n").is_err());
        assert!(parse_invite("anamn-sync:2|https://example.workers.dev|t|k|").is_err());
    }

    /// v3 is the #272 active-allowlist invite: url, key and nonce, and no
    /// credential, so a paired device never holds the owner's.
    #[test]
    fn invite_v3_carries_no_credential() {
        let s = format_invite_nonce("https://example.workers.dev", "keykey", "nonce123");
        assert_eq!(
            s,
            "anamn-sync:3|https://example.workers.dev|keykey|nonce123"
        );
        let inv = parse_invite(&s).unwrap();
        assert_eq!(inv.token, None, "a v3 invite carries no credential");
        assert_eq!(inv.key, "keykey");
        assert_eq!(inv.nonce.as_deref(), Some("nonce123"));
        assert!(!format!("{inv:?}").contains("keykey"));
        // Shape discipline: a missing nonce or an extra field is refused.
        assert!(parse_invite("anamn-sync:3|https://example.workers.dev|k").is_err());
        assert!(parse_invite("anamn-sync:3|https://example.workers.dev|k|n|extra").is_err());
        assert!(parse_invite("anamn-sync:3|https://example.workers.dev|k|").is_err());
        assert!(parse_invite("anamn-sync:3|http://evil.example|k|n").is_err());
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
