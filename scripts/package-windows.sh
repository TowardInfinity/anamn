#!/bin/sh
# Cross-build Windows x86_64 gnu zip. No Windows PC required.
# Usage: scripts/package-windows.sh
# Needs: x86_64-w64-mingw32-gcc, rustup target x86_64-pc-windows-gnu
# Output: dist/anamn-windows-x86_64.zip containing anamn.exe
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

for cmd in x86_64-w64-mingw32-gcc x86_64-w64-mingw32-g++ x86_64-w64-mingw32-ar zip; do
  command -v "$cmd" >/dev/null || {
    echo "scripts/package-windows.sh: need $cmd" >&2
    exit 1
  }
done

export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="${CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER:-x86_64-w64-mingw32-gcc}"
export CC_x86_64_pc_windows_gnu="${CC_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-gcc}"
export CXX_x86_64_pc_windows_gnu="${CXX_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-g++}"
export AR_x86_64_pc_windows_gnu="${AR_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-ar}"

cargo build --release -p anamn-cli --target x86_64-pc-windows-gnu

mkdir -p dist
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
cp target/x86_64-pc-windows-gnu/release/anamn.exe "$STAGE/anamn.exe"
OUT="$ROOT/dist/anamn-windows-x86_64.zip"
rm -f "$OUT"
(cd "$STAGE" && zip -q "$OUT" anamn.exe)
echo "$OUT"
