-- anamn sync mailbox D1 schema (WP6). Apply locally only, e.g.
-- `wrangler d1 execute anamn-mailbox --local --file src/schema.sql`.
-- The mailbox holds ciphertext payloads plus metadata; device SQLite
-- stays authoritative and plaintext never reaches this store.

CREATE TABLE IF NOT EXISTS events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT UNIQUE NOT NULL,
    device_id TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

-- P7 device allowlist (membership only, no per-record signing). Empty =
-- legacy shared-token mode (all Bearer-authed traffic allowed). The
-- first enroll activates enforcement: unknown devices get 403 on
-- push/pull until enrolled or re-allowed.
CREATE TABLE IF NOT EXISTS devices (
    device_id TEXT PRIMARY KEY,
    approved_at INTEGER NOT NULL
);

-- Per-device write secrets (#87/#107). The Worker verifies an HMAC-SHA256
-- over each write, so a revoke can stop a device writing instead of only
-- blocking the name it claims. A device without a row here is legacy:
-- Bearer + allowlist only. Created by re-applying this file.
CREATE TABLE IF NOT EXISTS device_keys (
    device_id TEXT PRIMARY KEY,
    secret TEXT NOT NULL
);

-- One-time enrollment nonces (#107, #272). On an active allowlist only a
-- keeper- or owner-minted, unused, unexpired nonce can add a device, so a
-- revoked device cannot re-enroll itself. `device_id` binds the nonce to one
-- target (NULL = whoever holds the string, for a device that has not
-- enrolled yet); `minted_by` names the device that minted it (NULL/empty =
-- the owner credential). A revoke deletes the unused invites of the device
-- it ejects, so a nonce minted before the revoke cannot bring it back.
-- Existing mailboxes: apply src/migrate-272.sql for the two columns.
CREATE TABLE IF NOT EXISTS invites (
    nonce TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at INTEGER,
    minted_by TEXT,
    device_id TEXT
);

-- Fail-closed Free-tier guard: daily write reservations. When the day's
-- reserved writes plus the incoming batch exceed the budget, the push is
-- rejected (HTTP 429) and nothing is written; the local outbox queues.
CREATE TABLE IF NOT EXISTS quota (
    day TEXT PRIMARY KEY,
    writes INTEGER NOT NULL DEFAULT 0
);
