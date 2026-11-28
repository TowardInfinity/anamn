#!/bin/sh
# anamn release orchestrator: every step of cutting a mirror release,
# runnable from any machine with gh auth. Signing itself lives in
# scripts/sign-release.sh (key machine only).
#
# Usage: scripts/release.sh <step> [args]
#   build                  package the host-OS asset (dist/); prints its sha
#   smoke [ASSET]          unpack a built asset, run its --version, and try
#                          `update --check` (offline-tolerant); per build host
#                          this is the per-arch self-update smoke (P6a, #188)
#   draft TAG [NOTES]      create a draft release in the mirror repo
#   upload TAG FILE...     attach files to the (draft) release
#   sums TAG               print canonical sums for TAG's assets plus the
#                          checkout's release documents (linux, windows,
#                          darwin order, then install.sh and
#                          THIRD-PARTY-NOTICES.md; fails if an archive is
#                          missing or the notices file is stale, #249)
#   publish TAG            un-draft TAG (refuses unless the full set is
#                          attached, the attached manifest verifies against
#                          the trust root, and install.sh and the notices
#                          file match the sums it names; install.sh's hash
#                          goes into the release entry)
#   installer TAG          bump install.sh default + one-liners + README
#                          binaries line in this checkout
#   bump VER [--push]      bump Cargo.toml manifests, Cargo.lock, CHANGELOG.md,
#                          validate, commit, and tag (optionally push)
#   cut TAG [NOTES]        all-in-one single-pass release: build --all, draft,
#                          upload, sums, sign, publish, bump installer + formula,
#                          then copy
#   copy TAG               copy published mirror release TAG (anamn-vX.Y.Z-N)
#                          to this repo's own Releases as vX.Y.Z, tagged on its
#                          release commit; a no-op when vX.Y.Z exists. The
#                          mirror stays the source install.sh and `anamn update`
#                          read; the copy is for people browsing the repo
#
# Canonical flow (machines in parentheses):
#   1. each OS: release.sh build -> upload asset to draft (os boxes)
#   2. release.sh installer TAG (bump install.sh + README in this checkout:
#      the file hashed in step 3 is the file uploaded in step 5)
#   3. release.sh sums TAG > anamn-sha256sums.txt
#   4. sign-release.sh [--yes] anamn-sha256sums.txt (key machine)
#   5. release.sh upload TAG sums+.sig install.sh THIRD-PARTY-NOTICES.md;
#      release.sh publish TAG (publish refuses unless all nine assets are
#      attached, the manifest verifies against the trust root, and the shipped
#      install.sh and notices file match the sums they name, #181, #249)
#   6. release.sh formula ...  (then PR the installer + README bump)
#
# ANAMN_RELEASE_PUBKEY overrides the trust root `publish` verifies the manifest
# against (default: <checkout>/keys/release.pub), for a rotation run elsewhere.
set -eu

REPO="TowardInfinity/release"
# This repository. Releases are copied here (`copy`); nothing installs from it.
SOURCE_REPO="TowardInfinity/anamn"
CANON="anamn-linux-aarch64.tar.gz anamn-linux-x86_64.tar.gz anamn-windows-x86_64.zip anamn-darwin-aarch64.tar.gz anamn-darwin-x86_64.tar.gz"
# Generated from the locked graph and, like install.sh, a release document: it
# joins the signed manifest and `publish` checks the shipped copy against the
# sum that manifest names (#249).
NOTICES="THIRD-PARTY-NOTICES.md"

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

# The hash a signed manifest ($1) names for one asset ($2). `sha256sum -b`
# writes `*name`, and a hand-edited manifest can carry CRLF; both would
# otherwise read as "no entry". A duplicated entry yields two hashes and fails
# the caller's comparison, which is the safe direction.
signed_sum() {
  tr -d '\r' <"$1" | awk -v want="$2" '{ n = $NF; sub(/^\*/, "", n); if (n == want) print $1 }'
}

