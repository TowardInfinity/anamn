//! The harness descriptors: where each harness keeps its config, which entry
//! wires anamn, and the file anamn owns beside it.
//!
//! Every descriptor is evidence-backed rather than guessed. The evidence for
//! each one is named in its comment, and a shape that could not be verified
//! was left out rather than invented (see the "snippet only" note on
//! opencode's hook surface below).
//!
//! Adding the next harness is adding one `Harness` here — its files and the
//! config entries that name them — and its fixture pair under
//! `crates/anamn/tests/fixtures/wiring/`. Nothing in the installer, the
//! record, or the doctor report changes.

use super::{ConfigEntry, Format, Harness, OwnedFile, Step, Value, Wiring};

/// Hermes Agent — **evidence:** its own hooks documentation, read on this
/// machine at `~/.hermes/hermes-agent/website/docs/user-guide/features/hooks.md`
/// ("Shell Hooks": declared in the profile's `config.yaml` under a top-level
/// `hooks:` block, a list of `command:` entries per event, run in CLI,
/// Gateway, Desktop and TUI sessions; the JSON payload arrives on **stdin**
/// and `{"context": "..."}` on **stdout** is injected into the next LLM turn,
/// which the doc names as the Claude-Code `UserPromptSubmit` equivalent). The
/// script lives under `~/.hermes/agent-hooks/` by the doc's own convention,
/// and the owner's live `~/.hermes/config.yaml` confirms the profile root and
/// the YAML shape.
pub static HERMES: Harness = Harness {
    name: "hermes",
    root_env: Some("HERMES_HOME"),
    root: ".hermes",
    steps: &[
        Step::File(OwnedFile {
            path: "agent-hooks/anamn-recall.py",
            body: HERMES_SCRIPT,
            executable: true,
        }),
        Step::Entry(ConfigEntry {
            config: "config.yaml",
            format: Format::Yaml,
            wiring: Wiring::Nested {
                key: "hooks",
                nested: "pre_llm_call",
                item_key: "command",
            },
            value: Value::AbsPath("agent-hooks/anamn-recall.py"),
            fresh: "hooks:\n  pre_llm_call:\n    - command: \"{ITEM}\"\n",
        }),
    ],
    note: "Hermes asks for consent the first time it runs a new (event, command) \
           pair: approve it in the session, or export HERMES_ACCEPT_HOOKS=1 for \
           non-interactive runs.",
};

/// pi — **evidence:** the installed pi package's own docs, read on this
/// machine at `~/.pi/agent/install/releases/1.1.0/node_modules/@earendil-works/pi-coding-agent/docs/`:
/// `configuration.md` lists `<agent-dir>/settings.json` (with
/// `PI_CODING_AGENT_DIR` moving `<agent-dir>`, default `~/.pi/agent`) and
/// `<agent-dir>/extensions/` as the user extensions directory, and
/// `settings.md` documents the `extensions` resource array;
/// `extensions.md` documents a default-export factory taking `ExtensionAPI`,
/// and that returning `systemPrompt` from `before_agent_start` replaces the
/// run's system prompt. The owner's live `~/.pi/agent/extensions/anamn.ts`
/// (a hand-written version of this wiring, symlinked into omp as well) is the
/// working precedent the payload follows.
pub static PI: Harness = Harness {
    name: "pi",
    root_env: Some("PI_CODING_AGENT_DIR"),
    root: ".pi/agent",
    steps: &[
        Step::File(OwnedFile {
            path: "extensions/anamn-recall.ts",
            body: EXTENSION_TS,
            executable: false,
        }),
        Step::Entry(ConfigEntry {
            config: "settings.json",
            format: Format::Json,
            wiring: Wiring::List("extensions"),
            value: Value::AbsPath("extensions/anamn-recall.ts"),
            fresh: "{\n  \"extensions\": [\n    \"{ITEM}\"\n  ]\n}\n",
        }),
        Step::Entry(MCP_SERVER),
    ],
    note: "Restart pi (or run /reload) to load the extension and the anamn MCP server.",
};

