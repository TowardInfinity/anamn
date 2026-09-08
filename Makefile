# Entry point for humans and CI. Pack scripts keep OS-specific tooling.
.PHONY: test version ci linux windows help

ANAMN_TEST_KEY ?= test-key-wp1a
export ANAMN_TEST_KEY

help:
	@echo "make test     cargo test (needs ANAMN_TEST_KEY)"
	@echo "make version  cargo run -p anamn-cli -- --version"
	@echo "make ci       test + version (GitHub Actions)"
	@echo "make linux    dist/anamn-<os>-<arch>.tar.gz"
	@echo "make windows  dist/anamn-windows-x86_64.zip (mingw)"

test:
	cargo test -- --test-threads=1

version:
	cargo run -p anamn-cli -- --version

ci: test version

linux:
	./scripts/package-unix.sh

windows:
	./scripts/package-windows.sh