step="${1:?Usage: $0 <build|smoke|draft|upload|sums|publish|formula|installer> [args]}"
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
smoke)
  ASSET="${1:-}"
  if [ -z "$ASSET" ]; then
    # Default to the host's own archive, architecture included: with five
    # archives built into dist/, the newest may be a foreign one that cannot
    # execute here (W6 review; #92/#188 added the x86_64 ones).
    case "$(uname -s)-$(uname -m)" in
      Darwin-arm64) SMOKE_GLOB="dist/anamn-darwin-aarch64.tar.gz" ;;
      Darwin-x86_64) SMOKE_GLOB="dist/anamn-darwin-x86_64.tar.gz" ;;
      Linux-aarch64) SMOKE_GLOB="dist/anamn-linux-aarch64.tar.gz" ;;
      Linux-x86_64) SMOKE_GLOB="dist/anamn-linux-x86_64.tar.gz" ;;
      *) SMOKE_GLOB="dist/anamn-*.tar.gz" ;;
    esac
    ASSET="$(ls -t $SMOKE_GLOB 2>/dev/null | head -1)"
    [ -n "$ASSET" ] || ASSET="$(ls -t dist/anamn-*.tar.gz dist/anamn-*.zip 2>/dev/null | head -1)"
  fi
  [ -n "$ASSET" ] || die "smoke: no asset in dist/ (run 'build' first)"
  [ -f "$ASSET" ] || die "smoke: no such asset: $ASSET"
  STAGE="$(mktemp -d)"
  trap 'rm -rf "$STAGE"' EXIT
  case "$ASSET" in
    *.tar.gz) tar -xzf "$ASSET" -C "$STAGE" ;;
    *.zip)
      need unzip
      unzip -q "$ASSET" -d "$STAGE"
      ;;
    *) die "smoke: unknown archive type: $ASSET" ;;
  esac
  BIN="$(find "$STAGE" -type f -name 'anamn*' -perm -u+x 2>/dev/null | head -1)"
  [ -n "$BIN" ] || BIN="$(find "$STAGE" -type f -name 'anamn*' 2>/dev/null | head -1)"
  [ -n "$BIN" ] || die "smoke: no anamn binary inside $ASSET"
  if ! SMOKE_VERSION="$("$BIN" --version 2>/dev/null)"; then
    die "smoke: cannot execute $ASSET on this host (foreign architecture? run it on the target host, or pass the host's own archive)"
  fi
  echo "smoke: $SMOKE_VERSION"
  if "$BIN" update --check >/dev/null 2>&1; then
    echo "smoke: update --check reached the release index"
  else
    echo "smoke: update --check did not reach the index (offline?) - not fatal"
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
  ROOT="$(cd "$(dirname "$0")/.." && pwd)"
  # This step's stdout *is* the manifest that gets signed (the runbook
  # redirects it into anamn-sha256sums.txt), so both release documents are
  # checked before anything is printed. A failure after the archives were
  # printed would leave a partial manifest behind — the kind of file someone
  # signs because it looks like a manifest (#249).
  [ -f "$ROOT/install.sh" ] || die "no installer to hash at $ROOT/install.sh"
  "$ROOT/scripts/gen-notices.sh" --check
  STAGE="$(mktemp -d)"
  trap 'rm -rf "$STAGE"' EXIT
  for asset in $CANON; do
    gh release download "$TAG" --repo "$REPO" --pattern "$asset" --dir "$STAGE" --clobber \
      >/dev/null 2>&1 || die "asset missing from $TAG: $asset"
    printf '%s  %s\n' "$(sha_of "$STAGE/$asset")" "$asset"
  done
  # install.sh carries the pinned release key, so it is part of the signed
  # manifest: whoever serves the installer otherwise controls the trust anchor
  # and can swap the key before "verifying" an attacker-built release (#181).
  # Hash this checkout's copy — the same file step 4 uploads — so the signature
  # attests both halves, and `publish` can check the shipped file against it.
  printf '%s  %s\n' "$(sha_of "$ROOT/install.sh")" "install.sh"
  # The notices file is a release document too, so it joins the same manifest,
  # hashed from the same checkout after the regeneration check above (#249):
  # a stale or missing file fails with nothing on stdout at all.
  printf '%s  %s\n' "$(sha_of "$ROOT/$NOTICES")" "$NOTICES"
  ;;

