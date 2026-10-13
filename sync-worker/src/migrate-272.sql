-- anamn sync mailbox migration for #272 (request authentication and the
-- credential split). Additive only: two columns on `invites`.
--
-- Apply before deploying the Worker that uses them, e.g.
-- `wrangler d1 execute anamn-mailbox --remote --file src/migrate-272.sql`.
-- A re-run reports "duplicate column name" for each ALTER; that is harmless
-- (the columns are already there), and every other statement in
-- src/schema.sql is CREATE ... IF NOT EXISTS.

ALTER TABLE invites ADD COLUMN minted_by TEXT;
ALTER TABLE invites ADD COLUMN device_id TEXT;
