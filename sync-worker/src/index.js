//! anamn sync mailbox Worker (WP6, local-only reference).
//!
//! D1-only mailbox: devices POST opaque (client-encrypted) events and GET
//! them back. The cloud holds ciphertext plus metadata; device SQLite is
//! authoritative and plaintext never reaches this store.
//!
//! Rules (stable, see docs/sync-selfhost.md):
//! - Auth is a pre-shared Bearer token (`SYNC_TOKEN` Worker secret, set via
//!   `wrangler secret put` on your own machine). Missing/invalid auth is
//!   rejected as `unsigned`; when no token is configured the Worker fails
//!   closed and rejects everything.
//! - Batch budget: 20 events / 128 KiB default, hard cap 47 / 256 KiB.
//! - A default 20-event push uses 23 D1 statements (devices SELECT +
//!   quota SELECT + N INSERTs + quota upsert). Hard cap 47 so N+3 never
//!   exceeds D1 Free 50 queries/invocation.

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
    const auth = checkAuth(request, env);
    if (auth !== "ok") {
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
    const url = new URL(request.url);
    if (request.method === "POST" && url.pathname === "/v1/push") {
      return handlePush(request, env);
    }
    if (request.method === "GET" && url.pathname === "/v1/pull") {
      return handlePull(url, env);
    }
    if (request.method === "GET" && url.pathname === "/v1/devices") {
      return handleDevicesList(env);
    }
    if (request.method === "POST" && url.pathname === "/v1/devices") {
      return handleDevicesEnroll(request, env);
    }
    if (request.method === "DELETE" && url.pathname === "/v1/devices") {
      return handleDevicesRevoke(request, url, env);
    }
    if (request.method === "POST" && url.pathname === "/v1/invites") {
      return handleInvitesMint(request, env);
    }
    if (request.method === "POST" && url.pathname === "/v1/gc") {
      return handleGc(request, env);
    }
    return json(404, err("not-found", "unknown route"));
  },
};

/**
 * Auth check. Returns "ok", "unsigned", or "unconfigured".
 * Fail-closed: without a configured token nothing is trusted.
 */