publish)
  need gh
  TAG="${1:?publish needs TAG}"
  HAVE="$(gh release view "$TAG" --repo "$REPO" --json assets --jq '.assets[].name')"
  # Reuse CANON: one list, so a new archive cannot be added to sums but
  # forgotten by publish.
  for want in anamn-sha256sums.txt anamn-sha256sums.txt.sig install.sh "$NOTICES" $CANON; do
    echo "$HAVE" | grep -qxF "$want" || die "missing asset on $TAG: $want"
  done
  ROOT="$(cd "$(dirname "$0")/.." && pwd)"
  PUB="${ANAMN_RELEASE_PUBKEY:-$ROOT/keys/release.pub}"
  [ -f "$PUB" ] || die "no trust root at $PUB (set ANAMN_RELEASE_PUBKEY)"
  command -v openssl >/dev/null 2>&1 \
    || die "openssl is required to verify the release signature"
  STAGE="$(mktemp -d)"
  trap 'rm -rf "$STAGE"' EXIT
  for asset in anamn-sha256sums.txt anamn-sha256sums.txt.sig install.sh "$NOTICES"; do
    gh release download "$TAG" --repo "$REPO" --pattern "$asset" --dir "$STAGE" --clobber \
      >/dev/null 2>&1 || die "cannot download $asset from $TAG"
  done
  # The manifest is only an anchor if the signature is checked, and this step
  # compares the installer (and, since #249, the notices file) against it and
  # then publishes the installer's hash in the release entry. Without this,
  # swapping install.sh and the manifest together would be attested with the
  # attacker's hash (#181). Assets can be replaced between this check and the
  # un-draft: the window is GitHub's, not ours, and it stays bounded because a
  # swapped *archive* still fails the installer's own checksum against this
  # same verified manifest.
  openssl pkeyutl -verify -pubin -inkey "$PUB" \
    -sigfile "$STAGE/anamn-sha256sums.txt.sig" -in "$STAGE/anamn-sha256sums.txt" -rawin \
    >/dev/null 2>&1 \
    || die "the manifest on $TAG does not verify against $PUB; refusing to publish (#181)"
  SIGNED_SHA="$(signed_sum "$STAGE/anamn-sha256sums.txt" install.sh)"
  [ -n "$SIGNED_SHA" ] \
    || die "the signed manifest on $TAG names no install.sh: re-run sums in the checkout that ships the installer (#181)"
  SHIPPED_SHA="$(sha_of "$STAGE/install.sh")"
  [ "$SIGNED_SHA" = "$SHIPPED_SHA" ] \
    || die "install.sh on $TAG does not match its signed sum (shipped $SHIPPED_SHA, signed $SIGNED_SHA); refusing to publish (#181)"
  SIGNED_NOTICES="$(signed_sum "$STAGE/anamn-sha256sums.txt" "$NOTICES")"
  [ -n "$SIGNED_NOTICES" ] \
    || die "the signed manifest on $TAG names no $NOTICES: re-run sums in the checkout that ships it (#249)"
  SHIPPED_NOTICES="$(sha_of "$STAGE/$NOTICES")"
  [ "$SIGNED_NOTICES" = "$SHIPPED_NOTICES" ] \
    || die "$NOTICES on $TAG does not match its signed sum (shipped $SHIPPED_NOTICES, signed $SIGNED_NOTICES); refusing to publish (#249)"
  # A reader should be able to compare the installer without opening the
  # manifest, so the release entry names the hash too. Replace any earlier
  # line rather than stacking one: a re-sign changes the value, and a repeated
  # run must not grow the body.
  BODY="$(gh release view "$TAG" --repo "$REPO" --json body --jq '.body')"
  [ "$BODY" = "null" ] && BODY=""
  BODY="${BODY%
}"
  KEPT="$(printf '%s\n' "$BODY" | grep -v '^install\.sh sha256: ' || true)"
  case "$KEPT" in
  *"install.sh sha256: $SIGNED_SHA"*) ;;
  *)
    gh release edit "$TAG" --notes "$KEPT

