# Third-party notices

anamn itself is MIT-licensed (`LICENSE`). This file lists the third-party
crates in anamn's locked dependency graph with the licence each one declares,
so those licences' notice obligations travel with both the source tree and the
release assets.

- **Generated, never hand-edited.** `scripts/gen-notices.sh` writes this file
  from `cargo metadata --locked`, using only the toolchain the repository
  already requires. Regenerate with `sh scripts/gen-notices.sh`.
- **Kept honest.** `sh scripts/gen-notices.sh --check` fails when this file and
  the locked graph disagree. `scripts/validate.sh` runs that as a gate, so a
  dependency change cannot land with a stale file, and `scripts/release.sh`
  checks it before signing a manifest, so no release carries one either.
- **Scope: 357 third-party crates.** Every package in `Cargo.lock`
  (360 in total) except this workspace's own three — `anamn`,
  `anamn-core`, `anamn-sync` (MIT, covered by `LICENSE`). That is the set
  `cargo deny check licenses` gates over, minus those own crates, and it is
  deliberately wider than what the shipped binaries link: build-time-only
  crates and crates used only on another platform are listed too. The
  generator fails if the set it emits and the lock's third-party set ever
  disagree, so this count is checked rather than asserted.
- **Licence texts: linked, not copied.** Each entry names the licence as the
  crate declares it and links the crate on crates.io; the table below links the
  canonical text of every identifier that appears there. The texts themselves
  are the crates' own files and are not reproduced here. Where a crate offers a
  choice (`A OR B`), anamn distributes it under whichever alternatives
  `deny.toml` allows; the alternatives not taken are listed anyway, because
  they are what the crate declares. 13 identifiers appear in all.

## Components

Sorted by name, then version.

