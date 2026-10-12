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
3. On the device that will share its store: `anamn sync invite`.
   It prints the invite string — that string *is* the invite:

   ```text
   anamn-sync:1|<url>|<MAILBOX_TOKEN>|<MAILBOX_KEY>
   ```

   Hand it to the other device out-of-band. It is not written to any file.
4. Put `MAILBOX_TOKEN` in the Worker as `SYNC_TOKEN` (`wrangler secret put`).
   The Worker never sees `MAILBOX_KEY`.
5. On device B: `anamn sync accept '<invite>'`
6. Prefer `anamn sync snapshot` / `catch-up` for the first fill, then
   `anamn sync now` on either box.

Windows: `sync on` / `sync accept` are refused (`unsupported`). Use export/import.

## File transport (`file://`)

A `file://` mailbox is a shared directory (USB stick, synced folder,
airgap drive). It is otherwise unencrypted: set `ANAMN_MAILBOX_KEY` to the
same value on every device and `sync now` / `catch-up` age-encrypt each
event file and decrypt on read. Without it the files are plaintext JSON on
disk and `sync now` prints a warning. Events written before the key was set
still open (a file that neither decrypts nor parses as plaintext JSON is
counted as undecryptable and warned, so a wrong key is never silent), so
turning encryption on does not strand an existing mailbox. Setting
`ANAMN_MAILBOX_KEY` alone is enough; there is no token role. `sync invite`
does not apply here: there is no Worker and no registry (#115).

## What each party can see

| Party | Can see | Cannot see |
| --- | --- | --- |
| The sync Worker / mailbox host | event ids, timestamps, device ids, op types, parent ids, opaque ciphertext blobs | memory bodies, `MAILBOX_KEY`, plaintext metadata |
| A paired device | everything it decrypts with `MAILBOX_KEY` | n/a |
| A removed device | its own stale local plaintext (unstoppable — it is on its disk) | new events once revoked (403) |

**Convergence limit:** tombstones (`review --drop`, `maintain --apply` drops) are
local-only and are never synced. A replica that still holds the id keeps it live
until it drops the memory itself. Deletion is not convergent across devices today;
removing a memory everywhere means dropping it on every keeper and rotating.

**Other local-only state:** explicit entity aliases (`anamn entity <name> <id>`),
trust promotions (`anamn promote <id>`), retrieval feedback (`anamn feedback`)
and the serve log (`anamn context --record`, the bodies this device already
handed out) are also stored on the device that made them and never sync. The
embedding sketches (`search --sketch`) are local too: they are recomputed on
each device rather than shipped. A second
device does not see the alias, the promotion or the serve log until it repeats the
command locally. `sync status` reports `diverged_risk: true`
while any of this local-only state — tombstone, alias, or promotion — exists, so
a keeper can tell it may differ from its peers without a network round-trip (#155).

**Concurrent supersede:** the wire format carries no causal parent, so a
remote `supersede` is an ordered operation: it replaces whatever version the
receiver holds and becomes the new current one, in mailbox order. If two
keepers edit the same id while partitioned, both push a supersede; the later
one wins and the earlier edit survives only in `history`. That is deliberate
for the current protocol (shared key, no vector clock, no per-record signing
— see A8), and it is why `sync status` reports `diverged_risk`; reconcile by
hand with `resolve` or `export`/`import` (#119).

**Transient failures:** one `sync now` request is retried up to three times
with exponential backoff and jitter on a transport error (refused, timeout,
DNS) or a 5xx. A 4xx is a caller error and surfaces immediately, and a 429
is surfaced as `sync-deferred` rather than hammered. Retries are safe
because sync is at-least-once: a push chunk is acked only after a 2xx and
the Worker dedupes by event id, while pull resumes from the stored
watermark (#204).

## Devices (P7 membership)

This supersedes the old no-registry stance: the Worker keeps a `devices`
allowlist and a per-device write key (see the signing section). Empty
allowlist = bootstrap mode: the first `sync enroll` (or `sync accept`)
registers a device and activates enforcement. After that an unknown device
gets `unknown-device` 403 on push and pull, and joining needs a one-time
invite.

Adoption:

1. On keeper A: `anamn sync enroll` (the first one bootstraps).
2. On A: `anamn sync invite` → hand the printed string to keeper B.
3. On keeper B: `anamn sync accept '<invite>'` (enrolls with the nonce).
4. On either: `anamn sync devices` shows both ids; `anamn sync now` on
   each keeper, confirm `skipped: 0`.

Re-running `sync enroll` on an already-enrolled device refreshes its write
key (signed with the key it already has). Run it once after upgrading an
older Worker.

## Per-device write signing (#87/#107)

`sync enroll` (and the auto-enroll inside `sync accept`) mints a 32-byte
secret on the device, keeps it in the encrypted store, and registers it
with the Worker. From then on every push is signed:

    POST /v1/push
    Authorization: Bearer <MAILBOX_TOKEN>
    X-Device: <device-id>
    X-Timestamp: <unix seconds>
    X-Signature: base64url(HMAC-SHA256(secret, "<timestamp>\nPOST /v1/push\n<body>"))

The Worker recomputes that over the raw body and refuses a mismatch, a
missing header, or a timestamp more than 10 minutes from its clock
(`bad-signature`). A signed push may only carry the sender's own
`device_id`, so one device can no longer write as another.
`POST /v1/gc` follows the same rule when the caller sends `X-Device`.

Upgrading an existing mailbox: apply `sync-worker/src/schema.sql` (it
creates `device_keys` and `invites`) **before** deploying the new Worker —
the code fails closed without the tables, so every push and pull answers
`storage-error` until the schema lands. A device with no key row is legacy
and still pushes with the Bearer token alone, so pairing keeps working
until each keeper runs `sync enroll` once. Run that on every keeper
promptly: until a legacy id has a key, any Bearer holder can re-register it
(the shared token is its only credential). The Worker holds the device secrets — it
must, to verify an HMAC — so treat the mailbox as trusted for attribution,
not confidentiality; it still never sees `MAILBOX_KEY` or any plaintext.

## Invites and enrollment (#107)

On an active allowlist, `anamn sync invite` mints a one-time nonce with
the Worker (only an enrolled device with a registered key can) and prints

    anamn-sync:2|<url>|<MAILBOX_TOKEN>|<MAILBOX_KEY>|<nonce>

The nonce lives 15 minutes and is consumed by the first `anamn sync
accept` that presents it. A v1 invite (no nonce) still works on an empty
allowlist, where the joiner bootstraps itself; on an active one, `accept`
reports that an invite from a keeper is required.

Because only a keeper can mint a nonce, **a revoked device cannot re-enroll
itself**: `sync revoke` deletes the membership and the key, and the next
enroll is refused with `invite-required` until a keeper deliberately
invites it back. Revoking also requires an enrolled keeper, and a keyed one
must sign the request, so a revoked device cannot wipe the allowlist to
re-open the bootstrap path.

## Removing a device (revoke, then rotate the token when it matters)

1. On a keeper: `anamn sync revoke <device-id>` (see `sync devices`).
   Idempotent. It deletes the membership and the device's write key, so
   every push/pull fails 403 and the device cannot re-enroll itself (that
   needs a fresh one-time invite from a keeper). Keepers converge
   untouched; the removed device keeps its stale local plaintext
   (unstoppable — it is on its disk).
2. The Bearer token is still shared, so a removed keeper that kept the
   invite token can still *read* ciphertext. When that matters, rotate
   **both** secrets afterwards (runbook below) — revoke ejects writes and
   the allowlist, rotation is full ejection including reads.

### Full rotation (token + key)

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

Limits (accepted, shared-key model): the Bearer token is still one shared
read credential, so a leaked invite can read ciphertext and needs the
rotation runbook below to eject fully; enrollment itself is nonce-gated on
an active allowlist. Writes are signed per device (above), and GC is signed
when the caller identifies a keyed device (a Bearer-only call still prunes —
rotate the token to stop a revoked holder pruning). Device ids are cleartext
metadata, and already-synced plaintext on a removed disk is unrecoverable
by design. `file://` mailboxes have no server and no registry: P7 is
HTTPS-only.

## Wire

- Push: `POST /v1/push` with Bearer token, the per-device
  `X-Device`/`X-Timestamp`/`X-Signature` signature (above), and opaque
  base64 age payloads.
- Pull: `GET /v1/pull?since=&limit=` (`&device=<own-id>`; required once
  the allowlist is active, ignored otherwise). One `sync now` pulls at
  most 5000 pages (20 events each — far above the 50 000-row GC ceiling);
  a full page that does not advance the watermark stops the pull and is
  reported rather than re-requested.
- Devices: `GET /v1/devices` (list), `POST /v1/devices` (`{device_id}`),
  `DELETE /v1/devices?device_id=` (revoke). Unknown route on pre-P7
  workers (404): clients treat that as shared-token mode.
- GC: `POST /v1/gc` prefix-prunes oldest events when the mailbox exceeds
  50 000 rows (keeps the newest 40 000). Two D1 statements.
- Batch: 20 events / 128 KiB default, hard cap **47** / 256 KiB (47 so
  the P7 devices check + quota check + inserts + quota upsert stay
  within D1 Free's 50 statements/invocation).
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
