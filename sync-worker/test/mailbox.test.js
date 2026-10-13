//! WP6 mailbox Worker tests (vitest, fake D1 only).
//! Covers: unsigned rejected, fail-closed quota, 20-event batch under
//! 50 D1 statements, hard caps, dedupe, pull ordering, and the #272 route
//! gates (signed pull/roster/gc, no Bearer-side keying or keyless path, the
//! last-device guard, and the owner/per-device credential split).

import { describe, expect, it } from "vitest";
import worker from "../src/index.js";
import { HARD_MAX_BYTES, HARD_MAX_EVENTS } from "../src/config.js";
import { createFakeDb, env } from "./fake-d1.js";

function req(path, { method = "GET", token = "test-token", body, raw, headers: extra } = {}) {
  const headers = { ...(extra || {}) };
  if (token) headers["authorization"] = "Bearer " + token;
  return new Request("https://mailbox.local" + path, {
    method,
    headers,
    body: raw !== undefined ? raw : body === undefined ? undefined : JSON.stringify(body),
  });
}

function events(n, device = "dev-A") {
  return Array.from({ length: n }, (_, i) => ({
    event_id: `ev-${i}`,
    device_id: device,
    payload: `ciphertext-${i}`,
  }));
}

const SECRET = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"; // 32 zero bytes

/**
 * A per-device Bearer: the credential a device paired by a v3 invite holds
 * (#272). It is *not* the Worker's admin credential, so it carries none of
 * the owner powers — minting an invite, retiring the last device, or the
 * bootstrap enroll.
 */
const DEVICE_TOKEN = "device-own-token";

function b64url(bytes) {
  let s = "";
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

async function hmac(secret, message) {
  const b64 = secret.replace(/-/g, "+").replace(/_/g, "/");
  const pad = b64.length % 4 === 0 ? "" : "=".repeat(4 - (b64.length % 4));
  const bin = atob(b64 + pad);
  const keyBytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) keyBytes[i] = bin.charCodeAt(i);
  const key = await crypto.subtle.importKey(
    "raw",
    keyBytes,
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const mac = await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(message));
  return b64url(new Uint8Array(mac));
}

/**
 * Enroll one device, signing the request like the real client does: the
 * canonical string is the route plus the exact JSON body (#272 finding 4),
 * so a captured signature cannot be spliced onto a different secret.
 */
async function enrollRaw(e, body, opts = {}) {
  const deviceId = opts.device || body.device_id;
  const raw = JSON.stringify(body);
  const ts = opts.ts === undefined ? Math.floor(Date.now() / 1000) : opts.ts;
  const canonical = "POST /v1/devices\n" + raw;
  const headers = { "x-device": deviceId, "x-timestamp": String(ts) };
  if (opts.secret) {
    headers["x-signature"] = await hmac(
      opts.secret,
      String(ts) + "\n" + (opts.canonical || canonical),
    );
  } else if (opts.sign) {
    headers["x-signature"] = opts.sign;
  }
  return worker.fetch(
    req("/v1/devices", {
      method: "POST",
      token: opts.token === undefined ? "test-token" : opts.token,
      raw,
      headers,
    }),
    e,
  );
}

/** Enroll one device, signing the request like the real client does. */
async function enrollDevice(e, device_id, secret, nonce) {
  const body = { device_id };
  if (secret) body.secret = secret;
  if (nonce) body.nonce = nonce;
  const res = await enrollRaw(e, body, { secret });
  return { status: res.status, json: await res.json() };
}

/**
 * Mint a one-time enrollment invite from an enrolled, keyed keeper. `target`
 * binds the nonce to one device id, and the canonical string covers it
 * (#272 findings 1/4).
 */
async function mintInvite(e, device_id, secret, token = "test-token", target = "") {
  const ts = Math.floor(Date.now() / 1000);
  const sig = await hmac(secret, String(ts) + "\n" + "POST /v1/invites\n" + target);
  const path = target === "" ? "/v1/invites" : `/v1/invites?device_id=${target}`;
  const res = await worker.fetch(
    req(path, {
      method: "POST",
      token,
      raw: "",
      headers: { "x-device": device_id, "x-timestamp": String(ts), "x-signature": sig },
    }),
    e,
  );
  return { status: res.status, json: await res.json() };
}


/** Push with a device signature (the keyed-device path). `token: null`
 * drops the Authorization header: a device paired by a v3 invite carries no
 * mailbox Bearer at all (#272). */
async function signedPush(e, body, opts = {}) {
  const deviceId = opts.deviceId || "dev-A";
  const raw = JSON.stringify(body);
  const ts = opts.ts === undefined ? Math.floor(Date.now() / 1000) : opts.ts;
  const canonical = "POST /v1/push\n" + raw;
  let sig = await hmac(opts.secret || SECRET, String(ts) + "\n" + canonical);
  if (opts.tamper) sig = sig.slice(0, -1) + (sig.endsWith("A") ? "B" : "A");
  return worker.fetch(
    req("/v1/push", {
      method: "POST",
      raw,
      token: opts.token === undefined ? "test-token" : opts.token,
      headers: { "x-device": deviceId, "x-timestamp": String(ts), "x-signature": sig },
    }),
    e,
  );
}

/** Revoke with a keyed caller's signature (the Worker requires it). The
 * caller's `token` is the credential it presents; `DEVICE_TOKEN` is a
 * per-device Bearer (not the owner credential). The canonical covers the
 * target id (#272 finding 4); `reopen` asks the owner path to empty the
 * allowlist deliberately. */
async function signedRevoke(
  e,
  caller,
  target,
  secret = SECRET,
  token = "test-token",
  opts = {},
) {
  const ts = Math.floor(Date.now() / 1000);
  const canonical = opts.canonical || "DELETE /v1/devices\n" + target;
  const sig = await hmac(secret, String(ts) + "\n" + canonical);
  const reopen = opts.reopen ? "&reopen=bootstrap" : "";
  return worker.fetch(
    req("/v1/devices?device_id=" + target + "&caller=" + caller + reopen, {
      method: "DELETE",
      token,
      headers: { "x-device": caller, "x-timestamp": String(ts), "x-signature": sig },
    }),
    e,
  );
}

/**
 * A signed request from an enrolled device (#272): `X-Device`,
 * `X-Timestamp` and the HMAC over `canonical`. `token` is the Bearer to
 * send; pass `null` to send none, which is what a device paired by a v3
 * invite does (its own secret is the credential, carried by the signature).
 */