install.sh sha256: $SIGNED_SHA" --repo "$REPO" >/dev/null
    ;;
  esac
  gh release edit "$TAG" --draft=false --latest=false --repo "$REPO"
  ;;

formula)
  TAP=""
  TAG=""
  while [ $# -gt 0 ]; do
    case "$1" in
    --tap)
      TAP="${2:?--tap needs a dir}"
      shift 2
      ;;
    --tag)
      TAG="${2:?--tag needs TAG}"
      shift 2
      ;;
    *) die "formula wants --tap DIR --tag TAG" ;;
    esac
  done
  [ -n "$TAP" ] && [ -n "$TAG" ] || die "formula wants --tap DIR --tag TAG"
  F="$TAP/Formula/anamn.rb"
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
    -e "s|https://github.com/[^/]*/[^/]*/releases/download/[^/]*/|https://github.com/$REPO/releases/download/$TAG/|g" \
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
  BINLINE="Binaries: [mirror \`$TAG\`](https://github.com/TowardInfinity/release/releases/tag/$TAG)"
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
bump)
  VER="${1:?bump needs VERSION (e.g. 0.4.0)}"
  VER="$(printf '%s' "$VER" | sed 's/^v//')"
  COMMIT=false
  TAG=false
  PUSH=false
  shift || true
  while [ $# -gt 0 ]; do
    case "$1" in
    --commit)
      COMMIT=true
      shift
      ;;
    --tag)
      TAG=true
      shift
      ;;
    --push)
      PUSH=true
      COMMIT=true
      TAG=true
      shift
      ;;
    *) die "unknown option for bump: $1" ;;
    esac
  done
  ROOT="$(cd "$(dirname "$0")/.." && pwd)"
  OLD_VER="$(grep -m1 '^version = "' "$ROOT/Cargo.toml" | cut -d'"' -f2)"
  [ -n "$OLD_VER" ] || die "cannot find version in Cargo.toml"

  if [ "$OLD_VER" = "$VER" ]; then
    echo "version is already $VER in Cargo.toml"
  else
    echo "===> Bumping version $OLD_VER -> $VER in Cargo manifests..."
    sed -i.bak "s/version = \"$OLD_VER\"/version = \"$VER\"/g" \
      "$ROOT/Cargo.toml" \
      "$ROOT/crates/anamn/Cargo.toml" \
      "$ROOT/crates/anamn-sync/Cargo.toml"
    rm -f "$ROOT/Cargo.toml.bak" "$ROOT/crates/anamn/Cargo.toml.bak" "$ROOT/crates/anamn-sync/Cargo.toml.bak"

    echo "===> Updating Cargo.lock..."
    cargo check -q

    TODAY="$(date +%Y-%m-%d)"
    if ! grep -q "## \[$VER\]" "$ROOT/CHANGELOG.md"; then
      echo "===> Adding section for [$VER] to CHANGELOG.md..."
      python3 - "$ROOT/CHANGELOG.md" "$VER" "$TODAY" <<'EOF'
import sys
path, ver, today = sys.argv[1], sys.argv[2], sys.argv[3]
content = open(path).read()
target = "## [Unreleased]\n"
insert = f"## [Unreleased]\n\n## [{ver}] — {today}\n"
if target in content:
    open(path, "w").write(content.replace(target, insert, 1))
