---
name: anamn-release
description: Use when cutting, fixing, or verifying an anamn release — the signed mirror flow in scripts/release.sh, the installer-hash trust chain, the publish guards, and the ordering mistakes that break a release.
metadata:
  repo: TowardInfinity/anamn
  mirror: TowardInfinity/dots-releases
  owner-file: SECURITY.md
---

# Cutting an anamn release

Releases do **not** live in this repository. They are published to the mirror
`TowardInfinity/dots-releases`, tagged `anamn-vX.Y.Z-N`, and `scripts/release.sh`
is the orchestrator. `SECURITY.md` ("Release integrity") owns the threat model;
this skill is the operational order and the traps.

## The trust chain, in one breath

An Ed25519 key signs `anamn-sha256sums.txt`. That manifest lists the five
archives **and `install.sh`** (which carries the pinned public key, so whoever
serves it controls the anchor). `publish` verifies the manifest's signature
against `keys/release.pub` and refuses unless the attached `install.sh` matches
the sum the manifest names. The public key exists in **three** places and a
rotation must update all of them at once: `keys/release.pub`,
`crates/anamn/keys/release.pub` (compiled into `anamn update`), and the PEM
block embedded in `install.sh`.

## Order (the part that breaks releases)

`scripts/release.sh cut TAG` does, in this order — and the manual flow must
match it:

1. build all platform archives (`dist/`)
2. create the draft release on the mirror
3. upload the archives
4. **`installer TAG`** — bump `install.sh` + README in the checkout
5. **`sums TAG`** — hashes the five *uploaded* archives and the *checkout's*
   `install.sh` (`cut` prints the value)
6. `sign-release.sh` — key machine only, fails closed
7. upload manifest + `.sig` + `install.sh`
8. **`publish TAG`** — verify, guard, un-draft, name the hash in the entry

Never run `sums` before `installer`: the manifest would attest an installer whose
version string has not been bumped yet, and `publish` would (correctly) refuse.

## Verifying a release

```sh
sh scripts/release.sh sums anamn-vX.Y.Z-N            # six lines: 5 archives + install.sh
sh scripts/release.sh publish anamn-vX.Y.Z-N         # refuses unless the pair verifies
ANAMN_RELEASE_PUBKEY=/path/other.pub sh scripts/release.sh publish TAG   # rotation on another box
```

A release published *before* the installer entered the manifest cannot be
re-published by the current script — it fails with "names no install.sh". That is
expected: the manifest is immutable once signed.

## Gotchas

- **Signing is key-machine-only.** If `~/.config/anamn/release-key.pem` is
  absent you can still run every read-only step; you cannot sign.
- **`gh release upload --clobber` can replace assets** between `publish`'s check
  and its un-draft. The window is GitHub's, not ours, and it stays bounded: a
  swapped *archive* still fails `install.sh`'s own checksum against the verified
  manifest.
- **The Homebrew formula lives in the mirror repo** and `cut` commits + pushes
  it with `PRE_PUSH_ALLOW=1`; a missing `../dots-releases` checkout warns instead
  of failing.
- **`crates.io` is a separate, owner-only call** (publishing credentials);
  `cargo install anamn` still resolves an old version there.
- The manifest has six lines now; both consumers look their asset up by name
  (`install.sh` uses `grep -F "  ${ASSET}"`, `anamn update` matches exactly), so
  extra entries are ignored — verified, not assumed.
- `release.sh` must stay POSIX `sh` (shellcheck runs in the gate).
