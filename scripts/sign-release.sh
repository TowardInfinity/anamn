#!/bin/sh
# Sign a release sums file with the Ed25519 release key, then verify it.
# The private key never leaves this machine and is never printed.
#
# Usage: scripts/sign-release.sh [--key PATH] [--pub PATH] [--yes] SUMS_FILE
#   --key PATH  private key (default: ~/.config/anamn/release-key.pem)
#   --pub PATH  trust root to verify against
#               (default: <repo>/keys/release.pub)
#   --yes       skip the eyeball confirmation prompt
#
# Exits nonzero unless the signature verifies afterward (fail closed).
set -eu

KEY="${HOME}/.config/anamn/release-key.pem"
PUB=""
YES=false
SUMS=""

while [ $# -gt 0 ]; do
  case "$1" in
    --key) KEY="${2:?--key needs a path}"; shift 2 ;;
    --pub) PUB="${2:?--pub needs a path}"; shift 2 ;;
    --yes) YES=true; shift ;;
    -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
    -*) echo "Unknown option: $1" >&2; exit 1 ;;
    *) SUMS="$1"; shift ;;
  esac
done

[ -n "$SUMS" ] || { echo "Usage: $0 [--key PATH] [--pub PATH] [--yes] SUMS_FILE" >&2; exit 1; }
[ -f "$SUMS" ] || { echo "refusing to sign: no such file: $SUMS" >&2; exit 1; }
[ -f "$KEY" ] || { echo "refusing to sign: no key at $KEY" >&2; exit 1; }
if [ -z "$PUB" ]; then
  PUB="$(cd "$(dirname "$0")/.." && pwd)/keys/release.pub"
fi
[ -f "$PUB" ] || { echo "refusing to sign: no trust root at $PUB" >&2; exit 1; }
command -v openssl >/dev/null 2>&1 || { echo "refusing to sign: openssl not found" >&2; exit 1; }

# The key must not be group/world-readable (portable stat dance).
MODE="$(stat -c %a "$KEY" 2>/dev/null || stat -f %Lp "$KEY" 2>/dev/null || echo unknown)"
case "$MODE" in
  600|400) ;;
  *) echo "refusing to sign: key mode is $MODE, want 600 (chmod 600 $KEY)" >&2; exit 1 ;;
esac

echo "--- about to sign ---"
cat "$SUMS"
echo "--- key: $KEY (mode $MODE) ---"
if [ "$YES" != "true" ]; then
  printf 'sign this file? [y/N] '
  read -r ans < /dev/tty 2>/dev/null || { echo "no TTY: re-run with --yes" >&2; exit 1; }
  case "$ans" in
    y|Y|yes|YES) ;;
    *) echo "aborted" >&2; exit 1 ;;
  esac
fi

openssl pkeyutl -sign -inkey "$KEY" -in "$SUMS" -out "${SUMS}.sig" -rawin
openssl pkeyutl -verify -pubin -inkey "$PUB" \
  -sigfile "${SUMS}.sig" -in "$SUMS" -rawin >/dev/null 2>&1 \
  || { echo "refusing: signature did not verify for $SUMS" >&2; exit 1; }
echo "Signature verified: ${SUMS}.sig"