/// omp — **evidence:** omp's own extension docs, read on this machine
/// (`omp://extension-loading.md`, `omp://extensions.md`,
/// `omp://hooks.md`): the user directory is the active agent directory's
/// `extensions/` (default `~/.omp/agent/extensions`, moved by
/// `PI_CODING_AGENT_DIR`), `extensions:` in `~/.omp/agent/config.yml` is the
/// configured-path list, and the loader rewrites legacy
/// `@earendil-works/*` specifiers onto its own bundled copies — which is why
/// the same payload file serves both pi and omp, exactly as the owner's live
/// `~/.omp/agent/extensions/anamn.ts` symlink does.
pub static OMP: Harness = Harness {
    name: "omp",
    root_env: Some("PI_CODING_AGENT_DIR"),
    root: ".omp/agent",
    steps: &[
        Step::File(OwnedFile {
            path: "extensions/anamn-recall.ts",
            body: EXTENSION_TS,
            executable: false,
        }),
        Step::Entry(ConfigEntry {
            config: "config.yml",
            format: Format::Yaml,
            wiring: Wiring::List("extensions"),
            value: Value::AbsPath("extensions/anamn-recall.ts"),
            fresh: "extensions:\n  - \"{ITEM}\"\n",
        }),
        Step::Entry(MCP_SERVER),
    ],
    note: "Restart omp (or run /reload) to load the extension and the anamn MCP server.",
};

/// The `anamn mcp` server, for a harness that reads `mcpServers` from an
/// `mcp.json` of its own under its root (#291) — **evidence:** pi's
/// `docs/mcp.md` (user servers in `~/.pi/agent/mcp.json`; "Stdio servers use
/// `command`, `args`, `env`, and `cwd`") and omp's own `mcp-schema.json`,
/// which the owner's live `~/.omp/agent/mcp.json` names as its `$schema`
/// (`stdioServer` takes `command`, `args` and `env`). `anamn mcp` runs the CLI
/// as a child, so `ANAMN_HARNESS` attributes what the model remembers. Being
/// a file of its own there, it is the only anamn entry in it.
const MCP_SERVER: ConfigEntry = ConfigEntry {
    config: "mcp.json",
    format: Format::Json,
    wiring: Wiring::Member(&["mcpServers"]),
    value: Value::Json(
        r#"{"command": "anamn", "args": ["mcp"], "env": {"ANAMN_HARNESS": "{HARNESS}"}}"#,
    ),
    fresh: "{\n  \"mcpServers\": {\n    \"anamn\": {ITEM}\n  }\n}\n",
};

/// opencode — **evidence:** the owner's live
/// `~/.config/opencode/opencode.json` (JSONC, with the comment "Deterministic
/// memory instructions, loaded every session. Resolved relative to this
/// file's directory"), which is exactly the `instructions` list this
/// descriptor appends to. The MCP server goes in the same file (#293):
/// opencode 2.0.26's own `opencode mcp add --global` writes a local server
/// as `mcp.servers.<name>` with `type: "local"`, `command` as the whole argv
/// and `environment`, and `opencode mcp list` in a throwaway config dir showed
/// exactly the member below as connected. That command also reformats the
/// rest of the file, which is why anamn splices the member instead.
///
/// Do **not** guess a hook here. opencode's local plugin files load from the
/// config dir's `plugin/` and `plugins/` (the owner's live `secretgate.js`,
/// `herdr-agent-state.js`; the binary's own diagnostic text names those
/// directories), but the module contract disagrees with itself in this
/// version: the installed `@opencode-ai/plugin` 1.18.1 types say a plugin is
/// `async (input) => Hooks`, while the working `secretgate.js` exports
/// `{ id, setup }`. Wiring a hook on a shape we cannot verify would be a
/// guess, so opencode gets the documented instruction-list wiring and a hook
/// waits for a verified contract.
pub static OPENCODE: Harness = Harness {
    name: "opencode",
    root_env: Some("XDG_CONFIG_HOME"),
    root: ".config",
    steps: &[
        Step::File(OwnedFile {
            path: "opencode/anamn-recall.md",
            body: OPENCODE_MD,
            executable: false,
        }),
        Step::Entry(ConfigEntry {
            config: "opencode/opencode.json",
            format: Format::Jsonc,
            wiring: Wiring::List("instructions"),
            value: Value::FileName("opencode/anamn-recall.md"),
            fresh: "{\n  \"instructions\": [\n    \"{ITEM}\"\n  ]\n}\n",
        }),
        Step::Entry(ConfigEntry {
            config: "opencode/opencode.json",
            format: Format::Jsonc,
            wiring: Wiring::Member(&["mcp", "servers"]),
            value: Value::Json(
                r#"{"type": "local", "command": ["anamn", "mcp"], "environment": {"ANAMN_HARNESS": "{HARNESS}"}}"#,
            ),
            fresh: "{\n  \"mcp\": {\n    \"servers\": {\n      \"anamn\": {ITEM}\n    }\n  }\n}\n",
        }),
    ],
    note: "Restart opencode to load the instructions and the anamn MCP server.",
};

