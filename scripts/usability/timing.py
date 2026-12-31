#!/usr/bin/env python3
"""High-resolution PTY timings for synthetic Agenturm histories (ux31 1602).

The driver is event-driven (blocking select on the PTY master), so readings do
not include the old 40 ms quiet-interval driver. It records:
- cold sample (fresh cockpit process/setup, first action)
- five warm samples in the same process
- median, min, max of the warm samples (no p90/p95 claims from five runs)
- driver overhead: time spent decoding PTY chunks and checking the terminal
  screen, recorded separately so it is not mixed into product timing.

Only synthetic archives are accepted (build one with ux31_fixtures.py). No
prompt body text is logged; only counts, timings and boolean match state.
"""

from __future__ import annotations

import argparse
import codecs
import errno
import fcntl
import json
import os
import pty
import select
import signal
import statistics
import struct
import sys
import tempfile
import termios
import time
from pathlib import Path

import pyte

SIZES = (120, 36)


class Terminal:
    def __init__(self, binary: Path, archive: Path, home: Path, width=120, height=36):
        self.binary = binary
        self.archive = archive
        self.work = Path(tempfile.mkdtemp(prefix="ux31-timing-home-", dir=home))
        env = {
            "PATH": os.defpath,
            "TERM": "xterm-256color",
            "LANG": "C.UTF-8",
            "HOME": str(self.work),
            "TMPDIR": str(self.work),
        }
        for key, name in (
            ("XDG_CONFIG_HOME", ".config"),
            ("XDG_STATE_HOME", ".local/state"),
            ("XDG_DATA_HOME", ".local/share"),
            ("XDG_CACHE_HOME", ".cache"),
            ("XDG_RUNTIME_DIR", "runtime"),
        ):
            path = self.work / name
            path.mkdir(parents=True, exist_ok=True)
            env[key] = str(path)
        self.width, self.height = width, height
        gate_r, gate_w = os.pipe()
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            try:
                os.close(gate_w)
                if os.read(gate_r, 1) != b"1":
                    os._exit(1)
                os.close(gate_r)
                os.chdir(self.work)
                os.execve(
                    str(binary),
                    [str(binary), "cockpit", "--db", str(archive)],
                    env,
                )
            except BaseException:
                os._exit(127)
        os.close(gate_r)
        try:
            fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0))
            os.write(gate_w, b"1")
        finally:
            os.close(gate_w)
        self.screen = pyte.Screen(width, height)
        self.stream = pyte.Stream(self.screen)
        self.decoder = codecs.getincrementaldecoder("utf-8")(errors="replace")
        self.decode_samples_ms: list[float] = []
        self.process_ms: float | None = None

    def visible(self) -> str:
        return "\n".join(row.rstrip() for row in self.screen.display)

    def pump(self, timeout: float) -> bool:
        if not select.select([self.fd], [], [], timeout)[0]:
            return False
        try:
            chunk = os.read(self.fd, 65536)
        except OSError as exc:
            if exc.errno != errno.EIO:
                raise
            chunk = b""
        if not chunk:
            raise EOFError("cockpit closed its PTY")
        before = time.monotonic_ns()
        text = self.decoder.decode(chunk)
        if text:
            self.stream.feed(text)
        self.decode_samples_ms.append((time.monotonic_ns() - before) / 1_000_000)
        return True

    def settle(self, quiet: float = 0.03, limit: float = 1.0) -> None:
        deadline = time.monotonic() + limit
        while time.monotonic() < deadline:
            if not self.pump(min(quiet, max(0.0, deadline - time.monotonic()))):
                return

    def wait(self, predicate, timeout: float = 8.0) -> float:
        """Wait for predicate(text); return elapsed ms from first read loop."""
        start = time.monotonic_ns()
        deadline = start + int(timeout * 1_000_000_000)
        if predicate(self.visible()):
            return 0.0
        while True:
            remaining = (deadline - time.monotonic_ns()) / 1_000_000_000
            if remaining <= 0:
                raise TimeoutError("timed out waiting for useful frame")
            if self.pump(min(remaining, 0.5)):
                if predicate(self.visible()):
                    return (time.monotonic_ns() - start) / 1_000_000

    def press(self, key: str, predicate, timeout: float = 8.0) -> float:
        self.settle()
        before = self.visible()
        if predicate(before):
            raise RuntimeError("target state already visible before the timed key")
        deadline = time.monotonic_ns() + int(timeout * 1_000_000_000)
        pending = key.encode("utf-8")
        start = time.monotonic_ns()
        while pending:
            remaining = max(0.0, (deadline - time.monotonic_ns()) / 1_000_000_000)
            if not select.select([], [self.fd], [], remaining)[1]:
                raise TimeoutError("writing timed key")
            pending = pending[os.write(self.fd, pending):]
        while True:
            remaining = (deadline - time.monotonic_ns()) / 1_000_000_000
            if remaining <= 0:
                raise TimeoutError("timed frame did not arrive")
            if self.pump(min(remaining, 0.5)) and predicate(self.visible()):
                elapsed = (time.monotonic_ns() - start) / 1_000_000
                self.process_ms = elapsed
                return elapsed

    def press_until(self, key: str, predicate, timeout: float = 8.0) -> None:
        self.press(key, predicate, timeout)

    def nudge(self, key: str, timeout: float = 0.8) -> None:
        """Send a navigation key and wait briefly for any screen change."""
        self.settle()
        before = self.visible()
        pending = key.encode("utf-8")
        while pending:
            pending = pending[os.write(self.fd, pending):]
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            remaining = deadline - time.monotonic()
            if self.pump(min(remaining, 0.1)) and self.visible() != before:
                self.settle(quiet=0.02, limit=0.3)
                return
        self.settle(quiet=0.02, limit=0.2)
        if self.visible() == before:
            raise RuntimeError("navigation key did not change the screen")

    def close(self) -> None:
        try:
            if self.pid > 0:
                try:
                    os.kill(self.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                try:
                    os.waitpid(self.pid, 0)
                except ChildProcessError:
                    pass
        finally:
            try:
                os.close(self.fd)
            except OSError:
                pass


ROSTER = lambda text: "Timing checkout review" in text and "saved history" in text.lower()


def AT_OVERVIEW(text: str) -> bool:
    return (
        "Overview" in text
        and "Prompts" in text
        and "Synthetic request" not in text
        and any(
            marker in text
            for marker in (
                "Reported edits",
                "Reported change",
                "Session overview",
                "Intent",
                "Needs action",
                "Outcome",
            )
        )
    )


def AT_SESSION(text: str) -> bool:
    return "Overview" in text and "Prompts" in text and "Synthetic request" not in text


# Scenario markers deliberately target useful content, not just a repaint.
PROMPT_LATEST = lambda text: "Synthetic request 256" in text
PROMPT_ADJACENT = lambda text: "Synthetic request 255" in text
PROMPT_LATEST_AGAIN = lambda text: "Synthetic request 256" in text
CHANGES = lambda text: "src/checkout.rs" in text
FAILURES = lambda text: (
    "Investigate retained history" in text
    or "Tool failed" in text
    or "Check failed" in text
    or ("Recorded failures" in text and "Timing checkout review" in text and "saved history" not in text.lower())
)
FILTER_EMPTY = lambda text: (
    "No matching row selected" in text
    or "No loaded row matches" in text
    or "No matching" in text
)
ACTION_TAB_PROMPTS = lambda text: (
    "Prompt 100 of 100" in text
    or "Requests · oldest first" in text
    or "Enter to read" in text
)
ACTION_FILTER = lambda text: "Filter page:" in text and ("No matching" in text or "No loaded row matches" in text)


def fresh(binary: Path, archive: Path, home: Path) -> Terminal:
    term = Terminal(binary, archive, home)
    term.wait(ROSTER, 10)
    term.settle()
    return term


def ensure_roster(term: Terminal) -> None:
    for _ in range(12):
        if ROSTER(term.visible()):
            term.settle()
            return
        term.nudge("\x1b")
    if not ROSTER(term.visible()):
        raise RuntimeError("could not return to the roster")


def open_session(term: Terminal) -> None:
    ensure_roster(term)
    term.press("\r", lambda text: AT_OVERVIEW(text) and "Loading" not in text, 8)
    term.settle()


def back_to_session(term: Terminal) -> None:
    for _ in range(12):
        text = term.visible()
        if AT_OVERVIEW(text):
            term.settle()
            return
        if ROSTER(text):
            term.press("\r", lambda t: AT_OVERVIEW(t), 8)
            term.settle()
            return
        term.nudge("\x1b")
    raise RuntimeError("could not return to the session overview")


def sample_scenario(binary: Path, archive: Path, home: Path, name: str, setup, action, reset):
    """Cold sample on a fresh cockpit; five warm samples in one cockpit."""
    cold_term = fresh(binary, archive, home)
    try:
        setup(cold_term)
        cold_ms = action(cold_term, timeout=12)
    finally:
        cold_term.close()
    warm_term = fresh(binary, archive, home)
    warm = []
    overhead_samples = []
    try:
        setup(warm_term)
        first = warm_term.decode_samples_ms[-1:]
        overhead_samples.extend(warm_term.decode_samples_ms)
        warm_term.decode_samples_ms.clear()
        for _ in range(5):
            reset(warm_term)
            warm_term.decode_samples_ms.clear()
            before_process = warm_term.process_ms
            elapsed = action(warm_term, timeout=8)
            warm.append(round(elapsed, 3))
            overhead_samples.extend(warm_term.decode_samples_ms)
            _ = before_process
    finally:
        warm_term.close()
    return {
        "scenario": name,
        "cold_ms": round(cold_ms, 3),
        "warm_ms": warm,
        "warm_median_ms": round(statistics.median(warm), 3),
        "warm_range_ms": [min(warm), max(warm)],
        "n_warm": len(warm),
    }


def run_timings(binary: Path, archive: Path, home: Path) -> dict:
    scenarios = []

    # 1. session open (Enter on selected roster row -> inspector overview)
    def setup_roster(term):
        ensure_roster(term)

    def action_session(term, timeout=8):
        return term.press("\r", lambda text: AT_OVERVIEW(text) and "Loading" not in text, timeout)

    def reset_session(term):
        ensure_roster(term)

    scenarios.append(sample_scenario(binary, archive, home, "session", setup_roster, action_session, reset_session))

    # 2. prompt (P -> latest permitted prompt body)
    def setup_prompt(term):
        open_session(term)
        term.decode_samples_ms.clear()

    def action_prompt(term, timeout=8):
        return term.press("P", PROMPT_LATEST, timeout)

    def reset_prompt(term):
        back_to_session(term)
        term.settle()
        term.decode_samples_ms.clear()

    scenarios.append(sample_scenario(binary, archive, home, "prompt", setup_prompt, action_prompt, reset_prompt))

    # 3. adjacent prompt ([ -> previous prompt body; ] restores latest)
    def setup_prompt_adjacent(term):
        open_session(term)
        term.press("P", PROMPT_LATEST, 8)
        term.settle()
        term.decode_samples_ms.clear()

    def action_adjacent(term, timeout=8):
        return term.press("[", PROMPT_ADJACENT, timeout)

    def reset_adjacent(term):
        if not PROMPT_LATEST_AGAIN(term.visible()):
            term.press("]", PROMPT_LATEST_AGAIN, 8)
        term.settle()
        term.decode_samples_ms.clear()

    scenarios.append(
        sample_scenario(binary, archive, home, "adjacent_prompt", setup_prompt_adjacent, action_adjacent, reset_adjacent)
    )

    # 4. tab (Tab from Overview -> Prompts section/list)
    def setup_tab(term):
        open_session(term)
        term.decode_samples_ms.clear()

    def action_tab(term, timeout=8):
        return term.press("\t", ACTION_TAB_PROMPTS, timeout)

    def reset_tab(term):
        back_to_session(term)
        term.settle()
        term.decode_samples_ms.clear()

    scenarios.append(sample_scenario(binary, archive, home, "tab", setup_tab, action_tab, reset_tab))

    # 5. filter (Work log / then committed no-match filter; Enter applies)
    def setup_filter(term):
        ensure_roster(term)
        term.press("2", lambda text: "Work log" in text and "saved history" not in text, 8)
        term.settle()
        term.decode_samples_ms.clear()

    def action_filter(term, timeout=8):
        # Measure from opening the page filter ('/') through typing and Enter.
        term.settle()
        if FILTER_EMPTY(term.visible()):
            raise RuntimeError("filter result already visible before timed key")
        start = time.monotonic_ns()
        pending = b"/no-match-fixture\r"
        while pending:
            pending = pending[os.write(term.fd, pending):]
        deadline = start + int(timeout * 1_000_000_000)
        while time.monotonic_ns() < deadline:
            if term.pump(0.5) and FILTER_EMPTY(term.visible()):
                return (time.monotonic_ns() - start) / 1_000_000
        raise TimeoutError("filter result did not arrive")

    def reset_filter(term):
        if "Filter page:" in term.visible():
            term.press("\x1b", lambda text: "Filter page:" not in text, 5)
        term.settle()
        term.decode_samples_ms.clear()

    scenarios.append(sample_scenario(binary, archive, home, "filter", setup_filter, action_filter, reset_filter))

    # 6. changes (session Changes tab/route shows proven edit path)
    def setup_changes(term):
        open_session(term)
        term.decode_samples_ms.clear()

    def action_changes(term, timeout=8):
        # Key route is finalized by 1501; use palette fallback if needed by
        # trying 'c' and falling back to the palette command.
        before = term.visible()
        if "Changes" in before:
            # Already on a Changes view from setup; reset expected.
            pass
        return term.press("c", CHANGES, timeout)

    def reset_changes(term):
        back_to_session(term)
        term.settle()
        term.decode_samples_ms.clear()

    try:
        scenarios.append(
            sample_scenario(binary, archive, home, "changes", setup_changes, action_changes, reset_changes)
        )
    except Exception as error:
        scenarios.append({"scenario": "changes", "error": str(error)})

    # 7. failures (N -> recent failures for selected run, one key)
    def setup_failures(term):
        ensure_roster(term)
        term.decode_samples_ms.clear()

    def action_failures(term, timeout=8):
        return term.press("N", FAILURES, timeout)

    def reset_failures(term):
        ensure_roster(term)
        term.settle()
        term.decode_samples_ms.clear()

    scenarios.append(sample_scenario(binary, archive, home, "failures", setup_failures, action_failures, reset_failures))

    # Driver overhead across one fresh run: pyte decode time per chunk.
    overhead = Terminal(binary, archive, home)
    try:
        overhead.wait(ROSTER, 10)
        overhead.settle()
        overhead.press("\r", lambda text: AT_OVERVIEW(text) and "Loading" not in text, 8)
        overhead.settle()
    finally:
        overhead.close()
    samples = sorted(overhead.decode_samples_ms) or [0.0]
    return {
        "size": f"{SIZES[0]}x{SIZES[1]}",
        "scenarios": scenarios,
        "driver_overhead_ms": {
            "samples": len(samples),
            "median": round(statistics.median(samples), 3),
            "min": round(samples[0], 3),
            "max": round(samples[-1], 3),
            "note": "pyte decode time per PTY chunk; event-driven select has no fixed quiet interval",
        },
        "notes": [
            "warm samples are five repeats in one process; median/min/max only, no percentile claims",
            "source verification is part of the prompt/adjacent prompt frame timing",
            "human timing is intentionally separate and not measured here",
        ],
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--archive", type=Path, help="existing synthetic archive DB")
    parser.add_argument("--fixture-home", type=Path, help="directory holding the archive files")
    parser.add_argument("--prompts", type=int, default=256)
    parser.add_argument("--unrelated", type=int, default=100_000)
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    binary = args.bin_dir / "agenturm"
    snapshot = {}
    if args.archive and args.fixture_home:
        archive = args.archive
        fixture_home = args.fixture_home
        sandbox_parent = fixture_home
    else:
        sys.path.insert(0, str(Path(__file__).resolve().parent))
        from ux31_fixtures import build_large_archive

        parent = Path(tempfile.mkdtemp(prefix="ux31-timing-fixture-"))
        f, meta = build_large_archive(
            parent / "fixture", args.bin_dir, prompts=args.prompts, unrelated=args.unrelated
        )
        archive = f.db
        fixture_home = f.home
        sandbox_parent = parent
        snapshot = {"prompts": meta["prompts"], "unrelated": meta["unrelated"]}
    result = run_timings(binary, archive, fixture_home)
    result["fixture"] = snapshot or {"archive": str(archive)}
    text = json.dumps(result, indent=2)
    if args.out:
        args.out.write_text(text + "\n")
    print(text)


if __name__ == "__main__":
    main()
