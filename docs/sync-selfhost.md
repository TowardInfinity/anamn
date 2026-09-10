# Self-hosted sync (stable)

Device SQLite is authoritative. The optional cloud mailbox holds ciphertext
plus metadata. Exceeding a Cloudflare Free quota fails closed (local outbox
queues); never upgrade to Paid to fix a miss.

## Pairing (Linux + Mac)

1. Deploy `sync-worker/` yourself (`wrangler d1 create`, `wrangler deploy`).
   Canonical URL is `https://anamn.toin.in` (custom domain on your zone;
   adding it disables the workers.dev route). No other custom domain.
   Not `memory.toin.in` — ever.
2. On device A: `anamn sync on https://anamn.toin.in`
   (`http://` is refused except exact loopback).

   ```text
   anamn-sync:1|<url>|<MAILBOX_TOKEN>|<MAILBOX_KEY>
   ```

4. Put `MAILBOX_TOKEN` in the Worker as `SYNC_TOKEN` (`wrangler secret put`).
   The Worker never sees `MAILBOX_KEY`.
5. On device B: `anamn sync accept '<invite>'`
6. Prefer `anamn sync snapshot` / `catch-up` for the first fill, then
   `anamn sync now` on either box.

Windows: `sync on` / `sync accept` are refused (`unsupported`). Use export/import.

## Removing a device (rotation)

There is no per-device revoke: anyone holding the invite is a full peer.
Removing a device means rotating **both** secrets and re-pairing the
keepers. The removed device keeps its stale local data (unstoppable —
it is on its disk) but can never read or write anything new.

1. Mint fresh secrets on a throwaway store (never the live DB, so the
   live creds stay until switchover):
   `ANAMN_DB=/tmp/rot.db anamn sync on <url> --json` then
   `ANAMN_DB=/tmp/rot.db anamn sync invite --json`.
   Put that token in the Worker: `wrangler secret put SYNC_TOKEN`.
   Delete `/tmp/rot.db` after (needs `ANAMN_TEST_KEY` set, like all commands).
2. Wipe the mailbox so old-epoch ciphertext cannot linger:
   `wrangler d1 execute anamn-mailbox --remote --command "DELETE FROM events;"`.
   (Skipping this still converges — undecryptable rows are skipped and
   counted — but wipe is cleaner.)
3. On every keeper: `anamn sync accept '<new-invite>'`. Accept probes
   the mailbox first (a dead invite changes nothing) and resets the
   pull watermark when the URL or key changes.
4. `anamn sync now` on each keeper; confirm `skipped: 0`.
5. The removed device now gets `401 unsigned` on every run.

Half-rotation (new token, old key, or vice versa) fails loudly: pushes
under a mismatched key are unreadable to re-paired peers, and `sync on`
refuses exactly one of `ANAMN_MAILBOX_TOKEN` / `ANAMN_MAILBOX_KEY` being set.

Limits (accepted, shared-key model): no per-record write auth (a key holder
can force-`supersede` any id it has seen — rotate promptly on suspicion),
device ids are cleartext metadata, and already-synced plaintext on a
removed disk is unrecoverable by design.

## Wire

- Push: `POST /v1/push` with Bearer token and opaque base64 age payloads.
- Pull: `GET /v1/pull?since=&limit=`
- GC: `POST /v1/gc` prefix-prunes oldest events when the mailbox exceeds
  50 000 rows (keeps the newest 40 000). Two D1 statements.
- Batch: 20 events / 128 KiB default, hard cap **48** / 256 KiB.
- Outbox rows are dropped only after a 2xx push (`ack_outbox`).
- Cross-device `supersede` is an op, not a conflict.
- `link`/`unlink` are ops too: edges converge idempotently per
  (pair, relation). An edge whose endpoints are missing or tombstoned
  here skips (file transports retry it next pull; HTTP advances past
  it — snapshot catch-up is the repair). Unknown ops skip as poison,
  so old binaries ignore edge events instead of misapplying them.

## Worker

Reference in `sync-worker/`. D1 only. Fail-closed if the token is unset.
No deploy from this repository's CI.