/// Hermes' `pre_llm_call` hook: the documented JSON wire protocol, in the
/// standard library only (no `jq`, no third-party import), and a silent `{}`
/// on every failure so a turn is never broken.
const HERMES_SCRIPT: &str = r#"#!/usr/bin/env python3
# Written by `anamn setup --install hermes`; `anamn setup --uninstall hermes`
# removes it. Hermes runs this on every pre_llm_call: the hook payload arrives
# as JSON on stdin and {"context": "..."} on stdout is injected into the next
# turn (Hermes "Shell Hooks"). Any failure prints {} so a turn never breaks.
import json
import os
import subprocess
import sys

BUDGET = "1200"


def prompt_of(payload):
    extra = payload.get("extra")
    if isinstance(extra, dict):
        for key in ("user_message", "prompt", "message"):
            value = extra.get(key)
            if isinstance(value, str) and value.strip():
                return value.strip()
    value = payload.get("message")
    return value.strip() if isinstance(value, str) else ""


def main():
    try:
        payload = json.load(sys.stdin)
    except Exception:
        payload = {}
    if not isinstance(payload, dict):
        payload = {}
    prompt = prompt_of(payload)
    if not prompt:
        print("{}")
        return
    env = dict(os.environ)
    env["ANAMN_HARNESS"] = "hermes"
    session = payload.get("session_id")
    if isinstance(session, str) and session:
        env["ANAMN_SESSION"] = session
    try:
        done = subprocess.run(
            ["anamn", "hook", "recall", "--budget", BUDGET, "--", prompt],
            capture_output=True,
            text=True,
            timeout=10,
            env=env,
        )
    except Exception:
        print("{}")
        return
    context = done.stdout.strip() if done.returncode == 0 else ""
    print(json.dumps({"context": context}) if context else "{}")


if __name__ == "__main__":
    main()
"#;

/// The pi/omp extension: `before_agent_start` returns the run's system prompt
/// with anamn's packed memory appended: as one more block on omp, whose
/// prompt is a `string[]`, and as text on pi, whose prompt is a string
/// (#287). `{HARNESS}` is replaced with the harness name, so one payload
/// serves both (the loader maps the `@earendil-works/*` specifier onto the
/// host's own copy).
const EXTENSION_TS: &str = r#"// Written by `anamn setup --install {HARNESS}`; `anamn setup --uninstall
// {HARNESS}` removes it. Before each turn it asks the local anamn binary for
// the memory that fits the prompt and appends it to the system prompt, using
// the documented `before_agent_start` return shape. Nothing leaves the
// machine, and a missing store or key injects nothing.
import { spawnSync } from "node:child_process";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const HARNESS = "{HARNESS}";
const BUDGET = "1200";

function anamnEnv(): Record<string, string> {
  const env = { ...process.env } as Record<string, string>;
  env.PATH = `${process.env.HOME}/.local/bin:${process.env.PATH ?? ""}`;
  env.ANAMN_HARNESS = HARNESS;
  const session = process.env.PI_SESSION_ID ?? process.env.OMP_SESSION_ID ?? "";
  if (session) env.ANAMN_SESSION = session;
  return env;
}

export default function anamnRecall(pi: ExtensionAPI) {
  pi.on("before_agent_start", async (event) => {
    const prompt = typeof event.prompt === "string" ? event.prompt.trim() : "";
    if (!prompt) return;
    const done = spawnSync(
      "anamn",
      ["hook", "recall", "--budget", BUDGET, "--", prompt],
      { encoding: "utf-8", env: anamnEnv(), maxBuffer: 4 * 1024 * 1024, timeout: 10_000 },
    );
    const memories = (done.stdout ?? "").trim();
    if (done.status !== 0 || !memories) return;
    const block = `<anamn-context>\n${memories}\n</anamn-context>`;
    // omp passes the prompt as blocks (string[]), pi as one string.
    const systemPrompt: unknown = event.systemPrompt;
    if (Array.isArray(systemPrompt)) return { systemPrompt: [...systemPrompt, block] };
    if (typeof systemPrompt !== "string") return;
    return { systemPrompt: `${systemPrompt}\n\n${block}` };
  });
}
"#;

/// opencode reads this file every session (its `instructions` list). It tells
/// the model when a question is about memory, because the config's own key
/// cannot run a hook (see the descriptor's note).
const OPENCODE_MD: &str = r#"<!-- Written by `anamn setup --install opencode`; `anamn setup --uninstall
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
"#;
