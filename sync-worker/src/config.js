//! anamn sync mailbox Worker tunables (imported by `src/index.js`).
//!
//! Kept in a separate module because the bundled workerd treats every
//! named export of the entry module as a potential entrypoint and
//! refuses to boot when one is a plain constant. Tests import from
//! here; the entry module exports only its default handler.

export const DEFAULT_MAX_EVENTS = 20;
export const DEFAULT_MAX_BYTES = 128 * 1024;
// Hard cap: 47 events so 1 devices SELECT + 1 quota SELECT + N inserts
// + 1 quota upsert <= 50 (P7 membership check costs one statement).
export const HARD_MAX_EVENTS = 47;
export const HARD_MAX_BYTES = 256 * 1024;
// Mailbox retention: prune oldest prefix when over 50k events (P6a).
export const MAILBOX_MAX_EVENTS = 50_000;
export const MAILBOX_KEEP_EVENTS = 40_000;
// Conservative Free-tier daily write guard (env.QUOTA_DAILY_WRITES overrides).
export const DEFAULT_DAILY_WRITE_BUDGET = 100_000;