| Component | Version | Licence (as declared) | Source |
| --- | --- | --- | --- |
| `aead` | 0.5.2 | MIT OR Apache-2.0 | https://crates.io/crates/aead/0.5.2 |
| `aes` | 0.8.4 | MIT OR Apache-2.0 | https://crates.io/crates/aes/0.8.4 |
| `aes` | 0.9.3 | MIT OR Apache-2.0 | https://crates.io/crates/aes/0.9.3 |
| `aes-gcm` | 0.10.3 | Apache-2.0 OR MIT | https://crates.io/crates/aes-gcm/0.10.3 |
| `age` | 0.12.1 | MIT OR Apache-2.0 | https://crates.io/crates/age/0.12.1 |
| `age-core` | 0.12.0 | MIT OR Apache-2.0 | https://crates.io/crates/age-core/0.12.0 |
| `aho-corasick` | 1.1.5 | Unlicense OR MIT | https://crates.io/crates/aho-corasick/1.1.5 |
| `anstream` | 1.0.0 | MIT OR Apache-2.0 | https://crates.io/crates/anstream/1.0.0 |
| `anstyle` | 1.0.14 | MIT OR Apache-2.0 | https://crates.io/crates/anstyle/1.0.14 |
| `anstyle-parse` | 1.0.0 | MIT OR Apache-2.0 | https://crates.io/crates/anstyle-parse/1.0.0 |
| `anstyle-query` | 1.1.5 | MIT OR Apache-2.0 | https://crates.io/crates/anstyle-query/1.1.5 |
| `anstyle-wincon` | 3.0.11 | MIT OR Apache-2.0 | https://crates.io/crates/anstyle-wincon/3.0.11 |
| `apple-native-keyring-store` | 1.0.2 | MIT OR Apache-2.0 | https://crates.io/crates/apple-native-keyring-store/1.0.2 |
| `arc-swap` | 1.9.2 | MIT OR Apache-2.0 | https://crates.io/crates/arc-swap/1.9.2 |
| `async-broadcast` | 0.7.2 | MIT OR Apache-2.0 | https://crates.io/crates/async-broadcast/0.7.2 |
| `async-channel` | 2.5.0 | Apache-2.0 OR MIT | https://crates.io/crates/async-channel/2.5.0 |
| `async-executor` | 1.14.0 | Apache-2.0 OR MIT | https://crates.io/crates/async-executor/1.14.0 |
| `async-io` | 2.6.0 | Apache-2.0 OR MIT | https://crates.io/crates/async-io/2.6.0 |
| `async-lock` | 3.4.2 | Apache-2.0 OR MIT | https://crates.io/crates/async-lock/3.4.2 |
| `async-process` | 2.5.0 | Apache-2.0 OR MIT | https://crates.io/crates/async-process/2.5.0 |
| `async-recursion` | 1.2.0 | MIT OR Apache-2.0 | https://crates.io/crates/async-recursion/1.2.0 |
| `async-signal` | 0.2.14 | Apache-2.0 OR MIT | https://crates.io/crates/async-signal/0.2.14 |
| `async-task` | 4.7.1 | Apache-2.0 OR MIT | https://crates.io/crates/async-task/4.7.1 |
| `async-trait` | 0.1.92 | MIT OR Apache-2.0 | https://crates.io/crates/async-trait/0.1.92 |
| `atomic-waker` | 1.1.2 | Apache-2.0 OR MIT | https://crates.io/crates/atomic-waker/1.1.2 |
| `autocfg` | 1.5.1 | Apache-2.0 OR MIT | https://crates.io/crates/autocfg/1.5.1 |
| `base16ct` | 0.2.0 | Apache-2.0 OR MIT | https://crates.io/crates/base16ct/0.2.0 |
| `base64` | 0.22.1 | MIT OR Apache-2.0 | https://crates.io/crates/base64/0.22.1 |
| `base64` | 0.23.1 | MIT OR Apache-2.0 | https://crates.io/crates/base64/0.23.1 |
| `basic-toml` | 0.1.10 | MIT OR Apache-2.0 | https://crates.io/crates/basic-toml/0.1.10 |
| `bech32` | 0.11.1 | MIT | https://crates.io/crates/bech32/0.11.1 |
| `bitflags` | 2.13.2 | MIT OR Apache-2.0 | https://crates.io/crates/bitflags/2.13.2 |
| `block-buffer` | 0.10.4 | MIT OR Apache-2.0 | https://crates.io/crates/block-buffer/0.10.4 |
| `block-buffer` | 0.12.1 | MIT OR Apache-2.0 | https://crates.io/crates/block-buffer/0.12.1 |
| `block-padding` | 0.4.2 | MIT OR Apache-2.0 | https://crates.io/crates/block-padding/0.4.2 |
| `block2` | 0.6.2 | MIT | https://crates.io/crates/block2/0.6.2 |
| `blocking` | 1.7.0 | Apache-2.0 OR MIT | https://crates.io/crates/blocking/1.7.0 |
| `bumpalo` | 3.20.3 | MIT OR Apache-2.0 | https://crates.io/crates/bumpalo/3.20.3 |
| `byteorder` | 1.5.0 | Unlicense OR MIT | https://crates.io/crates/byteorder/1.5.0 |
| `bytes` | 1.12.1 | MIT | https://crates.io/crates/bytes/1.12.1 |
| `cbc` | 0.2.1 | MIT OR Apache-2.0 | https://crates.io/crates/cbc/0.2.1 |
| `cc` | 1.8.0 | MIT OR Apache-2.0 | https://crates.io/crates/cc/1.8.0 |
| `cfg-if` | 1.0.5 | MIT OR Apache-2.0 | https://crates.io/crates/cfg-if/1.0.5 |
| `cfg_aliases` | 0.2.2 | MIT | https://crates.io/crates/cfg_aliases/0.2.2 |
| `chacha20` | 0.10.2 | MIT OR Apache-2.0 | https://crates.io/crates/chacha20/0.10.2 |
| `chacha20` | 0.9.1 | Apache-2.0 OR MIT | https://crates.io/crates/chacha20/0.9.1 |
| `chacha20poly1305` | 0.10.1 | Apache-2.0 OR MIT | https://crates.io/crates/chacha20poly1305/0.10.1 |
| `cipher` | 0.4.4 | MIT OR Apache-2.0 | https://crates.io/crates/cipher/0.4.4 |
| `cipher` | 0.5.2 | MIT OR Apache-2.0 | https://crates.io/crates/cipher/0.5.2 |
| `clap` | 4.6.7 | MIT OR Apache-2.0 | https://crates.io/crates/clap/4.6.7 |
| `clap_builder` | 4.6.7 | MIT OR Apache-2.0 | https://crates.io/crates/clap_builder/4.6.7 |
| `clap_complete` | 4.6.11 | MIT OR Apache-2.0 | https://crates.io/crates/clap_complete/4.6.11 |
| `clap_derive` | 4.6.7 | MIT OR Apache-2.0 | https://crates.io/crates/clap_derive/4.6.7 |
| `clap_lex` | 1.1.1 | MIT OR Apache-2.0 | https://crates.io/crates/clap_lex/1.1.1 |
| `cmov` | 0.5.4 | Apache-2.0 OR MIT | https://crates.io/crates/cmov/0.5.4 |
| `colorchoice` | 1.0.5 | MIT OR Apache-2.0 | https://crates.io/crates/colorchoice/1.0.5 |
| `concurrent-queue` | 2.5.0 | Apache-2.0 OR MIT | https://crates.io/crates/concurrent-queue/2.5.0 |
| `const-oid` | 0.10.2 | Apache-2.0 OR MIT | https://crates.io/crates/const-oid/0.10.2 |
| `const-oid` | 0.9.6 | Apache-2.0 OR MIT | https://crates.io/crates/const-oid/0.9.6 |
| `cookie` | 0.18.2 | MIT OR Apache-2.0 | https://crates.io/crates/cookie/0.18.2 |
| `cookie-factory` | 0.3.3 | MIT | https://crates.io/crates/cookie-factory/0.3.3 |
| `cookie_store` | 0.22.1 | MIT OR Apache-2.0 | https://crates.io/crates/cookie_store/0.22.1 |
| `core-foundation` | 0.10.1 | MIT OR Apache-2.0 | https://crates.io/crates/core-foundation/0.10.1 |
| `core-foundation-sys` | 0.8.7 | MIT OR Apache-2.0 | https://crates.io/crates/core-foundation-sys/0.8.7 |
| `cpubits` | 0.1.1 | MIT OR Apache-2.0 | https://crates.io/crates/cpubits/0.1.1 |
| `cpufeatures` | 0.2.17 | MIT OR Apache-2.0 | https://crates.io/crates/cpufeatures/0.2.17 |
| `cpufeatures` | 0.3.1 | MIT OR Apache-2.0 | https://crates.io/crates/cpufeatures/0.3.1 |
| `crossbeam-utils` | 0.8.23 | MIT OR Apache-2.0 | https://crates.io/crates/crossbeam-utils/0.8.23 |
| `crypto-bigint` | 0.5.5 | Apache-2.0 OR MIT | https://crates.io/crates/crypto-bigint/0.5.5 |
| `crypto-common` | 0.1.7 | MIT OR Apache-2.0 | https://crates.io/crates/crypto-common/0.1.7 |
| `crypto-common` | 0.2.2 | MIT OR Apache-2.0 | https://crates.io/crates/crypto-common/0.2.2 |
| `ctr` | 0.9.2 | MIT OR Apache-2.0 | https://crates.io/crates/ctr/0.9.2 |
| `ctrlc` | 3.5.2 | MIT/Apache-2.0 | https://crates.io/crates/ctrlc/3.5.2 |
| `ctutils` | 0.4.3 | Apache-2.0 OR MIT | https://crates.io/crates/ctutils/0.4.3 |
| `curve25519-dalek` | 4.1.3 | BSD-3-Clause | https://crates.io/crates/curve25519-dalek/4.1.3 |
| `curve25519-dalek` | 5.0.0 | BSD-3-Clause | https://crates.io/crates/curve25519-dalek/5.0.0 |
| `curve25519-dalek-derive` | 0.1.1 | MIT/Apache-2.0 | https://crates.io/crates/curve25519-dalek-derive/0.1.1 |
| `der` | 0.7.10 | Apache-2.0 OR MIT | https://crates.io/crates/der/0.7.10 |
| `deranged` | 0.5.8 | MIT OR Apache-2.0 | https://crates.io/crates/deranged/0.5.8 |
| `digest` | 0.10.7 | MIT OR Apache-2.0 | https://crates.io/crates/digest/0.10.7 |
| `digest` | 0.11.3 | MIT OR Apache-2.0 | https://crates.io/crates/digest/0.11.3 |
| `dispatch2` | 0.3.1 | Zlib OR Apache-2.0 OR MIT | https://crates.io/crates/dispatch2/0.3.1 |
| `displaydoc` | 0.2.7 | MIT OR Apache-2.0 | https://crates.io/crates/displaydoc/0.2.7 |
| `document-features` | 0.2.12 | MIT OR Apache-2.0 | https://crates.io/crates/document-features/0.2.12 |
| `ed25519` | 3.0.0 | Apache-2.0 OR MIT | https://crates.io/crates/ed25519/3.0.0 |
| `ed25519-dalek` | 3.0.0 | BSD-3-Clause | https://crates.io/crates/ed25519-dalek/3.0.0 |
| `elliptic-curve` | 0.13.8 | Apache-2.0 OR MIT | https://crates.io/crates/elliptic-curve/0.13.8 |
| `endi` | 1.1.1 | MIT | https://crates.io/crates/endi/1.1.1 |
| `enumflags2` | 0.7.12 | MIT OR Apache-2.0 | https://crates.io/crates/enumflags2/0.7.12 |
| `enumflags2_derive` | 0.7.12 | MIT OR Apache-2.0 | https://crates.io/crates/enumflags2_derive/0.7.12 |
| `equivalent` | 1.0.2 | Apache-2.0 OR MIT | https://crates.io/crates/equivalent/1.0.2 |
| `errno` | 0.3.14 | MIT OR Apache-2.0 | https://crates.io/crates/errno/0.3.14 |
| `event-listener` | 5.4.2 | Apache-2.0 OR MIT | https://crates.io/crates/event-listener/5.4.2 |
| `event-listener-strategy` | 0.5.4 | Apache-2.0 OR MIT | https://crates.io/crates/event-listener-strategy/0.5.4 |
| `fallible-iterator` | 0.3.0 | MIT/Apache-2.0 | https://crates.io/crates/fallible-iterator/0.3.0 |
| `fallible-streaming-iterator` | 0.1.9 | MIT/Apache-2.0 | https://crates.io/crates/fallible-streaming-iterator/0.1.9 |
| `fastrand` | 2.5.0 | Apache-2.0 OR MIT | https://crates.io/crates/fastrand/2.5.0 |
| `ff` | 0.13.1 | MIT/Apache-2.0 | https://crates.io/crates/ff/0.13.1 |
| `fiat-crypto` | 0.2.9 | MIT OR Apache-2.0 OR BSD-1-Clause | https://crates.io/crates/fiat-crypto/0.2.9 |
| `fiat-crypto` | 0.3.0 | MIT OR Apache-2.0 OR BSD-1-Clause | https://crates.io/crates/fiat-crypto/0.3.0 |
| `find-crate` | 0.6.3 | Apache-2.0 OR MIT | https://crates.io/crates/find-crate/0.6.3 |
| `find-msvc-tools` | 0.1.14 | MIT OR Apache-2.0 | https://crates.io/crates/find-msvc-tools/0.1.14 |
| `fluent` | 0.17.0 | Apache-2.0 OR MIT | https://crates.io/crates/fluent/0.17.0 |
| `fluent-bundle` | 0.16.0 | Apache-2.0 OR MIT | https://crates.io/crates/fluent-bundle/0.16.0 |
| `fluent-langneg` | 0.13.1 | Apache-2.0 OR MIT | https://crates.io/crates/fluent-langneg/0.13.1 |
| `fluent-syntax` | 0.12.0 | Apache-2.0 OR MIT | https://crates.io/crates/fluent-syntax/0.12.0 |
| `foldhash` | 0.2.0 | Zlib | https://crates.io/crates/foldhash/0.2.0 |
| `form_urlencoded` | 1.2.2 | MIT OR Apache-2.0 | https://crates.io/crates/form_urlencoded/1.2.2 |
| `futures` | 0.3.34 | MIT OR Apache-2.0 | https://crates.io/crates/futures/0.3.34 |
| `futures-channel` | 0.3.34 | MIT OR Apache-2.0 | https://crates.io/crates/futures-channel/0.3.34 |
| `futures-core` | 0.3.34 | MIT OR Apache-2.0 | https://crates.io/crates/futures-core/0.3.34 |
| `futures-executor` | 0.3.34 | MIT OR Apache-2.0 | https://crates.io/crates/futures-executor/0.3.34 |
| `futures-io` | 0.3.34 | MIT OR Apache-2.0 | https://crates.io/crates/futures-io/0.3.34 |
| `futures-lite` | 2.6.1 | Apache-2.0 OR MIT | https://crates.io/crates/futures-lite/2.6.1 |
| `futures-macro` | 0.3.34 | MIT OR Apache-2.0 | https://crates.io/crates/futures-macro/0.3.34 |
| `futures-sink` | 0.3.34 | MIT OR Apache-2.0 | https://crates.io/crates/futures-sink/0.3.34 |
| `futures-task` | 0.3.34 | MIT OR Apache-2.0 | https://crates.io/crates/futures-task/0.3.34 |
| `futures-util` | 0.3.34 | MIT OR Apache-2.0 | https://crates.io/crates/futures-util/0.3.34 |
| `generic-array` | 0.14.7 | MIT | https://crates.io/crates/generic-array/0.14.7 |
| `getrandom` | 0.2.17 | MIT OR Apache-2.0 | https://crates.io/crates/getrandom/0.2.17 |
| `getrandom` | 0.4.3 | MIT OR Apache-2.0 | https://crates.io/crates/getrandom/0.4.3 |
| `ghash` | 0.5.1 | Apache-2.0 OR MIT | https://crates.io/crates/ghash/0.5.1 |
| `group` | 0.13.0 | MIT/Apache-2.0 | https://crates.io/crates/group/0.13.0 |
| `hashbrown` | 0.16.1 | MIT OR Apache-2.0 | https://crates.io/crates/hashbrown/0.16.1 |
| `hashbrown` | 0.17.1 | MIT OR Apache-2.0 | https://crates.io/crates/hashbrown/0.17.1 |
| `hashlink` | 0.12.2 | MIT OR Apache-2.0 | https://crates.io/crates/hashlink/0.12.2 |
| `heck` | 0.5.0 | MIT OR Apache-2.0 | https://crates.io/crates/heck/0.5.0 |
| `hermit-abi` | 0.5.3 | MIT OR Apache-2.0 | https://crates.io/crates/hermit-abi/0.5.3 |
| `hex` | 0.4.3 | MIT OR Apache-2.0 | https://crates.io/crates/hex/0.4.3 |
| `hkdf` | 0.12.4 | MIT OR Apache-2.0 | https://crates.io/crates/hkdf/0.12.4 |
| `hkdf` | 0.13.0 | MIT OR Apache-2.0 | https://crates.io/crates/hkdf/0.13.0 |
| `hmac` | 0.12.1 | MIT OR Apache-2.0 | https://crates.io/crates/hmac/0.12.1 |
| `hmac` | 0.13.0 | MIT OR Apache-2.0 | https://crates.io/crates/hmac/0.13.0 |
| `hpke` | 0.12.0 | MIT/Apache-2.0 | https://crates.io/crates/hpke/0.12.0 |
| `http` | 1.5.0 | MIT OR Apache-2.0 | https://crates.io/crates/http/1.5.0 |
| `httparse` | 1.10.1 | MIT OR Apache-2.0 | https://crates.io/crates/httparse/1.10.1 |
| `hybrid-array` | 0.2.3 | MIT OR Apache-2.0 | https://crates.io/crates/hybrid-array/0.2.3 |
| `hybrid-array` | 0.4.15 | MIT OR Apache-2.0 | https://crates.io/crates/hybrid-array/0.4.15 |
| `i18n-config` | 0.4.8 | MIT | https://crates.io/crates/i18n-config/0.4.8 |
| `i18n-embed` | 0.16.0 | MIT | https://crates.io/crates/i18n-embed/0.16.0 |
| `i18n-embed-fl` | 0.10.1 | MIT | https://crates.io/crates/i18n-embed-fl/0.10.1 |
| `i18n-embed-impl` | 0.8.4 | MIT | https://crates.io/crates/i18n-embed-impl/0.8.4 |
| `icu_collections` | 2.3.0 | Unicode-3.0 | https://crates.io/crates/icu_collections/2.3.0 |
| `icu_locale_core` | 2.3.0 | Unicode-3.0 | https://crates.io/crates/icu_locale_core/2.3.0 |
| `icu_normalizer` | 2.3.0 | Unicode-3.0 | https://crates.io/crates/icu_normalizer/2.3.0 |
| `icu_normalizer_data` | 2.3.0 | Unicode-3.0 | https://crates.io/crates/icu_normalizer_data/2.3.0 |
| `icu_properties` | 2.3.0 | Unicode-3.0 | https://crates.io/crates/icu_properties/2.3.0 |
| `icu_properties_data` | 2.3.0 | Unicode-3.0 | https://crates.io/crates/icu_properties_data/2.3.0 |
| `icu_provider` | 2.3.1 | Unicode-3.0 | https://crates.io/crates/icu_provider/2.3.1 |
| `idna` | 1.1.0 | MIT OR Apache-2.0 | https://crates.io/crates/idna/1.1.0 |
| `idna_adapter` | 1.2.2 | Apache-2.0 OR MIT | https://crates.io/crates/idna_adapter/1.2.2 |
| `indexmap` | 2.14.2 | Apache-2.0 OR MIT | https://crates.io/crates/indexmap/2.14.2 |
| `inout` | 0.1.4 | MIT OR Apache-2.0 | https://crates.io/crates/inout/0.1.4 |
| `inout` | 0.2.2 | MIT OR Apache-2.0 | https://crates.io/crates/inout/0.2.2 |
| `intl-memoizer` | 0.5.3 | Apache-2.0 OR MIT | https://crates.io/crates/intl-memoizer/0.5.3 |
| `intl_pluralrules` | 7.0.2 | Apache-2.0/MIT | https://crates.io/crates/intl_pluralrules/7.0.2 |
| `io_tee` | 0.1.1 | MIT OR Apache-2.0 | https://crates.io/crates/io_tee/0.1.1 |
| `is_terminal_polyfill` | 1.70.2 | MIT OR Apache-2.0 | https://crates.io/crates/is_terminal_polyfill/1.70.2 |
| `itoa` | 1.0.18 | MIT OR Apache-2.0 | https://crates.io/crates/itoa/1.0.18 |
| `js-sys` | 0.3.106 | MIT OR Apache-2.0 | https://crates.io/crates/js-sys/0.3.106 |
| `keccak` | 0.1.6 | Apache-2.0 OR MIT | https://crates.io/crates/keccak/0.1.6 |
| `kem` | 0.3.0-pre.0 | Apache-2.0 OR MIT | https://crates.io/crates/kem/0.3.0-pre.0 |
| `keyring` | 4.2.0 | MIT OR Apache-2.0 | https://crates.io/crates/keyring/4.2.0 |
| `keyring-core` | 1.0.0 | MIT OR Apache-2.0 | https://crates.io/crates/keyring-core/1.0.0 |
| `lazy_static` | 1.5.1 | MIT OR Apache-2.0 | https://crates.io/crates/lazy_static/1.5.1 |
| `libc` | 0.2.190 | MIT OR Apache-2.0 | https://crates.io/crates/libc/0.2.190 |
| `libsqlite3-sys` | 0.38.2 | MIT | https://crates.io/crates/libsqlite3-sys/0.38.2 |
| `linux-raw-sys` | 0.12.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | https://crates.io/crates/linux-raw-sys/0.12.1 |
| `litemap` | 0.8.3 | Unicode-3.0 | https://crates.io/crates/litemap/0.8.3 |
| `litrs` | 1.0.1 | MIT OR Apache-2.0 | https://crates.io/crates/litrs/1.0.1 |
| `lock_api` | 0.4.14 | MIT OR Apache-2.0 | https://crates.io/crates/lock_api/0.4.14 |
| `log` | 0.4.34 | MIT OR Apache-2.0 | https://crates.io/crates/log/0.4.34 |
| `memchr` | 2.8.3 | Unlicense OR MIT | https://crates.io/crates/memchr/2.8.3 |
| `memoffset` | 0.9.1 | MIT | https://crates.io/crates/memoffset/0.9.1 |
| `mime` | 0.3.17 | MIT OR Apache-2.0 | https://crates.io/crates/mime/0.3.17 |
| `mime_guess` | 2.0.5 | MIT | https://crates.io/crates/mime_guess/2.0.5 |
| `ml-kem` | 0.2.3 | Apache-2.0 OR MIT | https://crates.io/crates/ml-kem/0.2.3 |
| `nix` | 0.31.3 | MIT | https://crates.io/crates/nix/0.31.3 |
| `nom` | 8.0.0 | MIT | https://crates.io/crates/nom/8.0.0 |
| `num` | 0.4.3 | MIT OR Apache-2.0 | https://crates.io/crates/num/0.4.3 |
| `num-bigint` | 0.4.8 | MIT OR Apache-2.0 | https://crates.io/crates/num-bigint/0.4.8 |
| `num-complex` | 0.4.6 | MIT OR Apache-2.0 | https://crates.io/crates/num-complex/0.4.6 |
| `num-conv` | 0.2.2 | MIT OR Apache-2.0 | https://crates.io/crates/num-conv/0.2.2 |
| `num-integer` | 0.1.47 | MIT OR Apache-2.0 | https://crates.io/crates/num-integer/0.1.47 |
| `num-iter` | 0.1.46 | MIT OR Apache-2.0 | https://crates.io/crates/num-iter/0.1.46 |
| `num-rational` | 0.4.2 | MIT OR Apache-2.0 | https://crates.io/crates/num-rational/0.4.2 |
| `num-traits` | 0.2.19 | MIT OR Apache-2.0 | https://crates.io/crates/num-traits/0.2.19 |
| `objc2` | 0.6.5 | MIT | https://crates.io/crates/objc2/0.6.5 |
| `objc2-encode` | 4.1.0 | MIT | https://crates.io/crates/objc2-encode/4.1.0 |
| `once_cell` | 1.21.4 | MIT OR Apache-2.0 | https://crates.io/crates/once_cell/1.21.4 |
| `once_cell_polyfill` | 1.70.2 | MIT OR Apache-2.0 | https://crates.io/crates/once_cell_polyfill/1.70.2 |
| `opaque-debug` | 0.3.1 | MIT OR Apache-2.0 | https://crates.io/crates/opaque-debug/0.3.1 |
| `openssl-src` | 300.6.1+3.6.3 | MIT/Apache-2.0 | https://crates.io/crates/openssl-src/300.6.1+3.6.3 |
| `openssl-sys` | 0.9.117 | MIT | https://crates.io/crates/openssl-sys/0.9.117 |
| `ordered-stream` | 0.2.0 | MIT OR Apache-2.0 | https://crates.io/crates/ordered-stream/0.2.0 |
| `p256` | 0.13.2 | Apache-2.0 OR MIT | https://crates.io/crates/p256/0.13.2 |
| `parking` | 2.2.1 | Apache-2.0 OR MIT | https://crates.io/crates/parking/2.2.1 |
| `parking_lot` | 0.12.5 | MIT OR Apache-2.0 | https://crates.io/crates/parking_lot/0.12.5 |
| `parking_lot_core` | 0.9.12 | MIT OR Apache-2.0 | https://crates.io/crates/parking_lot_core/0.9.12 |
| `pbkdf2` | 0.12.2 | MIT OR Apache-2.0 | https://crates.io/crates/pbkdf2/0.12.2 |
| `percent-encoding` | 2.3.2 | MIT OR Apache-2.0 | https://crates.io/crates/percent-encoding/2.3.2 |
| `pin-project` | 1.1.13 | Apache-2.0 OR MIT | https://crates.io/crates/pin-project/1.1.13 |
| `pin-project-internal` | 1.1.13 | Apache-2.0 OR MIT | https://crates.io/crates/pin-project-internal/1.1.13 |
| `pin-project-lite` | 0.2.17 | Apache-2.0 OR MIT | https://crates.io/crates/pin-project-lite/0.2.17 |
| `piper` | 0.2.5 | MIT OR Apache-2.0 | https://crates.io/crates/piper/0.2.5 |
| `pkg-config` | 0.3.34 | MIT OR Apache-2.0 | https://crates.io/crates/pkg-config/0.3.34 |
| `polling` | 3.11.0 | Apache-2.0 OR MIT | https://crates.io/crates/polling/3.11.0 |
| `poly1305` | 0.8.0 | Apache-2.0 OR MIT | https://crates.io/crates/poly1305/0.8.0 |
| `polyval` | 0.6.2 | Apache-2.0 OR MIT | https://crates.io/crates/polyval/0.6.2 |
| `potential_utf` | 0.1.6 | Unicode-3.0 | https://crates.io/crates/potential_utf/0.1.6 |
| `powerfmt` | 0.2.1 | MIT OR Apache-2.0 | https://crates.io/crates/powerfmt/0.2.1 |
| `ppv-lite86` | 0.2.21 | MIT OR Apache-2.0 | https://crates.io/crates/ppv-lite86/0.2.21 |
| `primeorder` | 0.13.6 | Apache-2.0 OR MIT | https://crates.io/crates/primeorder/0.13.6 |
| `proc-macro-crate` | 3.5.0 | MIT OR Apache-2.0 | https://crates.io/crates/proc-macro-crate/3.5.0 |
| `proc-macro-error-attr3` | 3.1.1 | MIT OR Apache-2.0 | https://crates.io/crates/proc-macro-error-attr3/3.1.1 |
| `proc-macro-error3` | 3.1.1 | MIT OR Apache-2.0 | https://crates.io/crates/proc-macro-error3/3.1.1 |
| `proc-macro2` | 1.0.107 | MIT OR Apache-2.0 | https://crates.io/crates/proc-macro2/1.0.107 |
| `quote` | 1.0.47 | MIT OR Apache-2.0 | https://crates.io/crates/quote/1.0.47 |
| `r-efi` | 6.0.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later | https://crates.io/crates/r-efi/6.0.0 |
| `rand` | 0.10.3 | MIT OR Apache-2.0 | https://crates.io/crates/rand/0.10.3 |
| `rand` | 0.8.8 | MIT OR Apache-2.0 | https://crates.io/crates/rand/0.8.8 |
| `rand_chacha` | 0.3.1 | MIT OR Apache-2.0 | https://crates.io/crates/rand_chacha/0.3.1 |
| `rand_core` | 0.10.1 | MIT OR Apache-2.0 | https://crates.io/crates/rand_core/0.10.1 |
| `rand_core` | 0.6.4 | MIT OR Apache-2.0 | https://crates.io/crates/rand_core/0.6.4 |
| `redox_syscall` | 0.5.18 | MIT | https://crates.io/crates/redox_syscall/0.5.18 |
| `regex` | 1.13.1 | MIT OR Apache-2.0 | https://crates.io/crates/regex/1.13.1 |
| `regex-automata` | 0.4.18 | MIT OR Apache-2.0 | https://crates.io/crates/regex-automata/0.4.18 |
| `regex-syntax` | 0.8.11 | MIT OR Apache-2.0 | https://crates.io/crates/regex-syntax/0.8.11 |
| `ring` | 0.17.14 | Apache-2.0 AND ISC | https://crates.io/crates/ring/0.17.14 |
| `rpassword` | 7.5.4 | Apache-2.0 | https://crates.io/crates/rpassword/7.5.4 |
| `rsqlite-vfs` | 0.1.1 | MIT | https://crates.io/crates/rsqlite-vfs/0.1.1 |
| `rtoolbox` | 0.0.6 | Apache-2.0 | https://crates.io/crates/rtoolbox/0.0.6 |
| `rusqlite` | 0.40.2 | MIT | https://crates.io/crates/rusqlite/0.40.2 |
| `rust-embed` | 8.13.0 | MIT | https://crates.io/crates/rust-embed/8.13.0 |
| `rust-embed-impl` | 8.13.0 | MIT | https://crates.io/crates/rust-embed-impl/8.13.0 |
| `rust-embed-utils` | 8.13.0 | MIT | https://crates.io/crates/rust-embed-utils/8.13.0 |
| `rustc-hash` | 2.1.3 | Apache-2.0 OR MIT | https://crates.io/crates/rustc-hash/2.1.3 |
| `rustc_version` | 0.4.1 | MIT OR Apache-2.0 | https://crates.io/crates/rustc_version/0.4.1 |
| `rustix` | 1.1.5 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | https://crates.io/crates/rustix/1.1.5 |
| `rustls` | 0.23.45 | Apache-2.0 OR ISC OR MIT | https://crates.io/crates/rustls/0.23.45 |
| `rustls-pki-types` | 1.15.1 | MIT OR Apache-2.0 | https://crates.io/crates/rustls-pki-types/1.15.1 |
| `rustls-webpki` | 0.103.15 | ISC | https://crates.io/crates/rustls-webpki/0.103.15 |
| `rustversion` | 1.0.23 | MIT OR Apache-2.0 | https://crates.io/crates/rustversion/1.0.23 |
| `salsa20` | 0.10.2 | MIT OR Apache-2.0 | https://crates.io/crates/salsa20/0.10.2 |
| `same-file` | 1.0.6 | Unlicense/MIT | https://crates.io/crates/same-file/1.0.6 |
| `scopeguard` | 1.2.0 | MIT OR Apache-2.0 | https://crates.io/crates/scopeguard/1.2.0 |
| `scrypt` | 0.11.0 | MIT OR Apache-2.0 | https://crates.io/crates/scrypt/0.11.0 |
| `sec1` | 0.7.3 | Apache-2.0 OR MIT | https://crates.io/crates/sec1/0.7.3 |
| `secrecy` | 0.10.3 | Apache-2.0 OR MIT | https://crates.io/crates/secrecy/0.10.3 |
| `secret-service` | 5.2.0 | MIT OR Apache-2.0 | https://crates.io/crates/secret-service/5.2.0 |
| `security-framework` | 3.7.0 | MIT OR Apache-2.0 | https://crates.io/crates/security-framework/3.7.0 |
| `security-framework-sys` | 2.17.0 | MIT OR Apache-2.0 | https://crates.io/crates/security-framework-sys/2.17.0 |
| `self_cell` | 1.3.0 | Apache-2.0 OR GPL-2.0-only | https://crates.io/crates/self_cell/1.3.0 |
| `semver` | 1.0.28 | MIT OR Apache-2.0 | https://crates.io/crates/semver/1.0.28 |
| `serde` | 1.0.229 | MIT OR Apache-2.0 | https://crates.io/crates/serde/1.0.229 |
| `serde_core` | 1.0.229 | MIT OR Apache-2.0 | https://crates.io/crates/serde_core/1.0.229 |
| `serde_derive` | 1.0.229 | MIT OR Apache-2.0 | https://crates.io/crates/serde_derive/1.0.229 |
| `serde_json` | 1.0.154 | MIT OR Apache-2.0 | https://crates.io/crates/serde_json/1.0.154 |
| `serde_repr` | 0.1.21 | MIT OR Apache-2.0 | https://crates.io/crates/serde_repr/0.1.21 |
| `serde_spanned` | 1.1.2 | MIT OR Apache-2.0 | https://crates.io/crates/serde_spanned/1.1.2 |
| `sha2` | 0.10.9 | MIT OR Apache-2.0 | https://crates.io/crates/sha2/0.10.9 |
| `sha2` | 0.11.0 | MIT OR Apache-2.0 | https://crates.io/crates/sha2/0.11.0 |
| `sha3` | 0.10.9 | MIT OR Apache-2.0 | https://crates.io/crates/sha3/0.10.9 |
| `shlex` | 2.0.1 | MIT OR Apache-2.0 | https://crates.io/crates/shlex/2.0.1 |
| `signal-hook-registry` | 1.4.8 | MIT OR Apache-2.0 | https://crates.io/crates/signal-hook-registry/1.4.8 |
| `signature` | 3.0.0 | Apache-2.0 OR MIT | https://crates.io/crates/signature/3.0.0 |
| `slab` | 0.4.12 | MIT | https://crates.io/crates/slab/0.4.12 |
| `smallvec` | 1.16.3 | MIT OR Apache-2.0 | https://crates.io/crates/smallvec/1.16.3 |
| `sqlite-wasm-rs` | 0.5.5 | MIT | https://crates.io/crates/sqlite-wasm-rs/0.5.5 |
| `stable_deref_trait` | 1.2.1 | MIT OR Apache-2.0 | https://crates.io/crates/stable_deref_trait/1.2.1 |
| `strsim` | 0.11.1 | MIT | https://crates.io/crates/strsim/0.11.1 |
| `subtle` | 2.6.1 | BSD-3-Clause | https://crates.io/crates/subtle/2.6.1 |
| `syn` | 2.0.119 | MIT OR Apache-2.0 | https://crates.io/crates/syn/2.0.119 |
| `syn` | 3.0.9 | MIT OR Apache-2.0 | https://crates.io/crates/syn/3.0.9 |
| `synstructure` | 0.14.0 | MIT | https://crates.io/crates/synstructure/0.14.0 |
| `tempfile` | 3.27.0 | MIT OR Apache-2.0 | https://crates.io/crates/tempfile/3.27.0 |
| `thiserror` | 1.0.69 | MIT OR Apache-2.0 | https://crates.io/crates/thiserror/1.0.69 |
| `thiserror` | 2.0.21 | MIT OR Apache-2.0 | https://crates.io/crates/thiserror/2.0.21 |
| `thiserror-impl` | 1.0.69 | MIT OR Apache-2.0 | https://crates.io/crates/thiserror-impl/1.0.69 |
| `thiserror-impl` | 2.0.21 | MIT OR Apache-2.0 | https://crates.io/crates/thiserror-impl/2.0.21 |
| `time` | 0.3.55 | MIT OR Apache-2.0 | https://crates.io/crates/time/0.3.55 |
| `time-core` | 0.1.9 | MIT OR Apache-2.0 | https://crates.io/crates/time-core/0.1.9 |
| `time-macros` | 0.2.32 | MIT OR Apache-2.0 | https://crates.io/crates/time-macros/0.2.32 |
| `tinystr` | 0.8.4 | Unicode-3.0 | https://crates.io/crates/tinystr/0.8.4 |
| `toml` | 0.5.11 | MIT/Apache-2.0 | https://crates.io/crates/toml/0.5.11 |
| `toml` | 1.1.8+spec-1.1.0 | MIT OR Apache-2.0 | https://crates.io/crates/toml/1.1.8+spec-1.1.0 |
| `toml_datetime` | 1.1.2+spec-1.1.0 | MIT OR Apache-2.0 | https://crates.io/crates/toml_datetime/1.1.2+spec-1.1.0 |
| `toml_edit` | 0.25.17+spec-1.1.0 | MIT OR Apache-2.0 | https://crates.io/crates/toml_edit/0.25.17+spec-1.1.0 |
| `toml_parser` | 1.1.5+spec-1.1.0 | MIT OR Apache-2.0 | https://crates.io/crates/toml_parser/1.1.5+spec-1.1.0 |
| `toml_writer` | 1.1.3+spec-1.1.0 | MIT OR Apache-2.0 | https://crates.io/crates/toml_writer/1.1.3+spec-1.1.0 |
| `tracing` | 0.1.44 | MIT | https://crates.io/crates/tracing/0.1.44 |
| `tracing-attributes` | 0.1.31 | MIT | https://crates.io/crates/tracing-attributes/0.1.31 |
| `tracing-core` | 0.1.36 | MIT | https://crates.io/crates/tracing-core/0.1.36 |
| `type-map` | 0.5.1 | MIT/Apache-2.0 | https://crates.io/crates/type-map/0.5.1 |
| `typenum` | 1.20.1 | MIT OR Apache-2.0 | https://crates.io/crates/typenum/1.20.1 |
| `uds_windows` | 1.2.1 | MIT | https://crates.io/crates/uds_windows/1.2.1 |
| `ulid` | 3.0.0 | MIT | https://crates.io/crates/ulid/3.0.0 |
| `unic-langid` | 0.9.6 | MIT OR Apache-2.0 | https://crates.io/crates/unic-langid/0.9.6 |
| `unic-langid-impl` | 0.9.6 | MIT OR Apache-2.0 | https://crates.io/crates/unic-langid-impl/0.9.6 |
| `unicase` | 2.10.0 | MIT OR Apache-2.0 | https://crates.io/crates/unicase/2.10.0 |
| `unicode-ident` | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 | https://crates.io/crates/unicode-ident/1.0.27 |
| `universal-hash` | 0.5.1 | MIT OR Apache-2.0 | https://crates.io/crates/universal-hash/0.5.1 |
| `untrusted` | 0.9.0 | ISC | https://crates.io/crates/untrusted/0.9.0 |
| `ureq` | 3.4.2 | MIT OR Apache-2.0 | https://crates.io/crates/ureq/3.4.2 |
| `ureq-proto` | 0.6.4 | MIT OR Apache-2.0 | https://crates.io/crates/ureq-proto/0.6.4 |
| `url` | 2.5.8 | MIT OR Apache-2.0 | https://crates.io/crates/url/2.5.8 |
| `utf8-zero` | 0.8.1 | MIT OR Apache-2.0 | https://crates.io/crates/utf8-zero/0.8.1 |
| `utf8_iter` | 1.0.4 | Apache-2.0 OR MIT | https://crates.io/crates/utf8_iter/1.0.4 |
| `utf8parse` | 0.2.2 | Apache-2.0 OR MIT | https://crates.io/crates/utf8parse/0.2.2 |
| `uuid` | 1.28.0 | Apache-2.0 OR MIT | https://crates.io/crates/uuid/1.28.0 |
| `vcpkg` | 0.2.15 | MIT/Apache-2.0 | https://crates.io/crates/vcpkg/0.2.15 |
| `version_check` | 0.9.5 | MIT/Apache-2.0 | https://crates.io/crates/version_check/0.9.5 |
| `walkdir` | 2.5.0 | Unlicense/MIT | https://crates.io/crates/walkdir/2.5.0 |
| `wasi` | 0.11.1+wasi-snapshot-preview1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | https://crates.io/crates/wasi/0.11.1+wasi-snapshot-preview1 |
| `wasm-bindgen` | 0.2.129 | MIT OR Apache-2.0 | https://crates.io/crates/wasm-bindgen/0.2.129 |
| `wasm-bindgen-macro` | 0.2.129 | MIT OR Apache-2.0 | https://crates.io/crates/wasm-bindgen-macro/0.2.129 |
| `wasm-bindgen-macro-support` | 0.2.129 | MIT OR Apache-2.0 | https://crates.io/crates/wasm-bindgen-macro-support/0.2.129 |
| `wasm-bindgen-shared` | 0.2.129 | MIT OR Apache-2.0 | https://crates.io/crates/wasm-bindgen-shared/0.2.129 |
| `web-time` | 1.1.0 | MIT OR Apache-2.0 | https://crates.io/crates/web-time/1.1.0 |
| `webpki-roots` | 1.0.9 | CDLA-Permissive-2.0 | https://crates.io/crates/webpki-roots/1.0.9 |
| `winapi-util` | 0.1.11 | Unlicense OR MIT | https://crates.io/crates/winapi-util/0.1.11 |
| `windows-link` | 0.2.1 | MIT OR Apache-2.0 | https://crates.io/crates/windows-link/0.2.1 |
| `windows-native-keyring-store` | 1.1.0 | MIT OR Apache-2.0 | https://crates.io/crates/windows-native-keyring-store/1.1.0 |
| `windows-sys` | 0.52.0 | MIT OR Apache-2.0 | https://crates.io/crates/windows-sys/0.52.0 |
| `windows-sys` | 0.61.2 | MIT OR Apache-2.0 | https://crates.io/crates/windows-sys/0.61.2 |
| `windows-targets` | 0.52.6 | MIT OR Apache-2.0 | https://crates.io/crates/windows-targets/0.52.6 |
| `windows_aarch64_gnullvm` | 0.52.6 | MIT OR Apache-2.0 | https://crates.io/crates/windows_aarch64_gnullvm/0.52.6 |
| `windows_aarch64_msvc` | 0.52.6 | MIT OR Apache-2.0 | https://crates.io/crates/windows_aarch64_msvc/0.52.6 |
| `windows_i686_gnu` | 0.52.6 | MIT OR Apache-2.0 | https://crates.io/crates/windows_i686_gnu/0.52.6 |
| `windows_i686_gnullvm` | 0.52.6 | MIT OR Apache-2.0 | https://crates.io/crates/windows_i686_gnullvm/0.52.6 |
| `windows_i686_msvc` | 0.52.6 | MIT OR Apache-2.0 | https://crates.io/crates/windows_i686_msvc/0.52.6 |
| `windows_x86_64_gnu` | 0.52.6 | MIT OR Apache-2.0 | https://crates.io/crates/windows_x86_64_gnu/0.52.6 |
| `windows_x86_64_gnullvm` | 0.52.6 | MIT OR Apache-2.0 | https://crates.io/crates/windows_x86_64_gnullvm/0.52.6 |
| `windows_x86_64_msvc` | 0.52.6 | MIT OR Apache-2.0 | https://crates.io/crates/windows_x86_64_msvc/0.52.6 |
| `winnow` | 1.0.4 | MIT | https://crates.io/crates/winnow/1.0.4 |
| `writeable` | 0.6.4 | Unicode-3.0 | https://crates.io/crates/writeable/0.6.4 |
| `x25519-dalek` | 2.0.1 | BSD-3-Clause | https://crates.io/crates/x25519-dalek/2.0.1 |
| `yoke` | 0.8.3 | Unicode-3.0 | https://crates.io/crates/yoke/0.8.3 |
| `yoke-derive` | 0.8.4 | Unicode-3.0 | https://crates.io/crates/yoke-derive/0.8.4 |
| `zbus` | 5.19.0 | MIT | https://crates.io/crates/zbus/5.19.0 |
| `zbus-secret-service-keyring-store` | 1.0.1 | MIT OR Apache-2.0 | https://crates.io/crates/zbus-secret-service-keyring-store/1.0.1 |
| `zbus_macros` | 5.19.0 | MIT | https://crates.io/crates/zbus_macros/5.19.0 |
| `zbus_names` | 4.3.4 | MIT | https://crates.io/crates/zbus_names/4.3.4 |
| `zcheapstr` | 1.1.0 | MIT | https://crates.io/crates/zcheapstr/1.1.0 |
| `zerocopy` | 0.8.62 | BSD-2-Clause OR Apache-2.0 OR MIT | https://crates.io/crates/zerocopy/0.8.62 |
| `zerocopy-derive` | 0.8.62 | BSD-2-Clause OR Apache-2.0 OR MIT | https://crates.io/crates/zerocopy-derive/0.8.62 |
| `zerofrom` | 0.1.8 | Unicode-3.0 | https://crates.io/crates/zerofrom/0.1.8 |
| `zerofrom-derive` | 0.1.8 | Unicode-3.0 | https://crates.io/crates/zerofrom-derive/0.1.8 |
| `zeroize` | 1.9.1 | Apache-2.0 OR MIT | https://crates.io/crates/zeroize/1.9.1 |
| `zeroize_derive` | 1.5.0 | Apache-2.0 OR MIT | https://crates.io/crates/zeroize_derive/1.5.0 |
| `zerotrie` | 0.2.5 | Unicode-3.0 | https://crates.io/crates/zerotrie/0.2.5 |
| `zerovec` | 0.11.8 | Unicode-3.0 | https://crates.io/crates/zerovec/0.11.8 |
| `zerovec-derive` | 0.11.6 | Unicode-3.0 | https://crates.io/crates/zerovec-derive/0.11.6 |
| `zmij` | 1.0.23 | MIT | https://crates.io/crates/zmij/1.0.23 |
| `zvariant` | 5.15.0 | MIT | https://crates.io/crates/zvariant/5.15.0 |
| `zvariant_derive` | 5.15.0 | MIT | https://crates.io/crates/zvariant_derive/5.15.0 |
| `zvariant_utils` | 4.2.0 | MIT | https://crates.io/crates/zvariant_utils/4.2.0 |

## Licence texts

Every identifier used above, with the canonical text (SPDX licence list).

| Identifier | Text |
| --- | --- |
| Apache-2.0 | https://spdx.org/licenses/Apache-2.0.html |
| BSD-1-Clause | https://spdx.org/licenses/BSD-1-Clause.html |
| BSD-2-Clause | https://spdx.org/licenses/BSD-2-Clause.html |
| BSD-3-Clause | https://spdx.org/licenses/BSD-3-Clause.html |
| CDLA-Permissive-2.0 | https://spdx.org/licenses/CDLA-Permissive-2.0.html |
| GPL-2.0-only | https://spdx.org/licenses/GPL-2.0-only.html |
| ISC | https://spdx.org/licenses/ISC.html |
| LGPL-2.1-or-later | https://spdx.org/licenses/LGPL-2.1-or-later.html |
| LLVM-exception | https://spdx.org/licenses/LLVM-exception.html |
| MIT | https://spdx.org/licenses/MIT.html |
| Unicode-3.0 | https://spdx.org/licenses/Unicode-3.0.html |
| Unlicense | https://spdx.org/licenses/Unlicense.html |
| Zlib | https://spdx.org/licenses/Zlib.html |
