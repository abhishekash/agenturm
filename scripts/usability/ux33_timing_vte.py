#!/usr/bin/env python3
"""Independent offscreen VTE key-to-useful-frame timings for UX33.

Measures one cold and five warm samples for:
- Overview: roster Enter -> Overview with request/report/observed work ready
- Reply reveal: Overview r -> verified Agent reply reader ready

Uses only synthetic fixtures from ux33_fixtures.py (read-only) and the
already-built candidate binary (no rebuild). These are automated debug-profile
offscreen VTE timings, not human measurements; report samples plus median/min/
max only, never p95/p99 claims. No private histories or paid calls.
"""

from __future__ import annotations

import argparse
import json
import os
import statistics
import sys
import time
from datetime import UTC, datetime
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

from ux32_review import VteSession, sha256_file  # noqa: E402


def load_fixtures(path: Path):
    import importlib.util

    directory = str(path.parent)
    if directory not in sys.path:
        sys.path.insert(0, directory)
    spec = importlib.util.spec_from_file_location("ux33_shared_fixtures_timing", path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def flat(text: str) -> str:
    return " ".join(text.split())


def wait_text(session: VteSession, predicate, timeout: float, label: str) -> str:
    deadline = time.monotonic() + timeout
    last = ""
    while time.monotonic() < deadline:
        session.pump(0.004)
        last = session.text()
        if predicate(last):
            return last
    raise TimeoutError(f"{label}\n--- screen ---\n{last}")


def overview_ready(text: str) -> bool:
    f = flat(text)
    return (
        "Overview" in text
        and "You asked" in f
        and "Agent reported" in f
        and "drop the refund flag" in f
        and "Loading" not in text
    )


def roster_ready(text: str, title: str) -> bool:
    return "command center" in text and title in text and "Loading" not in text


def reader_ready(text: str) -> bool:
    f = flat(text)
    return (
        "Agent reply" in f
        and "readable" in f
        and "Restore the flag before retrying" in f
        and "Loading" not in text
    )


def open_overview(session: VteSession, title: str) -> float:
    session.settle(quiet=0.18, timeout=1.5)
    start = time.monotonic()
    session.key("\r")
    wait_text(session, overview_ready, 8.0, "overview_ready")
    elapsed = (time.monotonic() - start) * 1000.0
    session.settle(quiet=0.15, timeout=1.0)
    return round(elapsed, 3)


def back_to_roster(session: VteSession, title: str) -> None:
    for _ in range(4):
        session.key("\x1b")
        session.settle(quiet=0.1, timeout=0.6)
        if roster_ready(session.text(), title):
            return
    raise TimeoutError("could not return to roster")


def open_reader(session: VteSession) -> float:
    session.settle(quiet=0.12, timeout=0.8)
    start = time.monotonic()
    session.key("r")
    wait_text(session, reader_ready, 8.0, "reader_ready")
    elapsed = (time.monotonic() - start) * 1000.0
    session.settle(quiet=0.12, timeout=0.8)
    return round(elapsed, 3)


def back_to_overview(session: VteSession) -> None:
    for _ in range(3):
        session.key("\x1b")
        session.settle(quiet=0.12, timeout=0.8)
        if overview_ready(session.text()):
            return
    raise TimeoutError("could not return to overview")


def measure_size(binary: Path, fx, meta: dict, cols: int, rows: int, warm_count: int = 3) -> dict:
    title = meta["title"]
    # Cold Overview: fresh process, first Enter from roster.
    cold = VteSession(binary, fx.home, fx.db, cols, rows)
    cold.private_sentinels = []
    try:
        wait_text(cold, lambda t: roster_ready(t, title), 10.0, "cold roster")
        cold_overview = open_overview(cold, title)
        # Cold reply reveal in the same cold process (first reveal).
        cold_reply = open_reader(cold)
    finally:
        cold.close()

    # Warm Overview: one process, back to roster and Enter five times.
    warm = VteSession(binary, fx.home, fx.db, cols, rows)
    warm.private_sentinels = []
    try:
        wait_text(warm, lambda t: roster_ready(t, title), 10.0, "warm roster")
        overview_samples = []
        for index in range(warm_count):
            if index == 0:
                wait_text(warm, lambda t: roster_ready(t, title), 3.0, "warm roster0")
            else:
                back_to_roster(warm, title)
            overview_samples.append(open_overview(warm, title))
        # Warm reply reveal: reader -> Esc Overview -> r repeated.
        reply_samples = []
        if not overview_ready(warm.text()):
            raise TimeoutError("warm Overview not ready before reply reveal")
        for _ in range(warm_count):
            reply_samples.append(open_reader(warm))
            back_to_overview(warm)
    finally:
        warm.close()

    def summary(cold_ms: float, warm_ms: list[float]) -> dict:
        return {
            "cold_ms": cold_ms,
            "warm_ms": warm_ms,
            "warm_median_ms": round(statistics.median(warm_ms), 3),
            "warm_min_ms": min(warm_ms),
            "warm_max_ms": max(warm_ms),
            "n_warm": len(warm_ms),
        }

    return {
        "size": f"{cols}x{rows}",
        "overview": summary(cold_overview, overview_samples),
        "reply_reveal": summary(cold_reply, reply_samples),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--fixtures", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--now", default=None)
    parser.add_argument("--sizes", nargs="+", default=["80x24", "120x36"])
    parser.add_argument("--warm-samples", type=int, default=5)
    args = parser.parse_args()
    binary = (args.bin_dir / "agenturm").resolve()
    if not binary.is_file():
        raise SystemExit(f"missing {binary}")
    fx_module = load_fixtures(args.fixtures.resolve())
    now = datetime.fromisoformat(args.now) if args.now else datetime.now(UTC)
    if now.tzinfo is None:
        now = now.replace(tzinfo=UTC)
    fixture_root = Path(
        os.environ.get("UX33_TIMING_FIXTURE_ROOT", "/tmp/opencode/ux33-timing-fixtures")
    )
    if fixture_root.exists():
        import shutil

        shutil.rmtree(fixture_root)
    fixture_root.mkdir(parents=True)
    fx, meta = fx_module.build_review_no_checks(
        fixture_root, args.bin_dir.resolve(), now=now, grant=True
    )
    sizes = []
    for spec in args.sizes:
        cols, rows = spec.lower().split("x")
        sizes.append((int(cols), int(rows)))
    result = {
        "kind": "automated_offscreen_vte_timing",
        "is_human_result": False,
        "created_at": datetime.now(UTC).isoformat(),
        "anchor_now": now.isoformat(),
        "binary": {
            "path": str(binary),
            "sha256": sha256_file(binary),
        },
        "fixture_module": {
            "path": str(args.fixtures.resolve()),
            "sha256": sha256_file(args.fixtures.resolve()),
        },
        "fixture": "review-no-checks",
        "warm_samples": args.warm_samples,
        "sizes": [
            measure_size(binary, fx, meta, c, r, args.warm_samples)
            for c, r in sizes
        ],
        "definitions": {
            "cold": "fresh cockpit process, first key action after roster is ready",
            "warm": "same already-started process; reset with Escape back to roster/Overview",
            "overview": "Enter on selected roster row to Overview showing request, Agent reported and observed work",
            "reply_reveal": "r on Overview to Agent reply reader with visible reply body",
            "poll_interval_ms": 4,
        },
        "notes": [
            "Automated debug-profile offscreen VTE timings, not human measurements",
            f"One cold + {args.warm_samples} warm samples; median/min/max only",
            "Includes local file read/verify and UI render in the event loop",
        ],
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
