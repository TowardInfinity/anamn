//! WP6 mailbox Worker tests (vitest, fake D1 only).
//! Covers: unsigned rejected, fail-closed quota, 20-event batch under
//! 50 D1 statements, hard caps, dedupe, and pull ordering.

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
    const res = await worker.fetch(
      req("/v1/devices", { method: "POST", body: { device_id } }),
      e,
    );
    return { status: res.status, json: await res.json() };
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
    // List shows both keepers.
    const list = await worker.fetch(req("/v1/devices"), e);
    expect(list.status).toBe(200);
    expect((await list.json()).devices.map((d) => d.device_id).sort()).toEqual(["dev-A", "dev-B"]);
    // Keeper push/pull works with ?device=.
    const ok = await push(e, { events: events(2, "dev-A") });
    expect(ok.status).toBe(200);
    const pull = await worker.fetch(req("/v1/pull?since=0&device=dev-B"), e);
    expect(pull.status).toBe(200);
    // Removed device C: push and pull both 403, nothing written.
    const badPush = await push(e, { events: events(1, "dev-C") });
    expect(badPush.status).toBe(403);
    expect(badPush.json.error.code).toBe("unknown-device");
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
    const revoke = await worker.fetch(req("/v1/devices?device_id=dev-C", { method: "DELETE" }), e);
    expect(revoke.status).toBe(200);
    expect((await revoke.json()).revoked).toBe(true);
    // Revoking again is idempotent success with revoked:false.
    const again = await worker.fetch(req("/v1/devices?device_id=dev-C", { method: "DELETE" }), e);
    expect((await again.json()).revoked).toBe(false);
    // C is now rejected; A and B still push/pull.
    expect((await push(e, { events: events(1, "dev-C") })).status).toBe(403);
    expect((await push(e, { events: events(1, "dev-A") })).status).toBe(200);
    const pull = await worker.fetch(req("/v1/pull?since=0&device=dev-B"), e);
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
  const SECRET = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"; // 32 zero bytes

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

  async function enrollKeyed(e, deviceId) {
    const res = await worker.fetch(
      req("/v1/devices", { method: "POST", body: { device_id: deviceId, secret: SECRET } }),
      e,
    );
    return res.status;
  }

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
        headers: { "x-device": deviceId, "x-timestamp": String(ts), "x-signature": sig },
      }),
      e,
    );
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

  it("a legacy device with no secret still pushes with the Bearer", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await worker.fetch(req("/v1/devices", { method: "POST", body: { device_id: "dev-legacy" } }), e);
    const ok = await push(e, { events: events(1, "dev-legacy") });
    expect(ok.status).toBe(200);
  });


  it("revoke also drops the key, so a legacy re-enroll works", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollKeyed(e, "dev-A");
    const rev = await worker.fetch(req("/v1/devices?device_id=dev-A", { method: "DELETE" }), e);
    expect(rev.status).toBe(200);
    // Re-enroll without a secret: it must be legacy, not silently keyed.
    await worker.fetch(req("/v1/devices", { method: "POST", body: { device_id: "dev-A" } }), e);
    const ok = await push(e, { events: events(1, "dev-A") });
    expect(ok.status).toBe(200);
  });

  it("a legacy sender may only push its own events", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    for (const d of ["dev-a", "dev-b"]) {
      await worker.fetch(req("/v1/devices", { method: "POST", body: { device_id: d } }), e);
    }
    const res = await worker.fetch(
      req("/v1/push", {
        method: "POST",
        body: { events: events(1, "dev-b") },
        headers: { "x-device": "dev-a" },
      }),
      e,
    );
    expect(res.status).toBe(403);
    expect((await res.json()).error.code).toBe("bad-signature");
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

  it("gc needs a signature from a keyed device", async () => {
    const fake = createFakeDb();
    const e = env(fake);
    await enrollKeyed(e, "dev-A");
    const bare = await worker.fetch(req("/v1/gc", { method: "POST" }), e);
    expect(bare.status).toBe(200);
    const unsigned = await worker.fetch(
      req("/v1/gc", { method: "POST", headers: { "x-device": "dev-A" } }),
      e,
    );
    expect(unsigned.status).toBe(403);
    expect((await unsigned.json()).error.code).toBe("bad-signature");
  });
});

