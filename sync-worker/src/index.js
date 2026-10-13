//! anamn sync mailbox Worker (WP6, local-only reference).
//!
//! D1-only mailbox: devices POST opaque (client-encrypted) events and GET
//! them back. The cloud holds ciphertext plus metadata; device SQLite is
//! authoritative and plaintext never reaches this store.
//!
//! Credentials (#272, see docs/sync-selfhost.md). There are two kinds:
//! - The **owner admin credential** is the Worker secret `SYNC_TOKEN`. It
//!   is the owner's: it bootstraps an empty mailbox, mints an enrollment
//!   nonce, revokes a device, and is the only credential that may empty the
//!   allowlist (with an explicit `?reopen=bootstrap`). It cannot register a
//!   write key on an id, read, write or prune sync traffic, and no invite
//!   carries it, so a device never holds it.
//! - A **per-device credential** is the device's own write key, registered
//!   in `device_keys` by an enroll that only a keeper-minted one-time nonce
//!   (or, for an id that already holds a key, that key's own signature)
//!   authorizes. Every sync route proves it with
//!   `X-Device`/`X-Timestamp`/`X-Signature` over a canonical string that
//!   binds the fields the request changes; the Bearer is not a device
//!   credential and is ignored there.
//!
//! A nonce is single-use and bound to the id it was minted for, and it can
//! only ever *install* a key on an id that has none — never replace one. A
//! revoke deletes the device's key and its unused invites (both the ones it
//! minted and the ones minted for it), so a revoked device cannot come back
//! inside the nonce's 15 minute window.
//!
//! An **empty allowlist** is legacy shared-token mode: the owner credential
//! is the only one there is (nothing is enrolled, so there is no key to
//! attribute a write to), and every route accepts it exactly as before P7 —
//! except `POST /v1/invites`, which mints there so the first invite can be
//! handed out without a credential in the string. Once one device is
//! enrolled the allowlist is active and the per-device rules above replace
//! it; `GET /v1/pull`/`POST /v1/gc` then need a device signature, so a
//! revoked device cannot read or prune. Missing/invalid credentials are
//! rejected (`unsigned` 401, or `bad-signature` 403 on a device route); with
//! no `SYNC_TOKEN` configured the Worker fails closed and rejects
//! everything.
//!
//! Batch budget: 20 events / 128 KiB default, hard cap 47 / 256 KiB.
//! A default 20-event push uses 23 D1 statements (devices SELECT +
//! quota SELECT + N INSERTs + quota upsert). Hard cap 47 so N+3 never
//! exceeds D1 Free 50 queries/invocation.

import {
  DEFAULT_DAILY_WRITE_BUDGET,
  DEFAULT_MAX_BYTES,
  DEFAULT_MAX_EVENTS,
  HARD_MAX_BYTES,
  HARD_MAX_EVENTS,
  MAILBOX_KEEP_EVENTS,
  MAILBOX_MAX_EVENTS,
} from "./config.js";
export default {
  async fetch(request, env) {
    // Fail closed before anything else: no admin credential configured means
    // no trust at all (and no way to bootstrap one).
    if (!env.SYNC_TOKEN) return adminDenied("unconfigured");
    const url = new URL(request.url);
    if (request.method === "POST" && url.pathname === "/v1/push") {
      return handlePush(request, env);
    }
    if (request.method === "GET" && url.pathname === "/v1/pull") {
      return handlePull(request, url, env);
    }
    if (request.method === "GET" && url.pathname === "/v1/devices") {
      return handleDevicesList(request, env);
    }
    if (request.method === "POST" && url.pathname === "/v1/devices") {
      return handleDevicesEnroll(request, env);
    }
    if (request.method === "DELETE" && url.pathname === "/v1/devices") {
      return handleDevicesRevoke(request, url, env);
    }
    if (request.method === "POST" && url.pathname === "/v1/invites") {
      return handleInvitesMint(request, url, env);
    }
    if (request.method === "POST" && url.pathname === "/v1/gc") {
      return handleGc(request, env);
    }
    return json(404, err("not-found", "unknown route"));
  },
};

/**
 * The owner admin credential check. Returns "ok", "unsigned", or
 * "unconfigured". Fail-closed: without a configured token nothing is
 * trusted. Only the owner routes use it (#272).
 */
