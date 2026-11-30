// Managed by Agenturm. Export structural spans for completed Pi agent turns.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";


export default function tracing(pi: ExtensionAPI) {
  let started: number | undefined;
  pi.on("agent_start", () => { started = Date.now(); });
  pi.on("agent_end", async (_event, ctx) => {
    if (started === undefined) return;
    const start = started;
    started = undefined;
    await exportSpan("pi", "agent.run", ctx.sessionManager.getSessionId(), start);
  });
}