async function deviceFetch(e, { method = "GET", path, canonical, device = "dev-A", secret = SECRET, token = "test-token", body }) {
  const ts = Math.floor(Date.now() / 1000);
  const sig = await hmac(secret, String(ts) + "\n" + canonical);
  return worker.fetch(
    req(path, {
      method,
      token,
      body,
      headers: { "x-device": device, "x-timestamp": String(ts), "x-signature": sig },
    }),
    e,
  );
}

/// Signed pull (`GET /v1/pull`, #272).
function signedPull(e, device, secret = SECRET, { since = 0, limit = 20, token = "test-token" } = {}) {
  return deviceFetch(e, {
    path: `/v1/pull?device=${device}&since=${since}&limit=${limit}`,
    canonical: "GET /v1/pull\n",
    device,
    secret,
    token,
  });
}

/// Signed roster (`GET /v1/devices`, #272).
function signedRoster(e, device, secret = SECRET, token = "test-token") {
  return deviceFetch(e, {
    path: "/v1/devices",
    canonical: "GET /v1/devices\n",
    device,
    secret,
    token,
  });
}

/// Signed gc (`POST /v1/gc`, #272).
function signedGc(e, device, secret = SECRET, token = "test-token") {
  return deviceFetch(e, {
    method: "POST",
    path: "/v1/gc",
    canonical: "POST /v1/gc\n",
    device,
    secret,
    token,
  });
}

/** Enroll a device that registers no write key (legacy, empty allowlist). */
async function enrollKeyless(e, device_id) {
  return worker.fetch(req("/v1/devices", { method: "POST", body: { device_id } }), e);
}

/** Admit a keeper: the first bootstraps, later ones arrive by invite. */
async function enrollByInvite(e, device_id) {
  // A signed roster answers only for an already-enrolled device (#272); any
  // other answer means nobody is enrolled yet, so this is the bootstrap.
  const list = await signedRoster(e, "dev-A");
  const devices = list.status === 200 ? (await list.json()).devices || [] : [];
  if (devices.length === 0) return enrollDevice(e, device_id, SECRET);
  const nonce = (await mintInvite(e, "dev-A", SECRET)).json.nonce;
  return enrollDevice(e, device_id, SECRET, nonce);
}

async function push(envObj, body, token = "test-token") {
  const res = await worker.fetch(
    req("/v1/push", { method: "POST", token, body }),
    envObj,
  );
  return { status: res.status, json: await res.json() };
}

describe("auth", () => {
  it("rejects unsigned push and pull", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    const pushRes = await worker.fetch(
      req("/v1/push", { method: "POST", token: null, body: { events: events(1) } }),
      e,
    );
    expect(pushRes.status).toBe(401);
    expect((await pushRes.json()).error.code).toBe("unsigned");

    const pullRes = await worker.fetch(req("/v1/pull", { token: null }), e);
    expect(pullRes.status).toBe(401);
    expect((await pullRes.json()).error.code).toBe("unsigned");
  });

  it("rejects a wrong token", async () => {
    const fake = createFakeDb();
    const { status } = await push(env(fake), { events: events(1) }, "wrong");
    expect(status).toBe(401);
  });

  it("fails closed with no SYNC_TOKEN configured", async () => {
    const fake = createFakeDb();
    const { status, json } = await push({ DB: fake.db }, { events: events(1) });
    expect(status).toBe(500);
    expect(json.error.code).toBe("misconfigured");
    expect(fake.state.events).toHaveLength(0);
  });
});

describe("push batch", () => {
  it("accepts a 20-event batch using under 50 D1 statements", async () => {
    const fake = createFakeDb();
    const { status, json } = await push(env(fake), { events: events(20) });
    expect(status).toBe(200);
    expect(json.ok).toBe(true);
    expect(json.accepted).toBe(20);
    // 1 devices SELECT + 1 quota SELECT + 20 event INSERTs + 1 quota upsert = 23 prepares.
    expect(fake.state.statements.length).toBeLessThanOrEqual(50);
  });

  it("max-size batch stays at or under 50 D1 statements", async () => {
    const fake = createFakeDb();
    const { status, json } = await push(env(fake), { events: events(HARD_MAX_EVENTS) });
    expect(status).toBe(200);
    expect(json.accepted).toBe(HARD_MAX_EVENTS);
    expect(fake.state.statements.length).toBeLessThanOrEqual(50);
  });

  it("dedupes re-pushed event ids", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await push(e, { events: events(2) });
    const { status, json } = await push(e, { events: events(2) });
    expect(status).toBe(200);
    expect(json.accepted).toBe(0);
    expect(json.duplicates).toBe(2);
    expect(fake.state.events).toHaveLength(2);
  });

  it("refuses over-cap batches", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    const tooMany = await push(e, { events: events(HARD_MAX_EVENTS + 1) });
    expect(tooMany.status).toBe(413);
    const big = await push(e, {
      events: [{ event_id: "x", device_id: "d", payload: "z".repeat(HARD_MAX_BYTES) }],
    });
    expect(big.status).toBe(413);
    expect(fake.state.events).toHaveLength(0);
  });

  it("rejects malformed events without writing", async () => {
    const fake = createFakeDb();
    const { status } = await push(env(fake), { events: [{ device_id: "d" }] });
    expect(status).toBe(400);
    expect(fake.state.events).toHaveLength(0);
  });
});

describe("quota fail-closed", () => {
  it("rejects 429 with nothing written when over budget", async () => {
    const fake = createFakeDb();
    const e = env(fake, "test-token");
    e.QUOTA_DAILY_WRITES = 5;
    const full = await push(e, { events: events(5) });
    expect(full.status).toBe(200);
    const over = await push(e, { events: events(1) });
    expect(over.status).toBe(429);
    expect(over.json.error.code).toBe("quota-exceeded");
    expect(fake.state.events).toHaveLength(5);
  });

  it("returns 500 with nothing written when the quota check fails", async () => {
    const fake = createFakeDb({ failQuota: true });
    const { status, json } = await push(env(fake), { events: events(1) });
    expect(status).toBe(500);
    expect(json.error.code).toBe("storage-error");
    expect(fake.state.events).toHaveLength(0);
  });
});

describe("pull", () => {
  it("returns events in seq order with since/limit", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await push(e, { events: events(5) });
    const res = await worker.fetch(req("/v1/pull?since=2&limit=2"), e);
    expect(res.status).toBe(200);
    const { events: page } = await res.json();
    expect(page.map((r) => r.event_id)).toEqual(["ev-2", "ev-3"]);
    const rest = await worker.fetch(req("/v1/pull?since=4"), e);
    expect(((await rest.json()).events).map((r) => r.event_id)).toEqual(["ev-4"]);
  });
});

