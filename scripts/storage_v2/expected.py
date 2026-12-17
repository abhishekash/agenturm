"""Expected storage projection of the fixed A01 producer inputs."""

import hashlib

from . import source

# SHA-256 series ID for the fixture.gauge/1 instrument with empty resource,
# scope and point attributes, using the receiver's otlp.metric.series/v1 format.
GAUGE_ID = "4aa1568588f25420a34c5c8e09b04899ad7e035fdb5bcb4962f33f53f4210432"
PAYLOAD_FIELD_BYTES = 2048


def adapter_facts(config):
    config = source.seeded(config)
    for index in range(config["records"]):
        record = source.record(config, index)
        identity = record["identity"]
        fact = {"kind": record["kind"], **record["payload"]}
        if record["kind"] == "usage":
            fact.update(cache_read_tokens=None, cache_write_tokens=None, total_tokens=None)
        yield (record["event_id"], record["revision"], int(record["time_ns"]), "session",
               identity["session_id"], identity.get("worker_id"), identity.get("turn_id"),
               identity.get("operation_id"), fact, None)


def trace_id(seed):
    return f"5702a01f0000000000000000{seed:08x}"


def span_fields(profile, seed, index):
    end = source.BASE_TIME_NS + index // 4
    session_index = index // 2 if profile.mode == "payload-heavy" else index
    session = source.session_id(session_index % (profile.sessions // 2))
    return trace_id(seed), f"{index + 1:016x}", end, session


def metric_time(index):
    return source.BASE_TIME_NS + index


def payload_text(seed, index, field):
    return hashlib.shake_256(f"storage-v2:{seed}:{index}:{field}".encode("ascii")).hexdigest(
        PAYLOAD_FIELD_BYTES // 2
    )


def otlp_facts(profile, seed):
    count = profile.per_source
    payload_workload = profile.mode == "payload-heavy"
    if not payload_workload:
        count //= 2
        series = {"id": GAUGE_ID, "name": "fixture.gauge", "unit": "1", "service": None,
                  "scope": None, "kind": "gauge", "temporality": "unspecified", "monotonic": None}
        for index in range(count):
            at = metric_time(index)
            point = {"kind": "metric_point", "series": series, "start_unix_ns": None, "flags": 0,
                     "data": {"type": "gauge", "value": {"representation": "int",
                                                        "value": (seed + index) % 4093}},
                     "exemplars": []}
            yield (f"otlp-metric:{GAUGE_ID}:x:{at}", 0, at, "source",
                   None, None, None, None, point, None)
    for index in range(count):
        trace, span, end, session = span_fields(profile, seed, index)
        event = f"otlp:{trace}:{span}"
        ids = {"trace_id": trace, "span_id": span}
        fact = {"kind": "trace_span", **ids, "started_at_unix_ns": end - 10, "status": "unset"}
        payload = None
        if payload_workload:
            if index % 2:
                fact["parent_span_id"] = f"{index:016x}"
            payload = {field: payload_text(seed, index, field) for field in ("input", "output")}
        summary = {"kind": "trace_span_summary", **ids, "agent_run": False, "reported_error": False}
        identity = (0, end, "session", session, None, None, None)
        yield (event, *identity, fact, payload)
        yield (f"{event}:summary", *identity, summary, None)
