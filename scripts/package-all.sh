#!/bin/sh
# Build release packages for all supported target platforms available on this host.
# On macOS: builds native Apple Silicon, macOS Intel, Linux ARM64 (via zigbuild),
#           Linux x86_64 (via zigbuild), and Windows (via MinGW).
# On Linux: builds native Linux and Windows (via MinGW).
#
# Usage:
#   scripts/package-all.sh          Build all targets supported on this machine
#   scripts/package-all.sh --check  Check which targets can be built here
#   scripts/package-all.sh --native Build host-native package only
#   scripts/package-all.sh --linux  Build Linux packages only
#   scripts/package-all.sh --win    Build Windows package only
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

MODE="all"
while [ $# -gt 0 ]; do
  case "$1" in
  --check)
    MODE="check"
    shift
    ;;
  --native)
    MODE="native"
    shift
    ;;
  --linux)
    MODE="linux"
    shift
    ;;
  --win | --windows)
    MODE="windows"
    shift
    ;;
  --all)
    MODE="all"
    shift
    ;;
  -h | --help)
    echo "Usage: $0 [--check | --native | --linux | --windows | --all]"
    exit 0
    ;;
  *)
    echo "$0: unknown option: $1" >&2
    exit 1
    ;;
  esac
done

command -v cargo >/dev/null 2>&1 || {
  echo "package-all: cargo is required" >&2
  exit 1
}

HOST_OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
HOST_ARCH="$(uname -m)"
case "$HOST_ARCH" in
arm64) HOST_ARCH="aarch64" ;;
amd64) HOST_ARCH="x86_64" ;;
esac

sha_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

human_size() {
  if [ -f "$1" ]; then
    bytes="$(wc -c <"$1" | tr -d ' ')"
    if [ "$bytes" -ge 1048576 ]; then
      awk -v b="$bytes" 'BEGIN { printf "%.1fM\n", b/1048576 }'
    elif [ "$bytes" -ge 1024 ]; then
      awk -v b="$bytes" 'BEGIN { printf "%.1fK\n", b/1024 }'
    else
      printf '%sB\n' "$bytes"
    fi
  else
    echo "-"
  fi
}

has_target() {
  rustup target list 2>/dev/null | grep -F "$1 (installed)" >/dev/null 2>&1
}

CAN_BUILD_DARWIN_X86=false
CAN_BUILD_WINDOWS=false
CAN_BUILD_LINUX_ARM=false
CAN_BUILD_LINUX_X86=false

if [ "$HOST_OS" = "darwin" ] && has_target "x86_64-apple-darwin"; then
  CAN_BUILD_DARWIN_X86=true
fi

if command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1 && has_target "x86_64-pc-windows-gnu"; then
  CAN_BUILD_WINDOWS=true
fi

if command -v cargo-zigbuild >/dev/null 2>&1; then
  if has_target "aarch64-unknown-linux-gnu"; then
    CAN_BUILD_LINUX_ARM=true
  fi
  if has_target "x86_64-unknown-linux-gnu"; then
    CAN_BUILD_LINUX_X86=true
  fi
fi

if [ "$MODE" = "check" ]; then
  echo "=== Host Environment ==="
  echo "  OS:           $HOST_OS"
  echo "  Architecture: $HOST_ARCH"
  echo ""
  echo "=== Build Capabilities on this Host ==="
  echo "  [x] Native ($HOST_OS-$HOST_ARCH)"
  if [ "$CAN_BUILD_DARWIN_X86" = "true" ]; then
    echo "  [x] macOS Intel (x86_64-apple-darwin)"
  elif [ "$HOST_OS" = "darwin" ]; then
    echo "  [ ] macOS Intel (install: rustup target add x86_64-apple-darwin)"
  fi
  if [ "$HOST_OS" != "linux" ]; then
    if [ "$CAN_BUILD_LINUX_ARM" = "true" ]; then
      echo "  [x] Linux ARM64 (aarch64-unknown-linux-gnu via zigbuild)"
    else
      echo "  [ ] Linux ARM64 (install: brew install zig cargo-zigbuild && rustup target add aarch64-unknown-linux-gnu)"
    fi
    if [ "$CAN_BUILD_LINUX_X86" = "true" ]; then
      echo "  [x] Linux x86_64 (x86_64-unknown-linux-gnu via zigbuild)"
    else
      echo "  [ ] Linux x86_64 (install: rustup target add x86_64-unknown-linux-gnu)"
    fi
  fi
  if [ "$CAN_BUILD_WINDOWS" = "true" ]; then
    echo "  [x] Windows (x86_64-pc-windows-gnu via MinGW)"
  else
    echo "  [ ] Windows (needs: mingw-w64 and 'rustup target add x86_64-pc-windows-gnu')"
  fi
  exit 0
fi

mkdir -p dist
BUILT_FILES=""

