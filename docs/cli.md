# anamn CLI reference (stable)

Key: `ANAMN_TEST_KEY` (test key only; missing/empty aborts). Database:
`$ANAMN_DB`, else XDG data `anamn/memory.db`.

## Global

```text
anamn --version
anamn --help
anamn --json <command>   # versioned envelope instead of human output
```

## Commands (WP1)

```text
anamn remember --text ... [--facet f]... [--tag t]... [--id ID] [--json]
anamn get <id> [--json]
anamn search <query> [--json]
anamn history <id> [--json]
anamn supersede <old> --text ... [--json]
anamn resolve <conflict> --prefer <id> [--json]
anamn context --budget 4000 <question> [--json]
anamn export [--out PATH] [--plaintext --confirm] [--json]
anamn import <path> [--json]
anamn doctor [--json]
anamn setup --dry-run [--claude|--codex|--opencode|--omp|--pi|--agy|--mcp]
anamn mcp
anamn sync status [--json]
anamn sync on <file://.../mailbox> [--json]
anamn sync off [--json]
anamn sync now [--json]
```

- `remember` with a fresh id stores version 1 and prints its id. Reusing an
  existing id never overwrites: it records a conflict and prints how to
  resolve it (exit stays 0).
- `resolve --prefer <conflict-id>` promotes the attempt to a new version;
  `--prefer <memory-id>` keeps the current version and dismisses it.
- `supersede` appends a new version carrying facets/tags over; the old row
  is kept and marked replaced (visible in `history`).
- `context` packs relevant memories offline (FTS5 BM25 + 30-day recency
  decay + facet boosts) within `--budget` body characters (default 4000).
  On weak signal it abstains: exit 1, error code `abstain`.
- `export` writes live memories as an age-encrypted archive (scrypt key
  from `ANAMN_TEST_KEY`; pure Rust, no age binary needed) to stdout or
  `--out`. `--json` needs `--out` (ciphertext never mixes with the
  envelope). `export --plaintext --confirm` writes the raw JSON array
  instead; without `--confirm` it refuses.
- `import` reads an age archive or plaintext JSON file (auto-detected) and
  replays entries through `remember`: existing ids become conflict rows,
  never silent overwrites.

- `doctor` reports db path, WAL, 0600 mode, key **source name** (never the key).
- `setup --dry-run` prints a hook snippet and writes nothing.
- `mcp` is a stdio MCP server (`remember`/`get`/`search`/`context`).
- `sync status` shows the device id, mailbox URL, and pending outbox events.
- `sync on <file://.../mailbox>` enables filesystem sync with a local
  mailbox dir (created if missing). Refused on Windows: exit 1, error
  code `unsupported` (local-only there in v1).
- `sync off` disables sync but keeps the stored URL for `status`.
- `sync now` pushes this device's origin-device events (`<event_id>.json`
  files) and pulls/applies remote ones. Replicas apply without
  re-uploading: applied events never re-enter the outbox, so two devices
  sharing a mailbox converge. Needs `sync on` first, else `invalid`.

Not yet implemented: `device`, `key`.

## JSON envelope (v1)

`{ "ok", "schema": 1, "data" | "error": { "code", "message" } }`.
Exit codes: 0 ok, 2 usage, 1 failure. Error codes: `missing-key`,
`not-found`, `invalid`, `storage-error`, `io-error`, `abstain`,
`unsupported` (`sync on` on Windows).
