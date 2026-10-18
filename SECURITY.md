# Security Policy

## Supported versions

| Version | Supported |
| ------- | --------- |
| 0.6.x   | Yes |
| < 0.6   | No (upgrade; the store format and sync protocol are not frozen pre-0.6) |

## Threat model (summary)

- The local device store is authoritative and encrypted. A copied database
  file alone must not be openable without the key material.
- The optional sync cloud stores ciphertext plus metadata only; it never
  sees plaintext memory.
- Same-user malware that can invoke `anamn` on an unlocked device is out
  of scope.
- `anamn dash` binds loopback only, but loopback is not an access control
  on a shared host: **without `--token` every local user can read the
  served store while it runs.** Pass `--token` (or set
  `ANAMN_DASH_TOKEN`) to require a bearer token on every route; the CLI
  itself always needs the store key.

## Cryptographic parameters (what is actually in force)

Nothing here is secret; the point is that a reader can tell what cost was
assumed and when a dependency bump changed it.

- **Store (SQLCipher).** `anamn` pins no cipher pragmas: the parameters are
the bundled provider's defaults, currently **SQLCipher 4.x, `kdf_iter`
256 000, `cipher_page_size` 4096** (PBKDF2-HMAC-SHA512 for the key).
`crates/anamn-core/tests/cipher_params.rs` asserts the version, iteration
count and page size, so a dependency bump that weakens at-rest
encryption fails the gate loudly instead of shipping silently.
- **Backups and `sync snapshot` (age).** `export`, `export --out` and
  `sync snapshot` encrypt with age's scrypt recipient. age **calibrates the
  work factor at runtime**: it times `log_n` upward from 10 until the KDF
  takes about a second on the machine doing the export (fallback 18 when
  it cannot measure), with r=8, p=1 and a 32-byte key. The cost target is
  therefore "roughly one second on the exporting device", not a fixed N.
- **One secret, two domains — separable on request.** By default the key
  that opens the store is also the passphrase for age exports, so the
  recovery value is a single point of failure. Setting
  `ANAMN_EXPORT_PASSPHRASE` gives backups an independent secret, and the
  importer accepts either that or the store key, so files written before the
  split keep opening. The default stays shared deliberately: it keeps the
  recovery story one value, and it keeps exports openable by stock age (they
  are ordinary age files). A derived-subkey default would break that
  third-party readability, so it needs a deliberate decision.
- **Recovery.** Treat the printed recovery/key value as the only copy of
  the store *and* of every backup made with it. Keep two copies, at least
  one offline, and never in the repository or a shared shell history.
  Note that CI and the test suite use a constant value for the legacy
  `ANAMN_TEST_KEY`: anything exported under a value like that is readable by
  anyone with the repository, so never make a real backup with a test key.

## Release integrity (and its limits)

The mirror is `TowardInfinity/release`, tagged `anamn-vX.Y.Z-N`. Releases up to
`anamn-v0.6.0-1` stay in the retired `dots-releases` mirror, which remains
online as the archive; every URL below uses the current mirror.
A release carries five archives (linux-aarch64, linux-x86_64, darwin-aarch64,
darwin-x86_64, windows-x86_64), `anamn-sha256sums.txt`, its `.sig`,
`install.sh`, and `THIRD-PARTY-NOTICES.md`.

- **Trust root.** An Ed25519 release key. The private half lives only on the
  key machine (`~/.config/anamn/release-key.pem`, never printed, never in the
  repo); the public half is `keys/release.pub`. `scripts/sign-release.sh`
  signs the sums file and **fails closed** unless the signature verifies.
- **What the installer actually checks.** `install.sh` downloads the sums
  file and its `.sig`, then verifies the **Ed25519 signature** over the sums
  with the public key embedded in the script — refusing to proceed if
  `openssl` is missing or the signature does not verify — and only then
  checks the archive's SHA-256 against that sums file. So the chain *is*
  verified end to end; the residual trust is the embedded key itself (and
  TLS when fetching). `anamn update` verifies against the copy compiled into
  the binary (`crates/anamn/keys/release.pub`).