function adminAuth(request, env) {
  if (!env.SYNC_TOKEN) return "unconfigured";
  const header = request.headers.get("authorization") || "";
  const m = /^Bearer (.+)$/.exec(header);
  if (!m) return "unsigned";
  const a = new TextEncoder().encode(m[1]);
  const b = new TextEncoder().encode(env.SYNC_TOKEN);
  if (a.length !== b.length) return "unsigned";
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a[i] ^ b[i];
  return diff === 0 ? "ok" : "unsigned";
}

/** The answer for a missing or wrong owner credential. */
function adminDenied(auth) {
  return json(
    auth === "unconfigured" ? 500 : 401,
    err(
      auth === "unconfigured" ? "misconfigured" : "unsigned",
      auth === "unconfigured"
        ? "misconfigured: no SYNC_TOKEN set; refusing all sync traffic"
        : "unsigned: valid Bearer SYNC_TOKEN required",
    ),
  );
}

/**
 * Legacy shared-token mode (empty allowlist): the admin credential is the
 * whole credential, exactly as before P7. Returns null when the request may
 * proceed. Nothing is enrolled, so there is no device key to verify against.
 */
function legacyDenied(request, env) {
  const auth = adminAuth(request, env);
  return auth === "ok" ? null : adminDenied(auth);
}

/**
 * Load the allowlist plus the per-device write keys. Returns `{ state }`, or
 * `{ response }` when the read failed: a device check that cannot run must
 * not fall through to "no devices enrolled".
 */
async function readDeviceState(env) {
  try {
    return { state: await deviceState(env) };
  } catch (e) {
    return {
      response: json(500, err("storage-error", "device check failed: " + (e && e.message))),
    };
  }
}

/**
 * The per-device credential check for a sync route on an active allowlist
 * (#272): `X-Device` must be an enrolled device that registered a write key,
 * and `X-Timestamp`/`X-Signature` must verify `canonical` for that device.
 * The Bearer is deliberately not consulted here — it is the owner's
 * credential, and treating it as a device credential is what let a revoked
 * device keep reading the mailbox by naming a surviving id.
 * `expectedId` (when given) binds the signature to the device the request
 * claims to be. Returns null to proceed, or the 403 to send.
 */
async function requireDevice(request, state, canonical, expectedId = null) {
  const sender = request.headers.get("x-device") || "";
  if (sender === "") {
    return json(
      403,
      err(
        "bad-signature",
        "required: a signed request from an enrolled device (X-Device, X-Timestamp, X-Signature); the owner credential does not read or write sync traffic",
      ),
    );
  }
  if (expectedId !== null && expectedId !== sender) {
    return json(
      403,
      err("bad-signature", "a signed request must name the device that signed it (X-Device vs ?device=)"),
    );
  }
  if (!state.ids.has(sender)) {
    return json(
      403,
      err("unknown-device", "device not enrolled; owner runs `anamn sync enroll` per keeper"),
    );
  }
  if (!state.secrets.has(sender)) {
    // A keyless enrolled device has nothing to sign with: it is not a
    // bearer-only path, so it is refused until it registers a key.
    return json(
      403,
      err(
        "bad-signature",
        "this enrolled device registered no write key: run `anamn sync enroll`, or ask a keeper for `anamn sync invite`",
      ),
    );
  }
  return verifySignature(request, state.secrets.get(sender), canonical);
}

