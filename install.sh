#!/bin/sh
#
# anamn installer (mirrors dots install pattern).
#
# Usage:
#   ./install.sh             install best available binary to ~/.local/bin
#   ./install.sh --build     force compile from source with cargo
#   ./install.sh --dir DIR   install to DIR instead of ~/.local/bin
#
# Remote one-liner (tagged installer, public mirror, no auth needed):
#   curl -fsSL https://github.com/TowardInfinity/release/releases/download/anamn-v0.12.1-1/install.sh | sh
#
set -eu

# Public mirror (default source): TowardInfinity/release tags anamn-vX.Y.Z-N.
# Releases up to anamn-v0.6.0-1 stay in the retired dots-releases mirror, which
# remains online as the archive.
# Private direct installs: ANAMN_SOURCE_REPO=TowardInfinity/anamn
#   ANAMN_SUMS_FILE=sha256sums.txt ./install.sh --version v0.1.0
SRC_REPO="${ANAMN_SOURCE_REPO:-TowardInfinity/release}"
SUMS="${ANAMN_SUMS_FILE:-anamn-sha256sums.txt}"
DEFAULT_BIN_DIR="${HOME}/.local/bin"
BIN_DIR="${ANAMN_BIN_DIR:-$DEFAULT_BIN_DIR}"
BUILD=false
# Pinned so an install is reproducible. `release.sh installer` rewrites this
# (and the README's one-liners + Binaries line) at release time; the value here
# names the first release published to the current mirror.
VERSION="anamn-v0.12.1-1"

show_help() {
  cat <<EOF
anamn installer (public mirror by default; no GitHub access needed)

Usage:
  install.sh [OPTIONS]

Options:
  --build         Force build from source via cargo
  --dir DIR       Install directory (default: ~/.local/bin)
  --version TAG   Download specific release tag (default: anamn-v0.12.1-1)
  --help          Show this help
EOF
  exit 0
}

while [ $# -gt 0 ]; do
  case "$1" in
  --build)
    BUILD=true
    shift
    ;;
  --dir)
    case "${2:-}" in
    "" | --*)
      echo "--dir needs a directory argument" >&2
      exit 1
      ;;
    esac
    BIN_DIR="$2"
    shift 2
    ;;
  --version)
    case "${2:-}" in
    "" | --*)
      echo "--version needs a tag argument (e.g. anamn-v0.12.1-1)" >&2
      exit 1
      ;;
    esac
    VERSION="$2"
    shift 2
    ;;
  --help | -h) show_help ;;
  *)
    echo "Unknown option: $1" >&2
    exit 1
    ;;
  esac
done

if [ "$(id -u)" = "0" ] && [ "$BIN_DIR" = "${HOME}/.local/bin" ]; then
  echo "warning: running as root installs to /root/.local/bin; use --dir to pick a location" >&2
fi

detect_os() {
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  case "$os" in
  darwin) echo "darwin" ;;
  linux) echo "linux" ;;
  mingw* | msys* | cygwin*) echo "windows" ;;
  *)
    echo "unsupported OS: $os" >&2
    exit 1
    ;;
  esac
}

detect_arch() {
  arch="$(uname -m)"
  case "$arch" in
  arm64 | aarch64) echo "aarch64" ;;
  x86_64 | amd64) echo "x86_64" ;;
  *)
    echo "unsupported architecture: $arch" >&2
    exit 1
    ;;
  esac
}

OS="$(detect_os)"
ARCH="$(detect_arch)"

# Asset/member/binary per platform; every platform here has a canonical
# archive (#92/#188).
if [ "$OS" = "windows" ]; then
  if [ "$ARCH" != "x86_64" ]; then
    echo "unsupported: no Windows build for ${ARCH} (only x86_64)" >&2
    exit 1
  fi
  ASSET="anamn-windows-x86_64.zip"
  MEMBER="anamn.exe"
  BINNAME="anamn.exe"
else
  ASSET="anamn-${OS}-${ARCH}.tar.gz"
  MEMBER="anamn"
  BINNAME="anamn"
fi

