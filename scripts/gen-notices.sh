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
# formula, installer and bump steps). No cargo-about, no new crate, nothing
# hand-maintained, and no network beyond the registry access `cargo deny` and
# `cargo metadata` already need.
#
# `sums` redirects its stdout straight into the signed manifest, so everything
# this script says goes to stderr: stdout carries the file only in `-` mode.
#
# The emitted set is every package in Cargo.lock except this workspace's own
# crates, which is the same set `cargo deny check licenses` gates over
# (SECURITY.md, "Dependency licences"). The script refuses to emit when that
# set and the resolved graph disagree, when a crate declares no licence, or
# when a licence file a crate says it ships cannot be read — so "the file is
# complete" is checked rather than asserted. validate.sh runs `--check` as a
# gate and scripts/release.sh refuses to sign a manifest when it is stale.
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
import hashlib
import json
import os
import pathlib
import re
import sys
import tarfile

meta_path, out_path = sys.argv[1], sys.argv[2]

with open(meta_path, encoding="utf-8") as fh:
    meta = json.load(fh)

workspace = set(meta["workspace_members"])
own = sorted(
    (p for p in meta["packages"] if p["id"] in workspace),
    key=lambda p: (p["name"], p["version"]),
)
third = sorted(
    (p for p in meta["packages"] if p["id"] not in workspace),
    key=lambda p: (p["name"], p["version"]),
)


def refuse(reason):
    sys.exit(f"gen-notices.sh: refusing to emit: {reason}")


# Completeness is a check, not a claim: the emitted set must equal the
# third-party packages of Cargo.lock, which is the set the licence gate covers.
LOCK_ENTRY = re.compile(r'^\[\[package\]\]\nname = "([^"]+)"\nversion = "([^"]+)"', re.M)
with open("Cargo.lock", encoding="utf-8") as fh:
    locked = set(LOCK_ENTRY.findall(fh.read()))
own_ids = {(p["name"], p["version"]) for p in own}
expected = locked - own_ids
emitted = {(p["name"], p["version"]) for p in third}
if emitted != expected:
    for label, diff in (
        ("in Cargo.lock but not emitted", expected - emitted),
        ("emitted but not in Cargo.lock", emitted - expected),
    ):
        for name, version in sorted(diff):
            print(f"gen-notices.sh: {label}: {name} {version}", file=sys.stderr)
    refuse("the resolved graph and Cargo.lock disagree")

for pkg in third:
    if not pkg.get("license"):
        refuse(f"no licence declared for {pkg['name']} {pkg['version']}")


# --- the licence and notice files each crate ships ---------------------------
#
# A licence only discharges its notice duty if the notice travels, so the text
# is reproduced rather than linked: MIT asks for the copyright *and* permission
# notice, BSD-3-Clause for the notice, conditions and disclaimer, ISC and
# Unicode-3.0 for their notices, Apache-2.0 §4(a) for a copy of the licence,
# and §4(d) for any NOTICE file. `cargo metadata` names each package's manifest
# path; the files next to it are the crate's own, and a crate cargo has not
# unpacked is read from the `.crate` file the registry cache holds (the two are
# byte-identical, and a clean CI host has archives for the other platforms'
# crates rather than an unpacked tree).

LICENCE_FILE = re.compile(r"(?i)^(licen[cs]e|copying|unlicen[cs]e|copyright|notice)[-_.a-z0-9]*$")
REGISTRY_CACHE = pathlib.Path(os.environ.get("CARGO_HOME", "~/.cargo")).expanduser() / "registry" / "cache"


