---
name: anamn-cli
description: Use when verifying anamn's behaviour by hand — driving the CLI against a throwaway store, reading its JSON envelope and exit codes, and running the end-to-end smoke that proves a change without touching the owner's live store.
metadata:
  repo: TowardInfinity/anamn
  contract: docs/cli.md
---

# Driving the anamn CLI to verify a change

`docs/cli.md` is the command/JSON contract. This skill is the short path to a
verification that will not damage real data and will actually fail when the
change is wrong.

## Isolate the store first (non-negotiable)

```sh
D=$(mktemp -d)
export ANAMN_DB="$D/a.db"        # never the default ~/.local/share/anamn/memory.db
export ANAMN_KEY="smoke-key"     # any throwaway value
export ANAMN_TEST_KEYSTORE=off   # debug builds: no macOS Keychain dialog
```

`~/.local/share/anamn/` holds the owner's real store. A test that writes there
is a data-loss incident, not a failed test.

## Commands worth knowing

| Need | Command |
| --- | --- |
| Create the store + key | `anamn init` (prints the recovery value **once**) |
| Write | `anamn remember --text "…" [--tag t] [--facet f]` |
| Read | `anamn search "query" --json`, `anamn get <id> --json` |
| Pack for an agent | `anamn context "<topic>" [--budget N] --json` |
| Back up / restore | `anamn export --out backup.age`, `anamn import backup.age` |
| Inspect | `anamn doctor --json`, `anamn key status --json` |
| Keys | `ANAMN_KEY` (preferred) beats the legacy `ANAMN_TEST_KEY` |

Build the binary once with `cargo build -p anamn` and call
`./target/debug/anamn` — faster and closer to what users run than
`cargo run`.

## Contracts to assert on

- Success envelope: `{ok: true, schema: N, data: …, total: N, truncated: bool}`.
  For `search --json`, **`data` is the hit array itself** (not `data.hits`).
- Failure envelope: `{ok: false, schema: N, error: {code, message}}` — match on
  `error.code` (e.g. `abstained`, `crypto-error`, `not-found`), never on prose.
- Exit codes: `0` ok · `1` failure · `2` usage · `3` abstained.

## The smoke that proves a change (copy-paste)

```sh
export ANAMN_KEY=smoke-key-1 ANAMN_TEST_KEYSTORE=off
B=./target/debug/anamn; D=$(mktemp -d)
export ANAMN_DB="$D/a.db"
$B init
$B remember --text "smoke: the thing the change touches" --tag smoke
$B search "smoke" --json | grep -q "the thing the change touches"   # write→read
$B export --out "$D/backup.age"                                     # encrypted
ANAMN_DB="$D/b.db" $B import "$D/backup.age"                        # restore
ANAMN_DB="$D/b.db" $B search "the thing" --json | grep -q "smoke:"  # round-trip
ANAMN_DB="$D/c.db" $B search "the thing" --json | grep -qv "smoke:" # isolation
rm -rf "$D"
```

The isolation line is the one people skip: without it, a passing round-trip can
be a false positive from a shared default store.

## Gotchas

- `export` is age-encrypted by default; the raw JSON array needs
  `--plaintext --confirm` (and is refused without the acknowledgement).
- `import` takes the file as a positional argument, not `--in`.
- `anamn init` prints the recovery value once and stores nothing: a smoke test
  that ignores it cannot recover the store it just made.
- An empty or whitespace-only key is refused rather than treated as no key.
- `sync` on Windows (Git Bash) is refused by design: use `export`/`import`.
- Local ops never need an LLM or embedding key; if a change appears to require
  one on the keyless path, the change is wrong (see `AGENTS.md`).
