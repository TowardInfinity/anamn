#!/bin/sh
# Generate THIRD-PARTY-NOTICES.md from the locked dependency graph (#249).
#
# Usage: scripts/gen-notices.sh          rewrite the notices file in place
#        scripts/gen-notices.sh --check  fail (exit 1) when it is stale or absent
#        scripts/gen-notices.sh -        print it to stdout
#
# The data source is `cargo metadata --locked`, which needs nothing beyond the
# toolchain this repository already requires: cargo (the same resolve
# `cargo fmt`/`clippy`/`deny` use, reading the graph `Cargo.lock` pins) and
# python3 (already a release dependency — scripts/release.sh uses it for the
# formula, installer and bump steps). No cargo-about, no new crate, no
# advisory/licence database to keep current, and nothing hand-maintained.
#
# `sums` redirects its stdout straight into the signed manifest, so everything
# this script says goes to stderr: stdout carries the file only in `-` mode.
#
# The emitted set is every package in Cargo.lock except this workspace's own
# crates, which is the same set `cargo deny check licenses` gates over
# (SECURITY.md, "Dependency licences"). The script refuses to emit when that
# set and the resolved graph disagree, so "the file is complete" is checked
# rather than asserted; validate.sh runs `--check` as a gate and
# scripts/release.sh refuses to sign a manifest when the file is stale.
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="THIRD-PARTY-NOTICES.md"
MODE="write"

case "${1:-}" in
  "") MODE="write" ;;
  --check) MODE="check" ;;
  -) MODE="stdout" ;;
  -h | --help)
    awk 'NR == 1 { next } /^set -eu$/ { exit } { print }' "$0"
    exit 0
    ;;
  *) echo "gen-notices.sh: unknown argument: $1 (try --check or -)" >&2; exit 2 ;;
esac

command -v cargo >/dev/null 2>&1 || { echo "gen-notices.sh: need cargo on PATH" >&2; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "gen-notices.sh: need python3 on PATH" >&2; exit 1; }
[ -f "$ROOT/Cargo.lock" ] || { echo "gen-notices.sh: no Cargo.lock in $ROOT" >&2; exit 1; }

cd "$ROOT"
META="$(mktemp)"
TMP="$(mktemp)"
trap 'rm -f "$META" "$TMP"' EXIT

# --locked: the file describes the pinned graph, and cargo must not silently
# resolve something else (a stale manifest is an error here, not a quiet
# difference between the file and the lock).
cargo metadata --locked --format-version 1 >"$META"

python3 - "$META" "$TMP" <<'PY'
import json
import re
import sys

meta_path, out_path = sys.argv[1], sys.argv[2]

with open(meta_path, encoding="utf-8") as fh:
    meta = json.load(fh)

workspace = set(meta["workspace_members"])
own = {(p["name"], p["version"]) for p in meta["packages"] if p["id"] in workspace}
third = sorted(
    (p for p in meta["packages"] if p["id"] not in workspace),
    key=lambda p: (p["name"], p["version"]),
)

# Completeness is a check, not a claim: the emitted set must equal the
# third-party packages of Cargo.lock, which is the set the licence gate covers.
LOCK_ENTRY = re.compile(r'^\[\[package\]\]\nname = "([^"]+)"\nversion = "([^"]+)"', re.M)
with open("Cargo.lock", encoding="utf-8") as fh:
    locked = set(LOCK_ENTRY.findall(fh.read()))
expected = locked - own
emitted = {(p["name"], p["version"]) for p in third}
if emitted != expected:
    for label, diff in (
        ("in Cargo.lock but not emitted", expected - emitted),
        ("emitted but not in Cargo.lock", emitted - expected),
    ):
        for name, version in sorted(diff):
            print(f"gen-notices.sh: {label}: {name} {version}", file=sys.stderr)
    sys.exit("gen-notices.sh: refusing to emit: the resolved graph and Cargo.lock disagree")

unlicensed = [p["name"] for p in third if not p.get("license")]
if unlicensed:
    sys.exit("gen-notices.sh: refusing to emit: no licence declared for " + ", ".join(unlicensed))


def source_url(pkg):
    """Where the crate (and its licence text) comes from."""
    src = pkg.get("source") or ""
    if src.startswith("registry+"):
        return f"https://crates.io/crates/{pkg['name']}/{pkg['version']}"
    if src.startswith("git+"):
        return src[len("git+") :].split("?")[0].split("#")[0]
    return src