# Another method may already own an `anamn` on PATH. Installing beside it
# does not break that install, but the first PATH entry wins: warn loudly
# so brew/cargo users are not surprised by shadowing (their updater —
# `brew upgrade` / `cargo install` — keeps managing the other copy).
if command -v anamn >/dev/null 2>&1; then
  EXISTING="$(command -v anamn)"
  case "$EXISTING" in
  *Cellar*)
    echo "warning: brew-managed anamn at ${EXISTING}; this installs to ${BIN_DIR}/${BINNAME} and PATH order decides which runs" >&2
    ;;
  */.cargo/bin/*)
    echo "warning: cargo-installed anamn at ${EXISTING}; this installs to ${BIN_DIR}/${BINNAME} and PATH order decides which runs" >&2
    ;;
  "${BIN_DIR}/${BINNAME}")
    echo "refreshing ${EXISTING} in place"
    ;;
  *)
    echo "warning: another anamn at ${EXISTING}; this installs to ${BIN_DIR}/${BINNAME}" >&2
    ;;
  esac
fi

mkdir -p "$BIN_DIR"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

# Strategy 1: Build from source if --build
if [ "$BUILD" = "true" ]; then
  if command -v cargo >/dev/null 2>&1; then
    echo "Building anamn from source with cargo..."
    cargo build --release -p anamn
    cp "target/release/$BINNAME" "$STAGE/$BINNAME"
  else
    echo "cargo not found; cannot build from source" >&2
    exit 1
  fi
# Strategy 2: Use locally built target if running from checkout and binary exists
elif [ -f "target/release/$BINNAME" ]; then
  echo "Using local release build (target/release/$BINNAME)..."
  cp "target/release/$BINNAME" "$STAGE/$BINNAME"
# Strategy 3: Download prebuilt release asset (verified signature + checksum)
else
  BASE="${ANAMN_RELEASE_BASE:-https://github.com/${SRC_REPO}/releases/download/${VERSION}}"
  echo "Downloading anamn (${OS}-${ARCH}) ${VERSION} from ${SRC_REPO}..."
  DOWNLOADED=false
  # Try gh CLI first (works for public mirror and private repos)
  if command -v gh >/dev/null 2>&1; then
    if gh release download "$VERSION" --repo "$SRC_REPO" --pattern "$ASSET" --dir "$STAGE" 2>/dev/null &&
      gh release download "$VERSION" --repo "$SRC_REPO" --pattern "$SUMS" --dir "$STAGE" 2>/dev/null &&
      gh release download "$VERSION" --repo "$SRC_REPO" --pattern "${SUMS}.sig" --dir "$STAGE" 2>/dev/null; then
      DOWNLOADED=true
    fi
  fi

  # Fallback to curl/wget (token via config file, never argv)
  if [ "$DOWNLOADED" = "false" ]; then
    TOKEN="${GH_TOKEN:-${GITHUB_TOKEN:-}}"
    CURL_CFG="$STAGE/curl.cfg"
    if [ -n "$TOKEN" ]; then
      printf 'header = "Authorization: Bearer %s"\n' "$TOKEN" >"$CURL_CFG"
      chmod 600 "$CURL_CFG"
    fi
    if command -v curl >/dev/null 2>&1; then
      if [ -n "$TOKEN" ]; then
        curl -fsSL --config "$CURL_CFG" "${BASE}/${ASSET}" -o "$STAGE/$ASSET"
        curl -fsSL --config "$CURL_CFG" "${BASE}/${SUMS}" -o "$STAGE/$SUMS"
        curl -fsSL --config "$CURL_CFG" "${BASE}/${SUMS}.sig" -o "$STAGE/${SUMS}.sig"
      else
        curl -fsSL "${BASE}/${ASSET}" -o "$STAGE/$ASSET"
        curl -fsSL "${BASE}/${SUMS}" -o "$STAGE/$SUMS"
        curl -fsSL "${BASE}/${SUMS}.sig" -o "$STAGE/${SUMS}.sig"
      fi
    elif command -v wget >/dev/null 2>&1; then
      if [ -n "$TOKEN" ]; then
        echo "warning: wget exposes the token in process args; install gh or curl instead" >&2
        wget --header="Authorization: Bearer $TOKEN" -qO "$STAGE/$ASSET" "${BASE}/${ASSET}"
        wget --header="Authorization: Bearer $TOKEN" -qO "$STAGE/$SUMS" "${BASE}/${SUMS}"
        wget --header="Authorization: Bearer $TOKEN" -qO "$STAGE/${SUMS}.sig" "${BASE}/${SUMS}.sig"
      else
        wget -qO "$STAGE/$ASSET" "${BASE}/${ASSET}"
        wget -qO "$STAGE/$SUMS" "${BASE}/${SUMS}"
        wget -qO "$STAGE/${SUMS}.sig" "${BASE}/${SUMS}.sig"
      fi
    else
      echo "Cannot download: install gh, curl, or wget" >&2
      exit 1
    fi
    rm -f "$CURL_CFG"
  fi

  # Verify release signature (Ed25519, fail closed). The public key below is
  # the trust root; it must match keys/release.pub in the tagged repo.
  if [ ! -f "$STAGE/${SUMS}.sig" ]; then
    echo "refusing to install: ${SUMS}.sig missing for ${VERSION}" >&2
    exit 1
  fi
  cat >"$STAGE/release.pub" <<'PUBKEY'
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAD5JPlscDfk5h74lK8Ocw/oMAWJqrEqwLEvJMsPaW9UI=
-----END PUBLIC KEY-----
PUBKEY
  if ! command -v openssl >/dev/null 2>&1; then
    echo "refusing to install: openssl is required to verify the release signature" >&2
    exit 1
  fi
  if ! openssl pkeyutl -verify -pubin -inkey "$STAGE/release.pub" \
    -sigfile "$STAGE/${SUMS}.sig" -in "$STAGE/$SUMS" -rawin >/dev/null 2>&1; then
    echo "refusing to install: bad release signature for ${VERSION}" >&2
    exit 1
  fi
  echo "Release signature verified."

  # Verify checksum before extracting (fail closed)
  if [ ! -f "$STAGE/$SUMS" ]; then
    echo "refusing to install: ${SUMS} missing for ${VERSION}" >&2
    exit 1
  fi
  (cd "$STAGE" && grep -F "  ${ASSET}" "$SUMS" >want.sha 2>/dev/null) ||
    {
      echo "refusing to install: no checksum entry for ${ASSET}" >&2
      exit 1
    }
  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$STAGE" && sha256sum -c want.sha) || exit 1
  elif command -v shasum >/dev/null 2>&1; then
    (cd "$STAGE" && shasum -a 256 -c want.sha) || exit 1
  else
    echo "refusing to install: no sha256sum or shasum to verify ${ASSET}" >&2
    exit 1
  fi

  # Extract only the expected member; refuse symlinks
  if [ "$OS" = "windows" ]; then
    command -v unzip >/dev/null 2>&1 || {
      echo "refusing to install: unzip is required for ${ASSET}" >&2
      exit 1
    }
    unzip -q -j "$STAGE/$ASSET" "$MEMBER" -d "$STAGE" || {
      echo "refusing to install: cannot extract ${MEMBER} from ${ASSET}" >&2
      exit 1
    }
  else
    tar -xzf "$STAGE/$ASSET" -C "$STAGE" "$MEMBER"
  fi
  if [ -L "$STAGE/$MEMBER" ] || [ ! -f "$STAGE/$MEMBER" ]; then
    echo "refusing to install: unexpected ${MEMBER} member in ${ASSET}" >&2
    exit 1
  fi
fi

if [ ! -f "$STAGE/$BINNAME" ]; then
  echo "Installation failed: anamn binary not found in stage" >&2
  exit 1
fi

chmod 755 "$STAGE/$BINNAME"
mv "$STAGE/$BINNAME" "$BIN_DIR/$BINNAME"

echo "Installed anamn to ${BIN_DIR}/${BINNAME}"

# Check PATH
case ":$PATH:" in
*":$BIN_DIR:"*) ;;
*)
  echo ""
  echo "Note: ${BIN_DIR} is not in your PATH."
  echo "Add it to your shell configuration (e.g. ~/.zshrc or ~/.bashrc):"
  echo "  export PATH=\"${BIN_DIR}:\$PATH\""
  echo ""
  ;;
esac

# Smoke test
if [ -x "$BIN_DIR/$BINNAME" ]; then
  INSTALLED_VER="$("$BIN_DIR/$BINNAME" --version)"
  echo "Verified: ${INSTALLED_VER}"
fi
