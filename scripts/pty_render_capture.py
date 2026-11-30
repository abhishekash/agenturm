#!/usr/bin/env python3
"""Capture the first matching frame from an isolated Agenturm PTY run."""

import errno
import fcntl
import json
import os
import pty
import select
import signal
import struct
import sys
import termios
import time


def main():
    binary, database, receipt_epoch_ns, marker = sys.argv[1:]
    child, master = pty.fork()
    if child == 0:
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 120, 0, 0))
        os.execv(binary, [binary, "cockpit", "--db", database])

    output = bytearray()
    deadline = time.monotonic() + 30
    visible_at_ms = None
    while time.monotonic() < deadline:
        ready, _, _ = select.select([master], [], [], 0.1)
        if not ready:
            continue
        try:
            chunk = os.read(master, 65536)
        except OSError as error:
            if error.errno == errno.EIO:
                break
            raise
        if not chunk:
            break
        output.extend(chunk)
        if marker.encode() in output:
            visible_at_ms = max(0, (time.time_ns() - int(receipt_epoch_ns)) // 1_000_000)
            os.write(master, b"q")
            break

    if visible_at_ms is None:
        os.write(master, b"q")
        os.kill(child, signal.SIGTERM)
        os.waitpid(child, 0)
        raise RuntimeError(f"marker {marker!r} did not appear in the PTY output")

    while time.monotonic() < deadline:
        ready, _, _ = select.select([master], [], [], 0.1)
        if not ready:
            continue
        try:
            chunk = os.read(master, 65536)
        except OSError as error:
            if error.errno == errno.EIO:
                break
            raise
        if not chunk:
            break
        output.extend(chunk)
    _, status = os.waitpid(child, 0)
    if os.waitstatus_to_exitcode(status) != 0:
        raise RuntimeError("Agenturm did not exit cleanly after the PTY capture")

    # Preserve terminal control bytes so assertions inspect the actual frame.
    text = output.decode("utf-8", errors="replace")
    print(
        json.dumps(
            {
                "fixture": True,
                "receipt_to_visible_ms": visible_at_ms,
                "visible": text,
            }
        )
    )


if __name__ == "__main__":
    main()
