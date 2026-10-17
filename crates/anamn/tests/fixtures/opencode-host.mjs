// A fake opencode 2 plugin host for tests/wiring.rs: loads the plugin the way
// opencode does (`export default { id, setup(ctx) }`), keeps the hooks it
// registers, feeds it the events a session emits (shapes captured from
// opencode 2.0.26's own event stream) and prints what the hooks did as JSON.
const [, , pluginPath] = process.argv;
const mod = await import(pluginPath);

const hooks = {};
const queue = [];
let wake = null;
const emit = (type, data) => {
  queue.push({ type, data });
  wake?.();
};
const ctx = {
  session: {
    hook: async (name, fn) => {
      hooks[name] = fn;
      return { dispose() {} };
    },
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
const out = { id: mod.default.id };

const dispose = await mod.default.setup(ctx);
out.hooks = Object.keys(hooks).sort();
out.disposable = typeof dispose === "function";

const turn = async (sessionID, text) => {
  await hooks.prompt({ sessionID, prompt: { text, files: [] }, delivery: "steer" });
  const event = { sessionID, system: [{ type: "text", text: "base" }] };
  await hooks.context(event);
  return event.system.map((p) => p.text);
};

emit("session.created", { sessionID: "ses_root" });
emit("session.created", { sessionID: "ses_child", parentID: "ses_root" });
await sleep(50);

out.rootSystem = await turn("ses_root", "how do I deploy");
out.childSystem = await turn("ses_child", "subagent task");

// A turn with two assistant messages: only the last one is the reply.
emit("session.execution.started", { sessionID: "ses_root" });
emit("session.text.ended", { sessionID: "ses_root", assistantMessageID: "a1", ordinal: 0, text: "thinking aloud" });
emit("session.text.ended", { sessionID: "ses_root", assistantMessageID: "a2", ordinal: 0, text: "final answer" });
emit("session.execution.succeeded", { sessionID: "ses_root" });
emit("session.execution.started", { sessionID: "ses_child" });
emit("session.text.ended", { sessionID: "ses_child", assistantMessageID: "c1", ordinal: 0, text: "child reply" });
emit("session.execution.succeeded", { sessionID: "ses_child" });
await sleep(400);

// A compaction gets the memory for the last user message.
const compaction = {
  sessionID: "ses_root",
  system: [],
  messages: [{ role: "user", content: [{ type: "text", text: "how do I deploy" }] }],
};
await hooks.compaction(compaction);
out.compactionSystem = compaction.system.map((p) => p.text);

// An interrupted turn is dropped with its prompt: nothing is captured.
await turn("ses_root", "dropped prompt");
emit("session.execution.started", { sessionID: "ses_root" });
emit("session.execution.interrupted", { sessionID: "ses_root", reason: "user" });
emit("session.execution.succeeded", { sessionID: "ses_root" });
await sleep(400);

dispose();
await sleep(500);
console.log(JSON.stringify(out));
process.exit(0);
