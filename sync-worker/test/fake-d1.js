//! In-memory fake of the D1Database surface the Worker uses
//! (`prepare` / `bind` / `first` / `all` / `batch`). No Cloudflare login,
//! no network. Supports exactly the query shapes in src/index.js.
export function createFakeDb(options = {}) {
  const state = {
    events: [],
    byId: new Map(),
    quota: new Map(),
    devices: [],
    deviceKeys: new Map(),
    invites: new Map(),
    seq: 0,
    // Every prepare() call: used to assert the <50-statement budget.
    statements: [],
  };

  function execSelect(stmt) {
    const { __sql: sql, __args: args } = stmt;
    if (sql.startsWith("SELECT writes FROM quota")) {
      if (options.failQuota) throw new Error("fake quota outage");
      const [day] = args;
      return state.quota.has(day) ? { writes: state.quota.get(day) } : null;
    }
    if (sql.startsWith("SELECT seq, event_id")) {
      const [since, limit] = args;
      return state.events.filter((e) => e.seq > since).slice(0, limit);
    }
    if (sql.startsWith("SELECT d.device_id AS device_id")) {
      return state.devices.map((d) => ({
        device_id: d.device_id,
        secret: state.deviceKeys.get(d.device_id) ?? null,
      }));
    }
    if (sql.startsWith("SELECT device_id, approved_at FROM devices")) {
      return [...state.devices];
    }
    if (sql.startsWith("SELECT nonce FROM invites")) {
      const [nonce, now] = args;
      const row = state.invites.get(nonce);
      if (!row || row.used_at !== null || row.expires_at <= now) return null;
      return { nonce };
    }
    if (sql.startsWith("SELECT COUNT(*) AS n")) {
      const maxSeq = state.events.length
        ? Math.max(...state.events.map((e) => e.seq))
        : 0;
      return { n: state.events.length, max_seq: maxSeq };
    }
  }

  function execWrite(stmt) {
    const { __sql: sql, __args: args } = stmt;
    if (sql.startsWith("INSERT OR IGNORE INTO events")) {
      const [event_id, device_id, payload, created_at] = args;
      if (state.byId.has(event_id)) return { success: true, meta: { changes: 0 } };
      state.seq += 1;
      const row = { seq: state.seq, event_id, device_id, payload, created_at };
      state.events.push(row);
      state.byId.set(event_id, row);
      return { success: true, meta: { changes: 1 } };
    }
    if (sql.startsWith("INSERT INTO quota")) {
      const [day, n] = args;
      state.quota.set(day, (state.quota.get(day) || 0) + n);
      return { success: true, meta: { changes: 1 } };
    }
    if (sql.startsWith("INSERT OR IGNORE INTO devices")) {
      const [device_id, approved_at] = args;
      if (state.devices.some((d) => d.device_id === device_id)) {
        return { success: true, meta: { changes: 0 } };
      }
      state.devices.push({ device_id, approved_at });
      return { success: true, meta: { changes: 1 } };
    }
    if (sql.startsWith("INSERT INTO invites")) {
      const [nonce, created_at, expires_at] = args;
      state.invites.set(nonce, { nonce, created_at, expires_at, used_at: null });
      return { success: true, meta: { changes: 1 } };
    }
    if (sql.startsWith("UPDATE invites SET used_at")) {
      const [used_at, nonce, now] = args;
      const row = state.invites.get(nonce);
      if (!row || row.used_at !== null || row.expires_at <= now) {
        return { success: true, meta: { changes: 0 } };
      }
      row.used_at = used_at;
      return { success: true, meta: { changes: 1 } };
    }
    if (sql.startsWith("INSERT INTO device_keys")) {
      const [device_id, secret] = args;
      state.deviceKeys.set(device_id, secret);
      return { success: true, meta: { changes: 1 } };
    }
    if (sql.startsWith("DELETE FROM device_keys WHERE device_id =")) {
      const [device_id] = args;
      const had = state.deviceKeys.delete(device_id);
      return { success: true, meta: { changes: had ? 1 : 0 } };
    }
    if (sql.startsWith("DELETE FROM devices WHERE device_id =")) {
      const [device_id] = args;
      const before = state.devices.length;
      state.devices = state.devices.filter((d) => d.device_id !== device_id);
      return { success: true, meta: { changes: before - state.devices.length } };
    }
    if (sql.startsWith("DELETE FROM events WHERE seq <=")) {
      const [cutoff] = args;
      const before = state.events.length;
      state.events = state.events.filter((e) => e.seq > cutoff);
      state.byId = new Map(state.events.map((e) => [e.event_id, e]));
      return { success: true, meta: { changes: before - state.events.length } };
    }
    throw new Error(`fake D1: unexpected write: ${sql}`);
  }

  const db = {
    prepare(sql) {
      state.statements.push(sql);
      const stmt = {
        __sql: sql,
        __args: [],
        bind(...args) {
          stmt.__args = args;
          return stmt;
        },
        async first() {
          return execSelect(stmt);
        },
        async all() {
          return { results: execSelect(stmt) };
        },
        async run() {
          return execWrite(stmt);
        },
      };
      return stmt;
    },
    async batch(stmts) {
      if (options.failBatch) throw new Error("fake batch outage");
      return stmts.map(execWrite);
    },
  };

  return { db, state };
}

export function env(fake, syncToken = "test-token") {
  return { DB: fake.db, SYNC_TOKEN: syncToken };
}
