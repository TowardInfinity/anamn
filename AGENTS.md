# AGENTS.md — anamn

Instructions for coding agents working in this repo.

## Stable contracts (do not invent others)

- CLI tree and JSON envelope: see `docs/cli.md`.
- Self-host sync rules: see `docs/sync-selfhost.md`.

## Rules

- Local-first: all local ops work offline with no LLM/embedding keys.
  Never add a provider client crate — `deny.toml` bans them and CI
  (`make ci` / GitHub Actions ubuntu-only) must stay green.
- Device store is authoritative; sync cloud is ciphertext + metadata.
- No plans, ADRs, transcripts, tokens, or `.dev.vars` in this repo.
  Allowed docs: `README.md`, `LICENSE`, `SECURITY.md`, `CHANGELOG.md`,
  `docs/cli.md`, `docs/sync-selfhost.md`, `AGENTS.md`.
- Cloudflare: Workers Free tier only. Never Workers Paid, never R2/KV/DO/AI.
- Verify with `make validate` (fmt, clippy `-D warnings`, serial tests, deny bans, shellcheck, `--version`); `make ci` is the same gate for Actions. Research before assuming: reproduce with evidence, never ship on "works here".