def crate_files(pkg):
    """{name: bytes} of the licence/notice files in the crate's own root, plus
    any `license-file` its manifest names."""
    wanted = [pkg["license_file"]] if pkg.get("license_file") else []
    root = pathlib.Path(pkg["manifest_path"]).parent
    if root.is_dir():
        files = {
            f.name: f.read_bytes()
            for f in sorted(root.iterdir())
            if f.is_file() and (f.name in wanted or LICENCE_FILE.match(f.name))
        }
        # A declared `license-file` is collected wherever the crate puts it,
        # not only when it sits at the root.
        for name in wanted:
            declared = root / name
            if name not in files and declared.is_file():
                files[name] = declared.read_bytes()
    else:
        archives = sorted(REGISTRY_CACHE.glob(f"*/{pkg['name']}-{pkg['version']}.crate"))
        if not archives:
            refuse(f"no unpacked source and no cached .crate for {pkg['name']} {pkg['version']}")
        files = {}
        with tarfile.open(archives[0]) as tar:
            for member in tar.getmembers():
                if not member.isfile():
                    continue
                inner = member.name.split("/", 1)
                rel = inner[1] if len(inner) == 2 else ""
                if rel and (rel in wanted or ("/" not in rel and LICENCE_FILE.match(rel))):
                    files[rel] = tar.extractfile(member).read()
    for name in wanted:
        if name not in files:
            refuse(
                f"{pkg['name']} {pkg['version']} declares license-file = {name!r},"
                " which the crate does not ship"
            )
    for name, data in sorted(files.items()):
        if not data.strip():
            refuse(f"{pkg['name']} {pkg['version']} ships an empty {name}")
    return files


# Dedupe by content: a text shared by many crates (the Apache-2.0 one, or the
# same MIT text filed under two names) is reproduced once, and the components
# it covers are listed with it.
texts = {}
textless = []
for pkg in third:
    files = crate_files(pkg)
    if not files:
        textless.append(pkg)
        continue
    for name, data in sorted(files.items()):
        digest = hashlib.sha256(data).hexdigest()
        group = texts.get(digest)
        if group is None:
            try:
                data.decode("utf-8")
                encoding = "utf-8"
            except UnicodeDecodeError:
                # Reproducible byte for byte by re-encoding as latin-1; the
                # section says so rather than showing replacement characters.
                encoding = "latin-1"
            group = texts[digest] = {
                "name": name,
                "data": data,
                "encoding": encoding,
                "names": set(),
                "coverers": [],
            }
        group["names"].add(name)
        group["coverers"].append((pkg["name"], pkg["version"]))

groups = sorted(texts.items(), key=lambda kv: (kv[1]["coverers"][0], sorted(kv[1]["names"])[0]))
own_names = ", ".join(f"`{p['name']}`" for p in own)
by_component = {}
for digest, group in groups:
    for coverer in group["coverers"]:
        by_component.setdefault(coverer, []).append(digest[:10])

licences = []
for pkg in third:
    for part in re.split(r"\s+(?:OR|AND|WITH)\s+", pkg["license"].replace("/", " OR ")):
        part = part.strip().strip("()").strip()
        if part and part not in licences:
            licences.append(part)
licences.sort()

lines = [
    "# Third-party notices",
    "",
    "anamn itself is MIT-licensed (`LICENSE`). This file names the third-party",
    "crates in anamn's locked dependency graph and reproduces the licence and",
    "notice files those crates ship — for the few that ship none, it says so",
    "instead of claiming one. That is how the notice obligations of those licences",
    "travel with both the source tree and the release assets.",
    "",
    "- **Generated, never hand-edited.** `scripts/gen-notices.sh` writes this file",
    "  from `cargo metadata --locked`, using only the toolchain the repository",
    "  already requires. Regenerate with `sh scripts/gen-notices.sh`.",
    "- **Kept honest.** `sh scripts/gen-notices.sh --check` fails when this file and",
    "  the locked graph disagree. `scripts/validate.sh` runs that as a gate, so a",
    "  dependency change cannot land with a stale file, and `scripts/release.sh`",
    "  checks it before signing a manifest, so no release carries one either.",
    f"- **Scope: {len(third)} third-party crates.** Every package in `Cargo.lock` ({len(locked)} in total) except this workspace's own {len(own)} — {own_names} (MIT, covered by `LICENSE`). That is the set `cargo deny check licenses` gates over, minus those own crates, and it is deliberately wider than what the shipped binaries link: build-time-only crates and crates used only on another platform are listed too. The generator fails if the set it emits and the lock's third-party set ever disagree, so this count is checked rather than asserted.",
    f"- **The texts are reproduced, not linked to.** {len(groups)} distinct licence or notice files cover {len(third) - len(textless)} of the {len(third)} components; the table names, for each component, the texts it ships. A file shared by many crates is reproduced once, and the components it covers are listed with it. That is what these licences ask of a binary distribution: MIT's copyright and permission notice, BSD-3-Clause's notice, conditions and disclaimer, ISC's and Unicode-3.0's notices, Apache-2.0 §4(a)'s copy of the licence, and §4(d)'s attribution notices (`NOTICE`/`NOTICES` files are reproduced like any other). Nothing here summarises a licence, and no text is replaced by a link to it.",
    f"- **What is not in here.** {len(textless)} components declare their licence in the manifest but ship no licence or notice file inside the published crate, so there is no text to reproduce; they are listed at the end with their declared licence, and nothing about them is claimed as reproduced. Only a crate's own files are collected (its root, plus any `license-file` its manifest declares) — the licence files of code *vendored inside* a crate, such as the OpenSSL sources `openssl-src` carries, are not this file's subject.",
    "",
    "## Components",
    "",
    "Sorted by name, then version. `Texts` names the files reproduced for that",
    "component in the section below.",
    "",
    "| Component | Version | Licence (as declared) | Texts | Source |",
    "| --- | --- | --- | --- | --- |",
]
for pkg in third:
    ids = " ".join(sorted(by_component.get((pkg["name"], pkg["version"]), [])))
    src = pkg.get("source") or ""
    if src.startswith("git+"):
        src = src[len("git+"):].split("?")[0].split("#")[0]
    elif not src:
        src = f"https://crates.io/crates/{pkg['name']}/{pkg['version']}"
    else:
        src = f"https://crates.io/crates/{pkg['name']}/{pkg['version']}"
    lines.append(f"| `{pkg['name']}` | {pkg['version']} | {pkg['license']} | {ids} | {src} |")

