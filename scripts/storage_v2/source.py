#!/usr/bin/env python3
"""Configured-root protocol fixture; generates bounded batches from a small spec."""

import hashlib
import json
import os
from pathlib import Path
import struct
import sys

PLUGIN_ID = "fixture.storage-v2"
FEATURES = ["source-adapter/1", "configured-root/1"]
BASE_TIME_NS = 1_700_000_000_000_000_000
FRAME_BYTES = 64 * 1024
POLL_RECORDS = 256
REVISION_INTERVAL = 257


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False).encode("ascii")


def receive(stream):
    prefix = stream.read(4)
    if not prefix:
        return None
    size, = struct.unpack(">I", prefix)
    if not 0 < size <= FRAME_BYTES:
        raise ValueError("invalid fixture protocol frame size")
    body = stream.read(size)
    if len(body) != size:
        raise ValueError("truncated fixture protocol frame")
    return json.loads(body)


def send(stream, value):
    body = canonical(value)
    if len(body) > FRAME_BYTES:
        raise ValueError("oversized fixture protocol frame")
    stream.write(struct.pack(">I", len(body)) + body)
    stream.flush()


def session_id(index, long_ids=False):
    prefix = "session-"
    if long_ids:
        prefix += "s" * (511 - len(prefix) - 4)
    return f"{prefix}{index:04d}"


def event_key(mode, number):
    revision = int(mode == "usage" and number % REVISION_INTERVAL == REVISION_INTERVAL - 1)
    prefix = "fixture-event-"
    if mode == "long-id":
        prefix += "e" * (255 - len(prefix) - 9)
    return f"{prefix}{number - revision:09d}", revision


def record(config, number):
    mode = config["mode"]
    event_id, revision = event_key(mode, number)
    anchor = number - revision
    turn = anchor // 2 if mode == "tool-heavy" else anchor
    identity = {"session_id": session_id(turn % config["sessions"], mode == "long-id")}
    if turn % 4 == 0:
        identity["worker_id"] = f"synthetic-worker-{turn % 3}"
    value = (config["salt"] + number) % 4093
    if mode == "tool-heavy":
        kind = "tool"
        identity.update(turn_id=f"turn-{turn:09d}", operation_id=f"operation-{turn:09d}")
        result = "started" if number % 2 == 0 else ("failed" if value % 11 == 0 else "succeeded")
        payload = {"category": "other", "result": result}
    else:
        kind = "usage"
        payload = {"input_tokens": value, "output_tokens": 1}
    at = BASE_TIME_NS + config["seed"] + turn // 4
    return {"event_id": event_id, "revision": revision, "time_ns": str(at),
            "identity": identity, "kind": kind, "payload": payload}


def poll(config, request):
    start = int(request.get("cursor") or 0)
    if not 0 <= start <= config["records"]:
        raise ValueError("unexpected fixture cursor")
    limit = min(int(request.get("max_records", POLL_RECORDS)), POLL_RECORDS)
    byte_limit = min(int(request.get("max_bytes", FRAME_BYTES)), FRAME_BYTES)
    reply = {"type": "batch", "protocol": 1, "source_id": request["source_id"],
             "cursor": str(start), "records": []}
    # Allow for cursor growth and separators without re-encoding the batch on
    # each iteration. Long-ID records hit the byte limit before the row limit.
    remaining = byte_limit - len(canonical(reply)) - len(str(config["records"]))
    for number in range(start, min(start + limit, config["records"])):
        row = record(config, number)
        remaining -= len(canonical(row)) + 1
        if remaining < 0:
            break
        reply["records"].append(row)
        reply["cursor"] = str(number + 1)
    if start < config["records"] and not reply["records"]:
        raise ValueError("fixture record does not fit the poll budget")
    return reply


def seeded(config):
    digest = hashlib.sha256(str(config["seed"]).encode("ascii")).digest()
    return {**config, "salt": int.from_bytes(digest[:8], "big")}


def main():
    root = Path(os.environ["AGENTURM_PLUGIN_SOURCE_ROOT"])
    with (root / "source.json").open("rb") as stream:
        data = stream.read(4097)
    if len(data) > 4096:
        raise ValueError("oversized fixture source spec")
    config = seeded(json.loads(data))
    while request := receive(sys.stdin.buffer):
        kind = request["type"]
        if kind == "hello":
            send(sys.stdout.buffer, {"type": "hello_ack", "protocol": 1, "plugin_id": PLUGIN_ID,
                                     "features": FEATURES})
        elif kind == "poll":
            send(sys.stdout.buffer, poll(config, request))
        elif kind == "stop":
            break
        elif kind != "ack":
            raise ValueError("unexpected fixture protocol request")


if __name__ == "__main__":
    main()
