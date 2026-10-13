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
    if (sql.startsWith("SELECT nonce, device_id FROM invites")) {
      const [nonce] = args;
      const row = state.invites.get(nonce);
      if (!row) return null;
      return {
        nonce: row.nonce,
        device_id: row.device_id ?? null,
        used_at: row.used_at ?? null,
        expires_at: row.expires_at,
      };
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
      const [nonce, created_at, expires_at, minted_by, device_id] = args;
      state.invites.set(nonce, {
        nonce,
        created_at,
        expires_at,
        used_at: null,
        minted_by,
        device_id,
      });
      return { success: true, meta: { changes: 1 } };
    }
    if (sql.startsWith("UPDATE invites SET used_at")) {
      const [used_at, nonce, now, device_id] = args;
      const row = state.invites.get(nonce);
      if (!row || (row.used_at ?? null) !== null || row.expires_at <= now) {
        return { success: true, meta: { changes: 0 } };
      }
      // `device_id IS NULL` marks the open binding: an unbound nonce, or one
      // minted for this very id. Otherwise the nonce must be bound to it.
      const open = sql.includes("device_id IS NULL");
      const bound = row.device_id ?? null;
      if (open ? !(bound === null || bound === device_id) : bound !== device_id) {
        return { success: true, meta: { changes: 0 } };
      }
      row.used_at = used_at;
      return { success: true, meta: { changes: 1 } };
    }
    if (sql.startsWith("DELETE FROM invites WHERE")) {
      // Revoke drops the device's own unused invites and any invite minted
      // for it, so a pre-revoke nonce cannot bring it back (#272).
      const [minted_by, device_id] = args;
      const before = state.invites.size;
      for (const [nonce, row] of [...state.invites]) {
        if (row.used_at !== null) continue;
        const byMinter = minted_by !== "" && (row.minted_by ?? null) === minted_by;
        const byTarget = (row.device_id ?? null) === device_id;
        if (byMinter || byTarget) state.invites.delete(nonce);
      }
      return { success: true, meta: { changes: before - state.invites.size } };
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
      // The Worker's guarded form refuses to empty the allowlist in one
      // statement (#272), so two concurrent revokes cannot both pass.
      if (sql.includes("(SELECT COUNT(*) FROM devices) > 1") && state.devices.length <= 1) {
        return { success: true, meta: { changes: 0 } };
      }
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
