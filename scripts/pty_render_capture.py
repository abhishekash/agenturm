#!/usr/bin/env python3
"""Opt-in fixture benchmark: measure first matching output in an open cockpit."""

import errno
import fcntl
import os
import pty
import select
import signal
import struct
import sys
import termios
import time


def wait_for(master, marker):
    deadline = time.monotonic() + 8
    tail = b""
    while (remaining := deadline - time.monotonic()) > 0:
        readable, _, _ = select.select([master], [], [], remaining)
        if not readable:
            break
        try:
            chunk = os.read(master, 65536)
        except OSError as error:
            if error.errno == errno.EIO:
                break
            raise
        if not chunk:
            break
        window = tail + chunk
        if marker in window:
            return time.time_ns()
        tail = window[-len(marker) :]
    raise RuntimeError(f"marker {marker!r} did not appear in the open cockpit")


def main():
    binary, database, ready_marker = sys.argv[1:]
    child, master = pty.fork()
    if child == 0:
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 120, 0, 0))
        os.environ["TERM"] = "xterm-256color"
        os.environ["AGENTURM_UI_PREFERENCES"] = "0"
        os.execv(binary, [binary, "cockpit", "--db", database])
    try:
        wait_for(master, ready_marker.encode())
        print("ready", flush=True)
        for line in sys.stdin:
            receipt_ns, marker = line.strip().split(maxsplit=1)
            render_ns = wait_for(master, marker.encode())
            elapsed_ns = render_ns - int(receipt_ns)
            if elapsed_ns < 0:
                raise RuntimeError("local wall clock changed during sample")
            print(elapsed_ns // 1_000_000, flush=True)
    finally:
        try:
            os.write(master, b"q")
        except OSError:
            pass
        deadline = time.monotonic() + 2
        try:
            while time.monotonic() < deadline:
                if os.waitpid(child, os.WNOHANG)[0]:
                    break
                time.sleep(0.01)
            else:
                os.kill(child, signal.SIGKILL)
                os.waitpid(child, 0)
        finally:
            os.close(master)


if __name__ == "__main__":
    main()
