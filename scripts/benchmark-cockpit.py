#!/usr/bin/env python3
"""Measure synthetic Agenturm cockpit interactions at the PTY boundary (Linux).

Setup belongs outside this timer. Supply a synthetic archive or an isolated
HOME containing a synthetic live history. Only counts and durations are emitted;
PTY output (which may contain prompt text) is never written to a file.
"""

import argparse
from contextlib import ExitStack, closing
import errno
import fcntl
import json
import math
import os
from pathlib import Path
import pty
import select
import socket
import sqlite3
import statistics
import struct
import subprocess
import tempfile
import termios
import time

try:
    import pyte
except ImportError as error:
    pyte = None
    PYTE_ERROR = error


class Cockpit:
    def __init__(self, args, home, sandbox):
        # Do not inherit discovery roots, live telemetry ports, or user-manager
        # access from the shell that invoked the benchmark.
        env = {
            "LANG": "C.UTF-8",
            "TERM": "xterm-256color",
            "PATH": f"{sandbox / 'bin'}:{os.defpath}",
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "XDG_STATE_HOME": str(home / ".local" / "state"),
            "XDG_RUNTIME_DIR": str(sandbox),
        }
        if not args.archive:
            with socket.socket() as listener:
                listener.bind(("127.0.0.1", 0))
                env["AGENTURM_OTLP_PORT"] = str(listener.getsockname()[1])
        self.master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", args.height, args.width, 0, 0))
        command = [args.binary, "cockpit"]
        if args.archive:
            command.extend(("--db", args.archive))
        self.started = time.monotonic_ns()
        try:
            self.process = subprocess.Popen(
                command, stdin=slave, stdout=slave, stderr=slave, env=env, cwd=home
            )
        except BaseException:
            os.close(self.master)
            raise
        finally:
            os.close(slave)
        self.timeout = args.timeout
        self.screen = pyte.Screen(args.width, args.height)
        self.stream = pyte.ByteStream(self.screen)

    def read(self, timeout):
        if not select.select([self.master], [], [], timeout)[0]:
            return None
        try:
            return os.read(self.master, 65536)
        except OSError as error:
            if error.errno != errno.EIO:  # Slave closed after quit.
                raise
            return b""

    def expect(self, name, token, started, last_chunk=None, *, present=True):
        deadline = started + int(self.timeout * 1_000_000_000)
        while True:
            # Ratatui paints cell diffs: the full token can exist on screen
            # even when it never appears contiguously in the byte stream.
            if last_chunk is not None:
                matched = (token() if callable(token)
                           else any(token in row for row in self.screen.display))
                if matched == present:
                    return (last_chunk - started) / 1_000_000, last_chunk
            left = (deadline - time.monotonic_ns()) / 1_000_000_000
            if left <= 0:
                raise TimeoutError(f"timed out waiting for {name}")
            chunk = self.read(left)
            last_chunk = time.monotonic_ns()
            if chunk == b"":
                raise RuntimeError(f"cockpit exited while waiting for {name}")
            if chunk:
                self.stream.feed(chunk)
            else:
                last_chunk = None

    def selected_roster_row(self):
        return next((i for i, row in enumerate(self.screen.display)
                     if row.lstrip(" │").startswith("› ")), None)

    def drain(self):
        # Bound the drain even when the collector produces continuous updates.
        for _ in range(32):
            chunk = self.read(0.01)
            if not chunk:
                return
            self.stream.feed(chunk)

    def send(self, key):
        started = time.monotonic_ns()
        os.write(self.master, key)
        return started

    def close(self):
        try:
            if self.process.poll() is None:
                self.process.terminate()
                try:
                    self.process.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    self.process.kill()
                    self.process.wait()
        finally:
            os.close(self.master)


