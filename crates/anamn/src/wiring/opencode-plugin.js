// Written by `anamn setup --install {HARNESS}`; `anamn setup --uninstall
// {HARNESS}` removes it. opencode 2 loads it from its config directory's
// `plugin/`. For each prompt it asks the local anamn binary for the memory
// that fits and adds it to the system prompt of that turn (and of a
// compaction, so the summary keeps it); when a turn succeeds it hands the
// prompt and the reply to `anamn hook capture`, which keeps only what the
// user asked to last or corrected (unless `[hooks] capture = false` in
// anamn's config.toml); and once the session has been idle for a while, or
// opencode unloads the plugin, it starts `anamn hook settle` in the
// background. Nothing leaves the machine, and a missing store or key does
// nothing. Every failure is swallowed: a turn is never broken.
import { spawn } from "node:child_process";

const HARNESS = "{HARNESS}";
const BUDGET = "1200";
// A prompt waits at most this long for its recall.
const RECALL_TIMEOUT_MS = 10000;
// Settle starts this long after the last turn succeeded, if nothing ran since.
const IDLE_SETTLE_MS = 300000;

function anamnEnv(session) {
  const env = { ...process.env };
  env.PATH = `${process.env.HOME ?? ""}/.local/bin:${process.env.PATH ?? ""}`;
  env.ANAMN_HARNESS = HARNESS;
  // One opencode service hosts every session, so the session id travels
  // with each call rather than with the process.
  delete env.ANAMN_SESSION;
  if (session) env.ANAMN_SESSION = session;
  return env;
}

// Run `anamn <args>` and resolve with its stdout, or "" on any failure or
// timeout. Asynchronous: the one service hosts every session, so a slow
// recall must not stall the others.
function ask(args, session, timeoutMs) {
  return new Promise((resolve) => {
    let out = "";
    let done = false;
    let timer;
    const finish = (value) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      resolve(value);
    };
    let child;
    try {
      child = spawn("anamn", args, { env: anamnEnv(session), stdio: ["ignore", "pipe", "ignore"] });
    } catch {
      finish("");
      return;
    }
    timer = setTimeout(() => {
      try {
        child.kill();
      } catch {}
      finish("");
    }, timeoutMs);
    child.on("error", () => finish(""));
    child.stdout.on("data", (chunk) => {
      if (out.length < 4 * 1024 * 1024) out += chunk;
    });
    child.on("close", (code) => finish(code === 0 ? out.trim() : ""));
  });
}

// Start `anamn <args>` detached: the turn never waits on it.
function detach(args, session, input) {
  try {
    const child = spawn("anamn", args, {
      env: anamnEnv(session),
      stdio: [input === undefined ? "ignore" : "pipe", "ignore", "ignore"],
      detached: true,
    });
    child.on("error", () => {});
    if (input !== undefined) {
      child.stdin.on("error", () => {});
      child.stdin.end(input);
    }
    child.unref();
  } catch {}
}

async function recall(prompt, session) {
  const out = await ask(["--json", "hook", "recall", "--budget", BUDGET, "--", prompt], session, RECALL_TIMEOUT_MS);
  if (!out) return "";
  try {
    const items = JSON.parse(out)?.data?.items;
    if (!Array.isArray(items)) return "";
    return items
      .map((i) => (typeof i?.body === "string" ? i.body : ""))
      .filter((b) => b)
      .join("\n");
  } catch {
    // An anamn older than `hook recall --json` prints the bare bodies.
    return out;
  }
}

function userText(messages) {
  if (!Array.isArray(messages)) return "";
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i];
    if (m?.role !== "user" || !Array.isArray(m.content)) continue;
    const text = m.content
      .filter((p) => p?.type === "text" && typeof p.text === "string")
      .map((p) => p.text)
      .join("\n")
      .trim();
    if (text) return text;
  }
  return "";
}

export default {
  id: "anamn",
  async setup(ctx) {
    // Per session: the prompt a turn is answering, the memory recalled for
    // it, and the text blocks of the assistant message being written.
    const sessions = new Map();
    const stateOf = (id) => {
      let s = sessions.get(id);
      if (!s) {
        s = { prompt: "", memories: "", reply: { id: "", parts: [] } };
        sessions.set(id, s);
      }
      return s;
    };
    // A subagent's session has a parent; its turns are not the user's.
    const children = new Set();
    let ranTurn = false;
    let idle;

    const settle = () => {
      clearTimeout(idle);
      if (!ranTurn) return;
      ranTurn = false;
      detach(["hook", "settle"], "");
    };

    const block = (memories) => ({ type: "text", text: `<anamn-context>\n${memories}\n</anamn-context>` });

    await ctx.session.hook("prompt", async (event) => {
      try {
        const id = event?.sessionID;
        // The event stream may be a tick behind a child's first prompt.
        await new Promise((r) => setImmediate(r));
        if (!id || children.has(id)) return;
        const text = typeof event?.prompt?.text === "string" ? event.prompt.text.trim() : "";
        const s = stateOf(id);
        s.prompt = text;
        s.memories = text ? await recall(text, id) : "";
      } catch {}
    });

    await ctx.session.hook("context", (event) => {
      try {
        const memories = sessions.get(event?.sessionID)?.memories;
        if (memories && Array.isArray(event.system)) event.system.push(block(memories));
      } catch {}
    });

    await ctx.session.hook("compaction", async (event) => {
      try {
        const id = event?.sessionID;
        if (!id || children.has(id) || !Array.isArray(event.system)) return;
        const s = sessions.get(id);
        const memories = s?.memories || (await recall(s?.prompt || userText(event.messages), id));
        if (memories) event.system.push(block(memories));
      } catch {}
    });

    const abort = new AbortController();
    (async () => {
      try {
        for await (const event of ctx.event.subscribe({ signal: abort.signal })) {
          try {
            const data = event?.data ?? {};
            const id = data.sessionID;
            switch (event?.type) {
              case "session.created":
                if (id && data.parentID) children.add(id);
                break;
              case "session.deleted":
                if (id) {
                  sessions.delete(id);
                  children.delete(id);
                }
                break;
              case "session.execution.started":
                clearTimeout(idle);
                if (id) stateOf(id).reply = { id: "", parts: [] };
                break;
              case "session.text.ended": {
                if (!id || children.has(id) || typeof data.text !== "string") break;
                const s = stateOf(id);
                // Only the last assistant message of the turn is the reply;
                // tool output never arrives as a text block.
                if (s.reply.id !== data.assistantMessageID) s.reply = { id: data.assistantMessageID, parts: [] };
                s.reply.parts.push(data.text);
                break;
              }
              case "session.execution.succeeded": {
                if (!id || children.has(id)) break;
                const s = stateOf(id);
                ranTurn = true;
                clearTimeout(idle);
                idle = setTimeout(settle, IDLE_SETTLE_MS);
                idle.unref?.();
                const user = s.prompt;
                const assistant = s.reply.parts.join("\n").trim();
                s.prompt = "";
                s.memories = "";
                s.reply = { id: "", parts: [] };
                if (user) detach(["hook", "capture"], id, JSON.stringify({ user, assistant }));
                break;
              }
              case "session.execution.interrupted": {
                // An aborted run is dropped with its prompt; a failed one
                // keeps it for the run that finishes the work.
                const s = id ? sessions.get(id) : undefined;
                if (s) {
                  s.prompt = "";
                  s.memories = "";
                }
                break;
              }
              default:
                break;
            }
          } catch {}
        }
      } catch {}
    })();

    return () => {
      abort.abort();
      settle();
    };
  },
};