async function handlePush(request, env) {
  // Read the raw text once: the signature covers these exact bytes.
  const raw = await request.text();
  let body;
  try {
    body = JSON.parse(raw);
  } catch {
    return json(400, err("invalid", "push body must be JSON"));
  }
  const events = body && body.events;
  if (!Array.isArray(events) || events.length === 0) {
    return json(400, err("invalid", "push needs a non-empty events array"));
  }
  if (events.length > HARD_MAX_EVENTS) {
    return json(413, err("too-large", `push capped at ${HARD_MAX_EVENTS} events`));
  }
  const bytes = new TextEncoder().encode(JSON.stringify(events)).length;
  if (bytes > HARD_MAX_BYTES) {
    return json(413, err("too-large", `push capped at ${HARD_MAX_BYTES} bytes`));
  }
  const now = Date.now();
  const clean = [];
  for (const e of events) {
    if (!e || typeof e.event_id !== "string" || e.event_id === "") {
      return json(400, err("invalid", "every event needs a string event_id"));
    }
    if (typeof e.device_id !== "string" || e.device_id === "") {
      return json(400, err("invalid", "every event needs a string device_id"));
    }
    if (typeof e.payload !== "string" || e.payload === "") {
      return json(400, err("invalid", "every event needs an opaque string payload"));
    }
    clean.push({ event_id: e.event_id, device_id: e.device_id, payload: e.payload });
  }

  // Checked before quota so rejected devices consume no budget and write
  // nothing (local outbox queues).
  const { state, response } = await readDeviceState(env);
  if (response) return response;
  if (state.ids === null) {
    // Legacy shared-token mode: nothing is enrolled, so there is no key to
    // attribute the write to and the Bearer is the only credential.
    const denied = legacyDenied(request, env);
    if (denied) return denied;
  } else {
    // Active allowlist: the sender's own per-device key is the credential
    // (#272). A keyless enrolled device cannot sign, so it is refused rather
    // than trusted on the Bearer.
    const denied = await requireDevice(request, state, "POST /v1/push\n" + raw);
    if (denied) return denied;
    const sender = request.headers.get("x-device") || "";
    if ([...new Set(clean.map((e) => e.device_id))].some((d) => d !== sender)) {
      return json(403, err("bad-signature", "a push may only carry the sender's own device_id"));
    }
  }
  const budget = Number(env.QUOTA_DAILY_WRITES || DEFAULT_DAILY_WRITE_BUDGET);
  const day = new Date(now).toISOString().slice(0, 10);
  let reserved;
  try {
    const row = await env.DB.prepare("SELECT writes FROM quota WHERE day = ?")
      .bind(day)
      .first();
    reserved = row ? row.writes : 0;
  } catch (e) {
    return json(500, err("storage-error", `quota check failed: ${e && e.message}`));
  }
  if (reserved + clean.length > budget) {
    return json(429, err("quota-exceeded", "daily write budget exceeded; push rejected, outbox queues"));
  }

  // One devices SELECT + one quota SELECT + one INSERT per event plus
  // one quota upsert: a default 20-event batch is 23 statements, under
  // the 50-statement budget. D1 executes batch() atomically, so a
  // mid-batch failure writes nothing.
  const stmts = clean.map((e) =>
    env.DB.prepare(
      "INSERT OR IGNORE INTO events(event_id, device_id, payload, created_at) VALUES(?, ?, ?, ?)",
    ).bind(e.event_id, e.device_id, e.payload, now),
  );
  stmts.push(
    env.DB.prepare(
      "INSERT INTO quota(day, writes) VALUES(?, ?) ON CONFLICT(day) DO UPDATE SET writes = writes + excluded.writes",
    ).bind(day, clean.length),
  );
  let results;
  try {
    results = await env.DB.batch(stmts);
  } catch (e) {
    return json(500, err("storage-error", `push batch failed: ${e && e.message}`));
  }
  let accepted = 0;
  for (let i = 0; i < clean.length; i++) {
    if (results[i] && results[i].meta && results[i].meta.changes > 0) accepted++;
  }
  return json(200, { ok: true, accepted, duplicates: clean.length - accepted });
}

async function handlePull(request, url, env) {
  const since = Number(url.searchParams.get("since") || 0);
  if (!Number.isInteger(since) || since < 0) {
    return json(400, err("invalid", "since must be a non-negative integer"));
  }
  let limit = Number(url.searchParams.get("limit") || DEFAULT_MAX_EVENTS);
  if (!Number.isInteger(limit) || limit <= 0) {
    return json(400, err("invalid", "limit must be a positive integer"));
  }
  limit = Math.min(limit, HARD_MAX_EVENTS);
  const { state, response } = await readDeviceState(env);
  if (response) return response;
  if (state.ids === null) {
    // Legacy shared-token mode: nothing is enrolled yet.
    const denied = legacyDenied(request, env);
    if (denied) return denied;
  } else {
    // P7 membership + the per-device credential (#272): the caller sends
    // `?device=<own-id>` and signs the route, so a revoked device can no
    // longer read by naming a surviving keeper.
    const device = url.searchParams.get("device") || "";
    const denied = await requireDevice(request, state, "GET /v1/pull\n", device);
    if (denied) return denied;
  }
  try {
    const res = await env.DB.prepare(
      "SELECT seq, event_id, device_id, payload, created_at FROM events WHERE seq > ? ORDER BY seq ASC LIMIT ?",
    )
      .bind(since, limit)
      .all();
    return json(200, { ok: true, events: res.results || [] });
  } catch (e) {
    return json(500, err("storage-error", `pull failed: ${e && e.message}`));
  }
}