def identifiers(expr):
    """SPDX identifiers in a licence expression, in the order declared."""
    # Cargo's older `A/B` form means `A OR B`; parentheses do not nest.
    parts = re.split(r"\s+(?:OR|AND|WITH)\s+", expr.replace("/", " OR "))
    found = []
    for part in parts:
        part = part.strip().strip("()").strip()
        if part and part not in found:
            found.append(part)
    return found


licences = []
for pkg in third:
    for ident in identifiers(pkg["license"]):
        if ident not in licences:
            licences.append(ident)
licences.sort()

lines = [
    "# Third-party notices",
    "",
    "anamn itself is MIT-licensed (`LICENSE`). This file lists the third-party",
    "crates in anamn's locked dependency graph with the licence each one declares,",
    "so those licences' notice obligations travel with both the source tree and the",
    "release assets.",
    "",
    "- **Generated, never hand-edited.** `scripts/gen-notices.sh` writes this file",
    "  from `cargo metadata --locked`, using only the toolchain the repository",
    "  already requires. Regenerate with `sh scripts/gen-notices.sh`.",
    "- **Kept honest.** `sh scripts/gen-notices.sh --check` fails when this file and",
    "  the locked graph disagree. `scripts/validate.sh` runs that as a gate, so a",
    "  dependency change cannot land with a stale file, and `scripts/release.sh`",
    "  checks it before signing a manifest, so no release carries one either.",
    f"- **Scope: {len(third)} third-party crates.** Every package in `Cargo.lock`",
    f"  ({len(locked)} in total) except this workspace's own three — `anamn`,",
    "  `anamn-core`, `anamn-sync` (MIT, covered by `LICENSE`). That is the set",
    "  `cargo deny check licenses` gates over, minus those own crates, and it is",
    "  deliberately wider than what the shipped binaries link: build-time-only",
    "  crates and crates used only on another platform are listed too. The",
    "  generator fails if the set it emits and the lock's third-party set ever",
    "  disagree, so this count is checked rather than asserted.",
    "- **Licence texts: linked, not copied.** Each entry names the licence as the",
    "  crate declares it and links the crate on crates.io; the table below links the",
    "  canonical text of every identifier that appears there. The texts themselves",
    "  are the crates' own files and are not reproduced here. Where a crate offers a",
    "  choice (`A OR B`), anamn distributes it under whichever alternatives",
    "  `deny.toml` allows; the alternatives not taken are listed anyway, because",
    f"  they are what the crate declares. {len(licences)} identifiers appear in all.",
    "",
    "## Components",
    "",
    "Sorted by name, then version.",
    "",
    "| Component | Version | Licence (as declared) | Source |",
    "| --- | --- | --- | --- |",
]
for pkg in third:
    lines.append(f"| `{pkg['name']}` | {pkg['version']} | {pkg['license']} | {source_url(pkg)} |")

lines += [
    "",
    "## Licence texts",
    "",
    "Every identifier used above, with the canonical text (SPDX licence list).",
    "",
    "| Identifier | Text |",
    "| --- | --- |",
]
for ident in licences:
    lines.append(f"| {ident} | https://spdx.org/licenses/{ident}.html |")

with open(out_path, "w", encoding="utf-8") as fh:
    fh.write("\n".join(lines) + "\n")

print(
    f"gen-notices.sh: {len(third)} third-party crates, {len(licences)} licence identifiers"
    f" (Cargo.lock: {len(locked)} packages)",
    file=sys.stderr,
)
PY

case "$MODE" in
  stdout) cat "$TMP" ;;
  write)
    if cmp -s "$TMP" "$OUT"; then
      echo "gen-notices.sh: $OUT is already current" >&2
    else
      # `cat >` (not cp): the file is a checked-in document, so it keeps its
      # 0644 (or the checkout's) mode instead of mktemp's 0600.
      cat "$TMP" >"$OUT"
      echo "gen-notices.sh: wrote $OUT" >&2
    fi
    ;;
  check)
    if [ ! -f "$OUT" ]; then
      echo "gen-notices.sh: $OUT is missing; regenerate it: sh scripts/gen-notices.sh" >&2
      exit 1
    fi
    if cmp -s "$TMP" "$OUT"; then
      echo "gen-notices.sh: $OUT is current" >&2
      exit 0
    fi
    echo "gen-notices.sh: $OUT is stale: it does not match the locked dependency graph." >&2
    echo "  regenerate and commit it: sh scripts/gen-notices.sh" >&2
    if command -v diff >/dev/null 2>&1; then
      diff -u "$OUT" "$TMP" | sed -n '1,40p' >&2 || true
    fi
    exit 1
    ;;
esac
