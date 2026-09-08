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
//! - Quota is fail-closed: the day's reserved writes plus the incoming
//!   batch must fit the Free-tier daily budget or the push is rejected
//!   with 429 and NOTHING is written (local outbox queues).
//! - Batch budget: 20 events / 128 KiB default, hard cap 48 / 256 KiB.
//! - A default 20-event push uses 22 D1 statements (quota SELECT + N INSERTs
//!   + quota upsert). Hard cap 48 so N+2 never exceeds D1 Free 50 queries/invocation.

// Default batch budget: 20 events or 128 KiB.
export const DEFAULT_MAX_EVENTS = 20;
export const DEFAULT_MAX_BYTES = 128 * 1024;
// Hard cap: 48 events so 1 quota SELECT + N inserts + 1 quota upsert <= 50.
export const HARD_MAX_EVENTS = 48;
export const HARD_MAX_BYTES = 256 * 1024;
// Mailbox retention: prune oldest prefix when over 50k events (P6a).
export const MAILBOX_MAX_EVENTS = 50_000;
export const MAILBOX_KEEP_EVENTS = 40_000;
// Conservative Free-tier daily write guard (env.QUOTA_DAILY_WRITES overrides).
export const DEFAULT_DAILY_WRITE_BUDGET = 100_000;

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
    if (request.method === "POST" && url.pathname === "/v1/gc") {
      return handleGc(env);
    }
    return json(404, err("not-found", "unknown route"));
  },
};

/**
 * Auth check. Returns "ok", "unsigned", or "unconfigured".
 * Fail-closed: without a configured token nothing is trusted.
 */
export function checkAuth(request, env) {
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
  let body;
  try {
    body = await request.json();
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

  // Fail-closed quota reservation: read the day's reserved writes; any
  // check error or an over-budget batch rejects the push with nothing
  // written, so the local outbox simply queues.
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

  // One INSERT per event plus one quota upsert: a default 20-event batch
  // is 21 statements, under the 50-statement budget. D1 executes batch()
  // atomically, so a mid-batch failure writes nothing.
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

async function handleGc(env) {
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
