---
name: anamn-packet
description: Use for any change to the anamn repository — feature, fix, docs, or release prep. Adds what agents get wrong in practice on top of the loop CONTRIBUTING.md owns: the gate command and its environmental failures, the independent-review recipe, and the merge facts squash commits hide.
metadata:
  repo: TowardInfinity/anamn
  owner-file: CONTRIBUTING.md
---

# Working on anamn as a packet

`CONTRIBUTING.md` owns the packet loop (issue → branch → test → gate → review →
squash merge) and `AGENTS.md` owns the repo rules an agent must not break. Read
both. This skill does **not** restate them; it adds only the operational facts an
agent trips on in this repository.

## What agents actually trip on

- **The gate is a script, not a checklist.** `sh scripts/validate.sh` is the
  single source of truth (`make validate` and CI's `make ci` call the same one);
  never a bare `cargo test`, which needs `ANAMN_TEST_KEY` and can hang on a
  keystore dialog.
- **Three failures here are environmental, not code** — see below. Debugging the
  code first wastes a lot of time on this machine.
- **Reviews arrive with confident false positives.** Verify every finding
  against the file, `cargo metadata`, or the CI job list before implementing it,
  and record per finding whether it was fixed or overruled (with the command
  that overruled it).
- **Squash merges hide ancestry.** The branch tip is never an ancestor of
  `main`, so `git branch --merged` cannot prove a branch landed. Check the PR
  instead (`gh pr list --state all --head <branch>`) and delete the branch after
  merge.

## The gate

```sh
env -u ANAMN_HARNESS -u ANAMN_SESSION sh scripts/validate.sh
# must end with: validate: all gates green
```

One line is not a gate: the drift check is opt-in (`ANAMN_DRIFT=1`; a weekly
workflow runs it). `cargo deny licenses` **is** a gate — the allow list was
reviewed against the tree (#250), so a dependency whose licence nobody approved
fails it, and approving a licence is an owner decision (`CONTRIBUTING.md`).

## Known local-only failures (owner's Mac) — check these before debugging code

- **The login Keychain holds a live `anamn/default` entry** that opens the real
  store at `~/.local/share/anamn/memory.db` (hundreds of real memories). Tests
  that assume a *clean* machine keychain (`key status`, `init_key`, anything
  expecting a missing key) fail by design here. **Never delete that Keychain
  entry** to make them pass — it would lock the owner's store.
- **`ANAMN_HARNESS` / `ANAMN_SESSION` leak** from agent shells and flip
  harness-sensitive CLI tests. The `env -u` above removes them.
- **`cargo-deny` must be installed** for the bans gate (`cargo install
  cargo-deny`; CI uses `taiki-e/install-action`).
- CI is **ubuntu-only** (`.github/workflows/test.yml`) and is the authoritative
  gate per `AGENTS.md`; a green CI run settles what a local run cannot.

Never point the CLI at the owner's store — always a throwaway
`ANAMN_DB=<tmpdir>/a.db` (see the `anamn-cli` skill).

## Independent review

The author never reviews their own packet; a second model reads the diff.

```sh
git diff origin/main...HEAD -- . ':(exclude)sync-worker/package-lock.json' > /tmp/pr.diff
REVIEW_MODEL="${REVIEW_MODEL:-gemini-3.8-flash-high}"   # any capable model; see agy models
agy --add-dir /tmp --model "$REVIEW_MODEL" --effort high \
  --print-timeout 15m -p '<read-only review prompt>' > /tmp/review.md 2>&1
```

- `--print-timeout` takes a **Go duration** (`15m`); `900` is rejected.
- Redirect to a file: a finished shell job's raw output is not recoverable.
- Say in the prompt that it must not run commands or start background work, or
  it will start long-running work of its own and hang.
- Ask it to name what it could not confirm, and to check claims against the code
  rather than the diff alone.
- **A guard is not proven by its test passing.** Run the new test against the
  pre-fix file (`cp` the new version aside, `git checkout -- <file>`, run,
  restore) — deleting the guard must fail that test.

## Conventions that bite

- Commit subjects: `<type>(<scope>): summary (#NNN)`. A packet adds its own
  `## [Unreleased]` CHANGELOG entry; a `chore: bump version` commit owns the
  dated section.
- `deny.toml` bans (provider/embedding/vector clients) must stay green, and
  `AGENTS.md` forbids adding a provider client crate.
- Durable state belongs in the issue and its pull request — never in a new file
  (the docs allowlist is in `AGENTS.md`).
