#!/bin/sh
# anamn release orchestrator: every step of cutting a mirror release,
# runnable from any machine with gh auth. Signing itself lives in
# scripts/sign-release.sh (key machine only).
#
# Usage: scripts/release.sh <step> [args]
#   build                  package the host-OS asset (dist/); prints its sha
#   draft TAG [NOTES]      create a draft release in dots-releases
#   upload TAG FILE...     attach files to the (draft) release
#   sums TAG               print canonical sums for TAG's assets
#                          (linux, windows, darwin order; fails if any missing)
#   publish TAG            un-draft TAG (refuses unless the full set is
#                          attached: 3 archives + sums + sig + install.sh)
#   installer TAG          bump install.sh default + one-liners + README
#                          binaries line in this checkout
#   cut TAG [NOTES]        all-in-one single-pass release: build --all, draft,
#                          upload, sums, sign, publish, and bump installer + formula
#
# Canonical flow (machines in parentheses):
#   1. each OS: release.sh build -> upload asset to draft (os boxes)
#   2. release.sh sums TAG > anamn-sha256sums.txt (any box)
#   3. sign-release.sh [--yes] anamn-sha256sums.txt (key machine)
#   4. release.sh upload TAG sums+.sig install.sh; release.sh publish TAG
#      (publish refuses unless all six assets are attached)
#   5. release.sh formula ...; release.sh installer TAG (then PRs)
set -eu

REPO="TowardInfinity/dots-releases"
CANON="anamn-linux-aarch64.tar.gz anamn-windows-x86_64.zip anamn-darwin-aarch64.tar.gz"

die() {
  echo "release.sh: $*" >&2
  exit 1
}
need() { command -v "$1" >/dev/null 2>&1 || die "need $1 on PATH"; }

sha_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

step="${1:?Usage: $0 <build|draft|upload|sums|publish|formula|installer> [args]}"
shift || true

case "$step" in
build)
  need cargo
  if [ "${1:-}" = "--all" ]; then
    shift
    "$(dirname "$0")/package-all.sh" "$@"
  else
    OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
    if [ "$OS" = "windows" ] || uname -s | grep -qi "mingw\|msys\|cygwin"; then
      "$(dirname "$0")/package-windows.sh"
    else
      "$(dirname "$0")/package-unix.sh" >/dev/null
    fi
    ASSET="$(ls -t dist/anamn-*.tar.gz dist/anamn-*.zip 2>/dev/null | head -1)"
    [ -n "$ASSET" ] || die "no asset in dist/"
    echo "$ASSET"
    printf '%s  %s\n' "$(sha_of "$ASSET")" "$(basename "$ASSET")"
  fi
  ;;
draft)
  need gh
  TAG="${1:?draft needs TAG}"
  NOTES="${2:-$TAG}"
  gh release create "$TAG" --draft --title "anamn $TAG" --notes "$NOTES" --repo "$REPO"
  ;;

upload)
  need gh
  TAG="${1:?upload needs TAG}"
  shift
  [ $# -gt 0 ] || die "upload needs files"
  gh release upload "$TAG" "$@" --repo "$REPO"
  ;;

sums)
  need gh
  TAG="${1:?sums needs TAG}"
  STAGE="$(mktemp -d)"
  trap 'rm -rf "$STAGE"' EXIT
  for asset in $CANON; do
    gh release download "$TAG" --repo "$REPO" --pattern "$asset" --dir "$STAGE" --clobber \
      >/dev/null 2>&1 || die "asset missing from $TAG: $asset"
    printf '%s  %s\n' "$(sha_of "$STAGE/$asset")" "$asset"
  done
  ;;

publish)
  need gh
  TAG="${1:?publish needs TAG}"
  HAVE="$(gh release view "$TAG" --repo "$REPO" --json assets --jq '.assets[].name')"
  for want in anamn-sha256sums.txt anamn-sha256sums.txt.sig install.sh \
    anamn-linux-aarch64.tar.gz anamn-windows-x86_64.zip anamn-darwin-aarch64.tar.gz; do
    echo "$HAVE" | grep -qxF "$want" || die "missing asset on $TAG: $want"
  done
  gh release edit "$TAG" --draft=false --latest=false --repo "$REPO"
  ;;

formula)
  DOTS=""
  TAG=""
  while [ $# -gt 0 ]; do
    case "$1" in
    --dots)
      DOTS="${2:?--dots needs a dir}"
      shift 2
      ;;
    --tag)
      TAG="${2:?--tag needs TAG}"
      shift 2
      ;;
    *) die "formula wants --dots DIR --tag TAG" ;;
    esac
  done
  [ -n "$DOTS" ] && [ -n "$TAG" ] || die "formula wants --dots DIR --tag TAG"
  F="$DOTS/Formula/anamn.rb"
  [ -f "$F" ] || die "no formula at $F"
  VER="$(printf '%s' "$TAG" | sed -e 's/^anamn-v//' -e 's/-[0-9][0-9]*$//')"
  case "$VER" in
  *.*.*) ;;
  *) die "cannot parse version from $TAG" ;;
  esac
  SUMS="$(mktemp)"
  trap 'rm -f "$SUMS" "$F.new"' EXIT
  "$0" sums "$TAG" >"$SUMS"
  LINUX_SHA="$(awk '/anamn-linux-aarch64.tar.gz$/{print $1}' "$SUMS")"
  DARWIN_SHA="$(awk '/anamn-darwin-aarch64.tar.gz$/{print $1}' "$SUMS")"
  [ -n "$LINUX_SHA" ] && [ -n "$DARWIN_SHA" ] || die "sums incomplete"
  sed -e "s/^  version \".*\"/  version \"$VER\"/" \
    -e "s|releases/download/anamn-v[^/]*/anamn-darwin|releases/download/$TAG/anamn-darwin|" \
    -e "s|releases/download/anamn-v[^/]*/anamn-linux|releases/download/$TAG/anamn-linux|" \
    "$F" >"$F.new"
  python3 - "$F.new" "$DARWIN_SHA" "$LINUX_SHA" <<'EOF'
