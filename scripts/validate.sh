#!/bin/sh
# No-assumption validation gate: every check must pass on evidence, never
# on "it worked on my machine". Run before every PR and release.
#
# Gates (all blocking):
#   fmt check, clippy with -D warnings, cargo test (parallel: the few
#   env-touching tests serialize themselves),
#   deny bans (local-first rule), deny licenses (the reviewed allow list),
#   the committed third-party notices file (generated from that same graph,
#   #249), static analysis of shell scripts, a live --version run, and the
#   cross-harness e2e script (scripts/e2e-harnesses.sh). (The
#   proc-macro-error2 future-compat note is a rustc advisory, not a clippy
#   lint.)
# Advisories are gated below and skip (never fail) when the advisory database
# is unreachable; the freshness drift check is opt-in (ANAMN_DRIFT=1).
#
# Usage: scripts/validate.sh  (or `make validate`)
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
FAIL=0
# Per-run, not a fixed /tmp name: on a host shared by two users (the a1
# runner's own account beside the owner's) the other's file is unwritable
# and every gate failed on it (#369).
LOG="$(mktemp "${TMPDIR:-/tmp}/anamn-validate.XXXXXX")"
trap 'rm -f "$LOG"' EXIT

say() { printf '%s\n' "$*"; }
gate() {
  desc="$1"; shift
  if "$@" > "$LOG" 2>&1; then
    say "ok: $desc"
  else
    say "FAIL: $desc"
    tail -15 "$LOG"
    FAIL=1
  fi
}

export ANAMN_TEST_KEY="${ANAMN_TEST_KEY:-test-key-wp1a}"
# Debug-build gate: no Keychain traffic, so the gate never blocks on a dialog
# (each rebuild is a new ad-hoc binary to macOS). Release binaries ignore it.
export ANAMN_TEST_KEYSTORE="${ANAMN_TEST_KEYSTORE:-off}"

gate "cargo fmt --check" cargo fmt --check
gate "cargo clippy -D warnings" cargo clippy --workspace --all-targets -- -D warnings
gate "cargo test" cargo test
gate "cargo deny bans" cargo deny check bans
# The allow list was reviewed against the tree (#250): every entry is used and
# every used licence is listed, so this blocks a dependency whose licence
# nobody has approved.
gate "cargo deny licenses" cargo deny check licenses
# The notices file is generated from the same locked graph and committed, so a
# dependency change that lands without regenerating it fails here (#249). It
# needs only cargo and python3 — both already required by the other steps, and
# python3 by scripts/release.sh too — plus the same registry access the deny
# gate above already needs to report a licence for every crate in the lock:
# `cargo metadata` reads those manifests, including the crates only another
# platform uses.
gate "third-party notices current" scripts/gen-notices.sh --check
# -S warning: errors + warnings only. Info-level (e.g. SC2012 ls-vs-find
# on our constrained dist globs) is noise; changing those lines risks
# behavior for zero safety gain.
gate "sh scripts (warning+)" sh -c 'shellcheck -S warning scripts/*.sh install.sh'
# Clients parse a project skill's frontmatter strictly; one unquoted `: ` hides
# the whole skill (#285).
gate "project skills frontmatter" sh scripts/check-skills.sh
gate "anamn --version" cargo run -q -p anamn -- --version
# Install every harness into a throwaway HOME and drive their hook payloads
# (J10, #348): about a second, and it needs only the binary the line above
# just built, so it is a gate rather than a manual step.
gate "e2e harnesses" sh scripts/e2e-harnesses.sh "${CARGO_TARGET_DIR:-$ROOT/target}/debug/anamn"
# The sync Worker's JS is outside cargo, and its signature checks are part
# of the sync security story (#87/#107). CI installs the deps first; a
# checkout without them skips with a note instead of blocking the gate.
if [ -d sync-worker/node_modules ]; then
  gate "worker tests" sh -c 'cd sync-worker && pnpm test'
else
  say "skip: worker tests (run \`pnpm install\` in sync-worker to enable)"
fi
# Advisories are gated, with deny.toml's `ignore` list holding the ones we
# have consciously accepted. A host that cannot reach the advisory database
# cannot judge at all: that is a reported skip, never a build failure — the
# gate must not depend on the network being up (P5b, #204).
adv="$(cargo deny check advisories 2>&1 || true)"
if printf '%s' "$adv" | grep -qi 'failed to fetch advisory database\|failed to fetch latest changes\|couldn.t connect'; then
  say "skip: cargo deny advisories (advisory database unreachable)"
elif printf '%s' "$adv" | grep -q 'error\[advisory\]\|advisories FAILED'; then
  say "FAIL: cargo deny advisories"
  printf '%s\n' "$adv" | tail -15
  FAIL=1
else
  say "ok: cargo deny advisories"
fi
# Freshness (#211): compatible drift, opt-in because `cargo update
# --dry-run` pays a cold sparse-index fetch (minutes) and the PR gate has a
# 12-minute cap. The weekly `drift` workflow reports it instead, so nothing
# rots silently; set ANAMN_DRIFT=1 to run it here.
if [ "${ANAMN_DRIFT:-0}" = "1" ]; then
drift="$(cargo update --dry-run 2>&1 || true)"
# "Locking N package(s) ...": singular for one, absent when there is no
# drift. Never matches the "Updating crates.io index" line.
locked="$(printf '%s' "$drift" | sed -n 's/^ *Locking \([0-9][0-9]*\) package.*/\1/p' | head -1)"
case "$drift" in
  *"failed to fetch"* | *"network"* | *"offline"* | *"timed out"* | *"could not resolve"* | *"Connection refused"* | *"failed to get 200"*)
    say "skip: drift check (crates.io index unreachable)"
    ;;
  *error:*)
    say "skip: drift check (cargo update failed)"
    ;;
  *)
    if [ -n "$locked" ] && [ "$locked" -gt 0 ]; then
      say "drift: $locked compatible update(s) available (run cargo update)"
    else
      say "drift: none (compatible deps current)"
    fi
    ;;
esac
else
  say "skip: drift check (set ANAMN_DRIFT=1; the weekly drift workflow runs it)"
fi

if [ "$FAIL" -ne 0 ]; then
  say "validate: FAILED"
  exit 1
fi
say "validate: all gates green"
