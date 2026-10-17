#!/bin/sh
# End to end across harnesses (J10, #348): in a throwaway HOME, install every
# harness with `anamn setup --install`, drive the hook payloads the harnesses
# send, and check that a memory remembered through one harness comes back
# through another and that `anamn doctor` shows each job as fired.
#
#   pi        remembers: `hook capture` with an explicit instruction
#   claude    recalls:   the installed plugin's own UserPromptSubmit,
#                        SessionStart (compact) and SessionEnd commands, run
#                        as Claude Code would run them
#   opencode  recalls:   the call its plugin makes
#
# Needs only the built binary and sh. Nothing touches the real HOME, XDG
# dirs, store, config or Claude: all of them, ANAMN_DB and CLAUDE_CONFIG_DIR
# are pointed under one mktemp directory, and a stub `claude` that does
# nothing shadows the real one on PATH.
#
# Usage: scripts/e2e-harnesses.sh [path/to/anamn]
#        (default: $ANAMN_BIN, else target/debug/anamn in this checkout)
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${1:-${ANAMN_BIN:-${CARGO_TARGET_DIR:-$ROOT/target}/debug/anamn}}"
[ -x "$BIN" ] || { echo "e2e: no executable anamn at $BIN (build it first)" >&2; exit 2; }
case "$BIN" in /*) ;; *) BIN="$PWD/$BIN" ;; esac

WORK="$(mktemp -d "${TMPDIR:-/tmp}/anamn-e2e.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
trap 'exit 130' INT TERM
mkdir -p "$WORK/bin" "$WORK/home"

# Stubs that shadow every host CLI, so no real harness binary can run, and
# `anamn` by name for the commands the installed hooks run ("anamn hook ...").
for host in claude omp hermes pi opencode; do
  printf '#!/bin/sh\nexit 0\n' > "$WORK/bin/$host"
  chmod +x "$WORK/bin/$host"
done
ln -s "$BIN" "$WORK/bin/anamn"

export HOME="$WORK/home"
export XDG_CONFIG_HOME="$WORK/xdg/config"
export XDG_DATA_HOME="$WORK/xdg/data"
export XDG_STATE_HOME="$WORK/xdg/state"
export XDG_CACHE_HOME="$WORK/xdg/cache"
export CLAUDE_CONFIG_DIR="$WORK/claude"
export ANAMN_DB="$WORK/anamn.db"
export ANAMN_KEY="${ANAMN_E2E_KEY:-e2e-throwaway-key}"
export ANAMN_TEST_KEYSTORE=off
export PATH="$WORK/bin:$PATH"
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME" "$CLAUDE_CONFIG_DIR"
unset ANAMN_HARNESS ANAMN_SESSION ANAMN_TEST_KEY ANAMN_EXTRACT_PROVIDER ANAMN_EXTRACT_BASE_URL \
  ANAMN_EXTRACT_MODEL PI_CODING_AGENT_DIR HERMES_HOME ANAMN_TOKEN ANAMN_MAILBOX_TOKEN ANAMN_MAILBOX_KEY \
  ANAMN_API_BASE ANAMN_OLLAMA_BASE_URL ANAMN_APPLE_FM_BASE_URL ANAMN_SEMANTIC_API_KEY \
  ANAMN_MAINTAIN_MODEL ANAMN_DASH_TOKEN ANAMN_API_KEY ANAMN_LLM_API_KEY ANAMN_DOCTOR_PROBE \
  OPENCODE_API_KEY OPENROUTER_API_KEY

fail() { echo "e2e: FAIL: $*" >&2; exit 1; }
step() { echo "e2e: $*"; }

step "installing every harness into $HOME"
for h in pi omp hermes opencode claude; do
  "$BIN" setup --install "$h" > "$WORK/install-$h.log" 2>&1 \
    || { cat "$WORK/install-$h.log" >&2; fail "setup --install $h"; }
done

# The doctor matrix, one harness object per line. `doctor --json` is one line
# with sorted keys, so the `harnesses` array is what sits between
# `"harnesses":[` and `],"hooks":` and its objects begin at `{"jobs":`. Only
# that array is read: `wiring.harnesses` further along has the same names.
# No jq or python: sed and grep that BSD and GNU both run.
matrix_rows() {
  "$BIN" doctor --json > "$WORK/doctor.json"
  sed -n 's/.*"harnesses":\[\(.*\)\],"hooks":.*/\1/p' "$WORK/doctor.json" \
    | sed 's/},{"jobs":/}\
{"jobs":/g' > "$WORK/rows"
  [ -s "$WORK/rows" ] || fail 'doctor --json has no ..."harnesses":[{"jobs":{...},"name":...}],"hooks":... (sorted keys expected)'
}
# The one row for a harness, or a failure: none or more than one is a bug in
# doctor or in this parser.
row_of() {
  rows="$(grep -cF "\"name\":\"$1\"," "$WORK/rows" || true)"
  [ "$rows" = 1 ] || fail "doctor's harness matrix has $rows rows for $1 (expected exactly 1)"
  grep -F "\"name\":\"$1\"," "$WORK/rows"
}
# A job's count for a harness. Each field is read on its own from the job's
# object, so the order of keys inside it does not matter.
count_of_checked() {
  matrix_rows
  job_obj="$(row_of "$1" | sed -n "s/.*\"$2\":{\([^}]*\)}.*/\1/p")"
  [ -n "$job_obj" ] || fail "doctor --json has no $2 job for $1"
  n="$(printf '%s' "$job_obj" | sed -n 's/.*"count":\([0-9][0-9]*\).*/\1/p')"
  [ -n "$n" ] || fail "no count in $2 of $1: $job_obj"
  printf '%s' "$n"
}

