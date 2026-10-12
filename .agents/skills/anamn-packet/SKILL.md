---
name: anamn-packet
description: Use for any change to the anamn repository — feature, fix, docs, or release prep. Covers the packet loop (branch first, test first, the gate and its known macOS caveats, independent review before merge), what only the owner may decide, and the docs allowlist.
metadata:
  repo: TowardInfinity/anamn
  owner-file: CONTRIBUTING.md
---

# Working on anamn as a packet

One packet = one branch = one pull request. `CONTRIBUTING.md` owns the process,
`AGENTS.md` owns the repo rules an agent must not break. This skill is the
operational version: exact commands, and the failures that are environmental
rather than real.

## The loop

1. **Branch off updated `main` before editing**: `git checkout -b wave/<topic>`.
2. **Write the failing test first** at the level the change lives at (unit for a
   mapping, integration under `crates/*/tests/` for a CLI path). Keep the red
   output — it goes in the PR body.
3. **Run the gate.** Never a bare `cargo test`: the suite needs `ANAMN_TEST_KEY`
   and a keystore prompt can hang it.
4. **Get an independent review** (the author never reviews their own packet) and
   record every finding's disposition in the PR body.
5. **Squash-merge** once the gate and CI are green: `gh pr merge <n> --squash
   --delete-branch`. The PR body carries `Closes #NNN`.

## The gate

```sh
env -u ANAMN_HARNESS -u ANAMN_SESSION sh scripts/validate.sh
# must end with: validate: all gates green
```

`make validate` is the same script. Gates: `cargo fmt --check`, `clippy -D
warnings`, the test suite, `cargo deny` bans, shellcheck, `anamn --version`,
and the sync Worker's `npm` tests when `sync-worker/node_modules` exists.
`licenses` is report-only (do not silence it); `ANAMN_DRIFT=1` adds the drift
check.

## Known local-only failures (owner's Mac) — check these before debugging code

- **The login Keychain holds a live `anamn/default` entry** that opens the real
  store at `~/.local/share/anamn/memory.db` (hundreds of real memories). Tests
  that assume a *clean* machine keychain (`key status`, `init_key`, anything
  expecting a missing key) fail by design here. **Never delete that Keychain
  entry** to make them pass — it would lock the owner's store.
- **`ANAMN_HARNESS` / `ANAMN_SESSION` leak** from agent shells and flip
  harness-sensitive CLI tests. The `env -u` above removes them.
- **`cargo-deny` must be installed** for the bans gate (`cargo install
  cargo-deny`, or `taiki-e/install-action` in CI).
- CI is **ubuntu-only** (`.github/workflows/test.yml`) and is the authoritative
  gate per `AGENTS.md`; a local `make validate` that is green there is enough.

Never point the CLI at the owner's store: always `ANAMN_DB=<tmpdir>/a.db`
(see the `anamn-cli` skill).

## Independent review

The reviewer is a second model over the diff, not a rubber stamp:

```sh
git diff origin/main...HEAD -- . ':(exclude)sync-worker/package-lock.json' > /tmp/pr.diff
agy --add-dir /tmp --model gemini-3.8-flash-high --effort high \
  --print-timeout 15m -p '<read-only review prompt>' > /tmp/review.md 2>&1
```

- `--print-timeout` takes a **Go duration** (`15m`); `900` is rejected.
- Redirect to a file: a finished shell job's raw output is not recoverable.
- Tell the reviewer, in the prompt, not to run commands or start background work.
- Expect both a real blocker and confident false positives (it has claimed a
  crate was missing from `[workspace] members` by reading a diff hunk's context
  window). **Verify every finding against the file, `cargo metadata`, or the CI
  job list before implementing**, then record per finding: fixed, or rejected
  with the command output that overrules it. Deleting a guard must fail that
  guard's test — prove new guards are load-bearing by running their test against
  the pre-fix file.

## Owner decisions — do not decide these

Policy (`rust-version`/edition, retention), credentials and publishing
(crates.io, the release key), repo settings (visibility, Discussions, branch
protection), the Cloudflare tier, the LLM provider ladder, and accepting a new
dependency license. Open or find a `question` issue and wait.

## Docs allowlist

`AGENTS.md` permits exactly: `README.md`, `LICENSE`, `SECURITY.md`,
`CHANGELOG.md`, `CONTRIBUTING.md`, `docs/cli.md`, `docs/sync-selfhost.md`,
`AGENTS.md`, the `.github/` issue and pull request templates, and
`.agents/skills/**`. Everything else (plans, ADRs, notes, transcripts) is
gitignored scratch — durable state lives in the issue and its PR.

## Conventions that bite

- Commit subjects: `<type>(<scope>): summary (#NNN)`; a packet adds its own
  `## [Unreleased]` CHANGELOG entry (a `chore: bump version` commit owns the
  dated section).
- Squash merges mean the branch tip is never an ancestor of `main`, so
  `git branch --merged` cannot prove a branch landed — check the PR state
  (`gh pr list --state all --head <branch>`) and delete the branch after merge.
- `deny.toml` bans (provider/embedding/vector clients) must stay green, and
  `AGENTS.md` forbids adding a provider client crate.
