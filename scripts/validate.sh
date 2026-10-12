#!/bin/sh
# No-assumption validation gate: every check must pass on evidence, never
# on "it worked on my machine". Run before every PR and release.
#
# Gates (all blocking):
#   fmt check, clippy with -D warnings, cargo test (parallel: the few
#   env-touching tests serialize themselves), 
#   deny bans (local-first rule), static analysis of shell scripts,
#   and a live --version run. (The proc-macro-error2 future-compat
#   note is a rustc advisory, not a clippy lint.)
# Report-only (never block: pre-existing upstream findings):
#   cargo deny check advisories (blocking; only licenses stays report-only)
#
# Usage: scripts/validate.sh  (or `make validate`)
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
FAIL=0

say() { printf '%s\n' "$*"; }
gate() {
  desc="$1"; shift
  if "$@" > /tmp/anamn-validate.log 2>&1; then
    say "ok: $desc"
  else
    say "FAIL: $desc"
    tail -15 /tmp/anamn-validate.log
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
# -S warning: errors + warnings only. Info-level (e.g. SC2012 ls-vs-find
# on our constrained dist globs) is noise; changing those lines risks
# behavior for zero safety gain.
gate "sh scripts (warning+)" sh -c 'shellcheck -S warning scripts/*.sh install.sh'
gate "anamn --version" cargo run -q -p anamn -- --version
# The sync Worker's JS is outside cargo, and its signature checks are part
# of the sync security story (#87/#107). CI installs the deps first; a
# checkout without them skips with a note instead of blocking the gate.
if [ -d sync-worker/node_modules ]; then
  gate "worker tests" sh -c 'cd sync-worker && npm test'
else
  say "skip: worker tests (run \`npm ci\` in sync-worker to enable)"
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
say "--- report-only (informational) ---"
cargo deny check licenses 2>&1 | tail -2 || true

if [ "$FAIL" -ne 0 ]; then
  say "validate: FAILED"
  exit 1
fi
say "validate: all gates green"
