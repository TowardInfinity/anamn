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
