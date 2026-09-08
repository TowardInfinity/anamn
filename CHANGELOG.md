# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- WP0: Cargo workspace (`anamn-core`, `anamn-cli`, `anamn-sync`)
  with hello/smoke stubs; `anamn --version` binary; `deny.toml` forbidding
  LLM provider crates; docs allowlist skeleton.

### Removed

- WP23: stdio MCP crate, `anamn mcp`, `docs/mcp.md`, and MCP setup snippets.
  Agents exec the CLI (`--json` / hooks).
