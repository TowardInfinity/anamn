#!/bin/sh
# No-assumption validation gate: every check must pass on evidence, never
# on "it worked on my machine". Run before every PR and release.
#
# Gates (all blocking):
#   fmt check, clippy with -D warnings, serial cargo test,
#   deny bans (local-first rule), static analysis of shell scripts,
#   and a live --version run. (The proc-macro-error2 future-compat
#   note is a rustc advisory, not a clippy lint.)
# Report-only (never block: pre-existing upstream findings):
#   cargo deny check advisories / licenses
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
gate "cargo test (serial)" cargo test -- --test-threads=1
gate "cargo deny bans" cargo deny check bans
# -S warning: errors + warnings only. Info-level (e.g. SC2012 ls-vs-find
# on our constrained dist globs) is noise; changing those lines risks
# behavior for zero safety gain.
gate "sh scripts (warning+)" sh -c 'shellcheck -S warning scripts/*.sh install.sh'
gate "anamn --version" cargo run -q -p anamn -- --version
say "--- report-only (informational) ---"
cargo deny check advisories 2>&1 | tail -3 || true
cargo deny check licenses 2>&1 | tail -2 || true

if [ "$FAIL" -ne 0 ]; then
  say "validate: FAILED"
  exit 1
fi
say "validate: all gates green"
