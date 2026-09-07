# anamn MCP setup (stable)

> WP0: stub crate only. The stdio MCP server lands in WP5 and wraps the
> same core functions as the CLI.

- Transport: stdio.
- Versioned JSON envelope, same as `--json`: `{ "ok", "schema": 1, ... }`.
- No network and no LLM/embedding keys required for local operations.

Setup helpers (`anamn setup --dry-run`) land in WP5; `--dry-run` writes
nothing.
