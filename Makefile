# Entry point for humans and CI. Pack scripts keep OS-specific tooling.
.PHONY: test version ci linux unix windows install help

ANAMN_TEST_KEY ?= test-key-wp1a
export ANAMN_TEST_KEY
ROOT := $(dir $(abspath $(lastword $(MAKEFILE_LIST))))

help:
	@echo "make install  install anamn to ~/.local/bin"
	@echo "make test     cargo test (needs ANAMN_TEST_KEY)"
	@echo "make version  cargo run -p anamn-cli -- --version"
	@echo "make ci       test + version (GitHub Actions)"
	@echo "make linux    dist/anamn-<os>-<arch>.tar.gz (also: make unix)"
	@echo "make windows  dist/anamn-windows-x86_64.zip (mingw)"

test:
	cargo test -- --test-threads=1

version:
	cargo run -p anamn-cli -- --version

ci: test version

linux unix:
	$(ROOT)scripts/package-unix.sh

windows:
	$(ROOT)scripts/package-windows.sh

install:
	$(ROOT)install.sh
