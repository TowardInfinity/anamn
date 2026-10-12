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
  `CONTRIBUTING.md`, `docs/cli.md`, `docs/sync-selfhost.md`, `AGENTS.md`,
  `.agents/skills/**` (project skills), and the issue and pull request
  templates in `.github/`.
- Cloudflare: Workers Free tier only. Never Workers Paid, never R2/KV/DO/AI.
- Verify with `make validate` (fmt, clippy `-D warnings`, serial tests, deny bans, shellcheck, `--version`); `make ci` is the same gate for Actions. Research before assuming: reproduce with evidence, never ship on "works here".

## Working across sessions

- Durable state lives in GitHub issues and their pull requests, not in repo
  files. Read the issue before you code; if there is none, file one from
  `.github/ISSUE_TEMPLATE/`.
- The workflow (branch first, test first, the gate, independent review, squash
  merge) is owned by `CONTRIBUTING.md`. Follow it; do not restate it here.
- Owner decisions are `question` issues. Do not implement a policy, credential,
  repo setting, Cloudflare tier, or provider-ladder change without an answer.
- A packet is done only when the gate step in `CONTRIBUTING.md` is green.

## Agent assets

- This file is the single instruction file: Codex, Copilot, Cursor, Gemini CLI,
  opencode and Zed all read `AGENTS.md`, so do not add per-client instruction
  copies that will drift.
- `.agents/skills/<name>/SKILL.md` holds project skills that agents load on
  demand (the cross-client location). Each one is operational detail the repo
  would otherwise make an agent rediscover: `anamn-packet` (the change loop and
  the local gate's macOS-only failures), `anamn-cli` (throwaway-store
  verification, the JSON envelope, exit codes), `anamn-release` (the signed
  mirror flow and the installer-hash trust chain). Keep `name` equal to the
  directory name, the body short, and long reference material in `references/`.
- A skill must not restate a rule that `CONTRIBUTING.md` or this file owns; link
  to it instead.
