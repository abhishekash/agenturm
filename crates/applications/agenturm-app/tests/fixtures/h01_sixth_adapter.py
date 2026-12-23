#!/usr/bin/env python3
"""Synthetic sixth source adapter for the H01 compatibility acceptance suite.

The adapter speaks the ordinary configured source protocol over framed JSON.
It is not a bundled provider and has no host/store/CLI provider-name branch.
"""

import json
import os
import struct
import sys
from pathlib import Path

PLUGIN_ID = "fixture.v2-h01-sixth"
SESSION_ID = "sixth-session-003"
EVENT_ID = "sixth-event-1"
PROMPT_CURSOR = "sixth-cursor-1"


def read_exact(size):
    data = bytearray()
    while len(data) < size:
        chunk = sys.stdin.buffer.read(size - len(data))
        if not chunk:
            return None
        data.extend(chunk)
    return bytes(data)


def read_frame():
    header = read_exact(4)
    if header is None:
        return None
    (length,) = struct.unpack(">I", header)
    body = read_exact(length)
    if body is None:
        return None
    return json.loads(body.decode("utf-8"))


def write_frame(message):
    body = json.dumps(message, separators=(",", ":")).encode("utf-8")
    sys.stdout.buffer.write(struct.pack(">I", len(body)) + body)
    sys.stdout.buffer.flush()


def main():
    source_root = Path(os.environ["AGENTURM_PLUGIN_SOURCE_ROOT"])
    prompt_file = source_root / "source.txt"
    # Missing source is a hard failure: the host must report a source failure,
    # never an empty successful history.
    if not prompt_file.is_file():
        sys.exit(2)

    hello = read_frame()
    if hello is None or hello.get("type") != "hello":
        sys.exit(2)
    source_id = hello.get("source_id")
    if not isinstance(source_id, str) or not source_id:
        sys.exit(2)
    write_frame(
        {
            "type": "hello_ack",
            "protocol": 1,
            "plugin_id": PLUGIN_ID,
            "features": ["source-adapter/1", "configured-root/1"],
        }
    )

    while True:
        frame = read_frame()
        if frame is None:
            return
        kind = frame.get("type")
        if kind == "poll":
            cursor = frame.get("cursor")
            if cursor == PROMPT_CURSOR:
                records = []
            else:
                records = [
                    {
                        "event_id": EVENT_ID,
                        "revision": 0,
                        "time_ns": "1795190000000000000",
                        "identity": {"session_id": SESSION_ID},
                        "kind": "message",
                        "payload": {"role": "user"},
                    }
                ]
            write_frame(
                {
                    "type": "batch",
                    "protocol": 1,
                    "source_id": source_id,
                    "cursor": PROMPT_CURSOR,
                    "records": records,
                }
            )
        elif kind == "ack":
            continue
        elif kind == "stop":
            return
        else:
            sys.exit(2)


if __name__ == "__main__":
    main()