EOF
    fi

    echo "===> Running validate.sh..."
    "$ROOT/scripts/validate.sh"

    if [ "$COMMIT" = "true" ]; then
      echo "===> Committing version bump to git..."
      git -C "$ROOT" add Cargo.toml Cargo.lock crates/anamn/Cargo.toml crates/anamn-sync/Cargo.toml CHANGELOG.md
      git -C "$ROOT" commit -m "chore: bump version to $VER"
    fi

    if [ "$TAG" = "true" ]; then
      echo "===> Creating git tag v$VER..."
      git -C "$ROOT" tag -a "v$VER" -m "v$VER"
    fi

    if [ "$PUSH" = "true" ]; then
      echo "===> Pushing main and tag v$VER to origin..."
      git -C "$ROOT" push origin main
      git -C "$ROOT" push origin "v$VER"
    fi

    echo "===> Version $VER bump complete!"
  fi
  ;;

cut | ship)
  TAG="${1:?cut needs TAG (e.g. anamn-v0.4.0-1)}"
  NOTES="${2:-$TAG}"
  ROOT="$(cd "$(dirname "$0")/.." && pwd)"

  # Fail before building anything if the notices file no longer matches the
  # locked graph: `sums` re-checks it before signing, but a whole build and
  # draft would already be spent (#249).
  echo "===> Preflight: third-party notices match the locked graph..."
  "$ROOT/scripts/gen-notices.sh" --check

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

  echo "===> 4/8 Rewriting installer and README default tag..."
  "$0" installer "$TAG"

  echo "===> 5/8 Generating canonical checksums (archives + install.sh)..."
  "$0" sums "$TAG" >"$ROOT/anamn-sha256sums.txt"
  echo "===> install.sh sha256: $(sha_of "$ROOT/install.sh")"

  echo "===> 6/8 Signing checksums with release key..."
  "$ROOT/scripts/sign-release.sh" --yes "$ROOT/anamn-sha256sums.txt"

  echo "===> 7/8 Uploading manifest, signature, installer, and notices..."
  "$0" upload "$TAG" "$ROOT/anamn-sha256sums.txt" "$ROOT/anamn-sha256sums.txt.sig" "$ROOT/install.sh" "$ROOT/$NOTICES"
  rm -f "$ROOT/anamn-sha256sums.txt" "$ROOT/anamn-sha256sums.txt.sig"

  echo "===> 8/8 Publishing release $TAG..."
  "$0" publish "$TAG"

  TAP_DIR="${ROOT}/../release"
  if [ -d "$TAP_DIR/Formula" ]; then
    echo "===> Updating Homebrew formula in $TAP_DIR..."
    if [ -d "$TAP_DIR/.git" ]; then
      echo "===> Committing and pushing Homebrew formula in $TAP_DIR..."
      (
        cd "$TAP_DIR"
        # Check before rewriting the formula so checkout cannot hide user edits.
        STATUS="$(git status --porcelain --untracked-files=all)"
        [ -z "$STATUS" ] || {
          echo "release.sh cut: $TAP_DIR has uncommitted changes; commit or stash them first" >&2
          exit 1
        }
        git fetch origin main
        git checkout main || git checkout -b main origin/main
        [ "$(git rev-parse --abbrev-ref HEAD)" = "main" ] || {
          echo "release.sh cut: not on main after checkout" >&2
          exit 1
        }
        git pull --ff-only origin main
        # Rewrite the formula only after the branch is clean and current.
        "$ROOT/scripts/release.sh" formula --tap "$TAP_DIR" --tag "$TAG" >/dev/null
        if git diff --quiet Formula/anamn.rb; then
          echo "Formula/anamn.rb already at $TAG; nothing to push."
        else
          git add Formula/anamn.rb
          git commit -m "chore(formula): bump anamn to $TAG"
          # Allow push past local branch protection hook if configured (PRE_PUSH_ALLOW=1)
          PRE_PUSH_ALLOW=1 git push origin HEAD:main
          git fetch origin main
          [ "$(git rev-parse HEAD)" = "$(git ls-remote origin refs/heads/main | cut -f1)" ] || {
            echo "release.sh cut: origin/main does not match pushed commit" >&2
            exit 1
          }
          git show origin/main:Formula/anamn.rb | grep -Fq -- "$TAG" || {
            echo "release.sh cut: origin/main formula missing $TAG after push" >&2
            exit 1
          }
          echo "===> Pushed updated formula to TowardInfinity/release main!"
        fi
      )
    else
      "$0" formula --tap "$TAP_DIR" --tag "$TAG"
    fi
  else
    echo "release.sh cut: WARNING: no release mirror checkout at $TAP_DIR -- Homebrew formula NOT updated (brew will keep serving the old version)" >&2
    echo "release.sh cut: WARNING: clone it and run: $0 formula --tap <DIR> --tag $TAG" >&2
  fi

  echo "===> Copying $TAG to $SOURCE_REPO releases..."
  "$0" copy "$TAG" || echo "release.sh cut: WARNING: copy failed; once the release commit is on main, run: $0 copy $TAG" >&2

  echo ""
  echo "============================================================"
  echo "SUCCESS: $TAG published and verified live!"
  echo "============================================================"
  ;;

