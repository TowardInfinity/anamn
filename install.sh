#!/bin/sh
#
# anamn installer (mirrors dots install pattern).
#
# Usage:
#   ./install.sh             install best available binary to ~/.local/bin
#   ./install.sh --build     force compile from source with cargo
#   ./install.sh --dir DIR   install to DIR instead of ~/.local/bin
#
# Remote usage (pin a tag, not main):
#   curl -fsSL https://raw.githubusercontent.com/TowardInfinity/anamn/v0.1.0/install.sh | sh
#
set -eu

REPO="TowardInfinity/anamn"
DEFAULT_BIN_DIR="${HOME}/.local/bin"
BIN_DIR="${ANAMN_BIN_DIR:-$DEFAULT_BIN_DIR}"
BUILD=false
VERSION="v0.1.0"

show_help() {
  cat <<EOF
anamn installer

Usage:
  install.sh [OPTIONS]

Options:
  --build         Force build from source via cargo
  --dir DIR       Install directory (default: ~/.local/bin)
  --version TAG   Download specific release tag (default: v0.1.0)
  --help          Show this help
EOF
  exit 0
}

while [ $# -gt 0 ]; do
  case "$1" in
    --build) BUILD=true; shift ;;
    --dir)
      case "${2:-}" in
        ""|--*) echo "--dir needs a directory argument" >&2; exit 1 ;;
      esac
      BIN_DIR="$2"; shift 2 ;;
    --version)
      case "${2:-}" in
        ""|--*) echo "--version needs a tag argument (e.g. v0.1.0)" >&2; exit 1 ;;
      esac
      VERSION="$2"; shift 2 ;;
    --help|-h) show_help ;;
    *) echo "Unknown option: $1" >&2; exit 1 ;;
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
    *) echo "unsupported OS: $os" >&2; exit 1 ;;
  esac
}

detect_arch() {
  arch="$(uname -m)"
  case "$arch" in
    arm64|aarch64) echo "aarch64" ;;
    x86_64|amd64) echo "x86_64" ;;
    *) echo "unsupported architecture: $arch" >&2; exit 1 ;;
  esac
}

OS="$(detect_os)"
ARCH="$(detect_arch)"

mkdir -p "$BIN_DIR"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

# Strategy 1: Build from source if --build
if [ "$BUILD" = "true" ]; then
  if command -v cargo >/dev/null 2>&1; then
    echo "Building anamn from source with cargo..."
    cargo build --release -p anamn-cli
    cp target/release/anamn "$STAGE/anamn"
  else
    echo "cargo not found; cannot build from source" >&2
    exit 1
  fi
# Strategy 2: Use locally built target if running from checkout and binary exists
elif [ -f "target/release/anamn" ]; then
  echo "Using local release build (target/release/anamn)..."
  cp "target/release/anamn" "$STAGE/anamn"
