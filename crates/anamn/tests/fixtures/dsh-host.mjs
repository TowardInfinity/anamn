// A fake dsh plugin host for tests/wiring.rs: loads the plugin the way dsh's
// cordis loader does (`name`, `inject`, `apply(ctx)`), with a stand-in
// `@deepseek-ai/dsh-llm` beside it, feeds it the `session/event`s, the
// `agent/pre-step` waterfall and the dispose a session goes through (shapes
// from dsh 0.2.0-rc.2's own types) and prints what the plugin did as JSON.
//
// usage: node dsh-host.mjs <index.js> <calls-dir> <mode>
// The fake `anamn` writes one file per call into <calls-dir>; the driver
// polls that directory instead of sleeping.
//   full   - recalls, captures, an injected message, an interrupted reply,
//            an aborted turn, a subagent's session, a rejected step, dispose
//   nopath - one turn with no anamn anywhere on PATH
//   idle   - one turn, an aborted step, the idle settle, then dispose
//            (which settles no more)
import fs from "node:fs";
import path from "node:path";

const [, , pluginPath, callsDir, mode] = process.argv;

// dsh resolves its own packages for a plugin; here a stand-in sits in the
// profile's node_modules, beside the plugin.
const llm = path.join(path.dirname(pluginPath), "..", "@deepseek-ai", "dsh-llm");
fs.mkdirSync(llm, { recursive: true });
fs.writeFileSync(
  path.join(llm, "package.json"),
  JSON.stringify({ name: "@deepseek-ai/dsh-llm", type: "module", main: "./index.js" }),
);
fs.writeFileSync(
  path.join(llm, "index.js"),
  "let n = 0;\nexport function createUserMessage(input) {\n  return Object.freeze({ id: `msg-${++n}`, role: 'user', ...input });\n}\n",
);

// The plugin reads its idle window when it loads.
if (mode === "idle") process.env.ANAMN_DSH_IDLE_MS = "100";
const mod = await import(pluginPath);
const handlers = {};
const effects = [];
const ctx = {
  on(name, fn) {
    (handlers[name] ??= []).push(fn);
    return () => {};
  },
  effect(fn) {
    effects.push(fn());
  },
};
mod.apply(ctx, {});

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const count = () => fs.readdirSync(callsDir).length;
// Wait until `n` calls have landed (or a few seconds pass).
const calls = async (n) => {
  for (let i = 0; i < 300 && count() < n; i++) await sleep(20);
};

const root = { header: { id: "s-root", cwd: "/work" } };
const child = { header: { id: "s-child", cwd: "/work", origin: "subagent", parentSession: "s-root" } };
const agentOf = (session) => ({ session });
const text = (t) => [{ type: "text", text: t }];
const human = (t) => ({ id: `h-${t}`, role: "user", content: text(t), source: { kind: "user" } });
const injected = (t) => ({ id: `i-${t}`, role: "user", content: text(t), source: { kind: "agent-instructions" } });

let seq = 0;
const event = async (session, type, data) => {
  for (const fn of handlers["session/event"] ?? []) fn(session, { type, seq: seq++, time: Date.now(), data });
  await sleep(5);
};
// One step's waterfall: the plugin's listener wraps a `next` that enters the
// step with `messages` (or rejects it), and the driver reports what entered.
const step = async (session, turn, messages, downstream = "enter", abort = false) => {
  const fns = handlers["agent/pre-step"] ?? [];
  const control = new AbortController();
  if (abort) control.abort();
  const next = async () => (downstream === "enter" ? { kind: "enter", messages: [...messages] } : { kind: "reject" });
  const run = fns.reduceRight(
    (inner, fn) => () => fn({ agent: agentOf(session), messages, turn, signal: control.signal }, inner),
    next,
  );
  const result = await run();
  if (result.kind !== "enter") return result.kind;
  return result.messages.slice(messages.length).map((m) => ({
    source: m.source?.kind,
    text: m.content.map((b) => b.text).join(""),
  }));
};
const reply = (turn, t, extra = {}) => ({
  turn,
  step: 0,
  message: { id: `a-${t}`, role: "assistant", content: text(t), source: { kind: "model" } },
  stream: [],
  ...extra,
});

