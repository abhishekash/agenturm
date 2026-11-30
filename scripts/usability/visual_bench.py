#!/usr/bin/env python3
"""Alternate two warmed release cockpits on the same generated archive (Linux + pyte).

The clock stops on the PTY read containing the expected painted change, not on
the first byte or after a sleep. Never load the user's archive or write PTY text.
"""
import argparse
from collections import defaultdict
from contextlib import ExitStack
import fcntl
import json
import math
from pathlib import Path
import runpy
import signal
import statistics
import struct
import tempfile
import termios
import time
from types import SimpleNamespace

from fixture import seed

Cockpit = runpy.run_path(str(Path(__file__).resolve().parents[1] / "benchmark-cockpit.py"))["Cockpit"]


def resize(cockpit, width):
    cockpit.screen.resize(lines=24, columns=width)
    started = time.monotonic_ns()
    fcntl.ioctl(cockpit.master, termios.TIOCSWINSZ, struct.pack("HHHH", 24, width, 0, 0))
    # benchmark-cockpit opens a slave PTY, not a controlling terminal.
    cockpit.process.send_signal(signal.SIGWINCH)
    return started


def sample(cockpit):
    result = {}
    def record(name, condition, started, present=True):
        result[name], _ = cockpit.expect(name, condition, started, present=present)
        cockpit.drain()

    for direction, key in (("down", b"\x1b[B"), ("up", b"\x1b[A")):
        old = cockpit.selected_roster_row()
        if old is None:
            raise RuntimeError("missing focused task")
        record(direction, lambda: (row := cockpit.selected_roster_row()) is not None and row != old,
               cockpit.send(key))
    record("palette open", "Command palette", cockpit.send(b":"))
    record("palette close", "Command palette", cockpit.send(b"\x1b"), False)
    record("resize 80→120", "Selected task", resize(cockpit, 120))
    record("resize 120→80",
           lambda: "? Help" in cockpit.screen.display[0][-8:]
           and "Selected task" not in cockpit.screen.display[4], resize(cockpit, 80))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--bin-dir", type=Path, required=True, help="fixture loader and adapters")
    parser.add_argument("--samples", type=int, default=32)
    args = parser.parse_args()
    if args.samples < 1:
        parser.error("samples must be positive")
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="agenturm-visual-bench-")))
        fixture = seed(root, args.bin_dir)
        (root / "bin").mkdir()
        cockpits = []
        for binary in [args.baseline, args.candidate]:
            settings = SimpleNamespace(binary=binary.resolve(strict=True), archive=fixture.db,
                                       timeout=5, width=80, height=24)
            cockpit = Cockpit(settings, root, root)
            stack.callback(cockpit.close)
            cockpit.expect("roster", "Checkout review", cockpit.started)
            cockpit.drain()
            cockpits.append(cockpit)
        values = [defaultdict(list), defaultdict(list)]
        for n in range(-2, args.samples):
            for i in ((0, 1) if n % 2 == 0 else (1, 0)):
                for name, ms in sample(cockpits[i]).items():
                    if n >= 0:
                        values[i][name].append(ms)
        for i, arm in enumerate(("baseline", "candidate")):
            for name, samples in values[i].items():
                print(json.dumps(dict(arm=arm, action=name, n=len(samples),
                                      p50=round(statistics.median(samples), 3),
                                      p95=round(sorted(samples)[math.ceil(.95 * len(samples)) - 1], 3))))
            # This is an archive with static evidence, not a live collection.
            cockpit = cockpits[i]
            cockpit.expect("paused", "Paused", cockpit.send(b"p"))
            cockpit.drain()
            print(json.dumps(dict(arm=arm, paused_idle_bytes_1s=len(cockpit.read(1) or b""))))


if __name__ == "__main__":
    main()
