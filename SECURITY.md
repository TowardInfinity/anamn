# Security Policy

## Supported versions

| Version | Supported |
| ------- | --------- |
| 0.1.x   | Yes (prerelease; API unstable) |

## Threat model (summary)

- The local device store is authoritative and encrypted. A copied database
  file alone must not be openable without the key material.
- The optional sync cloud stores ciphertext plus metadata only; it never
  sees plaintext memory.
- Same-user malware that can invoke `anamn` on an unlocked device is out
  of scope.

## Platform notes

- The Windows link is not run on this aarch64 Linux host (no Windows
  toolchain here); Windows stays a compile+local-run target for later.

## Reporting a vulnerability

Open a private security advisory on GitHub, or contact the maintainer
listed in `Cargo.toml`. Do not file public issues for suspected
vulnerabilities. Expect an initial response within 7 days.