# 1. Native Build (Linux on Linux, or macOS on Mac)
if [ "$MODE" = "all" ] || [ "$MODE" = "native" ] || { [ "$MODE" = "linux" ] && [ "$HOST_OS" = "linux" ]; }; then
  echo "==> Building native ($HOST_OS-$HOST_ARCH)..."
  "$ROOT/scripts/package-unix.sh" >/dev/null
  NATIVE_ASSET="dist/anamn-${HOST_OS}-${HOST_ARCH}.tar.gz"
  if [ -f "$NATIVE_ASSET" ]; then
    BUILT_FILES="$BUILT_FILES $NATIVE_ASSET"
  fi
fi

# 2. Darwin x86_64 cross-compile (when running on macOS Apple Silicon)
if { [ "$MODE" = "all" ] || [ "$MODE" = "native" ]; } && [ "$CAN_BUILD_DARWIN_X86" = "true" ] && [ "$HOST_ARCH" = "aarch64" ]; then
  echo "==> Cross-compiling macOS Intel (x86_64-apple-darwin)..."
  cargo build --release -p anamn --target x86_64-apple-darwin
  STAGE="$(mktemp -d)"
  if cp target/x86_64-apple-darwin/release/anamn "$STAGE/anamn"; then
    DARWIN_X86_ASSET="dist/anamn-darwin-x86_64.tar.gz"
    tar -czf "$DARWIN_X86_ASSET" -C "$STAGE" anamn
    BUILT_FILES="$BUILT_FILES $DARWIN_X86_ASSET"
  fi
  rm -rf "$STAGE"
fi

# 3. Linux ARM64 cross-compile (when running on non-Linux host via zigbuild)
if { [ "$MODE" = "all" ] || [ "$MODE" = "linux" ]; } && [ "$HOST_OS" != "linux" ] && [ "$CAN_BUILD_LINUX_ARM" = "true" ]; then
  echo "==> Cross-compiling Linux ARM64 (aarch64-unknown-linux-gnu via zigbuild)..."
  cargo zigbuild --release -p anamn --target aarch64-unknown-linux-gnu.2.28
  STAGE="$(mktemp -d)"
  if cp target/aarch64-unknown-linux-gnu/release/anamn "$STAGE/anamn"; then
    LINUX_ARM_ASSET="dist/anamn-linux-aarch64.tar.gz"
    tar -czf "$LINUX_ARM_ASSET" -C "$STAGE" anamn
    BUILT_FILES="$BUILT_FILES $LINUX_ARM_ASSET"
  fi
  rm -rf "$STAGE"
fi

# 4. Linux x86_64 cross-compile (when running on non-Linux host via zigbuild)
if { [ "$MODE" = "all" ] || [ "$MODE" = "linux" ]; } && [ "$HOST_OS" != "linux" ] && [ "$CAN_BUILD_LINUX_X86" = "true" ]; then
  echo "==> Cross-compiling Linux x86_64 (x86_64-unknown-linux-gnu via zigbuild)..."
  cargo zigbuild --release -p anamn --target x86_64-unknown-linux-gnu.2.28
  STAGE="$(mktemp -d)"
  if cp target/x86_64-unknown-linux-gnu/release/anamn "$STAGE/anamn"; then
    LINUX_X86_ASSET="dist/anamn-linux-x86_64.tar.gz"
    tar -czf "$LINUX_X86_ASSET" -C "$STAGE" anamn
    BUILT_FILES="$BUILT_FILES $LINUX_X86_ASSET"
  fi
  rm -rf "$STAGE"
fi

# 5. Windows cross-compile
if [ "$MODE" = "all" ] || [ "$MODE" = "windows" ]; then
  if [ "$CAN_BUILD_WINDOWS" = "true" ]; then
    echo "==> Cross-compiling Windows (x86_64-pc-windows-gnu)..."
    "$ROOT/scripts/package-windows.sh" >/dev/null
    WIN_ASSET="dist/anamn-windows-x86_64.zip"
    if [ -f "$WIN_ASSET" ]; then
      BUILT_FILES="$BUILT_FILES $WIN_ASSET"
    fi
  else
    if [ "$MODE" = "windows" ]; then
      echo "package-all: Windows build requested but toolchain is missing (need mingw-w64 + target x86_64-pc-windows-gnu)" >&2
      exit 1
    else
      echo "==> Skipping Windows build (MinGW or rustup target x86_64-pc-windows-gnu not installed)"
    fi
  fi
fi

echo ""
echo "=== Build Summary ==="
printf '%-32s  %-8s  %s\n' "Asset" "Size" "SHA-256 Checksum"
printf '%-32s  %-8s  %s\n' "--------------------------------" "--------" "----------------------------------------------------------------"

for f in $BUILT_FILES; do
  if [ -f "$f" ]; then
    fname="$(basename "$f")"
    fsize="$(human_size "$f")"
    fsha="$(sha_of "$f")"
    printf '%-32s  %-8s  %s\n' "$fname" "$fsize" "$fsha"
  fi
done
echo "======================"
echo "Artifacts ready in dist/"
