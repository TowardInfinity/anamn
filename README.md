# anamn

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![rustc 1.89+](https://img.shields.io/badge/rustc-1.89%2B-blue.svg)](Cargo.toml)
[![Edition 2024](https://img.shields.io/badge/edition-2024-blue.svg)](Cargo.toml)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows%20(Git%20Bash)-blue.svg)](#install)

<sub>No CI badge on purpose: this repository is private, and both shields.io and
GitHub's own badge endpoints read a repository's workflow status over an API a
private repo does not expose, so the badge would render broken rather than
useful. The gate it would report is `sh scripts/validate.sh`.</sub>

Local-first AI-memory CLI. One binary, fully useful **without LLM or
embedding keys**. Memory lives in an encrypted local store (SQLCipher);
optional sync goes through a user-self-hosted Cloudflare Free Worker + D1
opaque mailbox.

Binaries: [mirror `anamn-v0.11.0-1`](https://github.com/TowardInfinity/release/releases/tag/anamn-v0.11.0-1)
(linux-aarch64, linux-x86_64, darwin-aarch64, darwin-x86_64, windows-x86_64),
signed + checksummed. Windows `sync on` is refused.

## Working on anamn with an agent

`AGENTS.md` is the instruction file agents look for — Codex, Copilot, Cursor,
opencode and Zed read it as-is (Aider and Gemini CLI need one line of config) —
so there are no per-client copies to keep in sync. Project skills live in
`.agents/skills/` and load on demand:

| Skill | Use it for |
| --- | --- |
| `anamn-packet` | What agents get wrong in practice: the gate and its environmental failures, the independent-review recipe, the facts squash merges hide |
| `anamn-cli` | Verifying behaviour by hand against a throwaway store: JSON envelope, exit codes, the end-to-end smoke |
| `anamn-release` | Cutting a release on the signed mirror, and the installer-hash trust chain |

`CONTRIBUTING.md` is the human version of the same loop, and owns the process.

## Where this fits

For a developer who wants an agent's memory to live on their own disk:
no account, no server in the loop, and useful with no keys at all. It suits
a laptop, a shared dev box, or a team that wants one encrypted store per
person (or per repo) instead of a hosted tenant.

| | anamn | hosted memory services | local embedding/graph stacks |
| --- | --- | --- | --- |
| Where memories live | one SQLCipher file you own | their cloud tenant | your infra, usually a vector DB |
| Retrieval | BM25 + recency, entity, feedback and validity signals; no model needed | embeddings + rerank | embeddings and/or a graph |
| Works offline | yes, by design | no | depends on the components |
| Accounts and keys | none required; optional LLM arm is opt-in per call | account-bound | your own keys |
| Network surface | loopback only; optional sync to a Worker you self-host | always on | varies |
| Dependencies | no provider client crates (`deny.toml` bans them) | n/a | often a provider SDK |

What it deliberately is not: a hosted service, a vector database, a hosted
MCP server (a local stdio `anamn mcp` shim exists; see
[SECURITY.md](SECURITY.md)), or a cloud that reads your memories. Sync exists, is optional, and moves ciphertext plus metadata
only.

## Install

Three methods; each owns its files and its updater. They install to
different places, so they never disturb each other — but the first
`anamn` on PATH wins, and both the installer and `doctor` tell you
which one that is.

| Method | macOS / Linux location | Windows | Update with |
| --- | --- | --- | --- |
| Homebrew | Cellar (`brew --prefix`/Cellar) | n/a | `brew upgrade anamn` |
| Script | `~/.local/bin` | `anamn.exe` via Git Bash | `anamn update --yes` |
| Cargo | `~/.cargo/bin` | `%USERPROFILE%\.cargo\bin` | `cargo install anamn` |

Prebuilt archives (mirror release): `anamn-linux-aarch64` and
`anamn-linux-x86_64` tarballs, `anamn-darwin-aarch64` and
`anamn-darwin-x86_64` tarballs, and `anamn-windows-x86_64.zip`. The
script installer and `anamn update` pick the one for your OS **and**
architecture, so Intel macOS and x86_64 Linux update themselves the same
way arm64 does.

`anamn update` refuses on brew/cargo installs (it would fight their
updater) and `anamn doctor` reports `install_method` (`brew`, `cargo`,
`script`, `unknown`).

Homebrew (macOS/Linux arm64; Intel uses the script or cargo). The repo is not
named `homebrew-release`, so the explicit URL is required:

```sh
brew tap towardinfinity/release https://github.com/TowardInfinity/release
brew trust towardinfinity/release   # Homebrew 5.x asks you to trust a new tap
brew install anamn
```

Already installed from the retired `dots-releases` tap? Brew will not untap a
tap that still holds an installed formula, so uninstall it first — your data is
unaffected — and if brew gives you any trouble, the script one-liner above
installs the same release:

```sh
brew uninstall anamn
brew untap towardinfinity/dots-releases
brew tap towardinfinity/release https://github.com/TowardInfinity/release
brew trust towardinfinity/release   # Homebrew 5.x
brew install anamn
```

One-liner script (macOS/Linux, no GitHub access needed). Signed
(Ed25519) and checksum-verified, installs to `~/.local/bin`:

```sh
curl -fsSL https://github.com/TowardInfinity/release/releases/download/anamn-v0.11.0-1/install.sh | sh
anamn --version
```

That installer carries the pinned release key, so it is hashed into the signed
`anamn-sha256sums.txt` and repeated in the release entry as
`install.sh sha256: <hash>`. Compare before running it (`SECURITY.md`,
"Release integrity"):

```sh
curl -fsSLO https://github.com/TowardInfinity/release/releases/download/anamn-v0.11.0-1/install.sh
sha256sum install.sh    # macOS: shasum -a 256 install.sh
```

Windows (Git Bash — ships curl, unzip, openssl): same one-liner installs
`anamn.exe`; `sync on` stays refused there:

```sh
curl -fsSL https://github.com/TowardInfinity/release/releases/download/anamn-v0.11.0-1/install.sh | sh
anamn.exe --version
```

### Moving from the old mirror (≤ 0.6.x)

Releases up to `anamn-v0.6.0-1` stay in the retired `dots-releases` mirror,
which remains online as an archive: nothing there breaks, and those URLs keep
installing 0.6.0. Everything from `0.7.0` onward is published to
`TowardInfinity/release`.

A binary built before the move has the old mirror compiled in, so it will
report no updates. Either reinstall with the one-liner above, or point that
binary at the new mirror for the run — `0.7.0` and later have the new mirror
compiled in, so the override is only ever needed for the old one:

```sh
ANAMN_SOURCE_REPO=TowardInfinity/release anamn update --yes
```

Neither path touches your data: the store, its key and any export are
unaffected — this replaces a binary and changes URLs.

Cargo (any OS with a Rust toolchain; builds SQLCipher from source, so
first install takes minutes and needs a C compiler):

```sh
cargo install anamn
anamn --version
```

From this repo instead:

```sh
make install   # or ./install.sh [--build] [--dir DIR] [--version TAG]
```

## Use

First run is `anamn init` — it creates the local store and the key for you.
Nothing else works until it has run once; every other command fails with
`missing key` / no-store until then. Save the recovery value it shows **once**:
it is not stored anywhere, and losing it means losing the store (and any
`export` / snapshot you made, since they are keyed from the same value).
Local-only is the default; nothing leaves the machine.

```sh
anamn init
anamn remember --text "Ada prefers morning deploys" --facet preference
anamn search "deploys"
```

Headless or no OS store: `init` prints an `export ANAMN_KEY=…`
line instead — set it before other commands, or put the value in a
`0600` key file (`~/.config/anamn/key`) so it stays out of every
process's environment. Details under Keys.

Daily memories. A memory carries a body, any number of facets, and tags
(no `--facet` means facet `project`). Reusing an id never overwrites —
it records a conflict you resolve explicitly:

```sh
anamn remember --text "..." --facet idea --facet tech --tag rust
anamn get <id>
anamn history <id>                 # every version, oldest first
anamn supersede <id> --text "..."  # new version; old kept, tombstoned
anamn resolve <conflict-id> --promote   # take the attempt (or --keep current)
anamn context "what do we know about X?" --budget 4000  # offline pack; abstains on weak signal
anamn export --out backup.age      # age-encrypted; --plaintext needs --confirm
anamn import backup.age
```

Two devices, same mailbox. On device A and B, point at one shared dir
(or a Worker URL); `sync now` pushes your writes and pulls theirs:

```sh
anamn sync on file:///shared/mailbox
anamn sync now
anamn sync status                  # device id, URL, pending outbox events
```

HTTPS pairing instead of a shared dir: `anamn sync invite` on A prints
one `anamn-sync:3|…` string (a one-time nonce and no credential: the
joiner signs with the key it generates itself), and `anamn sync accept`
takes it on B (probed before it overwrites
anything). A brand-new device skips the tail with
a snapshot: `anamn sync snapshot --out snap.age` on A, then
`anamn sync catch-up --from snap.age --mailbox <url>` on the new box.
Windows is local-only (`sync on` refused).

Keys. The DB key comes from `ANAMN_KEY` (preferred), the legacy
`ANAMN_TEST_KEY`, the OS keystore
(Keychain / Secret Service / Credential Manager), or a key file
(`ANAMN_KEY_FILE`, else `~/.config/anamn/key`, read only at mode `0600`
and owned by you), in that order.
Second device: paste the first device's recovery value — it is verified
against the store before anything is stored (wrong value errors, nothing
changes):

```sh
anamn key status                   # sources only, never values
anamn key set                      # TTY prompt, `*` per keystroke; verifies when a store exists
anamn key export-recovery          # prints the key to stderr, after a typed yes; refuses without a TTY
anamn init                         # same join prompt when its DB exists but the key is missing
ANAMN_REKEY="new-key" anamn key rekey   # re-encrypts; old key then fails
```

Staying current. Each install method owns its updater:
`brew upgrade anamn`, `cargo install anamn`, or `anamn update --yes`
for the standalone binary. Exit codes for `anamn update`:

- `0` — nothing newer, `--check` (report only), or `--dir` (stage a copy
  elsewhere) when the command succeeded.
- `1` with code `invalid` — a newer release exists but `--yes` was not
  given (the refusal names the flag), a pinned `--version` is not newer, or
  an externally managed install (brew, cargo) was asked to replace itself.
- `2` — usage error from the argument parser.

A report is not a failure: `anamn update --check` always exits `0` when it
could reach the release index
(script installs; `--check` only reports). `anamn doctor` shows the db
path, journal mode, file mode, which key source is in use, and which
install method actually runs (sync health is on the roadmap).

Agents. `anamn setup --dry-run` prints hook snippets per harness, and
`anamn setup --install <harness>` wires one (Hermes, pi, omp, opencode, Claude
Code, Claude Desktop, grok, cursor-agent, Antigravity's agy, DeepSeek's dsh) by
writing its own config entry and the local file it names —
`--uninstall <harness>` takes exactly that back out, and `--dry-run` prints
the plan first. `anamn mcp` serves the same store to MCP hosts over stdio
(local only).
Everything speaks `--json`:

```sh
anamn search "deploys" --json
# {"ok":true,"schema":1,"data":[...],"total":12,"truncated":false}
anamn get missing-id --json
# {"ok":false,"schema":1,"error":{"code":"not-found","message":"not found: missing-id"}}
```

Exit codes: 0 ok, 1 failure, 2 usage, 3 abstained (weak-signal
`context`: no matches, not breakage).

Trouble. `missing key` → set the env var or run `key set`. A store
that does not open now says which case it is (`wrong key for <path>`,
`plaintext SQLite database`, or `not a usable anamn store`) and names
the recovery path: `anamn key status` for the key source in use,
`ANAMN_KEY` (or the legacy `ANAMN_TEST_KEY`) to override, `anamn key set` to re-store the recovery
value. Surprising version → `doctor`'s `install_method` tells you
which install actually runs.

## Build / test

```sh
export ANAMN_TEST_KEY=test-key-wp1a
make ci          # cargo test + --version
make linux       # dist tarball
make windows     # mingw zip (optional)
```

GitHub Actions (private Free): every job runs on self-hosted runners (no
hosted minutes): the gate on macOS/arm64 with a Windows compile check, and a
non-gating Linux/aarch64 job after merge; no artifacts.

## Contributing

The repository is private. Issues are the channel: file work packets and bugs
from the templates, and read [CONTRIBUTING.md](CONTRIBUTING.md) for the packet
loop, the gate, and what counts as an owner decision. Discussions is not
enabled.

## Layout

```text
crates/anamn-core/     domain, storage, recommendation (WP1+)
crates/anamn/          `anamn` binary (WP1+)
crates/anamn-sync/     outbox/inbox sync (WP6+)
docs/                  CLI and self-host sync references
deny.toml              forbids LLM provider crates (v1 is keyless/BM25)
```

## License

MIT — see [LICENSE](LICENSE). Third-party components and the licences they
declare are listed in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md), which
ships with every release.
