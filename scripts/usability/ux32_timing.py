#!/usr/bin/env python3
"""Event-driven PTY timings for the three UX32 synthetic scenarios.

Measures one cold and five warm key-to-useful-frame samples for:
- Overview (Classic roster Enter -> concise Overview)
- Activity (Classic roster 2 -> Workspace Work log with grouped labels)
- Expansion (Work log group Enter -> individual records detail)
- Failure navigation (Overview Enter action -> exact failed operation evidence)

Only disposable synthetic fixtures from ux32_fixtures.py are accepted. No
operator database, real prompts, command text, paths or output is logged.
These are automated debug-profile pyte proxies, not human timings; five warm
samples yield median/min/max only, never p95/p99 claims.
"""

from __future__ import annotations

import argparse
import json
import statistics
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from timing import Terminal  # noqa: E402
from ux32_fixtures import (  # noqa: E402
    build_overview,
    build_overview_failure,
    build_work_log,
)


def selected_line_has(text: str, marker: str) -> bool:
    return any("›" in line and marker in line for line in text.splitlines())


def overview_ready(text: str) -> bool:
    return (
        "Overview" in text
        and "Next action" in text
        and "Recovery unknown" in text
        and "Loading" not in text
    )


def roster_overview(text: str) -> bool:
    return (
        "command center" in text
        and "Delegated review" in text
        and "Loading" not in text
        and "Overview" not in text
    )


def work_log_ready(text: str) -> bool:
    return (
        "Work log" in text
        and "3× pytest" in text
        and "cargo build" in text
        and "cargo test" in text
        and "Loading history" not in text
        and "Waiting for recorded evidence" not in text
    )


def roster_work_log(text: str) -> bool:
    return (
        "command center" in text
        and "Checkout work log" in text
        and "Loading" not in text
        and "Selected operation" not in text
    )


def expansion_ready(text: str) -> bool:
    # Expanded detail occupies the body (the list rows disappear) and lists
    # the exact individual records behind the group.
    return (
        "Record 1" in text
        and "Record 3" in text
        and "Group" in text
        and "User request" not in text
        and "cargo build" not in text
    )


def failure_overview(text: str) -> bool:
    return (
        "Overview" in text
        and "Action" in text
        and "Enter · Open exact evidence" in text
        and "Loading" not in text
    )


def failure_destination(text: str) -> bool:
    return (
        "Selected operation" in text
        and "harness.pi.ux32overviewfailure" in text
        and "ux32-overview-failure-session" in text
        and "ux32-failure-request" in text
        and "ux32-failure-operation" in text
    )


def roster_failure(text: str) -> bool:
    return (
        "command center" in text
        and "Checkout failure" in text
        and "Loading" not in text
        and "Selected operation" not in text
    )


def fresh(binary: Path, archive: Path, home: Path, predicate) -> Terminal:
    term = Terminal(binary, archive, home)
    term.wait(predicate, 10)
    term.settle()
    return term


def sample_scenario(
    binary: Path,
    archive: Path,
    home: Path,
    name: str,
    *,
    roster,
    setup,
    action,
    reset,
) -> dict:
    cold_term = fresh(binary, archive, home, roster)
    try:
        setup(cold_term)
        cold_term.decode_samples_ms.clear()
        cold_ms = action(cold_term)
        cold_overhead = list(cold_term.decode_samples_ms)
    finally:
        cold_term.close()

    warm_term = fresh(binary, archive, home, roster)
    warm: list[float] = []
    overhead: list[float] = list(cold_overhead)
    try:
        setup(warm_term)
        for _ in range(5):
            reset(warm_term)
            warm_term.settle()
            warm_term.decode_samples_ms.clear()
            elapsed = action(warm_term)
            warm.append(round(elapsed, 3))
            overhead.extend(warm_term.decode_samples_ms)
    finally:
        warm_term.close()
    overhead_sorted = sorted(overhead) or [0.0]
    return {
        "scenario": name,
        "cold_ms": round(cold_ms, 3),
        "warm_ms": warm,
        "warm_median_ms": round(statistics.median(warm), 3),
        "warm_range_ms": [min(warm), max(warm)],
        "n_warm": len(warm),
        "driver_overhead_median_ms": round(statistics.median(overhead_sorted), 3),
        "driver_overhead_max_ms": round(overhead_sorted[-1], 3),
    }