describe("gc prefix prune", () => {
  it("does nothing under the cap", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    e.MAILBOX_MAX_EVENTS = 10;
    e.MAILBOX_KEEP_EVENTS = 5;
    await push(e, { events: events(3) });
    const res = await worker.fetch(req("/v1/gc", { method: "POST" }), e);
    expect(res.status).toBe(200);
    const body = await res.json();
    expect(body.pruned).toBe(0);
    expect(fake.state.events).toHaveLength(3);
  });

  it("deletes the oldest prefix when over cap", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    e.MAILBOX_MAX_EVENTS = 5;
    e.MAILBOX_KEEP_EVENTS = 3;
    await push(e, { events: events(8) });
    const res = await worker.fetch(req("/v1/gc", { method: "POST" }), e);
    expect(res.status).toBe(200);
    const body = await res.json();
    expect(body.pruned).toBe(5);
    expect(fake.state.events.map((r) => r.event_id)).toEqual([
      "ev-5",
      "ev-6",
      "ev-7",
    ]);
  });
});

describe("P7 device allowlist", () => {
  async function enroll(e, device_id) {
    return enrollByInvite(e, device_id);
  }

  it("empty allowlist allows all traffic (legacy shared-token mode)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    const { status } = await push(e, { events: events(3, "dev-new") });
    expect(status).toBe(200);
    const pull = await worker.fetch(req("/v1/pull?since=0"), e);
    expect(pull.status).toBe(200);
  });

  it("enroll activates enforcement; unknown devices get 403, keepers converge", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    // Owner enrolls two keepers in one pass.
    for (const d of ["dev-A", "dev-B"]) {
      const r = await enroll(e, d);
      expect(r.status).toBe(200);
      expect(r.json.enrolled).toBe(true);
    }
    // Re-enroll is idempotent.
    const dup = await enroll(e, "dev-A");
    expect(dup.json.enrolled).toBe(false);
    // List shows both keepers (signed: the roster is not Bearer-readable).
    const list = await signedRoster(e, "dev-A");
    expect(list.status).toBe(200);
    expect((await list.json()).devices.map((d) => d.device_id).sort()).toEqual(["dev-A", "dev-B"]);
    // Keeper push/pull works with ?device= (A is keyed, so it signs).
    const ok = await signedPush(e, { events: events(2, "dev-A") });
    expect(ok.status).toBe(200);
    const pull = await signedPull(e, "dev-B");
    expect(pull.status).toBe(200);
    // Removed device C: push and pull both 403, nothing written.
    const badPush = await push(e, { events: events(1, "dev-C") });
    expect(badPush.status).toBe(403);
    // A Bearer-only push is not a device request at all (#272)...
    expect(badPush.json.error.code).toBe("bad-signature");
    // ...and a signed push from an id the allowlist does not know is refused
    // as unknown, before anything is written.
    const strangerPush = await signedPush(e, { events: events(1, "dev-C") }, { deviceId: "dev-C" });
    expect(strangerPush.status).toBe(403);
    expect((await strangerPush.json()).error.code).toBe("unknown-device");
    expect(fake.state.events).toHaveLength(2);
    const badPull = await worker.fetch(req("/v1/pull?since=0&device=dev-C"), e);
    expect(badPull.status).toBe(403);
    const noParam = await worker.fetch(req("/v1/pull?since=0"), e);
    expect(noParam.status).toBe(403);
  });

  it("revoke ejects a keeper mid-run; A<->B keep converging", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    for (const d of ["dev-A", "dev-B", "dev-C"]) await enroll(e, d);
    const revoke = await signedRevoke(e, "dev-A", "dev-C");
    expect(revoke.status).toBe(200);
    expect((await revoke.json()).revoked).toBe(true);
    // Revoking again is idempotent success with revoked:false.
    const again = await signedRevoke(e, "dev-A", "dev-C");
    expect((await again.json()).revoked).toBe(false);
    // C is now rejected; A and B still push/pull.
    expect((await push(e, { events: events(1, "dev-C") })).status).toBe(403);
    expect((await signedPush(e, { events: events(1, "dev-A") })).status).toBe(200);
    const pull = await signedPull(e, "dev-B");
    expect(pull.status).toBe(200);
  });

  it("rejects bad enroll and revoke shapes without writing", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    for (const bad of [{}, { device_id: "" }, { device_id: "x".repeat(129) }]) {
      const r = await enroll(e, bad.device_id);
      expect(r.status).toBe(400);
    }
    const revoke = await worker.fetch(req("/v1/devices", { method: "DELETE" }), e);
    expect(revoke.status).toBe(400);
    // Allowlist still empty: legacy traffic unaffected.
    expect((await push(e, { events: events(1, "dev-X") })).status).toBe(200);
  });
});

