#!/bin/sh
#
# anamn installer (mirrors dots install pattern).
#
# Usage:
#   ./install.sh             install best available binary to ~/.local/bin
#   ./install.sh --build     force compile from source with cargo
#   ./install.sh --dir DIR   install to DIR instead of ~/.local/bin
#
# Remote usage:
#   curl -fsSL https://raw.githubusercontent.com/TowardInfinity/anamn/main/install.sh | sh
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
    --dir) BIN_DIR="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --help|-h) show_help ;;
    *) echo "Unknown option: $1" >&2; exit 1 ;;
  esac
done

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
# Strategy 3: Download prebuilt release asset
else
  TARBALL="anamn-${OS}-${ARCH}.tar.gz"
  URL="https://github.com/${REPO}/releases/download/${VERSION}/${TARBALL}"
  echo "Downloading anamn (${OS}-${ARCH}) ${VERSION}..."

  DOWNLOADED=false
  # Try gh CLI first (supports private repos seamlessly)
  if command -v gh >/dev/null 2>&1; then
    if gh release download "$VERSION" --repo "$REPO" --pattern "$TARBALL" --dir "$STAGE" 2>/dev/null; then
      DOWNLOADED=true
    fi
  fi

  # Fallback to curl/wget
  if [ "$DOWNLOADED" = "false" ]; then
    TOKEN="${GH_TOKEN:-${GITHUB_TOKEN:-}}"
    if command -v curl >/dev/null 2>&1; then
      if [ -n "$TOKEN" ]; then
        curl -fsSL -H "Authorization: Bearer $TOKEN" "$URL" -o "$STAGE/$TARBALL"
      else
        curl -fsSL "$URL" -o "$STAGE/$TARBALL"
      fi
    elif command -v wget >/dev/null 2>&1; then
      if [ -n "$TOKEN" ]; then
        wget --header="Authorization: Bearer $TOKEN" -qO "$STAGE/$TARBALL" "$URL"
      else
        wget -qO "$STAGE/$TARBALL" "$URL"
      fi
    else
      echo "Cannot download: install gh, curl, or wget" >&2
      exit 1
    fi
  fi

  tar -xzf "$STAGE/$TARBALL" -C "$STAGE"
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
