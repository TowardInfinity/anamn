// Written by `anamn setup --install omp`; `anamn setup --uninstall
// omp` removes it. Before each turn it asks the local anamn binary for
// the memory that fits the prompt and adds it to the run as a hidden
// message, using the documented `before_agent_start` return shape; when the run ends it
// hands the prompt and the reply to `anamn hook capture`, which keeps only
// what the user asked to last or corrected and serves it from the next turn
// (unless `[hooks] capture = false` in anamn's config.toml); after a tool
// call it asks `anamn hook cue` for a memory cued by that command, path or
// error and appends it to the tool's result (unless `[hooks] cue = false`);
// and when the session closes it starts `anamn hook settle` in the
// background.
// Nothing leaves the machine, and a missing store or key does nothing.
import { spawn, spawnSync } from "node:child_process";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const HARNESS = "omp";
const BUDGET = "1200";
// A tool result waits at most this long for its cue.
const CUE_TIMEOUT_MS = 1500;
// The most error text a failed call sends to `hook cue`.
const CUE_ERROR_CHARS = 4000;

function anamnEnv(): Record<string, string> {
  const env = { ...process.env } as Record<string, string>;
  env.PATH = `${process.env.HOME}/.local/bin:${process.env.PATH ?? ""}`;
  env.ANAMN_HARNESS = HARNESS;
  const session = process.env.PI_SESSION_ID ?? process.env.OMP_SESSION_ID ?? "";
  if (session) env.ANAMN_SESSION = session;
  return env;
}

function lastReply(messages: unknown): { role?: unknown; content?: unknown; stopReason?: unknown } | undefined {
  if (!Array.isArray(messages)) return undefined;
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i] as { role?: unknown; content?: unknown; stopReason?: unknown };
    if (m?.role === "assistant") return m;
  }
  return undefined;
}

function textOf(m: { content?: unknown } | undefined): string {
  if (!m) return "";
  if (typeof m.content === "string") return m.content.trim();
  if (!Array.isArray(m.content)) return "";
  return m.content
      .filter((b: { type?: unknown }) => b?.type === "text")
      .map((b: { text?: unknown }) => (typeof b.text === "string" ? b.text : ""))
      .join("\n")
      .trim();
}

type Msg = { role?: unknown; content?: unknown; stopReason?: unknown };

// The run's exchanges: the opening prompt first, then every other user message
// in `messages` (one steered in while the run was underway), each paired with
// the last assistant message before the next user message. The opening prompt
// is the user message whose text is the `before_agent_start` prompt, else the
// run's first message; it is sent once, with the prompt as the host gave it.
function turnsOf(messages: unknown, opening: string): { user: string; reply?: Msg }[] {
  const list = (Array.isArray(messages) ? messages : []) as Msg[];
  const isUser = (m: Msg | undefined) => m?.role === "user";
  let open = list.findIndex((m) => isUser(m) && textOf(m) === opening);
  if (open < 0 && isUser(list[0])) open = 0;
  const turns: { user: string; reply?: Msg }[] = [{ user: opening }];
  let current = turns[0];
  list.forEach((m, i) => {
    if (isUser(m) && i !== open) {
      current = { user: textOf(m) };
      if (current.user) turns.push(current);
    } else if (m?.role === "assistant") {
      current.reply = m;
    }
  });
  return turns;
}