describe("per-device write signature", () => {
  async function enrollKeyed(e, deviceId) {
    return (await enrollByInvite(e, deviceId)).status;
  }

  it("a keyed device must sign, and a correct signature is accepted", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    expect(await enrollKeyed(e, "dev-A")).toBe(200);
    const unsigned = await push(e, { events: events(1, "dev-A") });
    expect(unsigned.status).toBe(403);
    expect(unsigned.json.error.code).toBe("bad-signature");
    expect(fake.state.events).toHaveLength(0);
    const ok = await signedPush(e, { events: events(1, "dev-A") });
    expect(ok.status).toBe(200);
    expect((await ok.json()).accepted).toBe(1);
  });

  it("rejects a tampered signature, a stale timestamp and a missing header", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollKeyed(e, "dev-A");
    const tampered = await signedPush(e, { events: events(1, "dev-A") }, { tamper: true });
    expect(tampered.status).toBe(403);
    const stale = await signedPush(
      e,
      { events: events(1, "dev-A") },
      { ts: Math.floor(Date.now() / 1000) - 3600 },
    );
    expect(stale.status).toBe(403);
    const noDevice = await worker.fetch(
      req("/v1/push", {
        method: "POST",
        body: { events: events(1, "dev-A") },
        headers: { "x-timestamp": "1", "x-signature": "x" },
      }),
      e,
    );
    expect(noDevice.status).toBe(403);
    expect(fake.state.events).toHaveLength(0);
  });

  it("a signed push may only carry the sender's own events", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollKeyed(e, "dev-A");
    await enrollKeyed(e, "dev-B");
    const mixed = await signedPush(e, { events: events(1, "dev-B") }, { deviceId: "dev-A" });
    expect(mixed.status).toBe(403);
    expect((await mixed.json()).error.code).toBe("bad-signature");
    expect(fake.state.events).toHaveLength(0);
  });

  it("a keyless bootstrap enroll activates enforcement: no silent Bearer path", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollKeyless(e, "dev-legacy");
    expect(fake.state.devices.map((d) => d.device_id)).toEqual(["dev-legacy"]);
    // Enrolling without a key does not leave a Bearer-driven write path open.
    const ok = await push(e, { events: events(1, "dev-legacy") });
    expect(ok.status).toBe(403);
    expect(fake.state.events).toHaveLength(0);
  });


  it("revoke drops the key, and the owner's last-device revoke reopens bootstrap mode", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollKeyed(e, "dev-A");
    // Only the owner credential retires the last device, and only when it
    // says so explicitly (#272 finding 3c); the response then states in its
    // own words what that does to the mailbox.
    const rev = await worker.fetch(
      req("/v1/devices?device_id=dev-A&reopen=bootstrap", { method: "DELETE" }),
      e,
    );
    expect(rev.status).toBe(200);
    const body = await rev.json();
    expect(body.revoked).toBe(true);
    expect(body.mailbox_mode).toBe("bootstrap");
    expect(body.note).toContain("bearer-only");
    // The key went with the membership.
    expect(fake.state.deviceKeys.has("dev-A")).toBe(false);
    // Back to legacy bootstrap mode: an enroll without a secret is accepted
    // (nobody is enrolled), but that id cannot sync until it registers a key.
    const boot = await worker.fetch(req("/v1/devices", { method: "POST", body: { device_id: "dev-A" } }), e);
    expect(boot.status).toBe(200);
    expect((await push(e, { events: events(1, "dev-A") })).status).toBe(403);
    // With a key — a nonce minted for this id by the owner credential, then
    // the key — it syncs again, signed.
    const minted = await worker.fetch(
      req("/v1/invites?device_id=dev-A", { method: "POST", raw: "" }),
      e,
    );
    expect(minted.status).toBe(200);
    const nonce = (await minted.json()).nonce;
    expect((await enrollDevice(e, "dev-A", SECRET, nonce)).status).toBe(200);
    expect((await signedPush(e, { events: events(1, "dev-A") })).status).toBe(200);
  });

  it("a keyless enrolled device is not a bearer-only path (#272)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    // A keyless bootstrap member makes the allowlist active.
    await enrollKeyless(e, "dev-a");
    fake.state.devices.push({ device_id: "dev-b", approved_at: 1 });
    // The Bearer names dev-a, but dev-a holds no key, so it cannot sign and
    // its write is refused rather than trusted on the Bearer alone.
    const res = await worker.fetch(
      req("/v1/push", {
        method: "POST",
        body: { events: events(1, "dev-a") },
        headers: { "x-device": "dev-a" },
      }),
      e,
    );
    expect(res.status).toBe(403);
    expect((await res.json()).error.code).toBe("bad-signature");
    expect(fake.state.events).toHaveLength(0);
  });

  it("rejects a keyed push with a missing timestamp as a missing header", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollKeyed(e, "dev-A");
    const res = await worker.fetch(
      req("/v1/push", {
        method: "POST",
        body: { events: events(1, "dev-A") },
        headers: { "x-device": "dev-A", "x-signature": "x" },
      }),
      e,
    );
    expect(res.status).toBe(403);
    expect((await res.json()).error.message).toContain("required");
  });

  it("gc needs a signature from an enrolled device whatever the Bearer", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollKeyed(e, "dev-A");
    // The mailbox Bearer alone must not prune (#272): the old code ran the
    // DELETE whenever the request carried no X-Device at all.
    const bare = await worker.fetch(req("/v1/gc", { method: "POST" }), e);
    expect(bare.status).toBe(403);
    expect((await bare.json()).error.code).toBe("bad-signature");
    const unsigned = await worker.fetch(
      req("/v1/gc", { method: "POST", headers: { "x-device": "dev-A" } }),
      e,
    );
    expect(unsigned.status).toBe(403);
    expect((await unsigned.json()).error.code).toBe("bad-signature");
    // A device the allowlist does not know cannot prune either.
    const stranger = await signedGc(e, "dev-Z");
    expect(stranger.status).toBe(403);
    expect((await stranger.json()).error.code).toBe("unknown-device");
    // A signed keeper can.
    const signed = await signedGc(e, "dev-A");
    expect(signed.status).toBe(200);
    expect((await signed.json()).ok).toBe(true);
  });

  // --- one-time enrollment invites (#107) ---

  it("an empty allowlist mints on the owner credential, never a credential in the string", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    // Nothing is enrolled: a device credential cannot mint (the owner
    // credential is the only one there is, so the refusal is `unsigned`).
    const deviceMint = await mintInvite(e, "dev-A", SECRET, DEVICE_TOKEN);
    expect(deviceMint.status).toBe(401);
    expect(deviceMint.json.error.code).toBe("unsigned");
    // ...the owner credential can, and what it hands out is a nonce.
    const minted = await worker.fetch(req("/v1/invites", { method: "POST", raw: "" }), e);
    expect(minted.status).toBe(200);
    expect(typeof (await minted.json()).nonce).toBe("string");
    expect((await enrollDevice(e, "dev-A", SECRET)).status).toBe(200);
  });

  it("an active allowlist requires a keeper-minted one-time invite", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    expect((await enrollDevice(e, "dev-A", SECRET)).status).toBe(200);
    const bare = await enrollDevice(e, "dev-B", SECRET);
    expect(bare.status).toBe(403);
    expect(bare.json.error.code).toBe("invite-required");
    const minted = await mintInvite(e, "dev-A", SECRET);
    expect(minted.status).toBe(200);
    const nonce = minted.json.nonce;
    expect(typeof nonce).toBe("string");
    expect((await enrollDevice(e, "dev-B", SECRET, nonce)).status).toBe(200);
    // Single use: the same nonce cannot admit a second device.
    expect((await enrollDevice(e, "dev-C", SECRET, nonce)).status).toBe(403);
  });

  it("a revoked device cannot re-enroll itself", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    expect((await enrollDevice(e, "dev-A", SECRET)).status).toBe(200);
    const n1 = (await mintInvite(e, "dev-A", SECRET)).json.nonce;
    expect((await enrollDevice(e, "dev-B", SECRET, n1)).status).toBe(200);
    const rev = await signedRevoke(e, "dev-A", "dev-B");
    expect(rev.status).toBe(200);
    const back = await enrollDevice(e, "dev-B", SECRET);
    expect(back.status).toBe(403);
    expect(back.json.error.code).toBe("invite-required");
    // A keeper can still re-admit it deliberately.
    const n2 = (await mintInvite(e, "dev-A", SECRET)).json.nonce;
    expect((await enrollDevice(e, "dev-B", SECRET, n2)).status).toBe(200);
  });

  it("a keyed caller must sign a revoke", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollDevice(e, "dev-A", SECRET);
    // A device's own (non-owner) Bearer plus the caller it claims: refused.
    const spoof = await worker.fetch(
      req("/v1/devices?device_id=dev-A&caller=dev-A", { method: "DELETE", token: DEVICE_TOKEN }),
      e,
    );
    expect(spoof.status).toBe(403);
    expect((await spoof.json()).error.code).toBe("bad-signature");
    // Still there: a device credential cannot wipe the allowlist.
    const list = await signedRoster(e, "dev-A");
    expect((await list.json()).devices.map((d) => d.device_id)).toEqual(["dev-A"]);
    // A signed keeper revoke works (a non-last device, so the guard is not hit).
    const nonce = (await mintInvite(e, "dev-A", SECRET)).json.nonce;
    expect((await enrollDevice(e, "dev-B", SECRET, nonce)).status).toBe(200);
    expect((await signedRevoke(e, "dev-A", "dev-B")).status).toBe(200);
  });

  it("an expired invite is refused", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollDevice(e, "dev-A", SECRET);
    fake.state.invites.set("expired-nonce", {
      nonce: "expired-nonce",
      created_at: 1,
      expires_at: 1,
      used_at: null,
    });
    const res = await enrollDevice(e, "dev-B", SECRET, "expired-nonce");
    expect(res.status).toBe(403);
    expect(res.json.error.code).toBe("invite-required");
  });

  it("only an enrolled device can revoke or mint, on its own credential", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollDevice(e, "dev-A", SECRET);
    const foreign = await worker.fetch(
      req("/v1/devices?device_id=dev-A&caller=dev-Z", { method: "DELETE", token: DEVICE_TOKEN }),
      e,
    );
    expect(foreign.status).toBe(403);
    const noCaller = await worker.fetch(
      req("/v1/devices?device_id=dev-A", { method: "DELETE", token: DEVICE_TOKEN }),
      e,
    );
    expect(noCaller.status).toBe(403);
    // A device credential cannot mint for an id the allowlist does not know.
    expect((await mintInvite(e, "dev-Z", SECRET, DEVICE_TOKEN)).status).toBe(403);
    // A wrong Bearer with no device signature is refused (#272).
    const wrong = await worker.fetch(
      req("/v1/invites", { method: "POST", token: "nope" }),
      e,
    );
    expect(wrong.status).toBe(403);
  });
});