const out = { name: mod.name, inject: mod.inject, listens: Object.keys(handlers).sort() };

if (mode === "full") {
  // Turn 1: a human prompt, a steer, a reply that thinks aloud, then the answer.
  await event(root, "turn/start", { turn: 1 });
  await event(root, "user/message", human("how do I deploy"));
  out.firstStep = await step(root, 1, [human("how do I deploy")]);
  // A later step of the same turn carries no prompt: no second recall.
  out.toolStep = await step(root, 1, []);
  // The user steers mid-turn: the turn's prompt is still the first one.
  await event(root, "user/message", human("and staging"));
  await event(root, "assistant/message", reply(1, "let me look"));
  await event(root, "assistant/message", reply(1, "first reply"));
  await event(root, "turn/end", { turn: 1, reason: { kind: "completed" } });

  // Turn 2: injected context first (AGENTS.md, a skill), then the prompt; a
  // step with only injected context recalls nothing; an interrupted reply
  // after the answer is not the answer.
  await event(root, "turn/start", { turn: 2 });
  await event(root, "user/message", injected("AGENTS.md says hi"));
  out.injectedStep = await step(root, 2, [injected("AGENTS.md says hi")]);
  await event(root, "user/message", human("run two"));
  out.secondStep = await step(root, 2, [human("run two")]);
  await event(root, "assistant/message", reply(2, "reply two"));
  await event(root, "assistant/message", reply(2, "half a", { interrupted: true }));
  await event(root, "turn/end", { turn: 2, reason: { kind: "completed" } });

  // Turn 3: aborted, so not captured; its step was rejected downstream.
  await event(root, "turn/start", { turn: 3 });
  await event(root, "user/message", human("dropped prompt"));
  out.rejectedStep = await step(root, 3, [human("dropped prompt")], "reject");
  await event(root, "assistant/message", reply(3, "never mind"));
  await event(root, "turn/end", { turn: 3, reason: { kind: "aborted", reason: { kind: "user" } } });

  // A subagent's session: neither recalled nor captured.
  await event(child, "turn/start", { turn: 1 });
  await event(child, "user/message", human("child task"));
  out.childStep = await step(child, 1, [human("child task")]);
  await event(child, "assistant/message", reply(1, "child reply"));
  await event(child, "turn/end", { turn: 1, reason: { kind: "completed" } });

  // recalls: deploy, run two, dropped; captures: turns 1 and 2
  await calls(5);
  await sleep(300);
  for (const dispose of effects) await dispose?.();
  await calls(6);
} else if (mode === "idle") {
  await event(root, "turn/start", { turn: 1 });
  await event(root, "user/message", human("how do I deploy"));
  out.firstStep = await step(root, 1, [human("how do I deploy")]);
  await event(root, "assistant/message", reply(1, "final answer"));
  await event(root, "turn/end", { turn: 1, reason: { kind: "completed" } });
  // The user aborts the next step: it enters without waiting on its recall.
  out.abortedStep = await step(root, 2, [human("never mind")], "enter", true);
  // two recalls, a capture, then the idle settle
  await calls(4);
  await sleep(300);
  out.beforeDispose = count();
  for (const dispose of effects) await dispose?.();
  await sleep(300);
} else {
  await event(root, "turn/start", { turn: 1 });
  await event(root, "user/message", human("how do I deploy"));
  out.firstStep = await step(root, 1, [human("how do I deploy")]);
  await event(root, "assistant/message", reply(1, "final answer"));
  await event(root, "turn/end", { turn: 1, reason: { kind: "completed" } });
  await sleep(500);
  for (const dispose of effects) await dispose?.();
}
await sleep(100);
out.calls = count();
console.log(JSON.stringify(out));
process.exit(0);