/**
 * The allowlist plus per-device write secrets, in one query (#87/#107).
 * `ids` is null when the allowlist is empty (legacy shared-token mode: all
 * write traffic is authenticated by the admin credential alone). `secrets`
 * holds only devices that registered a key; on an active allowlist a device
 * with no key has no credential at all and every request from it is refused
 * (#272).
 */
async function deviceState(env) {
  const res = await env.DB.prepare(
    "SELECT d.device_id AS device_id, k.secret AS secret FROM devices d LEFT JOIN device_keys k ON k.device_id = d.device_id",
  ).all();
  const rows = res.results || [];
  const ids = rows.length === 0 ? null : new Set(rows.map((r) => r.device_id));
  const secrets = new Map(
    rows.filter((r) => r.secret).map((r) => [r.device_id, r.secret]),
  );
  return { ids, secrets };
}

/**
 * Verify a keyed device's write signature. Returns null when the request
 * may proceed, or a 403 Response. The signed string is
 * "<unix seconds>\n<canonical>", HMAC-SHA256 with the device secret, so
 * the Worker can attribute a write to a key it holds (#87/#107).
 */
async function verifySignature(request, secret, canonical) {
  const rawTs = request.headers.get("x-timestamp");
  const ts = rawTs === null || rawTs === "" ? NaN : Number(rawTs);
  const sig = request.headers.get("x-signature") || "";
  if (!Number.isInteger(ts) || sig === "") {
    return json(
      403,
      err("bad-signature", "X-Timestamp and X-Signature are required for a keyed device"),
    );
  }
  const now = Math.floor(Date.now() / 1000);
  if (Math.abs(now - ts) > 600) {
    return json(403, err("bad-signature", "signature timestamp is outside the 10 minute window"));
  }
  const want = await hmacB64(secret, String(ts) + "\n" + canonical);
  if (!timingSafeEqual(sig, want)) {
    return json(403, err("bad-signature", "signature does not match the device key"));
  }
  return null;
}

async function hmacB64(secretB64, message) {
  const keyBytes = b64urlDecode(secretB64);
  const key = await crypto.subtle.importKey(
    "raw",
    keyBytes,
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const mac = await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(message));
  return b64urlEncode(new Uint8Array(mac));
}

