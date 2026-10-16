<!-- Written by `anamn setup --install opencode`; `anamn setup --uninstall
     opencode` removes it. Loaded by opencode's `instructions` list. -->

# anamn memory

This machine keeps durable memory in anamn: local, encrypted, no account, no
network call of its own.

- When a task depends on a past decision, a convention, a preference, or a
  quirk of this machine, ask anamn before planning:
  `anamn context --budget 2000 -- "<task>"` (`--json` for the envelope).
- When a durable fact appears — a decision, a convention, a preference, or a
  non-obvious cause — store it:
  `anamn remember --text "<fact>" --facet project`
  (`--facet preference|convention|tech` as appropriate).
- Never store chatter, progress notes, or a secret's value.
- `anamn search -- "<terms>"` finds one memory; `anamn get <id>` prints it.
