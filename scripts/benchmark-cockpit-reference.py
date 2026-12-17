#!/usr/bin/env python3
"""Drive the release cockpit against the reference test's isolated writer.

Run via the ignored Rust `reference_cockpit_under_ingest` test. Stdout is
reserved for the writer protocol; stderr contains only timing and work counts.
"""

import importlib.util
import json
import math
from pathlib import Path
import statistics
import sys
import tempfile
import time
from types import SimpleNamespace

# Import the existing cell-diff PTY measurement without creating repo caches.
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location(
    "cockpit_bench", Path(__file__).with_name("benchmark-cockpit.py")
)
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)

ALWAYS_APPROVAL = ("› Approval requested", "Reference approval")
ALWAYS_INPUT = ("› Input requested", "Reference input")
ARRIVAL = "Reference arrival"
TARGET_MS = {
    "first_selectable_roster_ms": 500,
    "first_selectable_home_ms": 500,
    "home_selection_ms": 16,
    "home_enter_to_request_ms": 50,
    "receipt_to_visible_ms": 2000,
}


def exchange(op):
    print(op, flush=True)
    line = sys.stdin.readline()
    if not line:
        raise RuntimeError(f"fixture writer disconnected during {op}")
    return json.loads(line)


def selected(terminal, request):
    marker, owner = request
    lines = [line.split("│", 1)[0].lstrip() for line in terminal.screen.display]
    return any(action.startswith(marker) and owner in title
               for action, title in zip(lines, lines[1:]))


def run(args, home, sandbox):
    cockpit = bench.Cockpit(args, home, sandbox)
    try:
        roster, _ = cockpit.expect(
            "selectable 200-row roster",
            lambda: cockpit.selected_roster_row() is not None
            and any("200 shown" in line for line in cockpit.screen.display),
            cockpit.started,
        )
        start = cockpit.send(b":Home")
        cockpit.expect("Home palette action", "Open requests, recent results", start)
        start = cockpit.send(b"\r")
        home_ready, shown = cockpit.expect(
            "selected Home approval", lambda: selected(cockpit, ALWAYS_APPROVAL), start
        )
        keys = []
        for _ in range(3):
            for key, match in ((b"j", ALWAYS_INPUT), (b"k", ALWAYS_APPROVAL)):
                latency, _ = cockpit.expect(
                    "updated Home selection", lambda: selected(cockpit, match), cockpit.send(key)
                )
                keys.append(latency)
        detail, _ = cockpit.expect("request detail", "Agenturm / Request", cockpit.send(b"\r"))
        cockpit.expect("return to the same approval", lambda: selected(cockpit, ALWAYS_APPROVAL),
                       cockpit.send(b"\x1b"))
        if any(ARRIVAL in line for line in cockpit.screen.display):
            raise RuntimeError("arrival already visible before its commit")
        emitted = time.monotonic_ns()
        receipt = exchange("approval")["receipt_ns"]
        elapsed, _ = cockpit.expect("new arrival inside Home", ARRIVAL, receipt)
        cleared = exchange("clear")["receipt_ns"]
        # A read can remove the label before drawing the selection on the
        # next cell diff. Require both properties in the same visible state.
        cockpit.expect(
            "arrival removed while preserving the selected approval",
            lambda: selected(cockpit, ALWAYS_APPROVAL)
            and not any(ARRIVAL in line for line in cockpit.screen.display),
            cleared,
        )
        cockpit.send(b"q")
        if cockpit.process.wait(timeout=args.timeout) != 0:
            raise RuntimeError("cockpit quit failed")
        return {
            "first_selectable_roster_ms": [roster],
            "first_selectable_home_ms": [(shown - cockpit.started) / 1_000_000],
            "palette_enter_to_selectable_home_ms": [home_ready],
            "home_selection_ms": keys,
            "home_enter_to_request_ms": [detail],
            "writer_command_to_receipt_ms": [(receipt - emitted) / 1_000_000],
            "receipt_to_visible_ms": [elapsed],
        }
    finally:
        cockpit.close()


def main(binary, home, runs="12"):
    if bench.pyte is None:
        raise RuntimeError("install pyte==0.8.2 in the test virtual environment")
    home = Path(home).resolve(strict=True)
    if (home / "agenturm-reference-fixture-v1").read_text() != "1000000\n":
        raise ValueError("not the isolated reference fixture")
    runs = int(runs)
    if runs < 1:
        raise ValueError("runs must be positive")
    args = SimpleNamespace(binary=Path(binary).resolve(strict=True), archive=None,
                           width=120, height=32, timeout=30)
    with tempfile.TemporaryDirectory(dir=home, prefix="pty-") as directory:
        sandbox = Path(directory)
        (sandbox / "bin").mkdir()
        systemctl = sandbox / "bin/systemctl"
        systemctl.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
        systemctl.chmod(0o700)
        for arm in ("idle", "busy"):
            exchange(arm)
            run(args, home, sandbox)  # warm-up uses the same workflow and is not measured
            before = exchange("stats")
            started = time.monotonic()
            metrics = {}
            for _ in range(runs):
                for name, values in run(args, home, sandbox).items():
                    metrics.setdefault(name, []).extend(values)
            seconds = time.monotonic() - started
            after = exchange("stats")
            batches = after["noise_batches"] - before["noise_batches"]
            rows = after["noise_observations"] - before["noise_observations"]
            if (arm == "busy" and (batches < runs or rows != 16 * batches)) or (arm == "idle" and rows):
                raise RuntimeError("writer did not sustain the requested reference workload")
            print(json.dumps(dict(arm=arm, noise_batches=batches, noise_rows=rows,
                                  duration_s=round(seconds, 3))), file=sys.stderr, flush=True)
            for name, values in metrics.items():
                values.sort()
                p95 = values[math.ceil(len(values) * 0.95) - 1]
                target = TARGET_MS.get(name)
                result = dict(arm=arm, metric=name, samples=len(values),
                              p50=round(statistics.median(values), 3), p95=round(p95, 3))
                if target is not None:
                    result.update(target_ms=target, within_target=p95 <= target)
                print(json.dumps(result), file=sys.stderr, flush=True)
    exchange("quit")


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary")
    parser.add_argument("home")
    parser.add_argument("runs", nargs="?", default="12")
    arguments = parser.parse_args()
    main(arguments.binary, arguments.home, arguments.runs)
