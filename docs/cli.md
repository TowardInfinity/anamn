# anamn CLI reference (stable)

> WP0: only `--version`, `--help`, and `--status` exist. The v1 command
> tree below is the stable contract; unlisted commands do not exist yet.

## Global

```text
anamn --version
anamn --help
anamn --status        # WP0 smoke: prints core status line
```

## v1 command tree (planned, WP1+)

```text
anamn remember --text ... [--facet f]... [--json]
anamn get <id>
anamn search <query>
anamn context --budget 4000 <question>
anamn history <id>
anamn supersede <old> --text ...
anamn resolve <conflict> --prefer <id>
anamn export [--plaintext --confirm]
anamn import <path>
anamn doctor
anamn setup --dry-run [--claude|--codex|--opencode|--omp|--pi|--agy|--mcp]
anamn sync status|on|off|now
anamn device enroll-request|fingerprint
anamn key rekey
```

## JSON envelope (v1)

`{ "ok", "schema": 1, "data" | "error": { "code", "message" } }`.
Exit codes: 0 ok, 2 usage, 1 failure.
