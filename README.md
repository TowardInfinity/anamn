# anamn

Local-first AI-memory CLI. One binary, fully useful **without LLM or
embedding keys**. Memory lives in an encrypted local store (SQLCipher);
optional sync goes through a user-self-hosted Cloudflare Free Worker + D1
opaque mailbox.

> WP0 status: workspace skeleton only (`cargo test` hello/smoke). The full
> CLI tree (`remember` / `search` / `context` / ...) lands in WP1+.

## Install (from source)

```sh
cargo build -p anamn-cli
./target/debug/anamn --version
```

## Install (release tarball)

```sh
scripts/package-unix.sh   # writes dist/anamn-<os>-<arch>.tar.gz
```

## Use (WP0)

```sh
cargo run -p anamn-cli -- --version
cargo run -p anamn-cli -- --status
cargo test
```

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
