# Contributing

One packet is one branch, one pull request, and one independent review.
This page owns the process. `AGENTS.md` owns the repo rules an agent must
not break.

## The packet loop

1. **File or pick up an issue.** Use the templates in
   `.github/ISSUE_TEMPLATE/`. The work packet form asks for the objective,
   the acceptance criteria, the constraints, and the evidence a reviewer
   will check. Durable state lives in the issue and its pull request, never
   in a file added to the repo.
2. **Branch before you edit.** `git checkout -b wave/<topic>` (numbered
   `wave/w<n>-<topic>` for a planned multi-packet wave). Commits
   that land on `main` locally are the one mistake this loop exists to
   prevent.
3. **Write the test first.** A packet that changes behavior starts with a
   test that fails today, at the level the change lives at: unit for a
   mapping, integration for a CLI path, a Worker test for a route.
4. **Run the gate.** `sh scripts/validate.sh` must end with
   `validate: all gates green`. Never run a bare `cargo test`: the suite
   needs `ANAMN_TEST_KEY`, and the OS keystore prompt can hang a test run.
5. **Get an independent review.** The packet author does not review it. Run
   a second model or a second person over the diff, then fix or answer every
   finding in the pull request body.
6. **Merge with `--squash --delete-branch`** once the gate and CI are green,
   and close the issue from the pull request body with `Closes #NNN`.

## Setup

The development loop is prompt free:

```sh
export ANAMN_TEST_KEY=test-key-wp1a
export ANAMN_TEST_KEYSTORE=off   # no Keychain dialog on macOS debug builds
sh scripts/validate.sh
```

`~/.config/anamn/dev.env` can hold the same values for a shell you source
first. The gate is the merge bar, not a suggestion: formatting, clippy with
`-D warnings`, the test suite, `cargo deny` bans, licences and advisories, the
committed third-party notices file, shellcheck, `anamn --version`, the
cross-harness e2e (`scripts/e2e-harnesses.sh`, about a second), and the sync
Worker tests when `sync-worker/node_modules` is installed. The suite runs in
parallel; the tests that touch process-wide state serialize themselves.

Changing the dependency graph therefore means regenerating
`THIRD-PARTY-NOTICES.md` in the same commit — `sh scripts/gen-notices.sh` —
because the gate compares the committed file against the locked graph (#249).

## What the gate leaves out

- The dependency drift line is opt in (`ANAMN_DRIFT=1`). A weekly `drift`
  workflow reports compatible updates instead of every pull request.

That is now the whole list: `licenses` was the other report-only line, its
review happened (#250), and `deny.toml`'s allow list is enforced — a dependency
whose licence is not listed fails the gate until the owner approves it (see
below).

## Owner decisions

Some changes are not a contributor call. Open a `question` issue from the
owner decision template and wait: policy (the MSRV floor, edition,
retention, and accepting a dependency licence — the licences gate blocks an
unlisted one until it is approved), credentials and publishing (crates.io,
the release key), repo settings (visibility, Discussions, branch protection),
the Cloudflare tier, and the LLM provider ladder. A packet does not start on
these until the owner answers.

## What this repo does not accept

- Repo rules (local-first, no provider client crates, Cloudflare Free tier
  only, the docs allowlist) are owned by `AGENTS.md`. Read them before you
  plan the change.
- Plans, ADRs, transcripts, or research notes as files. The issue is the
  plan.

## Where things live

| Question | Owner |
| --- | --- |
| Repo rules and stable contracts | `AGENTS.md` |
| CLI tree, JSON envelope, exit codes | `docs/cli.md` |
| Self-hosted sync, enrollment, rotation | `docs/sync-selfhost.md` |
| Threat model and release integrity | `SECURITY.md` |
| What changed, per release | `CHANGELOG.md` |