import re, sys
path, darwin, linux = sys.argv[1], sys.argv[2], sys.argv[3]
s = open(path).read()
s = re.sub(r'(on_macos do\n(?:.*\n)*?    sha256 ")[0-9a-f]+"', r'\g<1>' + darwin + '"', s, count=1)
s = re.sub(r'(on_linux do\n(?:.*\n)*?    sha256 ")[0-9a-f]+"', r'\g<1>' + linux + '"', s, count=1)
open(path, 'w').write(s)
EOF
  # Mirror-tag comment tracks the tag too (whole-group match: idempotent).
  sed -e "s/(anamn-v[^)]*)/($TAG)/" -e "s/v[0-9][0-9.]* ships arm64/v$VER ships arm64/" \
    "$F.new" >"$F"
  rm -f "$F.new"
  echo "formula rewritten for $TAG (review with git diff)"
  ;;

installer)
  TAG="${1:?installer needs TAG}"
  case "$TAG" in
  anamn-v*.*.*) ;;
  *) die "tag looks wrong: $TAG" ;;
  esac
  ROOT="$(cd "$(dirname "$0")/.." && pwd)"
  OLD="$(grep -m1 '^VERSION=' "$ROOT/install.sh" | cut -d'"' -f2)"
  [ -n "$OLD" ] || die "cannot find VERSION in install.sh"
  # OLD is regex-escaped: dots in tags must not match any char.
  OLD_RE="$(printf '%s' "$OLD" | sed 's/[.[\*^$/]/\\&/g')"
  grep -rl "$OLD" "$ROOT/install.sh" "$ROOT/README.md" | while read -r f; do
    sed -i.bak "s/$OLD_RE/$TAG/g" "$f" && rm -f "$f.bak"
  done
  BINLINE="Binaries: [mirror \`$TAG\`](https://github.com/TowardInfinity/dots-releases/releases/tag/$TAG)"
  python3 - "$ROOT/README.md" "$BINLINE" <<'EOF'
import sys
path, binline = sys.argv[1], sys.argv[2]
lines = open(path).read().split('\n')
found = False
for i, l in enumerate(lines):
    if l.startswith('Binaries:'):
        lines[i] = binline
        found = True
        break
if not found:
    sys.exit('Binaries: line missing from README')
open(path, 'w').write('\n'.join(lines))
EOF
  echo "installer + README bumped $OLD -> $TAG (review with git diff)"
  ;;

cut | ship)
  TAG="${1:?cut needs TAG (e.g. anamn-v0.4.0-1)}"
  NOTES="${2:-$TAG}"
  ROOT="$(cd "$(dirname "$0")/.." && pwd)"

  echo "===> 1/8 Building all platform packages into dist/..."
  "$ROOT/scripts/package-all.sh"

  echo "===> 2/8 Creating draft release $TAG on $REPO..."
  "$0" draft "$TAG" "$NOTES"

  echo "===> 3/8 Uploading built platform archives..."
  for f in dist/anamn-*.tar.gz dist/anamn-*.zip; do
    if [ -f "$f" ]; then
      "$0" upload "$TAG" "$f"
    fi
  done

  echo "===> 4/8 Generating canonical checksums..."
  "$0" sums "$TAG" >"$ROOT/anamn-sha256sums.txt"

  echo "===> 5/8 Signing checksums with release key..."
  "$ROOT/scripts/sign-release.sh" --yes "$ROOT/anamn-sha256sums.txt"

  echo "===> 6/8 Uploading manifest, signature, and installer..."
  "$0" upload "$TAG" "$ROOT/anamn-sha256sums.txt" "$ROOT/anamn-sha256sums.txt.sig" "$ROOT/install.sh"
  rm -f "$ROOT/anamn-sha256sums.txt" "$ROOT/anamn-sha256sums.txt.sig"

  echo "===> 7/8 Publishing release $TAG..."
  "$0" publish "$TAG"

  echo "===> 8/8 Updating installer and README default tag..."
  "$0" installer "$TAG"

  DOTS_DIR="${ROOT}/../dots-releases"
  if [ -d "$DOTS_DIR/Formula" ]; then
    echo "===> Updating Homebrew formula in $DOTS_DIR..."
    "$0" formula --dots "$DOTS_DIR" --tag "$TAG"
  fi

  echo ""
  echo "============================================================"
  echo "SUCCESS: $TAG published and verified live!"
  echo "============================================================"
  ;;

-h | --help | help)
  sed -n '2,22p' "$0"
  exit 0
  ;;
*) die "unknown step: $step (try: build|draft|upload|sums|publish|formula|installer)" ;;
esac
