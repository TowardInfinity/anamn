// Written by `anamn setup --install omp`; `anamn setup --uninstall
// omp` removes it. Before each turn it asks the local anamn binary for
// the memory that fits the prompt and appends it to the system prompt, using
// the documented `before_agent_start` return shape. Nothing leaves the
// machine, and a missing store or key injects nothing.
import { spawnSync } from "node:child_process";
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