// ---------------------------------------------------------------------------
// #272: Worker request authentication and the credential split.
//
// Two credential kinds replace one:
//   * the owner admin credential (the Worker secret SYNC_TOKEN): minting an
//     invite, revoking a device, and the empty-allowlist bootstrap;
//   * a per-device write key, proven by the HMAC signature, which is the only
//     credential that sync (push/pull/roster/gc) accepts once an allowlist
//     exists.
// The old single Bearer was both, so a revoked device kept reading (pull
// named a surviving id) and could prune (gc ran without a signature).
// ---------------------------------------------------------------------------
describe("#272 route gates and the credential split", () => {
  it("an unsigned pull is refused: a revoked device cannot read as a survivor", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    await enrollByInvite(e, "dev-B");
    expect((await signedPush(e, { events: events(2, "dev-A") })).status).toBe(200);

    // The whole defect: the mailbox Bearer naming an *enrolled* device was
    // enough to pull every keeper's ciphertext.
    const bearerOnly = await worker.fetch(req("/v1/pull?since=0&device=dev-A"), e);
    expect(bearerOnly.status).toBe(403);
    expect((await bearerOnly.json()).error.code).toBe("bad-signature");
    const noDevice = await worker.fetch(req("/v1/pull?since=0"), e);
    expect(noDevice.status).toBe(403);

    // A signed keeper pulls.
    const signed = await signedPull(e, "dev-A");
    expect(signed.status).toBe(200);
    expect((await signed.json()).events.map((r) => r.event_id)).toEqual(["ev-0", "ev-1"]);

    // A wrong key, and a signature that names another device, are refused.
    const wrongKey = await signedPull(e, "dev-A", "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB");
    expect(wrongKey.status).toBe(403);
    const mismatch = await deviceFetch(e, {
      path: "/v1/pull?device=dev-B&since=0&limit=20",
      canonical: "GET /v1/pull\n",
      device: "dev-A",
    });
    expect(mismatch.status).toBe(403);
    expect((await mismatch.json()).error.code).toBe("bad-signature");
  });

  it("a revoked device cannot pull with its old Bearer and key", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    await enrollByInvite(e, "dev-B");
    expect((await signedRevoke(e, "dev-A", "dev-B")).status).toBe(200);
    // Even holding MAILBOX_TOKEN + MAILBOX_KEY, it can no longer read: its
    // key is gone with its membership, and naming a survivor needs a
    // signature it does not have.
    expect((await signedPull(e, "dev-B")).status).toBe(403);
    const asSurvivor = await worker.fetch(req("/v1/pull?since=0&device=dev-A"), e);
    expect(asSurvivor.status).toBe(403);
    expect((await signedPull(e, "dev-A")).status).toBe(200);
  });

  it("the device roster is not disclosed to a Bearer", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    const bearerOnly = await worker.fetch(req("/v1/devices"), e);
    expect(bearerOnly.status).toBe(403);
    expect((await bearerOnly.json()).error.code).toBe("bad-signature");
    const signed = await signedRoster(e, "dev-A");
    expect(signed.status).toBe(200);
    expect((await signed.json()).devices.map((d) => d.device_id)).toEqual(["dev-A"]);
  });

  it("an unsigned gc prunes nothing; a signed keeper prunes", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    e.MAILBOX_MAX_EVENTS = 5;
    e.MAILBOX_KEEP_EVENTS = 3;
    await enrollByInvite(e, "dev-A");
    expect((await signedPush(e, { events: events(8, "dev-A") })).status).toBe(200);
    // The old code skipped the signature entirely without X-Device, then ran
    // DELETE FROM events.
    const bearer = await worker.fetch(req("/v1/gc", { method: "POST" }), e);
    expect(bearer.status).toBe(403);
    const stranger = await signedGc(e, "dev-Z");
    expect(stranger.status).toBe(403);
    expect(fake.state.events).toHaveLength(8);
    const signed = await signedGc(e, "dev-A");
    expect(signed.status).toBe(200);
    expect((await signed.json()).pruned).toBe(5);
    expect(fake.state.events.map((r) => r.event_id)).toEqual(["ev-5", "ev-6", "ev-7"]);
  });

  it("a Bearer cannot key a keyless enrolled id (the re-key hole)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollKeyless(e, "dev-legacy");
    // The old code verified a signature only when the id already held a key,
    // so the Bearer installed one and then signed as that device.
    const bearerKeying = await worker.fetch(
      req("/v1/devices", {
        method: "POST",
        body: { device_id: "dev-legacy", secret: SECRET },
      }),
      e,
    );
    expect(bearerKeying.status).toBe(403);
    expect(fake.state.deviceKeys.has("dev-legacy")).toBe(false);
    // Without a key there is nothing to sign with, so it cannot pull.
    expect((await signedPull(e, "dev-legacy")).status).toBe(403);
    // The owner mints a one-time nonce *for that id* and re-keys it
    // deliberately; that is the only way in.
    const minted = await worker.fetch(
      req("/v1/invites?device_id=dev-legacy", { method: "POST", raw: "" }),
      e,
    );
    expect(minted.status).toBe(200);
    const nonce = (await minted.json()).nonce;
    const rekey = await worker.fetch(
      req("/v1/devices", {
        method: "POST",
        body: { device_id: "dev-legacy", secret: SECRET, nonce },
      }),
      e,
    );
    expect(rekey.status).toBe(200);
    expect(fake.state.deviceKeys.get("dev-legacy")).toBe(SECRET);
    expect((await signedPull(e, "dev-legacy")).status).toBe(200);
  });

  it("a keyless enrolled device has no bearer-only path at all", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollKeyless(e, "dev-legacy");
    fake.state.devices.push({ device_id: "dev-other", approved_at: 1 });
    // The credential such a device actually holds: its own Bearer, which is
    // not the owner credential, plus the id it claims. Nothing is signed
    // because it has no key, and a signature is what every route needs.
    const push = await worker.fetch(
      req("/v1/push", {
        method: "POST",
        token: DEVICE_TOKEN,
        body: { events: events(1, "dev-legacy") },
        headers: { "x-device": "dev-legacy" },
      }),
      e,
    );
    expect(push.status).toBe(403);
    expect((await push.json()).error.code).toBe("bad-signature");
    expect(fake.state.events).toHaveLength(0);
    const revoke = await worker.fetch(
      req("/v1/devices?device_id=dev-other&caller=dev-legacy", {
        method: "DELETE",
        token: DEVICE_TOKEN,
        headers: { "x-device": "dev-legacy" },
      }),
      e,
    );
    expect(revoke.status).toBe(403);
    expect(fake.state.devices.map((d) => d.device_id)).toEqual(["dev-legacy", "dev-other"]);
    expect((await worker.fetch(req("/v1/devices", { token: DEVICE_TOKEN }), e)).status).toBe(403);
    const gc = await worker.fetch(
      req("/v1/gc", { method: "POST", token: DEVICE_TOKEN, headers: { "x-device": "dev-legacy" } }),
      e,
    );
    expect(gc.status).toBe(403);
    const invite = await worker.fetch(
      req("/v1/invites", {
        method: "POST",
        token: DEVICE_TOKEN,
        raw: "",
        headers: { "x-device": "dev-legacy" },
      }),
      e,
    );
    expect(invite.status).toBe(403);
  });

  it("a device-initiated revoke cannot empty the allowlist; the owner's can and says so", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    const nonce = (await mintInvite(e, "dev-A", SECRET)).json.nonce;
    expect((await enrollDevice(e, "dev-B", SECRET, nonce)).status).toBe(200);
    // Retire A so B is the last device, holding only its own credential.
    expect((await worker.fetch(req("/v1/devices?device_id=dev-A", { method: "DELETE" }), e)).status).toBe(200);
    expect(fake.state.devices.map((d) => d.device_id)).toEqual(["dev-B"]);
    const refused = await signedRevoke(e, "dev-B", "dev-B", SECRET, DEVICE_TOKEN);
    expect(refused.status).toBe(409);
    const body = await refused.json();
    expect(body.error.code).toBe("last-device");
    expect(body.error.message).toContain("bootstrap");
    expect(fake.state.devices.map((d) => d.device_id)).toEqual(["dev-B"]);
    // The owner credential may retire it once it says so, and the reply
    // states in its own words that the mailbox is back to bearer-only mode.
    const owner = await worker.fetch(
      req("/v1/devices?device_id=dev-B&reopen=bootstrap", { method: "DELETE" }),
      e,
    );
    expect(owner.status).toBe(200);
    const done = await owner.json();
    expect(done.revoked).toBe(true);
    expect(done.mailbox_mode).toBe("bootstrap");
    expect(done.note).toContain("bearer-only");
    expect(fake.state.devices).toHaveLength(0);
    expect(fake.state.deviceKeys.size).toBe(0);
    // Legacy mode is back.
    expect((await push(e, { events: events(1, "dev-X") })).status).toBe(200);
    expect((await worker.fetch(req("/v1/gc", { method: "POST" }), e)).status).toBe(200);
  });

  it("the shared Bearer is legacy-only: an allowlist turns it off for sync", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    // Empty allowlist: exactly the old behaviour, Bearer only.
    expect((await push(e, { events: events(1, "dev-X") })).status).toBe(200);
    expect((await worker.fetch(req("/v1/pull?since=0"), e)).status).toBe(200);
    expect((await worker.fetch(req("/v1/devices"), e)).status).toBe(200);
    expect((await worker.fetch(req("/v1/gc", { method: "POST" }), e)).status).toBe(200);
    // Active allowlist: the same Bearer opens no sync route.
    await enrollByInvite(e, "dev-A");
    expect((await push(e, { events: events(1, "dev-X") })).status).toBe(403);
    expect((await worker.fetch(req("/v1/pull?since=0&device=dev-A"), e)).status).toBe(403);
    expect((await worker.fetch(req("/v1/devices"), e)).status).toBe(403);
    expect((await worker.fetch(req("/v1/gc", { method: "POST" }), e)).status).toBe(403);
    // It still carries the owner operations: minting an invite...
    expect((await worker.fetch(req("/v1/invites", { method: "POST", raw: "" }), e)).status).toBe(200);
    // ...but it cannot enrol a brand-new id, so a revoked device holding it
    // cannot re-enrol itself.
    const fresh = await worker.fetch(
      req("/v1/devices", { method: "POST", body: { device_id: "dev-new", secret: SECRET } }),
      e,
    );
    expect(fresh.status).toBe(403);
    expect((await fresh.json()).error.code).toBe("invite-required");
  });

  it("a per-device key is the sync credential: no Bearer needed", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    const nonce = (await mintInvite(e, "dev-A", SECRET)).json.nonce;
    expect((await enrollDevice(e, "dev-B", SECRET, nonce)).status).toBe(200);
    // What a device paired by a v3 invite sends: no Authorization at all.
    const pushed = await signedPush(e, { events: events(1, "dev-B") }, { deviceId: "dev-B", token: null });
    expect(pushed.status).toBe(200);
    expect((await pushed.json()).accepted).toBe(1);
    const pulled = await signedPull(e, "dev-B", SECRET, { token: null });
    expect(pulled.status).toBe(200);
    expect((await pulled.json()).events.map((r) => r.event_id)).toEqual(["ev-0"]);
    expect((await signedRoster(e, "dev-B", SECRET, null)).status).toBe(200);
    // The owner credential reads nothing: sync is per-device only.
    expect((await worker.fetch(req("/v1/pull?since=0&device=dev-B"), e)).status).toBe(403);
  });

  it("the owner credential recovers a stranded keyless-only mailbox", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollKeyless(e, "dev-legacy");
    // Nobody can sign, so the owner credential is the only way to mint.
    const minted = await worker.fetch(req("/v1/invites", { method: "POST", raw: "" }), e);
    expect(minted.status).toBe(200);
    const nonce = (await minted.json()).nonce;
    expect((await enrollDevice(e, "dev-A", SECRET, nonce)).status).toBe(200);
    // A keyed keeper is on the allowlist now: it mints and syncs.
    expect((await mintInvite(e, "dev-A", SECRET)).status).toBe(200);
    expect((await signedPull(e, "dev-A")).status).toBe(200);
    // The keyless id is still keyless, so it still cannot sync.
    expect((await signedPull(e, "dev-legacy")).status).toBe(403);
  });

  it("the owner credential is not a device credential on push or pull", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    // Push as an enrolled id with only the owner Bearer: refused.
    const push = await worker.fetch(
      req("/v1/push", { method: "POST", body: { events: events(1, "dev-A") } }),
      e,
    );
    expect(push.status).toBe(403);
    expect(fake.state.events).toHaveLength(0);
  });
});