def run(args, home, sandbox, reviews=None):
    if reviews is not None:
        reviews.execute("BEGIN EXCLUSIVE")
    cockpit = Cockpit(args, home, sandbox)
    try:
        result = {}
        result["first_roster_output_ms"], _ = cockpit.expect(
            "populated roster", args.roster_token, cockpit.started
        )
        for _ in range(args.moves):
            cockpit.drain()
            started = cockpit.send(b"\x1b[B")
            sample, _ = cockpit.expect("terminal output after Down", "", started)
            result.setdefault("down_first_output_ms", []).append(sample)
        cockpit.drain()
        for _ in range(args.selection_roundtrips):
            selected = cockpit.selected_roster_row()
            if selected is None:
                raise RuntimeError("no visible roster selection")
            for key in (b"\x1b[B", b"\x1b[A"):
                previous = cockpit.selected_roster_row()
                started = cockpit.send(key)
                sample, _ = cockpit.expect(
                    "visible roster selection movement",
                    lambda: (current := cockpit.selected_roster_row()) is not None
                    and current != previous,
                    started,
                )
                result.setdefault("roster_selection_ms", []).append(sample)
            if cockpit.selected_roster_row() != selected:
                raise RuntimeError("selection did not return to the same row")
        if args.latest_prompt:
            started = cockpit.send(b"P")
            first, last_chunk = cockpit.expect("prompt reader", args.reader_token, started)
            result["prompt_reader_ms"] = first
            result["prompt_text_ms"], _ = cockpit.expect(
                "latest synthetic prompt", args.latest_prompt, started, last_chunk
            )
            cockpit.drain()
            started = cockpit.send(b"[")
            result["adjacent_prompt_text_ms"], _ = cockpit.expect(
                "previous synthetic prompt", args.older_prompt, started
            )
            cockpit.drain()
            started = cockpit.send(b"]")
            result["return_to_latest_prompt_text_ms"], _ = cockpit.expect(
                "latest synthetic prompt after ]", args.latest_prompt, started
            )
            cockpit.drain()
            started = cockpit.send(b"\x1b")
            if args.legacy_prompt_back:
                cockpit.expect("prompt body closed", args.latest_prompt, started, present=False)
                cockpit.drain()
                cockpit.send(b"\x1b")
            result["prompt_back_ms"], last_chunk = cockpit.expect(
                "return from prompt reader", args.roster_token, started
            )
            if reviews is not None:
                cockpit.expect("roster still enriching on return", "Loading task details",
                               started, last_chunk)
                reviews.rollback()
                cockpit.expect("completed roster enrichment", "Loading task details",
                               time.monotonic_ns(), present=False)
            cockpit.drain()
        if not args.roster_only:
            started = cockpit.send(b"\r")
            result["inspector_ready_ms"], _ = cockpit.expect(
                "inspector", args.inspector_token, started
            )
            cockpit.drain()
            started = cockpit.send(b"\x1b")
            result["inspector_back_ms"], _ = cockpit.expect(
                "return from inspector", args.roster_token, started
            )
            cockpit.drain()
        started = cockpit.send(b"q")
        if cockpit.process.wait(timeout=args.timeout) != 0:
            raise RuntimeError("cockpit quit failed")
        result["exit_ms"] = (time.monotonic_ns() - started) / 1_000_000
        return result
    finally:
        if reviews is not None:
            reviews.rollback()
        cockpit.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=lambda path: Path(path).resolve(strict=True))
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--archive", type=lambda path: Path(path).resolve(strict=True))
    mode.add_argument("--fixture-home", type=lambda path: Path(path).resolve(strict=True),
                      help="isolated synthetic HOME for a live cockpit; never use your actual HOME")
    parser.add_argument("--roster-token", default="200 shown")
    parser.add_argument("--inspector-token", default="Last recorded update")
    parser.add_argument("--reader-token", default="Request ")
    parser.add_argument("--legacy-prompt-back", action="store_true",
                        help="send the second Esc required by the baseline prompt reader")
    parser.add_argument("--latest-prompt", help="known synthetic text on the selected live session")
    parser.add_argument("--older-prompt", help="known synthetic text on its previous prompt")
    parser.add_argument("--stall-review", action="store_true",
                        help="hold a temporary synthetic review ledger until returning from Prompts")
    parser.add_argument("--roster-only", action="store_true", help="skip opening the inspector")
    parser.add_argument("--runs", type=int, default=12)
    parser.add_argument("--moves", type=int, default=15)
    parser.add_argument("--selection-roundtrips", type=int, default=0,
                        help="time visible Down/Up pairs without changing the selected session")
    parser.add_argument("--width", type=int, default=80)
    parser.add_argument("--height", type=int, default=24)
    parser.add_argument("--timeout", type=float, default=30)
    args = parser.parse_args()
    if pyte is None:
        parser.error(f"install pyte for terminal screen decoding (pip install pyte==0.8.2): {PYTE_ERROR}")
    if args.fixture_home == Path.home().resolve():
        parser.error("--fixture-home must not be your actual home directory")
    if bool(args.latest_prompt) != bool(args.older_prompt) or (args.latest_prompt and args.archive):
        parser.error("provide both synthetic prompt tokens, and only in live mode")
    if args.stall_review and (not args.latest_prompt or args.legacy_prompt_back):
        parser.error("--stall-review requires a live prompt fixture and the new reader")
    if (args.runs < 1 or min(args.moves, args.selection_roundtrips) < 0 or args.width < 60
            or args.height < 18 or args.timeout <= 0):
        parser.error("expected positive runs/timeout, nonnegative moves and at least 60×18")
    samples = {}
    with ExitStack() as stack:
        sandbox = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="agenturm-cockpit-bench-")))
        (sandbox / "bin").mkdir()
        systemctl = sandbox / "bin" / "systemctl"
        systemctl.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
        systemctl.chmod(0o700)
        home = args.fixture_home or sandbox
        reviews = None
        if args.stall_review:
            sidecar = home / ".local/state/agenturm-rust/history.sqlite.reviews.sqlite"
            try:
                with sidecar.open("xb"):
                    pass
            except FileExistsError:
                parser.error("--stall-review will not touch an existing review ledger")
            stack.callback(sidecar.unlink)
            reviews = stack.enter_context(closing(sqlite3.connect(sidecar)))
            reviews.execute("VACUUM")  # Write an empty SQLite header before locking.
        for _ in range(args.runs):
            for key, sample in run(args, home, sandbox, reviews).items():
                samples.setdefault(key, []).extend(sample if isinstance(sample, list) else [sample])
    for key, values in samples.items():
        values.sort()
        print(json.dumps({
            "metric": key,
            "samples": len(values),
            "p50": round(statistics.median(values), 3),
            "p95": round(values[math.ceil(len(values) * 0.95) - 1], 3),
        }))


if __name__ == "__main__":
    main()