# Strategy 3: Download prebuilt release asset (verified against sha256sums.txt)
else
  TARBALL="anamn-${OS}-${ARCH}.tar.gz"
  BASE="https://github.com/${REPO}/releases/download/${VERSION}"
  echo "Downloading anamn (${OS}-${ARCH}) ${VERSION}..."

  DOWNLOADED=false
  # Try gh CLI first (supports private repos seamlessly)
  if command -v gh >/dev/null 2>&1; then
    if gh release download "$VERSION" --repo "$REPO" --pattern "$TARBALL" --dir "$STAGE" 2>/dev/null \
      && gh release download "$VERSION" --repo "$REPO" --pattern "sha256sums.txt" --dir "$STAGE" 2>/dev/null \
      && gh release download "$VERSION" --repo "$REPO" --pattern "sha256sums.txt.sig" --dir "$STAGE" 2>/dev/null; then
      DOWNLOADED=true
    fi
  fi

  # Fallback to curl/wget (token via config file, never argv)
  if [ "$DOWNLOADED" = "false" ]; then
    TOKEN="${GH_TOKEN:-${GITHUB_TOKEN:-}}"
    CURL_CFG="$STAGE/curl.cfg"
    if [ -n "$TOKEN" ]; then
      printf 'header = "Authorization: Bearer %s"\n' "$TOKEN" > "$CURL_CFG"
      chmod 600 "$CURL_CFG"
    fi
    if command -v curl >/dev/null 2>&1; then
      if [ -n "$TOKEN" ]; then
        curl -fsSL --config "$CURL_CFG" "${BASE}/${TARBALL}" -o "$STAGE/$TARBALL"
        curl -fsSL --config "$CURL_CFG" "${BASE}/sha256sums.txt" -o "$STAGE/sha256sums.txt"
        curl -fsSL --config "$CURL_CFG" "${BASE}/sha256sums.txt.sig" -o "$STAGE/sha256sums.txt.sig"
      else
        curl -fsSL "${BASE}/${TARBALL}" -o "$STAGE/$TARBALL"
        curl -fsSL "${BASE}/sha256sums.txt" -o "$STAGE/sha256sums.txt"
        curl -fsSL "${BASE}/sha256sums.txt.sig" -o "$STAGE/sha256sums.txt.sig"
      fi
    elif command -v wget >/dev/null 2>&1; then
      if [ -n "$TOKEN" ]; then
        echo "warning: wget exposes the token in process args; install gh or curl instead" >&2
        wget --header="Authorization: Bearer $TOKEN" -qO "$STAGE/$TARBALL" "${BASE}/${TARBALL}"
        wget --header="Authorization: Bearer $TOKEN" -qO "$STAGE/sha256sums.txt" "${BASE}/sha256sums.txt"
        wget --header="Authorization: Bearer $TOKEN" -qO "$STAGE/sha256sums.txt.sig" "${BASE}/sha256sums.txt.sig"
      else
        wget -qO "$STAGE/$TARBALL" "${BASE}/${TARBALL}"
        wget -qO "$STAGE/sha256sums.txt" "${BASE}/sha256sums.txt"
        wget -qO "$STAGE/sha256sums.txt.sig" "${BASE}/sha256sums.txt.sig"
      fi
    else
      echo "Cannot download: install gh, curl, or wget" >&2
      exit 1
    fi
    rm -f "$CURL_CFG"
  fi

  # Verify release signature (Ed25519, fail closed). The public key below is
  # the trust root; it must match keys/release.pub in the tagged repo.
  if [ ! -f "$STAGE/sha256sums.txt.sig" ]; then
    echo "refusing to install: sha256sums.txt.sig missing for ${VERSION}" >&2
    exit 1
  fi
  cat > "$STAGE/release.pub" <<'PUBKEY'
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAD5JPlscDfk5h74lK8Ocw/oMAWJqrEqwLEvJMsPaW9UI=
-----END PUBLIC KEY-----
PUBKEY
  if ! command -v openssl >/dev/null 2>&1; then
    echo "refusing to install: openssl is required to verify the release signature" >&2
    exit 1
  fi
  if ! openssl pkeyutl -verify -pubin -inkey "$STAGE/release.pub" \
    -sigfile "$STAGE/sha256sums.txt.sig" -in "$STAGE/sha256sums.txt" -rawin >/dev/null 2>&1; then
    echo "refusing to install: bad release signature for ${VERSION}" >&2
    exit 1
  fi
  echo "Release signature verified."

  # Verify checksum before extracting (fail closed)
  if [ ! -f "$STAGE/sha256sums.txt" ]; then
    echo "refusing to install: sha256sums.txt missing for ${VERSION}" >&2
    exit 1
  fi
  (cd "$STAGE" && grep -F "  ${TARBALL}" sha256sums.txt > want.sha 2>/dev/null) \
    || { echo "refusing to install: no checksum entry for ${TARBALL}" >&2; exit 1; }
  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$STAGE" && sha256sum -c want.sha) || exit 1
  elif command -v shasum >/dev/null 2>&1; then
    (cd "$STAGE" && shasum -a 256 -c want.sha) || exit 1
  else
    echo "refusing to install: no sha256sum or shasum to verify ${TARBALL}" >&2
    exit 1
  fi

  # Extract only the expected member; refuse symlinks
  tar -xzf "$STAGE/$TARBALL" -C "$STAGE" anamn
  if [ -L "$STAGE/anamn" ] || [ ! -f "$STAGE/anamn" ]; then
    echo "refusing to install: unexpected anamn member in ${TARBALL}" >&2
    exit 1
  fi
fi

if [ ! -f "$STAGE/anamn" ]; then
  echo "Installation failed: anamn binary not found in stage" >&2
  exit 1
fi

chmod 755 "$STAGE/anamn"
mv "$STAGE/anamn" "$BIN_DIR/anamn"

echo "Installed anamn to ${BIN_DIR}/anamn"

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
if [ -x "$BIN_DIR/anamn" ]; then
  INSTALLED_VER="$("$BIN_DIR/anamn" --version)"
  echo "Verified: ${INSTALLED_VER}"
fi