function checkAuth(request, env) {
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

  // P7 membership: when the allowlist is non-empty, every distinct
  // event device must be enrolled. Checked before quota so rejected
  // devices consume no budget and write nothing (local outbox queues).
  let state;
  try {
    state = await deviceState(env);
  } catch (e) {
    return json(500, err("storage-error", "device check failed: " + (e && e.message)));
  }
  if (state.ids !== null) {
    const unknown = [...new Set(clean.map((e) => e.device_id))].filter((d) => !state.ids.has(d));
    if (unknown.length > 0) {
      return json(403, err("unknown-device", "device not enrolled; owner runs `anamn sync enroll` per keeper"));
    }
  }
  // Per-device write signature (#87/#107): an event from a device that
  // registered a key must be signed by that device, and a signed push may
  // only carry the sender's own events.
  const senders = new Set(clean.map((e) => e.device_id));
  const sender = request.headers.get("x-device") || "";
  if (sender) {
    // A keyed sender must sign; either way it may only push its own events,
    // so one device can never write as another.
    if (state.secrets.has(sender)) {
      const denied = await verifySignature(
        request,
        state.secrets.get(sender),
        "POST /v1/push\n" + raw,
      );
      if (denied) return denied;
    }
    if ([...senders].some((d) => d !== sender)) {
      return json(403, err("bad-signature", "a push may only carry the sender's own device_id"));
    }
  } else if ([...senders].some((d) => state.secrets.has(d))) {
    return json(403, err("bad-signature", "this device registered a write key: X-Device, X-Timestamp and X-Signature are required"));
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

async function handlePull(url, env) {
  const since = Number(url.searchParams.get("since") || 0);
  if (!Number.isInteger(since) || since < 0) {
    return json(400, err("invalid", "since must be a non-negative integer"));
  }
  let limit = Number(url.searchParams.get("limit") || DEFAULT_MAX_EVENTS);
  if (!Number.isInteger(limit) || limit <= 0) {
    return json(400, err("invalid", "limit must be a positive integer"));
  }
  limit = Math.min(limit, HARD_MAX_EVENTS);
  // P7 membership: callers send ?device=<own-id>; unknown or missing
  // devices are rejected once the owner enrolls the first keeper.
  try {
    const state = await deviceState(env);
    if (state.ids !== null) {
      const device = url.searchParams.get("device") || "";
      if (!state.ids.has(device)) {
        return json(403, err("unknown-device", "device not enrolled; owner runs `anamn sync enroll` per keeper"));
      }
    }
  } catch (e) {
    return json(500, err("storage-error", "device check failed: " + (e && e.message)));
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
 * Bearer-authed traffic allowed). `secrets` holds only devices that
 * registered a key; the rest are legacy and are not signature-checked.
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

async function handleDevicesList(env) {
  try {
    const res = await env.DB.prepare("SELECT device_id, approved_at FROM devices ORDER BY approved_at ASC").all();
    return json(200, { ok: true, devices: res.results || [] });
  } catch (e) {
    return json(500, err("storage-error", `devices list failed: ${e && e.message}`));
  }
}

/// Enrollment nonce lifetime, seconds.
const INVITE_TTL_SECONDS = 900;

/**
 * Mint a one-time enrollment nonce (#107). Only an enrolled device that
 * signed the request can mint one, so a revoked device cannot invite
 * itself back in. On an empty allowlist there is nothing to gate yet.
 */
async function handleInvitesMint(request, env) {
  const sender = request.headers.get("x-device") || "";
  let state;
  try {
    state = await deviceState(env);
  } catch (e) {
    return json(500, err("storage-error", "device check failed: " + (e && e.message)));
  }
  if (state.ids === null) {
    return json(
      409,
      err("invite-not-needed", "the allowlist is empty: enroll freely, no invite needed"),
    );
  }
  if (!sender || !state.ids.has(sender)) {
    return json(403, err("unknown-device", "only an enrolled device can mint an invite"));
  }
  if (!state.secrets.has(sender)) {
    return json(
      403,
      err("bad-signature", "this device has no registered write key: run `anamn sync enroll`"),
    );
  }
  const denied = await verifySignature(request, state.secrets.get(sender), "POST /v1/invites\n");
  if (denied) return denied;
  const nonce = mintNonce();
  const now = Math.floor(Date.now() / 1000);
  const expires = now + INVITE_TTL_SECONDS;
  try {
    await env.DB.prepare(
      "INSERT INTO invites(nonce, created_at, expires_at, used_at) VALUES(?, ?, ?, NULL)",
    )
      .bind(nonce, now, expires)
      .run();
  } catch (e) {
    return json(500, err("storage-error", "invite mint failed: " + (e && e.message)));
  }
  return json(200, { ok: true, nonce, expires_at: expires });
}

function mintNonce() {
  const bytes = new Uint8Array(32);
  crypto.getRandomValues(bytes);
  return b64urlEncode(bytes);
}

async function handleDevicesEnroll(request, env) {
  let body;
  try {
    body = await request.json();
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
  // On an active allowlist a device may only join with a keeper-minted,
  // unused, unexpired one-time nonce (#107), so a revoked device cannot
  // re-enroll itself. An empty allowlist is the bootstrap: enroll freely.
  const nonce = body && body.nonce;
  let state;
  try {
    state = await deviceState(env);
  } catch (e) {
    return json(500, err("storage-error", "device check failed: " + (e && e.message)));
  }
  if (state.ids !== null) {
    if (state.ids.has(id)) {
      // Refreshing an existing membership (registering or rotating a
      // secret): a device that already has a key must sign, so a Bearer
      // holder cannot take the id over by re-registering it.
      if (state.secrets.has(id)) {
        const denied = await verifySignature(request, state.secrets.get(id), "POST /v1/devices\n");
        if (denied) return denied;
      }
    } else {
      if (typeof nonce !== "string" || nonce === "") {
        return json(403, err("invite-required", "the allowlist is active: enroll needs a one-time invite from a keeper (`anamn sync invite`)"));
      }
      if (!secret) {
        return json(400, err("invalid", "enroll on an active allowlist needs a write secret"));
      }
      const now = Math.floor(Date.now() / 1000);
      // Consume the nonce in one atomic statement: a SELECT-then-UPDATE
      // would let two concurrent enrolls both pass the check.
      let consumed;
      try {
        consumed = await env.DB.prepare(
          "UPDATE invites SET used_at = ? WHERE nonce = ? AND used_at IS NULL AND expires_at > ?",
        )
          .bind(now, nonce, now)
          .run();
      } catch (e) {
        return json(500, err("storage-error", "invite consume failed: " + (e && e.message)));
      }
      if (!consumed || !consumed.meta || consumed.meta.changes < 1) {
        return json(403, err("invite-required", "invite is unknown, already used, or expired; ask a keeper for a new one"));
      }
    }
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
  // Only an enrolled device may revoke, so a device that was ejected
  // cannot turn around and eject a keeper (#107).
  let state;
  try {
    state = await deviceState(env);
  } catch (e) {
    return json(500, err("storage-error", "device check failed: " + (e && e.message)));
  }
  if (state.ids !== null) {
    const caller = url.searchParams.get("caller") || "";
    if (!state.ids.has(caller)) {
      return json(403, err("unknown-device", "only an enrolled device can revoke another"));
    }
    // A keyed caller must sign, so a revoked device (key deleted) or any
    // other Bearer holder cannot pass itself off as a keeper to wipe the
    // allowlist and re-bootstrap (#107).
    if (state.secrets.has(caller)) {
      const denied = await verifySignature(request, state.secrets.get(caller), "DELETE /v1/devices\n");
      if (denied) return denied;
    }
  }
  try {
    // Revoke the key with the membership: leaving the key behind would
    // resurrect it through the LEFT JOIN if the id were re-enrolled, and a
    // legacy re-enroll would then be silently held to a signature.
    const res = await env.DB.batch([
      env.DB.prepare("DELETE FROM devices WHERE device_id = ?").bind(id),
      env.DB.prepare("DELETE FROM device_keys WHERE device_id = ?").bind(id),
    ]);
    const revoked = res && res[0] && res[0].meta ? res[0].meta.changes > 0 : false;
    return json(200, { ok: true, revoked, device_id: id });
  } catch (e) {
    return json(500, err("storage-error", "revoke failed: " + (e && e.message)));
  }
}

async function handleGc(request, env) {
  // The same per-device signature rule as a push (#87/#107).
  const sender = request.headers.get("x-device") || "";
  if (sender) {
    let state;
    try {
      state = await deviceState(env);
    } catch (e) {
      return json(500, err("storage-error", "device check failed: " + (e && e.message)));
    }
    if (state.secrets.has(sender)) {
      const denied = await verifySignature(request, state.secrets.get(sender), "POST /v1/gc\n");
      if (denied) return denied;
    }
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
