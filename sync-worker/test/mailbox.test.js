//! WP6 mailbox Worker tests (vitest, fake D1 only).
//! Covers: unsigned rejected, fail-closed quota, 20-event batch under
//! 50 D1 statements, hard caps, dedupe, and pull ordering.

import { describe, expect, it } from "vitest";
import worker, {
  HARD_MAX_BYTES,
  HARD_MAX_EVENTS,
} from "../src/index.js";
import { createFakeDb, env } from "./fake-d1.js";

function req(path, { method = "GET", token = "test-token", body } = {}) {
  const headers = {};
  if (token) headers["authorization"] = `Bearer ${token}`;
  return new Request(`https://mailbox.local${path}`, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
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
    // 1 quota SELECT + 20 event INSERTs + 1 quota upsert = 22 prepares.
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