def run(binary: Path) -> dict:
    scenarios = []
    with tempfile.TemporaryDirectory(prefix="ux32-timing-") as root:
        base = Path(root)

        # 1. Overview
        ov_home = base / "overview"
        ov_home.mkdir()
        ov_fixture, _ = build_overview(ov_home, binary.parent)

        def ov_setup(term):
            # Roster is already the cold/fresh entry state; warm resets return here.
            term.settle()

        def ov_action(term):
            return term.press("\r", overview_ready, 8)

        def ov_reset(term):
            if not roster_overview(term.visible()):
                term.press("\x1b", roster_overview, 8)
            term.settle()

        scenarios.append(
            sample_scenario(
                binary,
                ov_fixture.db,
                ov_fixture.home,
                "overview",
                roster=roster_overview,
                setup=ov_setup,
                action=ov_action,
                reset=ov_reset,
            )
        )

        # 2. Activity and 3. Expansion share the Work log fixture.
        wl_home = base / "work_log"
        wl_home.mkdir()
        wl_fixture, _ = build_work_log(wl_home, binary.parent)

        def wl_setup(term):
            term.settle()

        def wl_action(term):
            return term.press("2", work_log_ready, 8)

        def wl_reset(term):
            if not roster_work_log(term.visible()):
                term.press("1", roster_work_log, 8)
            term.settle()

        scenarios.append(
            sample_scenario(
                binary,
                wl_fixture.db,
                wl_fixture.home,
                "activity",
                roster=roster_work_log,
                setup=wl_setup,
                action=wl_action,
                reset=wl_reset,
            )
        )

        def exp_setup(term):
            term.press("2", work_log_ready, 8)
            term.settle()
            for _ in range(8):
                if selected_line_has(term.visible(), "3× pytest"):
                    break
                term.nudge("k")
            term.settle()

        def exp_action(term):
            return term.press("\r", expansion_ready, 8)

        def exp_reset(term):
            if not selected_line_has(term.visible(), "3× pytest"):
                term.press("\x1b", work_log_ready, 8)
                for _ in range(8):
                    if selected_line_has(term.visible(), "3× pytest"):
                        break
                    term.nudge("k")
            term.settle()

        scenarios.append(
            sample_scenario(
                binary,
                wl_fixture.db,
                wl_fixture.home,
                "expansion",
                roster=roster_work_log,
                setup=exp_setup,
                action=exp_action,
                reset=exp_reset,
            )
        )

        # 4. Failure navigation
        fail_home = base / "failure"
        fail_home.mkdir()
        fail_fixture, _ = build_overview_failure(fail_home, binary.parent)

        def fail_setup(term):
            term.press("\r", failure_overview, 8)
            term.settle()

        def fail_action(term):
            return term.press("\r", failure_destination, 8)

        def fail_reset(term):
            if not failure_overview(term.visible()):
                term.press("\x1b", failure_overview, 8)
            term.settle()

        scenarios.append(
            sample_scenario(
                binary,
                fail_fixture.db,
                fail_fixture.home,
                "failure_navigation",
                roster=roster_failure,
                setup=fail_setup,
                action=fail_action,
                reset=fail_reset,
            )
        )

    return {
        "size": "120x36",
        "profile": "debug",
        "scenarios": scenarios,
        "notes": [
            "automated pyte/VTE-style PTY proxy on synthetic fixtures; not human timings",
            "one cold and five warm samples per scenario; median/min/max only",
            "driver overhead is pyte decode time per PTY chunk, separate from key-to-frame elapsed",
            "source verification and full page reads are included where the screen waits for them",
        ],
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    binary = (args.bin_dir / "agenturm").resolve(strict=True)
    result = run(binary)
    text = json.dumps(result, indent=2)
    if args.out:
        args.out.write_text(text + "\n")
    print(text)


if __name__ == "__main__":
    main()
