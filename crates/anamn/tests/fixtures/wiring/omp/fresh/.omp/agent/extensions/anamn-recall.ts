// Written by `anamn setup --install omp`; `anamn setup --uninstall
// omp` removes it. Before each turn it asks the local anamn binary for
// the memory that fits the prompt and appends it to the system prompt, using
// the documented `before_agent_start` return shape; when the run ends it
// hands the prompt and the reply to `anamn hook capture`, which keeps only
// what the user asked to last or corrected, quarantined until promoted.
// Nothing leaves the machine, and a missing store or key does nothing.
import { spawn, spawnSync } from "node:child_process";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const HARNESS = "omp";
const BUDGET = "1200";

function anamnEnv(): Record<string, string> {
  const env = { ...process.env } as Record<string, string>;
  env.PATH = `${process.env.HOME}/.local/bin:${process.env.PATH ?? ""}`;
  env.ANAMN_HARNESS = HARNESS;
  const session = process.env.PI_SESSION_ID ?? process.env.OMP_SESSION_ID ?? "";
  if (session) env.ANAMN_SESSION = session;
  return env;
}

function replyOf(messages: unknown): string {
  if (!Array.isArray(messages)) return "";
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i] as { role?: unknown; content?: unknown };
    if (m?.role !== "assistant") continue;
    if (typeof m.content === "string") return m.content.trim();
    if (!Array.isArray(m.content)) return "";
    return m.content
      .filter((b: { type?: unknown }) => b?.type === "text")
      .map((b: { text?: unknown }) => (typeof b.text === "string" ? b.text : ""))
      .join("\n")
      .trim();
  }
  return "";
}

export default function anamnRecall(pi: ExtensionAPI) {
  let lastPrompt = "";

  pi.on("agent_end", async (event) => {
    const user = lastPrompt;
    lastPrompt = "";
    if (!user || process.env.PI_SUBAGENT_CHILD === "1") return;
    if ((event as { willContinue?: unknown }).willContinue === true) return;
    try {
      const child = spawn("anamn", ["hook", "capture"], {
        env: anamnEnv(),
        stdio: ["pipe", "ignore", "ignore"],
        detached: true,
      });
      child.on("error", () => {});
      child.stdin?.on("error", () => {});
      child.stdin?.end(JSON.stringify({ user, assistant: replyOf(event.messages) }));
      child.unref();
    } catch {}
  });

  pi.on("before_agent_start", async (event) => {
    const prompt = typeof event.prompt === "string" ? event.prompt.trim() : "";
    lastPrompt = prompt;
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