function b64urlDecode(s) {
  const b64 = s.replace(/-/g, "+").replace(/_/g, "/");
  const pad = b64.length % 4 === 0 ? "" : "=".repeat(4 - (b64.length % 4));
  const bin = atob(b64 + pad);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

function b64urlEncode(bytes) {
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function timingSafeEqual(a, b) {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}

async function handleDevicesList(request, env) {
  const { state, response } = await readDeviceState(env);
  if (response) return response;
  if (state.ids === null) {
    const denied = legacyDenied(request, env);
    if (denied) return denied;
  } else {
    // The roster is the list of ids the pull path trusts, so it needs the
    // same per-device credential as a pull (#272): a Bearer no longer
    // discloses it.
    const denied = await requireDevice(request, state, "GET /v1/devices\n");
    if (denied) return denied;
  }
  try {
    const res = await env.DB.prepare("SELECT device_id, approved_at FROM devices ORDER BY approved_at ASC").all();
    return json(200, { ok: true, devices: res.results || [] });
  } catch (e) {
    return json(500, err("storage-error", `devices list failed: ${e && e.message}`));
  }
}

/// Enrollment nonce lifetime, seconds.
const INVITE_TTL_SECONDS = 900;

/** The 403 for a nonce that could not be spent, in its own words. */
function nonceRefused(reason) {
  return json(
    403,
    err(
      "invite-required",
      reason === "wrong-device"
        ? "this invite was minted for another device id; ask a keeper for one for this device"
        : "invite is unknown, already used, or expired; ask a keeper for a new one",
    ),
  );
}

/**
 * Consume a one-time enrollment nonce atomically (#107/#272). The UPDATE
 * *is* the check, so two concurrent enrolls cannot both spend one nonce, and
 * a nonce never enrolls a different id than the one it was minted for:
 * `binding` is "target" (the nonce must have been minted for this exact id —
 * how a keyless member is re-keyed) or "open" (an unbound nonce, or one
 * minted for this id — how a device joins). Returns null when the nonce was
 * spent, or a reason string when it was refused.
 */
async function consumeNonce(env, nonce, now, deviceId, binding) {
  if (typeof nonce !== "string" || nonce === "") return "missing";
  const target =
    binding === "target" ? "AND device_id = ?" : "AND (device_id IS NULL OR device_id = ?)";
  const res = await env.DB.prepare(
    `UPDATE invites SET used_at = ? WHERE nonce = ? AND used_at IS NULL AND expires_at > ? ${target}`,
  )
    .bind(now, nonce, now, deviceId)
    .run();
  if (res && res.meta && res.meta.changes >= 1) return null;
  // Refused: one extra read (only on this path) so the message can say
  // whether the nonce belonged to another device.
  const row = await env.DB.prepare("SELECT nonce, device_id FROM invites WHERE nonce = ?")
    .bind(nonce)
    .first();
  if (row && row.device_id && row.device_id !== deviceId) return "wrong-device";
  return "unusable";
}

/**
 * Mint a one-time enrollment nonce (#107/#272). Two credentials may ask: the
 * owner admin credential, or an enrolled device that signs the request with
 * its own write key. On an empty allowlist only the owner credential exists
 * — nothing is enrolled — and minting there is how the owner hands out the
 * first invite without ever putting a credential in a string.
 *
 * `?device_id=<id>` binds the nonce to one target: the enroll it authorizes
 * must present that id, and revoking that id deletes it. Without it the
 * nonce is unbound (whoever holds the string may join as a new device).
 * The signed canonical covers the target (#272 finding 4).
 */
async function handleInvitesMint(request, url, env) {
  const target = url.searchParams.get("device_id") || "";
  if (target.length > 128) {
    return json(400, err("invalid", "device_id must be at most 128 chars"));
  }
  const { state, response } = await readDeviceState(env);
  if (response) return response;
  const sender = request.headers.get("x-device") || "";
  const owner = adminAuth(request, env) === "ok";
  // A device that is enrolled *and* keyed mints on its own credential, and is
  // recorded as the minter, so revoking it invalidates what it minted — even
  // when it also holds the owner credential. A wrong signature is never
  // papered over by the owner path.
  let minter = "";
  if (state.ids !== null && sender !== "" && state.ids.has(sender) && state.secrets.has(sender)) {
    const denied = await requireDevice(request, state, "POST /v1/invites\n" + target);
    if (denied) return denied;
    minter = sender;
  } else if (!owner) {
    if (state.ids === null) {
      // Nothing is enrolled, so the owner credential is the only one there
      // is: no mint, and no "nobody is enrolled yet" disclosure either.
      return adminDenied(adminAuth(request, env));
    }
    const denied = await requireDevice(request, state, "POST /v1/invites\n" + target);
    if (denied) return denied;
    minter = sender;
  }
  const nonce = mintNonce();
  const now = Math.floor(Date.now() / 1000);
  const expires = now + INVITE_TTL_SECONDS;
  try {
    await env.DB.prepare(
      "INSERT INTO invites(nonce, created_at, expires_at, used_at, minted_by, device_id) VALUES(?, ?, ?, NULL, ?, ?)",
    )
      .bind(nonce, now, expires, minter, target === "" ? null : target)
      .run();
  } catch (e) {
    return json(500, err("storage-error", "invite mint failed: " + (e && e.message)));
  }
  return json(200, {
    ok: true,
    nonce,
    expires_at: expires,
    device_id: target === "" ? null : target,
  });
}

function mintNonce() {
  const bytes = new Uint8Array(32);
  crypto.getRandomValues(bytes);
  return b64urlEncode(bytes);
}

async function handleDevicesEnroll(request, env) {
  // Read the raw text once: the signature covers these exact bytes, so a
  // captured signature cannot be spliced onto a different secret (#272
  // finding 4).
  const raw = await request.text();
  let body;
  try {
    body = JSON.parse(raw);
  } catch {
    return json(400, err("invalid", "enroll body must be JSON"));
  }
  const id = body && body.device_id;
  if (typeof id !== "string" || id.trim() === "" || id.length > 128) {
    return json(400, err("invalid", "enroll needs a non-empty device_id (max 128 chars)"));
  }
  // Optional per-device write secret (#87/#107): 32 bytes, base64url.
  const secret = body && body.secret;
  if (
    secret !== undefined &&
    (typeof secret !== "string" || !/^[A-Za-z0-9_-]{43}$/.test(secret))
  ) {
    return json(400, err("invalid", "secret must be 43 base64url chars (32 bytes)"));
  }
  // Whose credential may register this id (#272):
  // - empty allowlist: the owner credential (its own first device), or an
  //   owner-minted nonce (a joiner invited before anything was enrolled);
  // - active allowlist, new id: a nonce (unbound, or bound to this id) plus
  //   a write key. The owner credential alone cannot add an id, so a revoked
  //   device holding it cannot re-enroll itself;
  // - active allowlist, existing keyed id: **that key's own signature** over
  //   the body. A nonce is never enough: a keeper holding an invite could
  //   otherwise install its own key on another device's id and sign as it;
  // - active allowlist, existing keyless id: a nonce minted for that exact
  //   id (it has nothing to sign with, and an unbound nonce could be spent
  //   on a different member).
  const nonce = body && body.nonce;
  const { state, response } = await readDeviceState(env);
  if (response) return response;
  const now = Math.floor(Date.now() / 1000);
  if (state.ids === null) {
    if (adminAuth(request, env) !== "ok") {
      if (typeof nonce !== "string" || nonce === "") {
        return json(
          403,
          err(
            "invite-required",
            "the allowlist is empty: enroll with the owner credential, or with an owner-minted invite (`anamn sync invite`)",
          ),
        );
      }
      if (!secret) {
        return json(400, err("invalid", "enroll with an invite needs a write secret"));
      }
      const refused = await consumeNonce(env, nonce, now, id, "open");
      if (refused) return nonceRefused(refused);
    }
  } else if (state.ids.has(id)) {
    if (state.secrets.has(id)) {
      const denied = await requireDevice(request, state, "POST /v1/devices\n" + raw, id);
      if (denied) return denied;
    } else {
      if (typeof nonce !== "string" || nonce === "") {
        return json(
          403,
          err(
            "bad-signature",
            "this enrolled device registered no write key: ask a keeper for `anamn sync invite --for <id>`",
          ),
        );
      }
      if (!secret) {
        return json(400, err("invalid", "enroll on an active allowlist needs a write secret"));
      }
      const refused = await consumeNonce(env, nonce, now, id, "target");
      if (refused) return nonceRefused(refused);
    }
  } else {
    if (typeof nonce !== "string" || nonce === "") {
      return json(403, err("invite-required", "the allowlist is active: enroll needs a one-time invite from a keeper (`anamn sync invite`)"));
    }
    if (!secret) {
      return json(400, err("invalid", "enroll on an active allowlist needs a write secret"));
    }
    const refused = await consumeNonce(env, nonce, now, id, "open");
    if (refused) return nonceRefused(refused);
  }
  try {
    const res = await env.DB.prepare(
      "INSERT OR IGNORE INTO devices(device_id, approved_at) VALUES(?, ?)",
    ).bind(id, Date.now()).run();
    if (secret) {
      await env.DB.prepare(
        "INSERT INTO device_keys(device_id, secret) VALUES(?, ?) ON CONFLICT(device_id) DO UPDATE SET secret = excluded.secret",
      ).bind(id, secret).run();
    }
    const enrolled = res && res.meta ? res.meta.changes > 0 : true;
    return json(200, { ok: true, enrolled, device_id: id });
  } catch (e) {
    return json(500, err("storage-error", "enroll failed: " + (e && e.message)));
  }
}

async function handleDevicesRevoke(request, url, env) {
  const id = url.searchParams.get("device_id") || "";
  if (id === "") {
    return json(400, err("invalid", "revoke needs ?device_id=<id>"));
  }
  // Emptying the allowlist returns the mailbox to legacy bearer-only mode,
  // where any Bearer reads and prunes. That is never silent: it needs the
  // owner credential *and* `?reopen=bootstrap` (#272 finding 3c).
  const reopen = url.searchParams.get("reopen") === "bootstrap";
  const { state, response } = await readDeviceState(env);
  if (response) return response;
  // Two credentials may revoke: the owner's admin credential, and an
  // enrolled device that signs with its own write key (over the target id,
  // #272 finding 4). A keyless enrolled device has no credential and is
  // refused, so it is not a bearer-only path.
  const owner = adminAuth(request, env) === "ok";
  const before = state.ids === null ? 0 : state.ids.size;
  if (state.ids === null) {
    const denied = legacyDenied(request, env);
    if (denied) return denied;
  } else if (!owner) {
    const caller = url.searchParams.get("caller") || "";
    const denied = await requireDevice(request, state, "DELETE /v1/devices\n" + id, caller);
    if (denied) return denied;
  }
  // The guard lives in the statement, not in a check-then-delete: two
  // concurrent revokes of each other cannot both see "2 members" and both
  // delete (#272 finding 5). The owner's explicit reopen skips it.
  const guard = reopen ? "" : " AND (SELECT COUNT(*) FROM devices) > 1";
  let deleted;
  try {
    deleted = await env.DB.prepare(`DELETE FROM devices WHERE device_id = ?${guard}`)
      .bind(id)
      .run();
  } catch (e) {
    return json(500, err("storage-error", "revoke failed: " + (e && e.message)));
  }
  const revoked = !!(deleted && deleted.meta && deleted.meta.changes > 0);
  if (!revoked) {
    if (state.ids.has(id) && state.ids.size === 1 && !reopen) {
      return json(
        409,
        err(
          "last-device",
          "refusing to revoke the last device: an empty allowlist returns the mailbox to legacy bootstrap mode (any Bearer can read and prune). The owner may do it deliberately with the owner credential plus `?reopen=bootstrap` (CLI: `anamn sync revoke <id> --reopen-bootstrap`).",
        ),
      );
    }
    // Not a member: idempotent success, nothing touched.
    return json(200, {
      ok: true,
      revoked: false,
      device_id: id,
      mailbox_mode: before > 0 ? "allowlist" : "bootstrap",
    });
  }
  try {
    // Drop the key with the membership — a leftover row is invisible to the
    // allowlist and any later enroll overwrites it — and every unused invite
    // this device held or was the target of, so a nonce minted before the
    // revoke cannot bring it back inside its 15 minutes (#272 finding 2).
    await env.DB.batch([
      env.DB.prepare("DELETE FROM device_keys WHERE device_id = ?").bind(id),
      env.DB.prepare(
        "DELETE FROM invites WHERE (minted_by = ? AND minted_by != '') OR (device_id = ? AND device_id IS NOT NULL)",
      ).bind(id, id),
    ]);
  } catch (e) {
    return json(500, err("storage-error", "revoke cleanup failed: " + (e && e.message)));
  }
  const remaining = Math.max(0, before - 1);
  const body = { ok: true, revoked, device_id: id, mailbox_mode: remaining > 0 ? "allowlist" : "bootstrap" };
  if (remaining === 0) {
    body.note =
      "the allowlist is empty: the mailbox is back to legacy bearer-only mode (any Bearer can read and prune); enroll a device to activate enforcement again";
  }
  return json(200, body);
}

async function handleGc(request, env) {
  const { state, response } = await readDeviceState(env);
  if (response) return response;
  if (state.ids === null) {
    // Legacy shared-token mode: nothing is enrolled yet.
    const denied = legacyDenied(request, env);
    if (denied) return denied;
  } else {
    // A prune is state-changing, so it needs the same per-device credential
    // as a push (#272): it used to run unsigned whenever X-Device was
    // absent, which let any Bearer — including a revoked device's — delete
    // the oldest prefix.
    const denied = await requireDevice(request, state, "POST /v1/gc\n");
    if (denied) return denied;
  }
  const cap = Number(env.MAILBOX_MAX_EVENTS || MAILBOX_MAX_EVENTS);
  const keep = Number(env.MAILBOX_KEEP_EVENTS || MAILBOX_KEEP_EVENTS);
  let row;
  try {
    row = await env.DB.prepare(
      "SELECT COUNT(*) AS n, MAX(seq) AS max_seq FROM events",
    ).first();
  } catch (e) {
    return json(500, err("storage-error", `gc count failed: ${e && e.message}`));
  }
  const n = row && row.n ? Number(row.n) : 0;
  const maxSeq = row && row.max_seq ? Number(row.max_seq) : 0;
  if (n <= cap || maxSeq === 0) {
    return json(200, { ok: true, pruned: 0, kept: n });
  }
  const cutoff = maxSeq - keep;
  try {
    const res = await env.DB.prepare("DELETE FROM events WHERE seq <= ?")
      .bind(cutoff)
      .run();
    const pruned = (res && res.meta && res.meta.changes) || 0;
    return json(200, { ok: true, pruned, kept: n - pruned });
  } catch (e) {
    return json(500, err("storage-error", `gc delete failed: ${e && e.message}`));
  }
}

function err(code, message) {
  return { ok: false, error: { code, message } };
}

function json(status, value) {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  });
}
