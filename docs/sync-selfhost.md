# Self-hosted sync (stable)

Device SQLite is authoritative. The optional cloud mailbox holds ciphertext
plus metadata. Exceeding a Cloudflare Free quota fails closed (local outbox
queues); never upgrade to Paid to fix a miss.

## Pairing (Linux + Mac)

1. Deploy `sync-worker/` yourself (`wrangler d1 create`, `wrangler deploy`).
   Default hostname is `*.workers.dev`. No custom domain. Not `memory.toin.in`.
2. On device A: `anamn sync on https://<you>.workers.dev`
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

## Wire

- Push: `POST /v1/push` with Bearer token and opaque base64 age payloads.
- Pull: `GET /v1/pull?since=&limit=`
- GC: `POST /v1/gc` prefix-prunes oldest events when the mailbox exceeds
  50 000 rows (keeps the newest 40 000). Two D1 statements.
- Batch: 20 events / 128 KiB default, hard cap **48** / 256 KiB.
- Outbox rows are dropped only after a 2xx push (`ack_outbox`).
- Cross-device `supersede` is an op, not a conflict.

## Worker

Reference in `sync-worker/`. D1 only. Fail-closed if the token is unset.
No deploy from this repository's CI.