lines += [
    "",
    "## Licence and notice files",
    "",
    "Each file below is reproduced verbatim from the corresponding crate as it is",
    "resolved in `Cargo.lock`; the heading is the id the table above uses (the first",
    "ten hex digits of the file's SHA-256, so the id is a check on the bytes), the",
    "file's own name in the crate, and its size in bytes. `Used by` lists every",
    "component that ships that exact file. Rendering adds exactly two things and",
    "changes nothing else: a closing newline where a file's last line does not end",
    "in one, and a fence long enough that the file's own backticks cannot close it.",
    "",
]
for digest, group in groups:
    names = ", ".join(f"`{n}`" for n in sorted(group["names"]))
    coverers = ", ".join(f"`{c}` {v}" for c, v in group["coverers"])
    fence = "`" * max(3, 1 + max((len(m.group(0)) for m in re.finditer(r"(?m)^`+", group["data"].decode("ascii", "replace"))), default=0))
    note = ""
    if group["encoding"] != "utf-8":
        note = " (not valid UTF-8; shown as ISO-8859-1, re-encode to recover the exact bytes)"
    lines += [
        f"### {digest[:10]} — {names} ({len(group['data'])} bytes{note})",
        "",
        f"Used by {len(group['coverers'])} component{'s' if len(group['coverers']) != 1 else ''}: {coverers}",
        "",
        fence,
        group["data"].decode(group["encoding"]),
        fence,
        "",
    ]

lines += [
    "## Licence identifiers",
    "",
    "Every identifier the declared licences use, with its canonical text (SPDX",
    "licence list). Where a crate offers a choice (`A OR B`), anamn distributes it",
    "under whichever alternatives `deny.toml` allows; the alternatives not taken are",
    "listed anyway, because they are what the crate declares.",
    "",
    "| Identifier | Text |",
    "| --- | --- |",
]
for ident in licences:
    lines.append(f"| {ident} | https://spdx.org/licenses/{ident}.html |")

lines += [
    "",
    "## Components that ship no licence file",
    "",
    f"{len(textless)} of the {len(third)} components declare a licence but carry no licence or notice file in the published crate, so there is nothing to reproduce. Their terms are those of the declared licence; its canonical text is linked in the table above, and the crate's own package is the source of record for anything else it says.",
    "",
    "| Component | Version | Licence (as declared) | Package |",
    "| --- | --- | --- | --- |",
]
for pkg in textless:
    lines.append(
        f"| `{pkg['name']}` | {pkg['version']} | {pkg['license']} | https://crates.io/crates/{pkg['name']}/{pkg['version']} |"
    )

with open(out_path, "w", encoding="utf-8", newline="\n") as fh:
    fh.write("\n".join(lines) + "\n")

print(
    f"gen-notices.sh: {len(third)} components, {len(groups)} distinct texts,"
    f" {len(textless)} with no licence file, {len(licences)} identifiers"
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
