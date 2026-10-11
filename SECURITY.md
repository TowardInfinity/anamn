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

The mirror is `TowardInfinity/dots-releases`, tagged `anamn-vX.Y.Z-N`.
A release carries three archives (linux-aarch64, darwin-aarch64,
windows-x86_64), `anamn-sha256sums.txt`, its `.sig`, and `install.sh`.

- **Trust root.** An Ed25519 release key. The private half lives only on the
  key machine (`~/.config/anamn/release-key.pem`, never printed, never in the
  repo); the public half is `keys/release.pub`. `scripts/sign-release.sh`
  signs the sums file and **fails closed** unless the signature verifies.
- **What the installer actually checks.** `install.sh` downloads the archive
  and the sums file from the same release, then verifies the archive's
  SHA-256 against its sums entry. It does **not** verify the signature: that
  chain currently rests on TLS and on the mirror being honest. Verify the
  signature yourself when it matters (`openssl pkeyutl -verify` with
  `keys/release.pub`, or the fingerprint below) — the sums file's own hash
  is the value to compare out of band.
- **Out-of-band publishing.** The release runbook requires the sums file's
  SHA-256 (or the signature) to be published somewhere other than the
  release page, so a compromised mirror is detectable. Treat any release
  whose hash you cannot confirm out of band as unverified; this is tracked
  as #181 on the installer side.
- **Rotating the trust root.** Generate a new Ed25519 keypair on the key
  machine, open a reviewed PR replacing `keys/release.pub`, re-sign the
  current `anamn-sha256sums.txt`, publish the new fingerprint out of band,
  and announce the rotation. Old signatures stay verifiable with the old
  public key, so keep it until no supported release depends on it. Until
  `install.sh` verifies signatures, rotation changes what *you* can verify,
  not what the installer enforces — say so in the announcement.
- **What the release scripts do not do.** `scripts/release.sh` refuses to
  publish until the full asset set is attached (archives + sums + sig +
  installer), and `smoke` exercises a built archive (binary `--version`, then
  an offline-tolerant `update --check`). Neither signs for you: signing is a
  separate, key-machine-only step on purpose.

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
