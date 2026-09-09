# anamn

Local-first AI-memory CLI. One binary, fully useful **without LLM or
embedding keys**. Memory lives in an encrypted local store (SQLCipher);
optional sync goes through a user-self-hosted Cloudflare Free Worker + D1
opaque mailbox.

Binaries: [v0.1.0](https://github.com/TowardInfinity/anamn/releases/tag/v0.1.0)
(linux-aarch64, darwin-aarch64, windows-x86_64). Windows `sync on` is refused.

## Install

Three methods; each owns its files and its updater. They install to
different places, so they never disturb each other — but the first
`anamn` on PATH wins, and both the installer and `doctor` tell you
which one that is.

| Method | macOS / Linux location | Windows | Update with |
|---|---|---|---|
| Homebrew | Cellar (`brew --prefix`/Cellar) | n/a | `brew upgrade anamn` |
| Script | `~/.local/bin` | `anamn.exe` via Git Bash | `anamn update --yes` |
| Cargo | `~/.cargo/bin` | `%USERPROFILE%\.cargo\bin` | `cargo install anamn-cli` |

`anamn update` refuses on brew/cargo installs (it would fight their
updater) and `anamn doctor` reports `install_method` (`brew`, `cargo`,
`script`, `unknown`).

Homebrew (macOS/Linux):

```sh
brew tap towardinfinity/dots-releases https://github.com/TowardInfinity/dots-releases
brew install anamn
```

One-liner script (macOS/Linux, no GitHub access needed). Signed
(Ed25519) and checksum-verified, installs to `~/.local/bin`:

```sh
curl -fsSL https://github.com/TowardInfinity/dots-releases/releases/download/anamn-v0.1.0-3/install.sh | sh
anamn --version
```

Windows (Git Bash — ships curl, unzip, openssl): same one-liner installs
`anamn.exe`; `sync on` stays refused there:

```sh
curl -fsSL https://github.com/TowardInfinity/dots-releases/releases/download/anamn-v0.1.0-3/install.sh | sh
anamn.exe --version
```

Cargo (any OS with a Rust toolchain; builds SQLCipher from source, so
first install takes minutes and needs a C compiler). Available once
v0.2.0 is published to crates.io:

```sh
cargo install anamn-cli
anamn --version
```

From this repo instead:

```sh
make install   # or ./install.sh [--build] [--dir DIR] [--version TAG]
```

## Build / test

```sh
export ANAMN_TEST_KEY=test-key-wp1a
make ci          # cargo test + --version
make linux       # dist tarball
make windows     # mingw zip (optional)
```

GitHub Actions (private Free): one `ubuntu-latest` job, 12 min cap, no
Windows/macOS runners, no artifacts.

## Layout

```text
crates/anamn-core/     domain, storage, recommendation (WP1+)
crates/anamn-cli/      `anamn` binary (WP1+)
crates/anamn-sync/     outbox/inbox sync (WP6+)
docs/                  CLI and self-host sync references
deny.toml              forbids LLM provider crates (v1 is keyless/BM25)
```

## License

MIT — see [LICENSE](LICENSE).
