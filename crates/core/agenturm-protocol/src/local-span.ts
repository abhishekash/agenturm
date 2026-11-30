import { randomBytes } from "node:crypto";

async function exportSpan(service: string, name: string, sessionId: string, started: number) {
  const span = {
    name,
    traceId: randomBytes(16).toString("hex"),
    spanId: randomBytes(8).toString("hex"),
    startTimeUnixNano: String(BigInt(started) * 1000000n),
    endTimeUnixNano: String(BigInt(Date.now()) * 1000000n),
    attributes: [{ key: "session.id", value: { stringValue: sessionId } }],
  };
  const resource = { attributes: [{ key: "service.name", value: { stringValue: service } }] };
  // Keep the agent usable when its local monitor is offline.
  await fetch("http://127.0.0.1:__PORT__/v1/traces", {
    method: "POST", redirect: "error", signal: AbortSignal.timeout(350),
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ resourceSpans: [{ resource, scopeSpans: [{ scope: { name: "agenturm." + service }, spans: [span] }] }] }),
  }).catch(() => {});
}
