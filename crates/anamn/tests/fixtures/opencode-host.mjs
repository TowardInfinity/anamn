// A fake opencode 2 plugin host for tests/wiring.rs: loads the plugin the way
// opencode does (`export default { id, setup(ctx) }`), keeps the hooks it
// registers, feeds it the events a session emits (shapes captured from
// opencode 2.0.26's own event stream) and prints what the hooks did as JSON.
//
// usage: node opencode-host.mjs <plugin.js> <calls-dir> <mode>
// The fake `anamn` writes one file per call into <calls-dir>; the driver
// polls that directory instead of sleeping.
//   full   - steer, queue, a child, interrupted and failed runs, compaction
//   idle   - one run, then waits for the idle settle (the plugin is never unloaded)
//   nopath - one run with no anamn anywhere on PATH
import fs from "node:fs";

const [, , pluginPath, callsDir, mode] = process.argv;
const mod = await import(pluginPath);

const hooks = {};
const queue = [];
let wake = null;
// Emit, then let the plugin's event loop take it before the next step.
const emit = async (type, data) => {
  queue.push({ type, data });
  wake?.();
  await new Promise((r) => setTimeout(r, 15));
};
const ctx = {
  session: {
    hook: async (name, fn) => {
      hooks[name] = fn;
      return { dispose() {} };
    },
    // A session this driver never announced, whose parent opencode knows.
    get: async ({ sessionID }) => (sessionID === "ses_hidden" ? { id: sessionID, parentID: "ses_root" } : { id: sessionID }),
  },
  event: {
    subscribe: ({ signal }) => ({
      [Symbol.asyncIterator]: () => ({
        next: async () => {
          while (!queue.length) {
            if (signal.aborted) return { done: true, value: undefined };
            await new Promise((r) => {
              wake = r;
              signal.addEventListener("abort", r, { once: true });
            });
          }
          return { done: false, value: queue.shift() };
        },
      }),
    }),
  },
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
// Wait until the fake anamn has been run `n` times, or give up after 10 s.
const calls = async (n) => {
  for (let i = 0; i < 200; i++) {
    if (fs.readdirSync(callsDir).length >= n) return;
    await sleep(50);
  }
};
const out = { id: mod.default.id };

const dispose = await mod.default.setup(ctx);
out.hooks = Object.keys(hooks).sort();
out.disposable = typeof dispose === "function";

const prompt = (sessionID, text, extra = {}) =>
  hooks.prompt({ sessionID, messageID: `m_${text}`, prompt: { text, files: [] }, delivery: "steer", ...extra });
const system = async (sessionID) => {
  const event = { sessionID, system: [{ type: "text", text: "base" }] };
  await hooks.context(event);
  return event.system.map((p) => p.text);
};
const text = (sessionID, assistantMessageID, t) =>
  emit("session.text.ended", { sessionID, assistantMessageID, ordinal: 0, text: t });
const started = (s) => emit("session.execution.started", { sessionID: s });
const succeeded = (s) => emit("session.execution.succeeded", { sessionID: s });

if (mode === "full") {
  await emit("session.created", { sessionID: "ses_root" });
  await emit("session.created", { sessionID: "ses_child", parentID: "ses_root" });
  await sleep(50);

  // A run with a message steered into it: the first prompt keeps the run's
  // memory, the steered one is captured with the reply that follows it.
  await prompt("ses_root", "how do I deploy");
  out.rootSystem = await system("ses_root");
  await started("ses_root");
  await text("ses_root", "a0", "thinking aloud");
  await text("ses_root", "a1", "first reply");
  await prompt("ses_root", "also staging", { delivery: "steer" });
  await emit("session.inbox.delivered", { sessionID: "ses_root", inboxID: "m_also staging" });
  await text("ses_root", "a2", "steered reply");
  out.steerSystem = await system("ses_root");
  await succeeded("ses_root");
  await calls(3);
  out.afterRunSystem = await system("ses_root");

  // A compaction gets the memory for the last user message.
  const compaction = {
    sessionID: "ses_root",
    system: [],
    messages: [{ role: "user", content: [{ type: "text", text: "how do I deploy" }] }],
  };
  await hooks.compaction(compaction);
  out.compactionSystem = compaction.system.map((p) => p.text);
  await calls(4);

  // A prompt queued behind a running one waits for the run it starts.
  await prompt("ses_root", "run two");
  await started("ses_root");
  await prompt("ses_root", "queued one", { delivery: "queue" });
  await text("ses_root", "b1", "reply two");
  await succeeded("ses_root");
  await started("ses_root");
  out.queuedSystem = await system("ses_root");
  await text("ses_root", "b2", "queued reply");
  await succeeded("ses_root");
  await calls(8);

  // Subagents: one announced with a parent, one found through `session.get`.
  await prompt("ses_child", "subagent task");
  out.childSystem = await system("ses_child");
  await prompt("ses_hidden", "hidden subagent task");
  out.hiddenSystem = await system("ses_hidden");
  await started("ses_child");
  await text("ses_child", "c1", "child reply");
  await succeeded("ses_child");
  await started("ses_hidden");
  await text("ses_hidden", "h1", "hidden reply");
  await succeeded("ses_hidden");

  // An interrupted run and a failed one are dropped with their prompts.
  await prompt("ses_root", "dropped prompt");
  await started("ses_root");
  await text("ses_root", "d1", "half a reply");
  await emit("session.execution.interrupted", { sessionID: "ses_root", reason: "user" });
  await prompt("ses_root", "failed prompt");
  await started("ses_root");
  await emit("session.execution.failed", { sessionID: "ses_root", error: {} });
  await calls(10);
  await sleep(300);

  dispose();
  await calls(11);
} else {
  await prompt("ses_root", "how do I deploy");
  out.rootSystem = await system("ses_root");
  await started("ses_root");
  await text("ses_root", "a1", "final answer");
  await succeeded("ses_root");
  if (mode === "idle") {
    // recall, capture, and the settle the idle timer starts
    await calls(3);
  } else {
    await sleep(500);
    dispose();
  }
}
await sleep(100);
out.calls = fs.readdirSync(callsDir).length;
console.log(JSON.stringify(out));
process.exit(0);
