#!/usr/bin/env python3
"""Framed source fixture: report records after the durable cursor, then ACK."""

import json
import os
from pathlib import Path
import struct
import sys
import time

source = "harness.service-fixture"
path = Path(os.environ["AGENTURM_PLUGIN_SOURCE_ROOT"])


def send(value):
    payload = json.dumps(value).encode()
    sys.stdout.buffer.write(struct.pack(">I", len(payload)) + payload)
    sys.stdout.buffer.flush()


while prefix := sys.stdin.buffer.read(4):
    request = json.loads(sys.stdin.buffer.read(struct.unpack(">I", prefix)[0]))
    match request["type"]:
        case "hello":
            send({"type": "hello_ack", "protocol": 1, "plugin_id": "fixture.source",
                  "features": ["source-adapter/1", "configured-root/1"]})
        case "poll":
            cursor = int(request["cursor"] or 0)
            end = int(path.read_text())
            records = [{"event_id": f"fixture-{number}", "revision": 0,
                        "time_ns": str(time.time_ns()),
                        "identity": {"session_id": "fixture-native-session"},
                        "kind": "usage", "payload": {"input_tokens": number}}
                       for number in range(cursor + 1, end + 1)]
            send({"type": "batch", "protocol": 1, "source_id": source,
                  "cursor": str(end), "records": records})
        case "ack":
            path.with_suffix(".ack").write_text(request["cursor"])
        case "stop":
            break
        case _:
            sys.exit(1)