export default function anamnRecall(pi: ExtensionAPI) {
  let lastPrompt = "";
  let ranTurn = false;
  // `hook cue` answered `cue off`: no more cue calls this session.
  let cueOff = false;
  // Recall rides in the transcript and is re-sent every turn, so a memory
  // already added this session is not added again. Whatever drops earlier
  // messages from the context (compaction, moving in the session tree, a
  // switch) forgets them too.
  let injected = new Set<string>();
  const forgetInjected = async () => {
    injected = new Set<string>();
  };
  pi.on("session_compact", forgetInjected);
  pi.on("session_tree", forgetInjected);
  pi.on("session_switch", forgetInjected);

  // A new or closed session has no turn in flight: a prompt left by a run
  // that never ended must not pair with a later run's reply.
  pi.on("session_start", async () => {
    lastPrompt = "";
    ranTurn = false;
    cueOff = false;
    injected = new Set<string>();
  });
  pi.on("session_shutdown", async (event) => {
    lastPrompt = "";
    // Settle (A4) once the session closes, if it ran a turn: maintenance
    // proposals (never applied) and a sync round, rate-limited per device.
    // A reload keeps the session going, so it does not settle.
    if ((event as { reason?: unknown })?.reason === "reload") return;
    if (!ranTurn || process.env.PI_SUBAGENT_CHILD === "1") return;
    ranTurn = false;
    try {
      const child = spawn("anamn", ["hook", "settle"], {
        env: anamnEnv(),
        stdio: "ignore",
        detached: true,
      });
      child.on("error", () => {});
      child.unref();
    } catch {}
  });

  pi.on("agent_end", async (event) => {
    ranTurn = true;
    if (!lastPrompt || process.env.PI_SUBAGENT_CHILD === "1") return;
    // A run omp will retry, or one that ended in an error, is not over:
    // the prompt waits for the run that finishes it. An aborted run is
    // dropped with its prompt.
    if ((event as { willContinue?: unknown }).willContinue === true) return;
    const reply = lastReply(event.messages);
    if (reply?.stopReason === "error") return;
    const opening = lastPrompt;
    lastPrompt = "";
    if (reply?.stopReason === "aborted") return;
    // The opening prompt, then each message steered into the run (#335), each
    // with the reply that followed it.
    for (const turn of turnsOf(event.messages, opening)) {
      try {
        const child = spawn("anamn", ["hook", "capture"], {
          env: anamnEnv(),
          stdio: ["pipe", "ignore", "ignore"],
          detached: true,
        });
        child.on("error", () => {});
        child.stdin?.on("error", () => {});
        child.stdin?.end(JSON.stringify({ user: turn.user, assistant: textOf(turn.reply) }));
        child.unref();
      } catch {}
    }
  });

  // Cue recall (A7): a memory cued by this call's command, path or error
  // is appended to its result, once per session. Anything but a quick
  // non-empty answer leaves the result as it was, and a `cue off` answer
  // stops asking until the next session.
  pi.on("tool_result", async (event, ctx) => {
    try {
      if (cueOff || process.env.PI_SUBAGENT_CHILD === "1" || event.parentToolCallId) return;
      if (!Array.isArray(event.content)) return;
      const input = (event.input ?? {}) as Record<string, unknown>;
      const payload: Record<string, unknown> = { tool: event.toolName, input };
      if (event.isError) payload.error = textOf(event).slice(0, CUE_ERROR_CHARS);
      const named = ["command", "path", "file_path", "paths"].some((k) => input[k] !== undefined);
      if (!named && payload.error === undefined) return;
      // The host process has no session env; the session manager knows it.
      const session = (ctx as { sessionManager?: { getSessionId?: () => unknown } })?.sessionManager?.getSessionId?.();
      if (typeof session === "string" && session) payload.session = session;
      const done = spawnSync("anamn", ["hook", "cue", "--json"], {
        encoding: "utf-8",
        env: anamnEnv(),
        input: JSON.stringify(payload),
        maxBuffer: 1024 * 1024,
        timeout: CUE_TIMEOUT_MS,
      });
      if (done.status !== 0 || !done.stdout) return;
      const data = JSON.parse(done.stdout)?.data;
      if (data?.reason === "cue off") {
        cueOff = true;
        return;
      }
      const bodies = (Array.isArray(data?.served) ? data.served : [])
        .map((s: { body?: unknown }) => (typeof s?.body === "string" ? s.body : ""))
        .filter((b: string) => b)
        .join("\n");
      if (!bodies) return;
      return {
        content: [...event.content, { type: "text" as const, text: `<anamn-cue>\n${bodies}\n</anamn-cue>` }],
        structuredContent: event.structuredContent,
      };
    } catch {
      return;
    }
  });

  pi.on("before_agent_start", async (event) => {
    const prompt = typeof event.prompt === "string" ? event.prompt.trim() : "";
    lastPrompt = prompt;
    if (!prompt) return;
    const done = spawnSync(
      "anamn",
      ["--json", "hook", "recall", "--budget", BUDGET, "--", prompt],
      { encoding: "utf-8", env: anamnEnv(), maxBuffer: 4 * 1024 * 1024, timeout: 10_000 },
    );
    const out = (done.stdout ?? "").trim();
    if (done.status !== 0 || !out) return;
    let memories = "";
    try {
      const items = JSON.parse(out)?.data?.items;
      if (!Array.isArray(items)) return;
      const fresh = items.filter(
        (i: { id?: unknown; body?: unknown }) =>
          typeof i?.id === "string" && typeof i?.body === "string" && !injected.has(i.id),
      );
      for (const i of fresh) injected.add(i.id);
      memories = fresh.map((i: { body: string }) => i.body).join("\n");
    } catch {
      // An anamn older than `hook recall --json` prints the bare bodies.
      memories = out;
    }
    if (!memories) return;
    // A hidden message beside the prompt, not a rewritten system prompt:
    // the block changes every turn, and the system prompt heads every
    // request, so changing it would miss the host's prompt cache each time.
    const content = `<anamn-context>\n${memories}\n</anamn-context>`;
    return { message: { customType: "anamn-context", content, display: false } };
  });
}
