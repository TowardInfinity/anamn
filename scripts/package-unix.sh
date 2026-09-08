#!/bin/sh
# WP12: build the Linux release binary and pack it as a tarball.
# Usage: scripts/package-unix.sh
# Output: dist/anamn-<os>-<arch>.tar.gz containing ./anamn
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

cargo build --release -p anamn-cli

OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
ARCH="$(uname -m)"
# Normalize common aliases so the tarball name is stable.
case "$ARCH" in
  arm64) ARCH="aarch64" ;;
  amd64) ARCH="x86_64" ;;
esac

mkdir -p dist
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
cp target/release/anamn "$STAGE/anamn"

OUT="dist/anamn-${OS}-${ARCH}.tar.gz"
tar -czf "$OUT" -C "$STAGE" anamn
echo "$OUT"