step "doctor lists all five harnesses wired"
matrix_rows
for h in pi omp hermes opencode claude; do
  row="$(row_of "$h")"
  case "$row" in *'"wired":true'*) ;; *) fail "doctor does not show $h as wired: $row" ;; esac
  case "$row" in *'"state":"wired"'*) ;; *) fail "doctor does not show $h in state wired: $row" ;; esac
done
for h in pi omp hermes opencode claude; do
  n="$(count_of_checked "$h" recall)"
  [ "$n" = 0 ] || fail "$h recall already fired before any hook ran (got: $n)"
done

step "pi remembers: an explicit instruction through hook capture"
printf '%s' '{"user":"From now on, always use pnpm for node packages","assistant":"Understood."}' \
  | ANAMN_HARNESS=pi "$BIN" hook capture \
  || fail "pi hook capture"
"$BIN" search pnpm | grep -qi pnpm || fail "the pi turn was not stored"

# The command the installed Claude plugin runs for an event: hooks.json is
# pretty-printed, one "command" per event, in the plugin's own words.
hooks_json="$XDG_DATA_HOME/anamn/claude-plugin-marketplace/plugins/anamn/hooks/hooks.json"
[ -f "$hooks_json" ] || fail "claude install wrote no plugin hooks at $hooks_json"
plugin_command() {
  sed -n 's/^ *"command": "\(.*[^,]\)",\{0,1\}$/\1/p' "$hooks_json" \
    | sed 's/\\"/"/g' | grep -- "$1" | head -1
}

step "claude recalls: the installed UserPromptSubmit command, with a prompt payload"
recall_cmd="$(plugin_command 'hook recall')"
[ -n "$recall_cmd" ] || fail "no recall command in $hooks_json"
out="$(printf '%s' '{"session_id":"e2e-1","hook_event_name":"UserPromptSubmit","prompt":"which package manager should I use for node packages?"}' \
  | sh -c "$recall_cmd")" || fail "claude recall command exited non-zero"
case "$out" in *pnpm*) ;; *) fail "claude did not recall the pi memory; got: $out" ;; esac

step "claude compacts: the SessionStart command, after /compact"
printf '%s' '{"session_id":"e2e-1","hook_event_name":"SessionStart","source":"compact","cwd":"/work/node-packages"}' \
  | sh -c "$recall_cmd" > /dev/null || fail "claude compact recall exited non-zero"

step "opencode recalls: the call its plugin makes"
out="$(ANAMN_HARNESS=opencode "$BIN" --json hook recall --budget 1200 -- 'which package manager should I use for node packages?')" \
  || fail "opencode hook recall"
case "$out" in *pnpm*) ;; *) fail "opencode did not recall the pi memory; got: $out" ;; esac

step "claude settles: the SessionEnd command (detached)"
settle_cmd="$(plugin_command 'hook settle')"
[ -n "$settle_cmd" ] || fail "no settle command in $hooks_json"
printf '%s' '{"session_id":"e2e-1","hook_event_name":"SessionEnd"}' | sh -c "$settle_cmd" \
  || fail "claude settle command exited non-zero"

step "doctor shows each job as fired by its harness"
expect_one() {
  n="$(count_of_checked "$1" "$2")"
  [ "$n" -ge 1 ] || fail "doctor shows $2 never fired for $1"
}
expect_one pi capture
expect_one claude recall
expect_one claude compact
expect_one opencode recall
# Settle is detached from the hook: give it a few seconds to note itself.
i=0
while [ "$(count_of_checked claude settle)" -lt 1 ]; do
  i=$((i + 1))
  [ "$i" -le 20 ] || fail "doctor shows settle never fired for claude"
  sleep 1
done
# Not fired where nothing ran: the matrix keys a run to its harness.
[ "$(count_of_checked omp recall)" = 0 ] || fail "omp recall fired but only claude and opencode recalled"
[ "$(count_of_checked pi recall)" = 0 ] || fail "pi recall fired but pi only captured"

step "the human table renders"
"$BIN" doctor | grep -q '^harnesses (job wired / last fired):' || fail "no harness table in doctor output"

echo "e2e-harnesses: ok"
