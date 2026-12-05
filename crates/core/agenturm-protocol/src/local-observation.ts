import { randomBytes } from "node:crypto";

async function postSignal(endpoint: string, payload: unknown) {
  await fetch(endpoint, {
    method: "POST", redirect: "error", signal: AbortSignal.timeout(350),
    headers: { "content-type": "application/json" }, body: JSON.stringify(payload),
  }).catch(() => {});
}

async function exportSpan(service: string, name: string, sessionId: string, started: number) {
  const end = Math.max(started, Date.now());
  const startTimeUnixNano = String(BigInt(started) * 1000000n);
  const endTimeUnixNano = String(BigInt(Math.max(started * 1000, Math.round((performance.timeOrigin + performance.now()) * 1000))) * 1000n);
  const attributes = [{ key: "session.id", value: { stringValue: sessionId } }];
  const resource = { attributes: [{ key: "service.name", value: { stringValue: service } }] };
  const scope = { name: "agenturm." + service };
  const span = { name, traceId: randomBytes(16).toString("hex"), spanId: randomBytes(8).toString("hex"),
    startTimeUnixNano, endTimeUnixNano, attributes };
  const point = { attributes, timeUnixNano: endTimeUnixNano };
  const metric = __MEASURE_DURATION__
    ? { name: name + ".duration", unit: "ms", gauge: { dataPoints: [{ ...point, asInt: String(end - started) }] } }
    : { name: name + ".count", unit: "1", sum: { aggregationTemporality: 1, isMonotonic: true,
        dataPoints: [{ ...point, startTimeUnixNano, asInt: "1" }] } };
  await Promise.all([
    postSignal("http://127.0.0.1:__PORT__/v1/traces", { resourceSpans: [{ resource, scopeSpans: [{ scope, spans: [span] }] }] }),
    postSignal("http://127.0.0.1:__PORT__/v1/metrics", { resourceMetrics: [{ resource, scopeMetrics: [{ scope, metrics: [metric] }] }] }),
  ]);
}