- **Out-of-band publishing.** The release runbook requires the sums file's
  SHA-256 to be published somewhere other than the release page. That is the
  value to compare if you want to check that the embedded key has not been
  swapped by a repository compromise; the key itself is public and lives in
  `keys/release.pub`. Treat any release whose hash you cannot confirm out of
  band as unverified.
- **Checking the installer itself.** `install.sh` carries the pinned release
  key, so whoever serves that file controls the trust anchor, and HTTPS is
  otherwise the only protection. It is listed in the same signed manifest —
  the `install.sh` line of `anamn-sha256sums.txt` — and the release entry
  repeats the value as `install.sh sha256: <hash>`. Compare before running it:

  ```sh
  curl -fsSLO https://github.com/TowardInfinity/release/releases/download/anamn-vX.Y.Z-N/install.sh
  sha256sum install.sh      # Linux; macOS: shasum -a 256 install.sh
  ```

  `scripts/release.sh publish` refuses to un-draft a release whose attached
  installer does not match that signed line, so a checkout that moved on
  after `sums` cannot sign one installer and ship another (#181).

  The signature is the anchor, not the release page: whoever can replace
  release assets can replace `install.sh` and the manifest together, so
  compare the hash *and*, if you want to rule that out, verify the manifest
  itself against the public key in this repository:

  ```sh
  curl -fsSLO https://github.com/TowardInfinity/release/releases/download/anamn-vX.Y.Z-N/anamn-sha256sums.txt
  curl -fsSLO https://github.com/TowardInfinity/release/releases/download/anamn-vX.Y.Z-N/anamn-sha256sums.txt.sig
  openssl pkeyutl -verify -pubin -inkey keys/release.pub \
    -sigfile anamn-sha256sums.txt.sig -in anamn-sha256sums.txt -rawin
  ```

  `keys/release.pub` there is *this repository's* copy of anamn's key. The
  mirror publishes the same key as `keys/anamn.pub`; its own
  `keys/release.pub` belongs to another product, so fetch the anamn name when
  verifying from the mirror.
- **Rotating the trust root.** The public key exists in **three** places and
  a rotation must update all of them in one reviewed change:
  `keys/release.pub` (the repo's copy), `crates/anamn/keys/release.pub`
  (compiled into the binary, used by `anamn update`), and the PEM block
  embedded in `install.sh`. Then re-sign the current
  `anamn-sha256sums.txt`, announce the rotation with the new key's hash out
  of band, and keep the old public key available until no supported release
  depends on it — old signatures stay verifiable with it.
- **What the release scripts do not do.** `scripts/release.sh` refuses to
  publish until the full asset set is attached (archives + sums + sig +
  installer + notices), the attached manifest verifies against
  `keys/release.pub` (or an `ANAMN_RELEASE_PUBKEY` override) with `openssl`,
  and the attached installer and notices file match the sums that manifest
  names; only then does it un-draft and write the installer's hash into the
  release entry. `smoke` exercises a built archive (binary
  `--version`, then an offline-tolerant `update --check`). Signing itself still
  happens only on the key machine, in a separate step.

## Dependency licences (what is actually in force)

`cargo deny check licenses` is a blocking gate over every crate in `Cargo.lock`,
for every platform in the lock rather than only the ones we ship. The allow list
in `deny.toml` was reviewed against the tree on 2026-10-12 (#250): every licence
any crate declares is listed, and every entry is declared by at least one crate
(being an OR-alternative counts, which is why `BSD-2-Clause` is there).

| Licence | What it covers | Where it ends up |
| --- | --- | --- |
| MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC | the bulk of the tree | mixed |
| Zlib | `foldhash` (inside `rusqlite`'s hashlink) and `dispatch2` (via `ctrlc`) | in the binary |
| Unicode-3.0 | `tinystr`, via `age` → `i18n-embed` → `unic-langid`, and `unicode-ident`, a proc-macro dependency of `clap_derive`. 19 crates in the lock declare this licence; the rest are ICU4X crates outside the host runtime graph | `tinystr` is in the binary; `unicode-ident` is build time only |
| CDLA-Permissive-2.0 | `webpki-roots`: the Mozilla/CCADB certificate store `ureq` verifies TLS against. A *data* licence from the Linux Foundation, so not an OSI software licence | in the binary, as data |

The list above is what anamn relies on. A few crates offer a choice that
includes a copyleft arm, and the notices file records each crate's declaration
in full, so those arms appear there even though anamn does not take them:
`self_cell` (`Apache-2.0 OR GPL-2.0-only`), `r-efi` (`MIT OR Apache-2.0 OR
LGPL-2.1-or-later`), `fiat-crypto` (also `BSD-1-Clause`), and `rustix` /
`linux-raw-sys` (`Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT`).

Every licence anamn takes is permissive and none is copyleft, so none places a
condition on anamn's own MIT licence. The obligations are notice-shaped: every
one of them except Zlib asks that its copyright notice travel with both source
and binary distributions, while Zlib asks it only for source distributions and
merely "appreciates" a mention in documentation.

`THIRD-PARTY-NOTICES.md` discharges them the conventional way (#249). It is
generated by `scripts/gen-notices.sh` from the locked graph — `cargo metadata
--locked`, no dependency beyond the toolchain the gate already uses — and it
names every third-party crate in `Cargo.lock` with the licence it declares, then
**reproduces the licence and notice files that crate ships** rather than linking
to them. A file shared by many crates is reproduced once (deduplicated by
content and addressed by the first ten hex digits of its SHA-256, so an id is a
check on the bytes), the components that ship it are listed with it, each
component row names the files it ships, and `NOTICE`/`NOTICES` files are
reproduced like any other. That is what the licences in force ask of a binary
distribution: MIT's copyright and permission notice, BSD-3-Clause's notice,
conditions and disclaimer, ISC's and Unicode-3.0's notices, and Apache-2.0
§4(a)'s copy of the licence. The file states its own boundary rather than
overclaiming it: a crate that declares a licence but ships no licence file
inside the published crate has no text to reproduce, so it is listed with its
declared licence and that licence's canonical text, and the file says so; and
licence files belonging to code *vendored inside* a crate — the OpenSSL sources
`openssl-src` carries — are out of its scope. The generator refuses to emit
(same discipline as an undeclared licence) when a crate's own licence file
cannot be read or is empty.

It is **committed**, so the notice travels with the source tree, and it is
attached to each release *and listed in the signed manifest*, so a reader who
verifies a release against `keys/release.pub` has verified the notice too;
`scripts/release.sh sums` refuses to sign a manifest over a stale notices file
and `publish` refuses to un-draft a release whose attached copy does not match
the sum that manifest names. `scripts/validate.sh` runs the same regeneration
check as a gate, so a dependency change that lands without regenerating the
file fails CI instead of drifting silently.

## Local agent interfaces (MCP)

`anamn mcp` is a Model Context Protocol server on stdin/stdout. It adds no
listener and no network path: the transport is the process's own pipes, so
reachability is exactly the reachability of the CLI. It inherits the CLI's
trust posture in full, because it calls the same binary:

- The store key comes from the same sources (`ANAMN_KEY`, the OS keystore,
  the `0600` key file),
  and a call that needs a key the process cannot resolve fails the same way
  the CLI does.
- Every tool is a thin call into the existing `--json` envelope, so MCP can
  do nothing the CLI could not do in the same shell with the same
  environment.
- `--read-only` drops `remember` from `tools/list` and refuses it, which is
  the right mode for a host that should only recall.
- Whoever can start the process can read the store. An MCP host is not a
  sandbox and does not lower the bar; do not hand the stdio pipes to a remote
  party.

## Platform notes

- **Windows (x86_64):** installs and runs from Git Bash (the installer needs
  `curl`, `unzip`, `openssl`). Local memory operations work. `sync on` and
  `sync accept` are refused there (`unsupported` error) — sync is Linux + macOS
  only, so Windows devices use `export` / `import` to move memories.
  The Windows link is not exercised in CI (ubuntu-only runners), so treat it
  as supported-but-less-tested than the macOS/Linux paths.
- **macOS / Linux:** fully tested and the reference platforms.

## Reporting a vulnerability

Open a private security advisory on GitHub, or contact the maintainer
listed in `Cargo.toml`. Do not file public issues for suspected
vulnerabilities. Expect an initial response within 7 days.
