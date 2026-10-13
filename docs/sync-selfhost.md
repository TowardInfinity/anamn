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
   It prints the invite string to stderr — that string *is* the invite:

   ```text
   anamn-sync:3|<url>|<MAILBOX_KEY>|<nonce>
   ```

   Hand it to the other device out-of-band. It is not written to any file.
   It carries **no credential at all** (#272): the one-time nonce is what
   authorizes one enrollment, and the joiner then signs with the write key
   it generates itself. That holds on an empty mailbox too — the owner
   credential mints the nonce there, so the first invite is possible
   without ever putting a credential in a string. `sync invite --for <id>`
   binds the nonce to one device id: use it to give an enrolled device that
   has no write key its first one (the enroll must present that id, and
   revoking that id deletes the nonce).
   `sync invite` refuses to print anything when the mailbox does not answer
   its device roster: a string minted blind could not be bound to anything,
   and the pre-#272 v1 form would hand out the caller's credential.
4. Put `MAILBOX_TOKEN` in the Worker as `SYNC_TOKEN` (`wrangler secret put`).
   That secret is the **owner admin credential**: it bootstraps an empty
   mailbox, mints enrollment nonces and retires devices. V3 invites never
   carry it, so paired devices do not hold it. The Worker never sees
   `MAILBOX_KEY`.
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
allowlist and a per-device write key (see the credential section). Empty
allowlist = bootstrap mode: the first `sync enroll` (or `sync accept`)
registers a device and activates enforcement. After that an unknown device
gets `unknown-device` 403 on push and pull, and joining needs a one-time
invite. **Every device on an active allowlist must have a write key**: a
member with no key has no credential at all, so push, pull, the roster,
`gc`, revoke and invite-mint all refuse it (`bad-signature`). Re-key one
with an invite.

Adoption:

1. On keeper A: `anamn sync enroll` (the first one bootstraps).
2. On A: `anamn sync invite` → hand the printed string to keeper B.
3. On keeper B: `anamn sync accept '<invite>'` (enrolls with the nonce).
4. On either: `anamn sync devices` shows both ids; `sync now` on
   each keeper, confirm `skipped: 0`.

Re-running `sync enroll` on an already-enrolled device refreshes its write
key (signed with the key it already has). Run it once after upgrading an
older Worker.

## Credentials: the owner's and each device's (#272)

Two credential kinds replace the one shared Bearer:

| Credential | Where it lives | What it authorizes |
| --- | --- | --- |
| Owner admin credential | the Worker secret `SYNC_TOKEN` (and `ANAMN_MAILBOX_TOKEN` on the owner's box) | bootstrap enroll on an empty allowlist; minting an enrollment nonce; revoking a device, including the last one |
| Per-device write key | generated on the device, registered in `device_keys`, held by the Worker to verify HMACs | every sync route: push, pull, the roster, `gc`, revoke, invite-mint — as a signature |

Route by route, on an active allowlist (`sync-worker/src/index.js`):

| Route | Required | Pinned by |
| --- | --- | --- |
| `POST /v1/push` | enrolled device, keyed, signed (`POST /v1/push\n<body>`); may carry only its own `device_id` | `#272 route gates … > an unsigned pull is refused …`, `… > a per-device key is the sync credential` |
| `GET /v1/pull` | same device as `?device=`, enrolled + keyed, signed over `GET /v1/pull\n` | `… > a revoked device cannot pull with its old Bearer and key` |
| `GET /v1/devices` | an enrolled keyed device's signature over `GET /v1/devices\n` | `… > the device roster is not disclosed to a Bearer` |
| `POST /v1/devices` | a one-time nonce (unbound, or bound to this id) + a write key for a new id, or a nonce **bound to that id** for an enrolled keyless one; an id that already holds a key is re-keyed only by **that key's signature** — never by a nonce or a Bearer | `#272 review findings > a nonce cannot install a key on an id that already has one`, `… > a nonce bound to a keyless id re-keys exactly that id` |
| `DELETE /v1/devices` | the caller's own signature over the target id, or the owner credential; emptying the allowlist needs the owner credential **and** `?reopen=bootstrap` (409 `last-device` otherwise, and the guard is in the statement, so two concurrent revokes cannot both pass) | `… > an owner-initiated last-device revoke needs the explicit acknowledgement`, `… > two concurrent device revokes cannot empty the allowlist` |
| `POST /v1/invites` | an enrolled keyed device's signature over the target it names, or the owner credential (the only path on an empty allowlist, and the recovery path for a keyless-only one) | `… > an invite-mint signature must cover the target it names`, `… > the owner credential mints on an empty allowlist` |
| `POST /v1/gc` | an enrolled keyed device's signature over `POST /v1/gc\n`; the Bearer alone never prunes | `… > an unsigned gc prunes nothing; a signed keeper prunes` |

Revoking a device also deletes its unused invites — the ones it minted and
the ones minted for it — so a nonce held before the revoke cannot bring it
back inside its 15 minute window (`… > revoke invalidates the device's
unused invites`).

An empty allowlist is **legacy shared-token mode**: nothing is enrolled, so
there is no key to attribute a request to, and every route accepts the owner
credential alone — exactly the pre-P7 behaviour, and the only way in. Once
one device is enrolled that path closes: the same Bearer reads nothing,
writes nothing and prunes nothing (`… > the shared Bearer is legacy-only`).

`Authorization: Bearer …` is the owner's credential, not a device's. On an
active allowlist a device request is authenticated by its signature, so it
may carry its own credential as the Bearer (that is what a v3-paired device
stores) or none at all. A device that still holds the owner credential —
only pairs made before this split did — is the owner as far as the Worker
can tell; rotate `SYNC_TOKEN` once (runbook below) to take that back.

Canonical strings the signature covers (HMAC-SHA256, `<unix seconds>\n…`):

```text
POST /v1/push\n<the exact body>
POST /v1/devices\n<the exact body>     (the secret it installs is bound)
DELETE /v1/devices\n<the target id>    (the target it names is bound)
POST /v1/invites\n<the target id>      (empty when the nonce is unbound)
POST /v1/gc\n
GET /v1/pull\n                         GET /v1/devices\n
```

Push, enroll, revoke and invite-mint bind what they change, so a captured
signature cannot be spliced onto a different secret or target inside the
10 minute window. The two `GET` forms cover the route only, and `gc` has no
body or target to bind: a replay can re-request a page (or the roster) the
same device is already entitled to, and re-prune what it may prune.

Upgrading an existing mailbox: apply `sync-worker/src/schema.sql` (it
creates `device_keys` and `invites`) **before** deploying the Worker — the
code fails closed without the tables, so every request answers
`storage-error` until the schema lands. An existing mailbox additionally
needs the two `invites` columns this change adds:
`wrangler d1 execute anamn-mailbox --remote --file src/migrate-272.sql`.

The Worker holds the device keys — it must, to verify an HMAC — so treat the
mailbox as trusted for attribution, not confidentiality; it still never sees
`MAILBOX_KEY` or any plaintext.

## Invites and enrollment (#107)

`anamn sync invite` mints a one-time nonce with the Worker and prints a v3
invite that carries no credential (a credential a legacy v1/v2 string
carries is used for that one accept and is not kept: from then on the device
signs with its own write key, and that key is never sent as a Bearer):

    anamn-sync:3|<url>|<MAILBOX_KEY>|<nonce>

The nonce lives 15 minutes and is consumed by the first `anamn sync accept`
that presents it. It is **bound**: an unbound nonce (or one minted for this
id) enrolls a new device, while re-keying an enrolled member needs one
minted for that exact id (`anamn sync invite --for <id>`). `sync accept`
sends no credential — the nonce admits the device, which then signs with
the key it generates. A v1 invite (no nonce) still bootstraps an empty
allowlist and a v2 string still parses, so a string already in flight keeps
working, but nothing mints either any more.

**A revoked device cannot re-enroll itself**: `sync revoke` deletes the
membership, the key, and every unused invite the device held or was the
target of, so a nonce minted just before the revoke is dead too; the next
enroll is refused with `invite-required` until a keeper deliberately
invites it back. Revoking needs a signature from an enrolled keyed device,
so a revoked device cannot wipe the allowlist to re-open the bootstrap path.

**A nonce never installs a key on an id that already has one.** That is what
stops a keeper from minting an invite and enrolling as another device: an
id that already holds a key is re-keyed only by that key's own signature.
A nonce can key an id that has none — how a member enrolled before write
keys existed recovers — and only the one it was minted for.

The owner credential is the way back in when nobody can sign: if every
member is keyless (a mailbox enrolled before write keys existed, or a
`curl` bootstrap with no `secret`), `anamn sync invite --for <id>` (or a
bare `POST /v1/invites?device_id=<id>` with the Bearer) mints the nonce on
the owner path, and `sync accept '<v3 invite>'` on the stranded device
registers the write key it generates. On an empty allowlist the owner
credential is also the only way to mint at all, which is how the first
invite is handed out without a credential in the string.

## Removing a device (revoke; rotate when a secret leaked)

1. On a keeper: `anamn sync revoke <device-id>` (see `sync devices`).
   Idempotent. It deletes the membership and the device's write key, so
   every later push, pull, roster read, `gc` and revoke from that device
   fails 403 — including with the `MAILBOX_TOKEN` and `MAILBOX_KEY` it
   still holds, because the mailbox no longer accepts it as an identity.
   Keepers converge untouched; the removed device keeps its stale local
   plaintext (unstoppable — it is on its disk).
2. **The last device** is guarded: revoking the only member is refused with
   `last-device` 409, whatever the credential, because an empty allowlist
   returns the mailbox to legacy bearer-only mode. The owner may retire it
   deliberately with `anamn sync revoke <id> --reopen-bootstrap` (or
   `?reopen=bootstrap` on the request); the reply then says in its own words
   that the mailbox is back to bootstrap mode, and enrolling a device
   activates enforcement again. The guard lives in the delete statement, so
   two devices revoking each other concurrently cannot both pass it.
3. Rotation is no longer needed to eject a device. It is still the remedy
   for a *leaked secret*: the mailbox pair when `MAILBOX_KEY` leaked
   (ciphertext confidentiality), and `SYNC_TOKEN` when the owner credential
   leaked (owner powers: minting a nonce, revoking, and reopening the
   mailbox). Rotating `SYNC_TOKEN` no longer disturbs sync at all: devices
   hold their own keys and never receive that credential from an invite.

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
5. The removed device now gets `401 unsigned` on owner routes and
   `403 bad-signature` on sync routes (its key was revoked in step 1 of the
   previous section).

Half-rotation (new token, old key, or vice versa) fails loudly: pushes
under a mismatched key are unreadable to re-paired peers, and `sync on`
refuses exactly one of `ANAMN_MAILBOX_TOKEN` / `ANAMN_MAILBOX_KEY` being set.

Limits (accepted): a leaked `MAILBOX_KEY` still reads ciphertext until the
pair is rotated, and a leaked `SYNC_TOKEN` still carries owner powers
(bootstrap, mint, revoke, reopen) until it is rotated — it can no longer
read, write or prune, and an invite never hands it out. A nonce minted on
the owner path is the owner's, not a device's: revoking a device deletes the
invites it minted and the ones minted for it, but an unbound nonce the owner
handed to someone else is a capability that only expires (15 minutes). Device ids are cleartext
metadata, and already-synced plaintext on a removed disk is unrecoverable by
design. `file://` mailboxes have no server and no registry: P7 is
HTTPS-only.

## Upgrading a mailbox to the split

The Worker enforces the new rules from the moment it is deployed, and it
fails closed. Order the rollout:

1. Upgrade the CLI on every device first. A pre-#272 CLI signs pushes but
   not pulls, so on an active allowlist it gets 403 on pull.
2. Apply `sync-worker/src/migrate-272.sql` (two additive `invites` columns:
   the nonce's target and its minter), then deploy the Worker. It fails
   closed without them, like the rest of the schema.
3. On every device run `anamn sync enroll` once. A device with no key row
   has no credential: it cannot pull, push, list, `gc`, revoke or mint until
   it registers one, and `sync enroll` on an active allowlist wants either
   its own key (already-keyed devices) or an invite: for a keyless one the
   owner mints with `anamn sync invite` (owner path when nobody can sign)
   and the device runs `anamn sync accept`.
4. Rotate `SYNC_TOKEN` once if any device was paired before the split: it
   holds the old shared secret as a Bearer, which is the owner credential,
   and only rotation takes that back.

## Wire

- Push: `POST /v1/push` with the per-device signature (above), opaque
  base64 age payloads, and optionally a Bearer. A device paired by a v3
  invite holds none and sends none: the signature is the credential, and
  the write key is never sent as a Bearer. The owner credential is not a
  device credential either: on an active allowlist it does not push.
- Pull: `GET /v1/pull?since=&limit=&device=<own-id>`, signed by that
  device (`?device` and `X-Device` must agree). One `sync now` pulls at
  most 5000 pages (20 events each — far above the 50 000-row GC ceiling);
  a full page that does not advance the watermark stops the pull and is
  reported rather than re-requested.
- Devices: `GET /v1/devices` (roster, signed), `POST /v1/devices`
  (`{device_id, secret[, nonce]}`), `DELETE /v1/devices?device_id=&caller=`
  (revoke; add `&reopen=bootstrap` to retire the last device on purpose).
  Unknown route on pre-P7 workers (404): clients treat that as
  shared-token mode.
- GC: `POST /v1/gc` prefix-prunes oldest events when the mailbox exceeds
  50 000 rows (keeps the newest 40 000), and only a signed enrolled device
  may call it. Three D1 statements.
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

Reference in `sync-worker/`. D1 only. Fail-closed if no admin credential is
set. No deploy from this repository's CI.