// ---------------------------------------------------------------------------
// #272 review findings: the holes an adversarial review confirmed in the
// first cut of the route gates.
//   1. a nonce could install a key on an id that already had one (identity
//      takeover of a keyed device);
//   2. revoke left unused invites alive, so a revoked device came back
//      inside the 15 minute window;
//   3. the bootstrap invite still handed out the owner credential, which
//      mints and revokes;
//   4. enroll/revoke/invite signatures covered the route only;
//   5. two concurrent revokes could empty the allowlist together.
// ---------------------------------------------------------------------------
describe("#272 review findings", () => {
  const OTHER = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"; // a second 32-byte key

  it("a nonce cannot install a key on an id that already has one (finding 1)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    await enrollByInvite(e, "dev-B");
    // A is a keyed keeper: it mints an invite, learns B's id from the signed
    // roster, and tries to enroll as B with its own new key.
    const nonce = (await mintInvite(e, "dev-A", SECRET)).json.nonce;
    const takeover = await enrollDevice(e, "dev-B", OTHER, nonce);
    expect(takeover.status).toBe(403);
    expect(fake.state.deviceKeys.get("dev-B")).toBe(SECRET);
    // A's key does not sign as B; B's own key still does.
    const asB = await signedPush(e, { events: events(1, "dev-B") }, { deviceId: "dev-B", secret: OTHER });
    expect(asB.status).toBe(403);
    expect((await signedPull(e, "dev-B")).status).toBe(200);
    // Even re-enrolling *itself* with a nonce is refused: its key is the
    // only thing that may replace its key.
    const selfNonce = (await mintInvite(e, "dev-B", SECRET)).json.nonce;
    const self = await enrollDevice(e, "dev-B", OTHER, selfNonce);
    expect(self.status).toBe(403);
    expect(fake.state.deviceKeys.get("dev-B")).toBe(SECRET);
  });

  it("a nonce minted for one id cannot enroll another (finding 1)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    const bound = await mintInvite(e, "dev-A", SECRET, "test-token", "dev-A");
    expect(bound.status).toBe(200);
    const cross = await enrollDevice(e, "dev-new", SECRET, bound.json.nonce);
    expect(cross.status).toBe(403);
    expect(cross.json.error.code).toBe("invite-required");
    expect(fake.state.devices.map((d) => d.device_id)).toEqual(["dev-A"]);
    // The same nonce at its own id installs nothing either: that id already
    // has a key, so only that key's signature may replace it.
    const own = await enrollDevice(e, "dev-A", OTHER, bound.json.nonce);
    expect(own.status).toBe(403);
    expect(fake.state.deviceKeys.get("dev-A")).toBe(SECRET);
  });

  it("a nonce bound to a keyless id re-keys exactly that id (finding 1 recovery)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollKeyless(e, "dev-legacy");
    // A target-bound nonce is the only way to give a keyless member a key.
    const bound = await mintInvite(e, "dev-legacy", SECRET, "test-token", "dev-legacy");
    expect(bound.status).toBe(200);
    const unbound = await worker.fetch(req("/v1/invites", { method: "POST", raw: "" }), e);
    expect(unbound.status).toBe(200);
    // An unbound nonce does not key an existing member.
    const loose = await enrollDevice(e, "dev-legacy", SECRET, unbound.json.nonce);
    expect(loose.status).toBe(403);
    expect(fake.state.deviceKeys.has("dev-legacy")).toBe(false);
    const keyed = await enrollDevice(e, "dev-legacy", SECRET, bound.json.nonce);
    expect(keyed.status).toBe(200);
    expect(fake.state.deviceKeys.get("dev-legacy")).toBe(SECRET);
    expect((await signedPull(e, "dev-legacy")).status).toBe(200);
  });

  it("revoke invalidates the device's unused invites (finding 2)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    await enrollByInvite(e, "dev-B");
    // B holds a nonce it minted on its own credential before being ejected.
    const held = (await mintInvite(e, "dev-B", SECRET, DEVICE_TOKEN)).json.nonce;
    expect(fake.state.invites.get(held).minted_by).toBe("dev-B");
    // A keeper invites B's next id, and B is revoked: that invite dies too.
    const targeted = (await mintInvite(e, "dev-A", SECRET, "test-token", "dev-B")).json.nonce;
    expect((await signedRevoke(e, "dev-A", "dev-B")).status).toBe(200);
    const back = await enrollDevice(e, "dev-B", SECRET, held);
    expect(back.status).toBe(403);
    expect(back.json.error.code).toBe("invite-required");
    const viaTarget = await enrollDevice(e, "dev-B", SECRET, targeted);
    expect(viaTarget.status).toBe(403);
    expect(fake.state.devices.map((d) => d.device_id)).toEqual(["dev-A"]);
    // A fresh keeper invite still works (the purge is not a blanket ban).
    const fresh = (await mintInvite(e, "dev-A", SECRET)).json.nonce;
    expect((await enrollDevice(e, "dev-B", SECRET, fresh)).status).toBe(200);
  });

  it("the owner credential mints on an empty allowlist, and a nonce enrolls without it (finding 3)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    // A stranger cannot even ask (no disclosure, no mint).
    const stranger = await worker.fetch(req("/v1/invites", { method: "POST", raw: "", token: "nope" }), e);
    expect(stranger.status).toBe(401);
    const minted = await worker.fetch(req("/v1/invites", { method: "POST", raw: "" }), e);
    expect(minted.status).toBe(200);
    const nonce = (await minted.json()).nonce;
    // The joiner holds no credential at all: the nonce is what admits it.
    const joiner = await enrollRaw(e, { device_id: "dev-new", secret: SECRET, nonce }, { token: null });
    expect(joiner.status).toBe(200);
    expect(fake.state.deviceKeys.get("dev-new")).toBe(SECRET);
    expect((await signedPull(e, "dev-new", SECRET, { token: null })).status).toBe(200);
    // With a member enrolled, the owner path still mints.
    expect((await worker.fetch(req("/v1/invites", { method: "POST", raw: "" }), e)).status).toBe(200);
  });

  it("an owner-initiated last-device revoke needs the explicit acknowledgement (finding 3c)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    // The owner credential alone no longer empties the allowlist silently.
    const silent = await worker.fetch(req("/v1/devices?device_id=dev-A", { method: "DELETE" }), e);
    expect(silent.status).toBe(409);
    const refusal = await silent.json();
    expect(refusal.error.code).toBe("last-device");
    expect(refusal.error.message).toContain("reopen=bootstrap");
    expect(fake.state.devices.map((d) => d.device_id)).toEqual(["dev-A"]);
    // Saying it explicitly is what reopens the mailbox, and the reply says so.
    const ack = await worker.fetch(
      req("/v1/devices?device_id=dev-A&reopen=bootstrap", { method: "DELETE" }),
      e,
    );
    expect(ack.status).toBe(200);
    const done = await ack.json();
    expect(done.mailbox_mode).toBe("bootstrap");
    expect(done.note).toContain("bearer-only");
    expect(fake.state.devices).toHaveLength(0);
    // Legacy mode is back: a Bearer-only request works again.
    expect((await push(e, { events: events(1, "dev-X") })).status).toBe(200);
  });

  it("a device's revoke signature cannot be replayed onto another target (finding 4)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    for (const d of ["dev-A", "dev-B", "dev-C"]) await enrollByInvite(e, d);
    // The pre-#272 canonical covered the route only: replay it onto C.
    const replayed = await signedRevoke(e, "dev-A", "dev-C", SECRET, DEVICE_TOKEN, {
      canonical: "DELETE /v1/devices\n",
    });
    expect(replayed.status).toBe(403);
    expect(fake.state.devices.map((d) => d.device_id)).toEqual(["dev-A", "dev-B", "dev-C"]);
    // The bound canonical still works (a device credential, not the owner's).
    expect((await signedRevoke(e, "dev-A", "dev-C", SECRET, DEVICE_TOKEN)).status).toBe(200);
  });

  it("an enroll signature must cover the body it enrolls (finding 4)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    // Sign the route alone (the old canonical) and rotate A's key: refused.
    const routeOnly = await enrollRaw(
      e,
      { device_id: "dev-A", secret: OTHER },
      { secret: SECRET, canonical: "POST /v1/devices\n" },
    );
    expect(routeOnly.status).toBe(403);
    expect(fake.state.deviceKeys.get("dev-A")).toBe(SECRET);
    // The body-bound canonical rotates it (signed by the key it replaces).
    const rotate = await enrollRaw(e, { device_id: "dev-A", secret: OTHER }, { secret: SECRET });
    expect(rotate.status).toBe(200);
    expect(fake.state.deviceKeys.get("dev-A")).toBe(OTHER);
    expect((await signedPull(e, "dev-A", OTHER)).status).toBe(200);
  });

  it("an invite-mint signature must cover the target it names (finding 4)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    // Sign the route alone while binding the nonce to an id: refused.
    const routeOnly = await deviceFetch(e, {
      method: "POST",
      path: "/v1/invites?device_id=dev-A",
      canonical: "POST /v1/invites\n",
      device: "dev-A",
      token: DEVICE_TOKEN,
    });
    expect(routeOnly.status).toBe(403);
    expect(fake.state.invites.size).toBe(0);
    expect((await mintInvite(e, "dev-A", SECRET, DEVICE_TOKEN, "dev-A")).status).toBe(200);
  });

  it("two concurrent device revokes cannot empty the allowlist (finding 5)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    await enrollByInvite(e, "dev-B");
    const [first, second] = await Promise.all([
      signedRevoke(e, "dev-A", "dev-B"),
      signedRevoke(e, "dev-B", "dev-A"),
    ]);
    expect([first.status, second.status].sort()).toEqual([200, 409]);
    expect(fake.state.devices).toHaveLength(1);
    const survivor = fake.state.devices[0].device_id;
    expect((await signedPull(e, survivor)).status).toBe(200);
  });

  it("gc binds nothing but the route, and that is all it has (finding 4 note)", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollByInvite(e, "dev-A");
    // gc carries no body and no target, so its canonical is the route; a
    // replayed prune only prunes what this device may prune anyway.
    expect((await signedGc(e, "dev-A")).status).toBe(200);
    expect(
      (
        await deviceFetch(e, {
          method: "POST",
          path: "/v1/gc",
          canonical: "POST /v1/gc\n",
          device: "dev-A",
        })
      ).status,
    ).toBe(200);
  });
});
