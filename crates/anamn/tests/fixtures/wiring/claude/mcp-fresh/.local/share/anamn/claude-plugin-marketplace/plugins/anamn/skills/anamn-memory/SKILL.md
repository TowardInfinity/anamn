---
name: anamn-memory
description: Long-term memory across sessions and agents, through the anamn CLI. Use it at the start of a task to recall what is known (`anamn --json context`), to look something up (`search`, `get`, `history`), and to keep a durable fact the user will want later — a preference, a convention, a quirk, a lesson learned (`remember`).
---

**Commands** (add `--json` for one envelope per call):

```sh
anamn search --since 1d --sort recent '*'
anamn search -- "words to find"
anamn remember --text "..." --facet preference
anamn supersede <id> --text "..."
anamn forget <id>
```

In order: what was saved lately, look something up, keep a durable fact,
replace a fact that changed, drop one (`--hard` erases it for good).

# anamn memory

<!-- Written by anamn's `setup` (install); its uninstall removes it. -->

anamn is the user's long-term memory, local and offline. Call it through
your shell tool; `--json` gives one envelope per call.

## When

- **Start of a task.** If the conversation holds no `<anamn-context>` block,
  recall first; if it does, that block is the recall already.

  ```sh
  anamn --json context --budget 2000 -- "what the task is about"
  ```

- **Looking something up.** Search, then read one memory or its versions.

  ```sh
  anamn --json search -- "release signing key"
  anamn --json get 01J0000000000000000000000
  anamn --json history 01J0000000000000000000000
  ```

- **A durable fact** — a preference, a convention, a quirk, a lesson
  learned. Never this turn's progress, never a secret.

  ```sh
  anamn --json remember --text "Deploys go out on weekday mornings" --facet preference
  anamn --json remember --text "The sync worker builds with wrangler 4" --facet tech --tag sync
  ```

  Common facets: `project` (the default), `preference`, `tech`, `global`,
  `idea`; any other name works too.

- **A fact that changed.** Replace it rather than adding a second one.

  ```sh
  anamn --json supersede 01J0000000000000000000000 --text "Deploys go out on Tuesdays"
  ```

## Output

Every `--json` call prints `{"ok": true, "schema": N, "data": ...}` or
`{"ok": false, "schema": N, "error": {"code": ..., "message": ...}}`.
Exit codes: 0 ok, 1 failure, 2 usage, 3 abstained (`context` found nothing
strong enough to pack — carry on without it).
