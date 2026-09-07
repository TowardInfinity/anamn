# Self-hosted sync (stable)

> WP0: stub crate only. Filesystem transport lands in WP6; the reference
> Worker + D1 mailbox lands in WP8.

Principles (stable):

- Device SQLite is authoritative. The cloud holds ciphertext plus metadata.
- Sync is optional and user-self-hosted on Cloudflare Free tier only.
  Exceeding a Free quota fails closed (local outbox queues); never upgrade
  to a paid tier to fix a quota miss.
- Batch budget: 20 events or 128 KiB default, hard cap 50 / 256 KiB.
- `anamn sync on` is refused on Windows (local-only there in v1).

Deploy and enrollment instructions will be documented here in WP8/WP10.
