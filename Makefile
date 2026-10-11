# Entry point for humans and CI. Pack scripts keep OS-specific tooling.
.PHONY: test version ci validate linux unix windows install help

ANAMN_TEST_KEY ?= test-key-wp1a
export ANAMN_TEST_KEY
# Debug builds only: the OS keystore stays silent, so `make test`/`make validate`
# never pop a Keychain prompt (a rebuilt ad-hoc binary is a new app to macOS).
ANAMN_TEST_KEYSTORE ?= off
export ANAMN_TEST_KEYSTORE
ROOT := $(dir $(abspath $(lastword $(MAKEFILE_LIST))))

help:
	@echo "make install  install anamn to ~/.local/bin"
	@echo "make test     cargo test (needs ANAMN_TEST_KEY)"
	@echo "make version  cargo run -p anamn -- --version"
	@echo "make validate scripts/validate.sh (fmt, clippy, test, deny bans, shellcheck, version)"
	@echo "make ci       validate (GitHub Actions)"
	@echo "make linux    dist/anamn-<os>-<arch>.tar.gz (also: make unix)"
	@echo "make windows  dist/anamn-windows-x86_64.zip (mingw)"

test:
	cargo test -- --test-threads=1

version:
	cargo run -p anamn -- --version

ci: validate

validate:
	$(ROOT)scripts/validate.sh

linux unix:
	$(ROOT)scripts/package-unix.sh

windows:
	$(ROOT)scripts/package-windows.sh

package-all all-dist:
	$(ROOT)scripts/package-all.sh

install:
	$(ROOT)install.sh
