#!/usr/bin/env python3
"""Deterministic synthetic source adapter for the D-035 benchmark fixture.

The fixture root is a directory containing two small text files:

* ``count`` -- the highest synthetic observation number that exists.
* ``sessions`` -- how many synthetic sessions the numbers map onto.

Each poll emits at most ``max_records`` deterministic usage observations for
the next sequence numbers. Good synthetic data only; never point this adapter
at a real history or source root.
"""

import json
import os
from pathlib import Path
import struct
import sys

PLUGIN_ID = "fixture.benchmark-source"
BASE_TIME_NS = 1_700_000_000_000_000_000


def read_integer(path, default):
    try:
        return max(0, int(Path(path).read_text(encoding="utf-8").strip()))
    except (OSError, ValueError):
        return default


def read_exact(stream, size):
    data = stream.read(size)
    return data if len(data) == size else None


def read_request(stream):
    prefix = read_exact(stream, 4)
    if prefix is None:
        return None
    length = struct.unpack(">I", prefix)[0]
    body = read_exact(stream, length)
    if body is None:
        return None
    return json.loads(body)


def send(stream, value):
    payload = json.dumps(value, separators=(",", ":")).encode("utf-8")
    stream.write(struct.pack(">I", len(payload)) + payload)
    stream.flush()


def main():
    root = Path(os.environ["AGENTURM_PLUGIN_SOURCE_ROOT"])
    stdin = sys.stdin.buffer
    stdout = sys.stdout.buffer
    while True:
        request = read_request(stdin)
        if request is None:
            break
        kind = request.get("type")
        if kind == "hello":
            send(
                stdout,
                {
                    "type": "hello_ack",
                    "protocol": 1,
                    "plugin_id": PLUGIN_ID,
                    "features": ["source-adapter/1", "configured-root/1"],
                },
            )
        elif kind == "poll":
            source_id = request["source_id"]
            try:
                cursor = max(0, int(request.get("cursor") or 0))
            except ValueError:
                cursor = 0
            count = read_integer(root / "count", 0)
            sessions = max(1, read_integer(root / "sessions", 1))
            if count < cursor:
                count = cursor
            max_records = min(max(1, int(request.get("max_records", 256))), 256)
            end = min(count, cursor + max_records)
            records = []
            for number in range(cursor + 1, end + 1):
                session = f"bench-{((number - 1) % sessions):03d}"
                records.append(
                    {
                        "event_id": f"bench-event-{number}",
                        "revision": 0,
                        "time_ns": str(BASE_TIME_NS + number),
                        "identity": {"session_id": session},
                        "kind": "usage",
                        "payload": {"input_tokens": number % 1000, "output_tokens": 1},
                    }
                )
            send(
                stdout,
                {
                    "type": "batch",
                    "protocol": 1,
                    "source_id": source_id,
                    "cursor": str(end),
                    "records": records,
                },
            )
        elif kind == "ack":
            continue
        elif kind == "stop":
            break
        else:
            break


if __name__ == "__main__":
    main()