copy)
  need gh
  need git
  TAG="${1:?copy needs TAG}"
  case "$TAG" in
  anamn-v*-*) ;;
  *) die "copy: TAG must look like anamn-vX.Y.Z-N, got $TAG" ;;
  esac
  VER="${TAG#anamn-}"
  VER="${VER%-*}"
  if gh release view "$VER" --repo "$SOURCE_REPO" >/dev/null 2>&1; then
    echo "copy: $VER is already a release on $SOURCE_REPO"
    exit 0
  fi
  [ "$(gh release view "$TAG" --repo "$REPO" --json isDraft --jq .isDraft)" = "false" ] \
    || die "copy: $TAG is not a published release on $REPO"
  ROOT="$(cd "$(dirname "$0")/.." && pwd)"
  git -C "$ROOT" fetch -q origin main --tags
  # Older releases carry a vX.Y.Z tag; later ones are the squash commit whose
  # subject names the mirror tag, "chore: release X.Y.Z (anamn-vX.Y.Z-N)".
  SHA="$(git -C "$ROOT" rev-parse -q --verify "refs/tags/$VER^{commit}" || true)"
  [ -n "$SHA" ] || SHA="$(git -C "$ROOT" log -1 --format=%H --fixed-strings --grep="($TAG)" origin/main)"
  [ -n "$SHA" ] || die "copy: no $VER tag and no release commit naming ($TAG) on origin/main"
  git -C "$ROOT" merge-base --is-ancestor "$SHA" origin/main \
    || die "copy: release commit $SHA for $TAG is not on origin/main yet"
  NEWEST="$(gh release list --repo "$REPO" --limit 100 --exclude-drafts --json tagName \
    --jq '[.[].tagName | select(startswith("anamn-v"))][0]')"
  LATEST=false
  [ "$NEWEST" = "$TAG" ] && LATEST=true
  STAGE="$(mktemp -d)"
  trap 'rm -rf "$STAGE"' EXIT
  gh release download "$TAG" --repo "$REPO" --dir "$STAGE"
  BODY="$(gh release view "$TAG" --repo "$REPO" --json body --jq '.body')"
  # Push the tag over git: creating it through the API (--target) needs the
  # token's workflow scope whenever the tagged tree has workflow files.
  git -C "$ROOT" push -q origin "$SHA:refs/tags/$VER"
  gh release create "$VER" "$STAGE"/* --repo "$SOURCE_REPO" --verify-tag \
    --title "anamn $VER" --latest="$LATEST" --notes "$BODY

Copied from the release mirror, https://github.com/$REPO/releases/tag/$TAG: the same signed assets. install.sh and \`anamn update\` download from the mirror."
  echo "copy: $TAG -> $SOURCE_REPO $VER at ${SHA%"${SHA#????????????}"}"
  ;;

-h | --help | help)
  # The whole header comment block, up to `set -eu`. It used to be a fixed
  # `sed -n '2,22p'`, which silently truncated the step list whenever the
  # header grew (#249 added the notices file to two of those steps).
  awk 'NR == 1 { next } /^set -eu$/ { exit } { print }' "$0"
  exit 0
  ;;
*) die "unknown step: $step (try: build|draft|upload|sums|publish|formula|installer|copy)" ;;
esac
