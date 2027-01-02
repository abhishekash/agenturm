#!/usr/bin/env python3
"""UX34 baseline usability capture for the previous CI-qualified candidate.

Builds only disposable synthetic histories under a caller-supplied scratch root
(default ``/tmp/opencode/ux34-baseline-fixtures``), renders the real cockpit in
an offscreen Linux VTE terminal at 160x45, 120x36, 80x24 and 60x18, and writes
frames plus a manifest under a caller-supplied artifact root (default
``/home/abhishekash/abhi-codes/agentic/agenturm-decision-plan/ux34/baseline``).

Representative workflows:
  review-no-checks            completed review with no checks
  implementation              completed implementation with passing check
  failed-verification         failed checkout verification
  research-no-checks          completed research with no checks
  live-updating               active/no-completion-boundary synthetic snapshot
  delegated-worker-failure    completed parent plus failed delegated worker
  long-reply-conclusion       ~9.9 KiB reply with a conclusion prefix
  permission-denied           completed review with assistant reply grant absent
  generic-operation-labels    named file/shell work shown through generic labels

Every identifier, path, request, reply and tool payload is synthetic. No
personal history database is accepted or read. Captures record the baseline
binary SHA-256, fixture metadata summaries, rendered screens, task key
sequences, advertised key results, and verification that Agents plus opened
Overview and Review frames exist for every size.

Automated offscreen VTE captures only; not a human usability study.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import sqlite3
import sys
import time
from contextlib import closing
from datetime import UTC, datetime
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(SCRIPT_DIR))

from ux32_review import VteSession, sha256_file  # noqa: E402
from ux33_review import parse_hints, select_row, selected_row  # noqa: E402
import ux33_fixtures as fx  # noqa: E402

DEFAULT_BINARY = Path(
    "/home/abhishekash/abhi-codes/agentic/agenturm-ux33/repair739/"
    "candidate-bin/agenturm"
)
EXPECTED_BINARY_SHA256 = (
    "79baa7667142ca61a3d128ee250dc16c3d61f9c3d37d82d33b0d1be20a05d2f8"
)
DEFAULT_OUT = Path(
    "/home/abhishekash/abhi-codes/agentic/agenturm-decision-plan/ux34/baseline"
)
DEFAULT_FIXTURE_ROOT = Path("/tmp/opencode/ux34-baseline-fixtures")
DEFAULT_SIZES = [(160, 45), (120, 36), (80, 24), (60, 18)]

CANARY = fx.CANARY
ASSISTANT_KIND = fx.ASSISTANT_KIND

SCENARIOS = [
    "review-no-checks",
    "implementation",
    "failed-verification",
    "research-no-checks",
    "live-updating",
    "delegated-worker-failure",
    "long-reply-conclusion",
    "permission-denied",
    "generic-operation-labels",
]

# The previous CI-qualified baseline binary has classic Agents/Overview/Review
# screens. These keys are always exercised in both roster and Overview contexts
# ("q" is last and safe because it quits the capture process).
TASK_KEYS_ROSTER = [
    "Up",
    "Down",
    "Enter",
    "Esc",
    "Tab",
    "/",
    "Space",
    "r",
    "c",
    "s",
    "a",
    "?",
    "Ctrl+P",
]
TASK_KEYS_OVERVIEW = [
    "Up",
    "Down",
    "Enter",
    "Esc",
    "Tab",
    "/",
    "Space",
    "r",
    "c",
    "s",
    "a",
    "?",
    "Ctrl+P",
]

KEY_SEQUENCE = {
    "Up": "\x1b[A",
    "Down": "\x1b[B",
    "Enter": "\r",
    "Esc": "\x1b",
    "Tab": "\t",
    "/": "/",
    "Space": " ",
    "F1": "\x1bOP",
    "F2": "\x1bOQ",
    "F3": "\x1bOR",
    "F4": "\x1bOS",
    "PgUp": "\x1b[5~",
    "PgDn": "\x1b[6~",
}


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def key_sequence(token: str) -> str:
    token = token.strip()
    if token in KEY_SEQUENCE:
        return KEY_SEQUENCE[token]
    low = token.lower()
    if low in {
        "enter",
        "return",
        "esc",
        "escape",
        "tab",
        "space",
        "up",
        "down",
        "left",
        "right",
        "pgup",
        "pgdn",
    }:
        mapping = {
            "enter": "\r",
            "return": "\r",
            "esc": "\x1b",
            "escape": "\x1b",
            "tab": "\t",
            "space": " ",
            "up": "\x1b[A",
            "down": "\x1b[B",
            "left": "\x1b[D",
            "right": "\x1b[C",
            "pgup": "\x1b[5~",
            "pgdn": "\x1b[6~",
        }
        return mapping[low]
    m = re.fullmatch(r"ctrl\+([A-Za-z])", token, re.I)
    if m:
        return chr(ord(m.group(1).upper()) - 64)
    m = re.fullmatch(r"shift\+([A-Za-z])", token, re.I)
    if m:
        return m.group(1).upper()
    if len(token) == 1:
        return token
    raise ValueError(f"unsupported key token {token!r}")


def canonical_key(token: str) -> str:
    token = token.strip()
    names = {
        "enter": "Enter",
        "return": "Enter",
        "esc": "Esc",
        "escape": "Esc",
        "tab": "Tab",
        "space": "Space",
        "up": "Up",
        "down": "Down",
        "pgup": "PgUp",
        "pgdn": "PgDn",
        "f1": "F1",
        "f2": "F2",
        "f3": "F3",
        "f4": "F4",
    }
    low = token.lower()
    if low in names:
        return names[low]
    m = re.fullmatch(r"ctrl\+([a-z])", token, re.I)
    if m:
        return f"Ctrl+{m.group(1).upper()}"
    m = re.fullmatch(r"shift\+([a-z])", token, re.I)
    if m:
        return f"Shift+{m.group(1).upper()}"
    return token


def safe_key_name(token: str) -> str:
    return (
        token.replace("+", "-")
        .replace("/", "slash")
        .replace("?", "question")
        .replace(" ", "space")
    )


def clean_lines(text: str) -> list[str]:
    return [line.rstrip() for line in text.splitlines() if line.strip()]


def diff_summary(before: str, after: str, limit: int = 4) -> str:
    bl, al = before.splitlines(), after.splitlines()
    diffs: list[str] = []
    for index in range(max(len(bl), len(al))):
        b = bl[index] if index < len(bl) else ""
        a = al[index] if index < len(al) else ""
        if a.strip() and a != b:
            diffs.append(f"line {index + 1}: {a.strip()[:140]}")
            if len(diffs) >= limit:
                break
    return " | ".join(diffs)


def advertised_hints(text: str) -> list[dict]:
    """Collect visible key hints from header, action/access rows and footer.

    The footer wraps at narrow widths (for example ``u`` at the end of one line
    and ``usage`` on the next). Joining those lines with the same two-space
    separator lets ``parse_hints`` recover ``u usage`` while avoiding arbitrary
    data rows from the screen body.
    """
    lines = [line.rstrip() for line in text.splitlines()]
    nonempty = [line for line in lines if line.strip()]
    header = nonempty[:4]
    footer = nonempty[-4:]
    special = [
        line
        for line in lines
        if re.search(r"(?:\bAction\b|\bReply access\b|\bPermits:\b)", line)
    ]
    combined = "\n".join(header + special + footer)
    hints: list[dict] = []
    seen: set[tuple[str, str]] = set()
    noise_labels = {"ready", "shown", "recorded states", "1]"}
    for hint in parse_hints(combined):
        label = hint["label"].strip()
        if not label or label.lower() in noise_labels:
            continue
        token = canonical_key(hint["key"])
        key = (token.lower(), label.lower())
        if key in seen:
            continue
        seen.add(key)
        hints.append(
            {
                "key": token,
                "raw_key": hint["key"],
                "label": label,
                "line": hint["line"],
            }
        )
    if "Tab/←→ sections" in combined:
        key = ("tab", "sections")
        if key not in seen:
            seen.add(key)
            hints.append(
                {
                    "key": "Tab",
                    "raw_key": "Tab",
                    "label": "sections",
                    "line": "Tab/←→ sections",
                }
            )
    return hints


def screen_destination(text: str, context: str) -> str:
    flat = re.sub(r"\s+", " ", text).strip()
    low = flat.lower()
    if not flat:
        return "blank/quit"
    if "agent reply access" in low or "permits:" in low:
        return "Reply access modal"
    if "command palette" in low:
        return "Command palette"
    if "╭ inspect" in low or "inspect destinations" in low:
        return "Inspect picker"
    if "╭ appearance" in low:
        return "Themes modal"
    if "╭ help" in low or re.match(r"^\s*help\s+·", low):
        return "Help"
    if "search sessions" in low:
        return "Search sessions"
    if "search loaded prompts" in low or "no loaded prompt matches" in low:
        return "Prompt search"
    if "request ·" in low or "prompt ─" in low or "enter to read this prompt" in low:
        return "Prompts section"
    if "agent reply ·" in low:
        return "Reply reader"
    if "review ─" in low or "review controls" in low:
        return "Review"
    if "changes ─" in low:
        return "Changes"
    if "work log  session details" in low or "work log ─" in low:
        return "Work log"
    if "usage  ·" in low or "usage ·" in low:
        return "Usage"
    if re.search(r"(?m)^\s*Traces\s*$", text):
        return "Traces"
    if "recorded failures" in low and text.lstrip().lower().startswith("recorded failures"):
        return "Recorded failures"
    if "overview prompts changes activity usage" in low and "you asked" in low:
        return "Overview"
    if "clipboard request sent" in low:
        return "Clipboard notice"
    if "command center" in low:
        return "Agents"
    if "overview" in low and "you asked" in low:
        return "Overview"
    first = clean_lines(text)
    return first[0][:80] if first else "unknown"


def settle_change(session: VteSession, before: str, timeout: float = 0.7) -> tuple[str, bool]:
    deadline = time.monotonic() + timeout
    last = before
    while time.monotonic() < deadline:
        session.pump(0.04)
        last = session.text()
        if last != before:
            session.settle(quiet=0.12, timeout=0.8)
            return session.text(), True
    return last, False


def ensure_roster(session: VteSession, title: str) -> str:
    for attempt in range(10):
        text = session.text()
        overlay = any(
            marker in text
            for marker in [
                "Search sessions",
                "Command palette",
                "╭ Help",
                "╭ Inspect",
                "╭ Appearance",
                "Permits:",
                "Agent reply access",
                "Request ·",
                "Review ─",
            ]
        )
        top_is_recorded = text.lstrip().startswith("Recorded failures")
        if (
            "command center" in text
            and title in text
            and "Loading" not in text
            and not overlay
            and not top_is_recorded
        ):
            session.settle(quiet=0.15, timeout=0.8)
            return session.text()
        if attempt >= 3 and ("Work log ─" in text or "Review ─" in text):
            session.key("1")
            session.pump(0.12)
        session.key("\x1b")
        session.pump(0.12)
        session.settle(quiet=0.12, timeout=0.7)
    text = session.text()
    if "command center" in text and title not in text:
        session.key("a")
        session.pump(0.15)
        session.settle(quiet=0.15, timeout=1.0)
        if title in session.text() and "command center" in session.text():
            return session.text()
    raise RuntimeError(f"could not restore Agents roster for {title!r}:\n{text[:1000]}")


def ensure_overview(session: VteSession, title: str) -> str:
    for _ in range(10):
        text = session.text()
        overlay = any(
            marker in text
            for marker in [
                "Search loaded prompts",
                "No loaded prompt matches",
                "╭ Help",
                "╭ Appearance",
                "Command palette",
                "Permits:",
                "Agent reply access",
                "Request ·",
                "Agent reply ·",
                "Review ─",
                "Work log  Session details",
                "Changes ─",
                "Work log ─",
                "Usage  ·",
                "Traces ─",
            ]
        )
        if (
            title in text
            and "Overview Prompts Changes Activity Usage" in text
            and "You asked" in text
            and "Loading" not in text
            and not overlay
        ):
            session.settle(quiet=0.18, timeout=0.9)
            return session.text()
        if "command center" in text and "Overview Prompts" not in text:
            try:
                select_row(session, title)
            except Exception:
                try:
                    ensure_roster(session, title)
                    select_row(session, title)
                except Exception:
                    pass
            session.key("\r")
            deadline = time.monotonic() + 5.0
            while time.monotonic() < deadline:
                session.pump(0.05)
                current = session.text()
                if title in current and "Overview" in current and "Loading" not in current:
                    break
            session.settle(quiet=0.22, timeout=1.0)
            continue
        session.key("\x1b")
        session.pump(0.12)
        session.settle(quiet=0.12, timeout=0.8)
    raise RuntimeError(f"could not restore Overview for {title!r}:\n{session.text()[:1000]}")


def wait_overview(session: VteSession, title: str, timeout: float = 10.0) -> str:
    deadline = time.monotonic() + timeout
    last = ""
    while time.monotonic() < deadline:
        session.pump(0.05)
        last = session.text()
        if (
            title in last
            and "Overview" in last
            and "You asked" in last
            and "Loading" not in last
        ):
            session.settle(quiet=0.35, timeout=2.0)
            return session.text()
    raise TimeoutError(f"Overview for {title!r} did not open:\n{last[:1000]}")


def wait_review(session: VteSession, title: str, timeout: float = 6.0) -> str:
    deadline = time.monotonic() + timeout
    last = ""
    while time.monotonic() < deadline:
        session.pump(0.05)
        last = session.text()
        if (
            "Review" in last
            and (
                "Review ─" in last
                or "Copy selected view" in last
                or "Export selected view" in last
                or "Review controls" in last
            )
            and "Loading" not in last
        ):
            session.settle(quiet=0.25, timeout=1.5)
            return session.text()
    raise TimeoutError(f"Review for {title!r} did not open:\n{last[:1000]}")


def build_delegated_worker_failure(root: Path, bin_dir: Path, *, now: datetime | None = None):
    """Completed parent plus a delegated child worker that failed verification."""
    f = fx.Fixture(root, bin_dir)
    _, base = fx._base(now, minutes=6)
    project = fx._workspace(f, "ux34-delegation-worker")
    parent_source = "harness.opencode.ux34parent"
    parent_session = "ses_ux34parent"
    child_source = "harness.opencode.ux34child"
    child_session = "ses_ux34child"
    parent_db = f.home / "parent.db"
    child_db = f.home / "child.db"
    fx._single_turn_db(
        parent_db,
        base,
        parent_session,
        project,
        "Delegated failure review",
        request="Review the payment retry work delegated to the worker.",
        reply="Reviewed the worker retry change; a delegated worker failed.",
        outcome="succeeded",
        finished=True,
    )
    fx._single_turn_db(
        child_db,
        base,
        child_session,
        project,
        "Worker retry failure",
        request="Update the payment retry guard and run checkout tests.",
        reply="The payment retry guard update did not complete because the test failed.",
        tools=[
            {
                "call_id": "call_child_fail",
                "name": "shell",
                "command": "pytest tests -q",
                "exit_code": 1,
                "output": CANARY + "-child-fail-output",
            }
        ],
        outcome="failed",
        finished=True,
    )
    with closing(sqlite3.connect(child_db)) as db:
        db.execute(
            "UPDATE session_v2 SET parent_id=? WHERE id=?",
            (parent_session, child_session),
        )
        db.commit()
    config = fx._configure_multi(
        f,
        [
            ("opencode", parent_source, parent_db),
            ("opencode", child_source, child_db),
        ],
    )
    meta = fx._finish_opencode_fixture(
        f,
        config,
        parent_source,
        parent_session,
        "Delegated failure review",
        project,
        grant=True,
        expected={
            "scenario": "delegated-worker-failure",
            "request": "Review the payment retry work delegated to the worker.",
            "reply": "Reviewed the worker retry change; a delegated worker failed.",
            "worker_source": child_source,
            "worker_session": child_session,
            "worker_title": "Worker retry failure",
            "worker_failed_check": "pytest",
            "delegation_parent_completed": True,
        },
        extra_sessions=[
            {
                "source": child_source,
                "session": child_session,
                "title": "Worker retry failure",
                "parent_session": parent_session,
            }
        ],
    )
    f.cli(
        "content",
        "grant",
        "--kind",
        ASSISTANT_KIND,
        "--config",
        str(config),
        "--source-id",
        child_source,
    )
    child_task = str(
        f.data(
            "task",
            "add",
            "--title",
            "Worker retry failure",
            "--workspace",
            project,
        )["id"]
    )
    f.cli(
        "task",
        "link",
        child_task,
        "--source-id",
        child_source,
        "--session-id",
        child_session,
    )
    meta["expected"]["worker_task_id"] = child_task
    return f, meta


def build_live_updating(root: Path, bin_dir: Path, *, now: datetime | None = None):
    """Static synthetic active snapshot with no completion boundary."""
    f = fx.Fixture(root, bin_dir)
    _, base = fx._base(now, minutes=1)
    project = fx._workspace(f, "ux34-live-updating")
    source = "harness.opencode.ux34live"
    session = "ses_ux34live"
    config = fx._configure_opencode(
        f, "ux34-live", source, f.home / "opencode.db"
    )
    fx._single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        "Live updating review",
        request="Review the live checkout retry changes while they are still running.",
        reply=(
            "I have started reviewing the live retry changes; the timeout branch "
            "is still being checked."
        ),
        tools=[
            {
                "call_id": "call_live_read",
                "name": "read",
                "path": "/synthetic/not-shown/src/checkout.rs",
                "output": CANARY + "-live-read-output",
            }
        ],
        outcome="succeeded",
        finished=False,
        updated=75,
    )
    meta = fx._finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Live updating review",
        project,
        grant=True,
        expected={
            "scenario": "live-updating",
            "request": "Review the live checkout retry changes while they are still running.",
            "reply": (
                "I have started reviewing the live retry changes; the timeout branch "
                "is still being checked."
            ),
            "live_style": "active snapshot with no completion boundary and a recent update",
            "completion_boundary": False,
        },
    )
    return f, meta


def build_generic_operation_labels(
    root: Path, bin_dir: Path, *, now: datetime | None = None
):
    """Named file read and shell verification rendered through generic labels."""
    f = fx.Fixture(root, bin_dir)
    _, base = fx._base(now, minutes=4)
    project = fx._workspace(f, "ux34-generic-operations")
    source = "harness.opencode.ux34generic"
    session = "ses_ux34generic"
    config = fx._configure_opencode(
        f, "ux34-generic", source, f.home / "opencode.db"
    )
    fx._single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        "Generic operation labels",
        request="Inspect src/checkout.rs and verify the checkout tests.",
        reply="Inspected src/checkout.rs and verified the checkout tests pass.",
        tools=[
            {
                "call_id": "call_generic_read",
                "name": "read",
                "path": "/synthetic/not-shown/src/checkout.rs",
                "output": CANARY + "-generic-read-output",
            },
            {
                "call_id": "call_generic_check",
                "name": "shell",
                "command": "pytest tests/test_checkout.py",
                "exit_code": 0,
                "output": CANARY + "-generic-test-output",
            },
        ],
        outcome="succeeded",
        finished=True,
    )
    meta = fx._finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Generic operation labels",
        project,
        grant=True,
        expected={
            "scenario": "generic-operation-labels",
            "request": "Inspect src/checkout.rs and verify the checkout tests.",
            "reply": "Inspected src/checkout.rs and verified the checkout tests pass.",
            "named_file": "/synthetic/not-shown/src/checkout.rs",
            "named_command": "pytest tests/test_checkout.py",
        },
    )
    return f, meta


def build_fixture(scenario: str, root: Path, bin_dir: Path, now: datetime):
    builders = {
        "review-no-checks": (
            "ux33_fixtures.build_review_no_checks",
            lambda r, b: fx.build_review_no_checks(r, b, now=now),
        ),
        "implementation": (
            "ux33_fixtures.build_implementation",
            lambda r, b: fx.build_implementation(r, b, now=now),
        ),
        "failed-verification": (
            "ux33_fixtures.build_failure_interruption(outcome='failed')",
            lambda r, b: fx.build_failure_interruption(
                r, b, now=now, outcome="failed"
            ),
        ),
        "research-no-checks": (
            "ux33_fixtures.build_research",
            lambda r, b: fx.build_research(r, b, now=now),
        ),
        "live-updating": (
            "ux34_baseline.build_live_updating",
            lambda r, b: build_live_updating(r, b, now=now),
        ),
        "delegated-worker-failure": (
            "ux34_baseline.build_delegated_worker_failure",
            lambda r, b: build_delegated_worker_failure(r, b, now=now),
        ),
        "long-reply-conclusion": (
            "ux33_fixtures.build_long_reply",
            lambda r, b: fx.build_long_reply(r, b, now=now),
        ),
        "permission-denied": (
            "ux33_fixtures.build_review_no_checks(grant=False)",
            lambda r, b: fx.build_review_no_checks(r, b, now=now, grant=False),
        ),
        "generic-operation-labels": (
            "ux34_baseline.build_generic_operation_labels",
            lambda r, b: build_generic_operation_labels(r, b, now=now),
        ),
    }
    builder_name, builder = builders[scenario]
    if root.exists():
        shutil.rmtree(root)
    root.mkdir(parents=True)
    f, meta = builder(root, bin_dir)
    return f, meta, builder_name


def summarize_fixture_meta(
    scenario: str,
    builder_name: str,
    meta: dict,
    root: Path,
    fixture_db: Path,
) -> dict:
    keep = [
        "source",
        "session",
        "title",
        "task_id",
        "project",
        "config",
        "assistant_grant",
        "assistant_kind",
        "worker_source",
        "worker_session",
        "worker_id",
        "extra_sessions",
    ]
    summary = {key: meta.get(key) for key in keep if key in meta}
    expected = meta.get("expected") or {}
    expected_summary: dict = {}
    for key, value in expected.items():
        if key == "assistant_events":
            expected_summary["assistant_event_count"] = len(value)
        elif isinstance(value, str):
            if len(value) > 220:
                expected_summary[key] = {
                    "preview": value[:120],
                    "bytes": len(value.encode("utf-8")),
                }
            else:
                expected_summary[key] = value
        elif isinstance(value, list):
            expected_summary[key] = {"count": len(value)}
        elif isinstance(value, dict):
            expected_summary[key] = {"keys": sorted(value)}
        else:
            expected_summary[key] = value
    summary.update(
        {
            "scenario": scenario,
            "fixture_builder": builder_name,
            "fixture_root": str(root),
            "fixture_db": str(fixture_db),
            "observation_count": len(meta.get("observations") or []),
            "expected_summary": expected_summary,
            "meta_sha256": sha256_text(
                json.dumps(meta, sort_keys=True, default=str)
            ),
        }
    )
    return summary


class Capture:
    def __init__(
        self,
        *,
        scenario: str,
        cols: int,
        rows: int,
        out_root: Path,
        session: VteSession,
    ):
        self.scenario = scenario
        self.cols = cols
        self.rows = rows
        self.size = f"{cols}x{rows}"
        self.out_root = out_root
        self.session = session
        self.frames: list[dict] = []
        self.key_tests: list[dict] = []
        self.errors: list[str] = []

    def save(self, label: str, kind: str) -> dict:
        directory = self.out_root / "frames" / self.scenario / self.size
        directory.mkdir(parents=True, exist_ok=True)
        stem = directory / label
        saved = self.session.save(stem)
        frame = {
            "label": label,
            "kind": kind,
            "size": self.size,
            "cols": self.cols,
            "rows": self.rows,
            "png": str(Path(saved["png"]).relative_to(self.out_root)),
            "text": str(Path(saved["text"]).relative_to(self.out_root)),
            "png_sha256": saved["png_sha256"],
            "text_sha256": saved["text_sha256"],
            "first_line": (
                clean_lines(saved["visible"])[0][:120]
                if clean_lines(saved["visible"])
                else ""
            ),
        }
        self.frames.append(frame)
        return {**frame, "visible": saved["visible"]}

    def save_key_frame(self, label: str, kind: str = "key") -> dict:
        directory = self.out_root / "keys" / self.scenario / self.size
        directory.mkdir(parents=True, exist_ok=True)
        stem = directory / label
        saved = self.session.save(stem)
        return {
            "label": label,
            "kind": kind,
            "size": self.size,
            "png": str(Path(saved["png"]).relative_to(self.out_root)),
            "text": str(Path(saved["text"]).relative_to(self.out_root)),
            "png_sha256": saved["png_sha256"],
            "text_sha256": saved["text_sha256"],
            "visible": saved["visible"],
        }


def press_key_test(
    capture: Capture,
    *,
    context: str,
    token: str,
    label: str | None,
    advertised: bool,
    reset,
    task_key: bool,
) -> str:
    session = capture.session
    before_text = reset()
    before_selection = selected_row(session)
    hints = advertised_hints(before_text)
    advertised_label = label
    if advertised_label is None:
        for hint in hints:
            if canonical_key(hint["key"]) == token:
                advertised_label = hint["label"]
                break
    sequence = key_sequence(token)
    session.key(sequence)
    after_text, changed = settle_change(session, before_text)
    try:
        saved = capture.save_key_frame(f"{context}-{safe_key_name(token)}")
    except Exception as exc:  # noqa: BLE001
        capture.errors.append(f"key frame {context}/{token}: {exc}")
        saved = {
            "label": f"{context}-{safe_key_name(token)}",
            "kind": "key",
            "size": capture.size,
            "png": None,
            "text": None,
            "png_sha256": None,
            "text_sha256": sha256_text(after_text),
        }
    destination = screen_destination(after_text, context)
    entry = {
        "context": context,
        "key": token,
        "advertised": advertised or advertised_label is not None,
        "advertised_label": advertised_label,
        "task_key": task_key,
        "changed": changed,
        "destination": destination,
        "first_line_after": (
            clean_lines(after_text)[0][:140] if clean_lines(after_text) else ""
        ),
        "diff": diff_summary(before_text, after_text),
        "before_selection": before_selection,
        "after_selection": selected_row(session),
        "before_text_sha256": sha256_text(before_text),
        "after_text_sha256": sha256_text(after_text),
        "after_frame": saved,
        "note": "",
    }
    if not changed:
        current_view_keys = {"1", "T", "O", "a", "Esc", "Up", "Down"}
        if token in current_view_keys:
            entry["note"] = (
                "no visible change; key is current-view/filter/reset or "
                "selection had no alternative row"
            )
        else:
            entry["note"] = "no visible change"
    capture.key_tests.append(entry)
    return after_text


def run_key_suite(
    capture: Capture,
    title: str,
    *,
    include_q: bool = True,
) -> bool:
    """Exercise task keys and every advertised key on Agents and Overview."""
    session = capture.session
    quit_ok = False
    for context, task_keys, reset in (
        (
            "agents",
            TASK_KEYS_ROSTER,
            lambda: ensure_roster(session, title),
        ),
        (
            "overview",
            TASK_KEYS_OVERVIEW,
            lambda: ensure_overview(session, title),
        ),
    ):
        base_text = reset()
        hints = advertised_hints(base_text)
        advertised_by_key: dict[str, str] = {}
        for hint in hints:
            token = canonical_key(hint["key"])
            try:
                key_sequence(token)
            except ValueError:
                capture.errors.append(
                    f"advertised key token unsupported: {hint!r}"
                )
                continue
            advertised_by_key.setdefault(token, hint["label"])
        ordered: list[tuple[str, bool, bool]] = []
        seen: set[str] = set()
        for token in task_keys:
            ordered.append((token, True, False))
            seen.add(token)
        for token, label in advertised_by_key.items():
            if token == "q" or token in seen:
                continue
            ordered.append((token, False, True))
            seen.add(token)
        for token, is_task, is_advertised in ordered:
            try:
                press_key_test(
                    capture,
                    context=context,
                    token=token,
                    label=advertised_by_key.get(token),
                    advertised=is_advertised,
                    reset=reset,
                    task_key=is_task,
                )
            except Exception as exc:  # noqa: BLE001
                capture.errors.append(f"key test {context}/{token}: {exc}")
                # Try to recover to the base screen for remaining tests.
                try:
                    ensure_roster(session, title)
                except Exception:
                    pass
    if include_q:
        try:
            ensure_overview(session, title)
            before = session.text()
            session.key("q")
            session.pump(0.4)
            after = session.text()
            exited = (not after.strip()) or (
                "command center" not in after and "Overview" not in after
            )
            capture.key_tests.append(
                {
                    "context": "overview",
                    "key": "q",
                    "advertised": False,
                    "advertised_label": None,
                    "task_key": True,
                    "changed": after != before,
                    "destination": "quit" if exited else screen_destination(after, "overview"),
                    "first_line_after": (
                        clean_lines(after)[0][:140] if clean_lines(after) else ""
                    ),
                    "diff": diff_summary(before, after),
                    "before_text_sha256": sha256_text(before),
                    "after_text_sha256": sha256_text(after),
                    "exited": exited,
                    "after_frame": None,
                    "note": "q tested last; process exited" if exited else "q did not exit",
                }
            )
            quit_ok = exited
        except Exception as exc:  # noqa: BLE001
            capture.errors.append(f"quit test: {exc}")
    return quit_ok


def capture_scenario_size(
    *,
    scenario: str,
    fixture,
    meta_summary: dict,
    binary: Path,
    cols: int,
    rows: int,
    out_root: Path,
    run_keys: bool,
) -> Capture:
    f, meta = fixture
    title = meta["title"]
    session = VteSession(binary, f.home, f.db, cols, rows)
    session.private_sentinels = [CANARY]
    capture = Capture(
        scenario=scenario,
        cols=cols,
        rows=rows,
        out_root=out_root,
        session=session,
    )
    try:
        session.wait(
            ["command center", title],
            timeout=12.0,
            label=f"{scenario} {cols}x{rows} Agents",
        )
        session.settle(quiet=0.25, timeout=1.2)
        session.settle(quiet=0.18, timeout=1.0)
        roster_frame = capture.save("agents", "agents")

        select_row(session, title)
        session.settle(quiet=0.16, timeout=0.9)
        session.key("\r")
        wait_overview(session, title)
        overview_frame = capture.save("overview", "overview")

        # Special extra capture for the long-reply workflow: the reply reader
        # shows whether the full conclusion remains reachable beyond the
        # Overview excerpt/truncation notice.
        if scenario == "long-reply-conclusion":
            session.key("r")
            deadline = time.monotonic() + 4.0
            while time.monotonic() < deadline:
                session.pump(0.05)
                if "Agent reply ·" in session.text():
                    break
            session.settle(quiet=0.22, timeout=1.2)
            capture.save("overview-reply-reader", "reply")

        ensure_overview(session, title)
        session.key("\x12")
        wait_review(session, title)
        capture.save("review", "review")
        ensure_overview(session, title)

        extra_titles = []
        if scenario == "delegated-worker-failure":
            extra_titles = ["Worker retry failure"]
        for extra in extra_titles:
            ensure_roster(session, title)
            select_row(session, extra)
            session.settle(quiet=0.16, timeout=0.9)
            session.key("\r")
            wait_overview(session, extra)
            suffix = "worker" if extra == "Worker retry failure" else "extra"
            capture.save(f"{suffix}-overview", "overview")
            ensure_overview(session, extra)
            session.key("\x12")
            wait_review(session, extra)
            capture.save(f"{suffix}-review", "review")
            ensure_roster(session, title)

        # Restore the primary roster for the optional key suite.
        ensure_roster(session, title)
        if run_keys:
            quit_ok = run_key_suite(capture, title, include_q=True)
            capture.quit_ok = quit_ok
    finally:
        try:
            session.close()
        except Exception:
            pass
    return capture


def analyze_findings(
    *,
    scenarios_manifest: dict,
    verification: dict,
    binary_sha256: str,
    sizes: list[str],
) -> dict:
    def texts_for(scenario: str, size: str | None = None) -> dict[str, str]:
        out: dict[str, str] = {}
        scenario_data = scenarios_manifest[scenario]
        for frame in scenario_data.get("frames", []):
            if size and frame["size"] != size:
                continue
            text_path = frame.get("text")
            if not text_path:
                continue
            key = f"{frame['size']}:{frame['label']}"
            out[key] = frame.get("_text", "")
        return out

    # Re-read frame text from disk lazily; manifest frames do not carry content.
    root = Path(scenarios_manifest["__out_root__"])
    observations: dict[str, dict] = {}
    patterns = {
        "generic_operation_labels": [
            r"Last action\s+read succeeded",
            r"Last action\s+edit succeeded",
            r"Last action\s+shell succeeded",
            r"Tool\s+(?:file|shell)\s+·\s+succeeded",
            r"Action\s+Enter · Open Work log · operation",
            r"Checks\s+pytest passed",
        ],
        "permission_boundary": [
            r"Latest reply\s+Permission required",
            r"Reply access\s+Not shared",
            r"a inspect and approve",
            r"Agent reply needs separate content",
        ],
        "long_reply_truncation": [
            r"\[Truncated excerpt:",
            r"preview limit 8",
            r"source limit 16",
            r"Conclusion: restore the refund flag",
        ],
        "failed_verification": [
            r"Failed operation\s+cargo test failed",
            r"Reported outcome\s+Failed",
            r"Action\s+Enter · Open Work log · failed operation",
        ],
        "delegated_worker_isolation": [
            r"Delegated failure review\s+◇\s+Ready",
            r"Worker retry failure\s+×\s+Failed",
            r"Delegated worker",
            r"worker failure",
        ],
        "live_updating": [
            r"Current work\s+Running · no current operation recorded",
            r"Latest reply",
            r"Working",
        ],
        "review_no_checks": [
            r"Last action\s+read succeeded",
            r"Action\s+Enter · Open Work log · operation",
        ],
        "implementation": [
            r"Checks\s+pytest passed",
            r"Last action\s+edit succeeded",
        ],
    }
    scenario_pattern_map = {
        "review-no-checks": ["review_no_checks", "generic_operation_labels"],
        "implementation": ["implementation", "generic_operation_labels"],
        "failed-verification": ["failed_verification"],
        "research-no-checks": ["generic_operation_labels"],
        "live-updating": ["live_updating"],
        "delegated-worker-failure": ["delegated_worker_isolation"],
        "long-reply-conclusion": ["long_reply_truncation"],
        "permission-denied": ["permission_boundary"],
        "generic-operation-labels": ["generic_operation_labels"],
    }
    for scenario in SCENARIOS:
        if scenario not in scenarios_manifest:
            continue
        data = scenarios_manifest[scenario]
        hits: list[dict] = []
        wanted = scenario_pattern_map.get(scenario, [])
        for frame in data.get("frames", []):
            text_rel = frame.get("text")
            if not text_rel:
                continue
            text = (root / text_rel).read_text(errors="replace")
            for pattern in wanted:
                for rx in patterns.get(pattern, []):
                    m = re.search(rx, re.sub(r"\s+", " ", text), re.I)
                    if m:
                        excerpt = re.sub(r"\s+", " ", m.group(0)).strip()
                        hits.append(
                            {
                                "frame": f"{frame['size']}:{frame['label']}",
                                "pattern": rx,
                                "excerpt": excerpt[:180],
                            }
                        )
        observations[scenario] = {
            "patterns_checked": wanted,
            "hits": hits[:40],
        }

    footer_checks = [
        "r read agent reply",
        "P prompts",
        "s work log",
        "Ctrl+R review",
        "u usage",
        "t traces",
        "Esc back",
    ]
    footer_visibility: dict[str, dict] = {}
    for scenario in SCENARIOS:
        if scenario not in scenarios_manifest:
            continue
        per_size: dict[str, dict] = {}
        for frame in scenarios_manifest[scenario].get("frames", []):
            if frame.get("label") != "overview":
                continue
            text_rel = frame.get("text")
            if not text_rel:
                continue
            text = (root / text_rel).read_text(errors="replace")
            collapsed = re.sub(r"\s+", " ", text)
            reply_not_advertised = (
                "Permission required" in collapsed or "Not shared" in collapsed
            )
            missing = []
            expected_absent = []
            for hint in footer_checks:
                if hint in collapsed:
                    continue
                if hint == "r read agent reply" and reply_not_advertised:
                    expected_absent.append(hint)
                else:
                    missing.append(hint)
            per_size[frame["size"]] = {
                "visible_overview_footer_hints": [
                    hint for hint in footer_checks if hint in collapsed
                ],
                "missing_overview_footer_hints": missing,
                "expected_absent_overview_footer_hints": expected_absent,
            }
        footer_visibility[scenario] = per_size

    dead: list[dict] = []
    no_change: list[dict] = []
    task_no_change: list[dict] = []
    key_summary: list[dict] = []
    for scenario, data in scenarios_manifest.items():
        if scenario.startswith("__"):
            continue
        for test in data.get("key_tests", []):
            row = {
                "scenario": scenario,
                "size": test.get("size", ""),
                "context": test.get("context"),
                "key": test.get("key"),
                "advertised": test.get("advertised"),
                "advertised_label": test.get("advertised_label"),
                "task_key": test.get("task_key"),
                "changed": test.get("changed"),
                "destination": test.get("destination"),
                "first_line_after": test.get("first_line_after"),
                "note": test.get("note"),
            }
            key_summary.append(row)
            if test.get("advertised") and not test.get("changed"):
                no_change.append(row)
                dead.append(row)
            if test.get("task_key") and not test.get("changed"):
                task_no_change.append(row)
    # Aggregate dead advertised keys per scenario/context/key for the summary.
    dedup_dead: dict[tuple, dict] = {}
    for row in dead:
        k = (row["scenario"], row["context"], row["key"], row["advertised_label"])
        if k not in dedup_dead:
            dedup_dead[k] = {**row, "sizes": [row.get("size")]}
        elif row.get("size") not in dedup_dead[k]["sizes"]:
            dedup_dead[k]["sizes"].append(row.get("size"))
    dedup_task_no_change: dict[tuple, dict] = {}
    for row in task_no_change:
        k = (row["context"], row["key"], row["destination"])
        dedup_task_no_change.setdefault(k, row)
    return {
        "observations": observations,
        "footer_hint_visibility": footer_visibility,
        "advertised_keys_without_visible_destination": list(dedup_dead.values()),
        "advertised_key_no_change_occurrences": len(no_change),
        "task_keys_without_visible_change": list(dedup_task_no_change.values()),
        "key_test_count": len(key_summary),
    }


def render_findings_md(findings: dict) -> str:
    lines = [
        "# UX34 baseline usability findings (previous CI-qualified candidate)",
        "",
        f"- Binary SHA-256: `{findings['baseline_binary']['sha256']}`",
        f"- Binary path: `{findings['baseline_binary']['path']}`",
        f"- Captured: {findings['created_at']}",
        f"- Fixture policy: disposable synthetic histories only; no personal histories read.",
        f"- Sizes: {', '.join(findings['sizes'])}",
        f"- Scenarios: {', '.join(findings['scenarios'])}",
        f"- Frames captured: {findings['frame_count']}",
        f"- Key tests recorded: {findings['key_test_count']}",
        "",
        "## Verification",
        "",
        f"- Agents frames present for all scenario/size pairs: {findings['verification']['agents_all_present']}",
        f"- Opened Overview frames present for all scenario/size pairs: {findings['verification']['overview_all_present']}",
        f"- Opened Review frames present for all scenario/size pairs: {findings['verification']['review_all_present']}",
        f"- Missing required frames: {len(findings['verification']['missing'])}",
        "",
    ]
    if findings["verification"]["missing"]:
        lines.append("Missing required frames:")
        for item in findings["verification"]["missing"]:
            lines.append(f"- `{item}`")
        lines.append("")

    lines.extend(
        [
            "## Advertised keys without a visible/working destination",
            "",
        ]
    )
    dead = findings.get("advertised_keys_without_visible_destination") or []
    if not dead:
        lines.append(
            "None recorded among advertised key hints exercised on Agents/Overview."
        )
    else:
        lines.append(
            "| Scenario | Context | Key | Advertised label | Sizes | Destination | Note |"
        )
        lines.append("| --- | --- | --- | --- | --- | --- | --- |")
        for row in dead:
            sizes_text = ", ".join(str(s) for s in (row.get("sizes") or [row.get("size")]))
            lines.append(
                f"| {row['scenario']} | {row['context']} | `{row['key']}` | "
                f"{row.get('advertised_label') or ''} | {sizes_text} | "
                f"{row.get('destination') or ''} | {row.get('note') or ''} |"
            )
    lines.extend(["", "## Overview footer hint visibility", ""])
    footer_vis = findings.get("footer_hint_visibility") or {}
    clipped_any = False
    for scenario, per_size in footer_vis.items():
        for size, data in per_size.items():
            missing = data.get("missing_overview_footer_hints") or []
            if missing:
                clipped_any = True
                lines.append(
                    f"- **{scenario}** at `{size}`: missing visible hints "
                    + ", ".join(f"`{m}`" for m in missing)
                )
    if not clipped_any:
        lines.append(
            "- All checked Overview footer hints were visible in every captured size."
        )
    lines.extend(["", "## Task keys with no visible change", ""])
    task_no_change = findings.get("task_keys_without_visible_change") or []
    if not task_no_change:
        lines.append("None.")
    else:
        for row in task_no_change[:30]:
            lines.append(
                f"- `{row['context']}` `{row['key']}` in {row['scenario']} at "
                f"`{row['size']}`: {row.get('destination')} — {row.get('note')}"
            )
    lines.extend(["", "## Task key sequence observations", ""])
    for scenario in findings["scenarios"]:
        tests = findings["key_results_by_scenario"].get(scenario, [])
        if not tests:
            continue
        changed = [t for t in tests if t["changed"]]
        unchanged = [t for t in tests if not t["changed"]]
        lines.append(
            f"- **{scenario}**: {len(tests)} key tests; changed {len(changed)}, "
            f"unchanged {len(unchanged)}."
        )
        notable = []
        for t in tests:
            if not t["task_key"] and not t["advertised"]:
                continue
            if t["key"] in {"Up", "Down", "Tab", "/", "Space", "a", "r", "c", "s", "Enter", "Esc", "?", "Ctrl+P", "q"}:
                notable.append(
                    f"{t['context']}:{t['key']}→{t['destination']}"
                    + ("" if t["changed"] else " (no visible change)")
                )
        if notable:
            lines.append("  " + "; ".join(notable[:26]))
    lines.extend(["", "## Per-workflow visible evidence", ""])
    for scenario, obs in findings["observations"].items():
        hits = obs.get("hits") or []
        if not hits:
            lines.append(f"- **{scenario}**: no pattern hits recorded.")
            continue
        examples = []
        seen = set()
        for hit in hits:
            token = (hit["pattern"], hit["excerpt"])
            if token in seen:
                continue
            seen.add(token)
            examples.append(f"`{hit['excerpt']}` ({hit['frame']})")
            if len(examples) >= 5:
                break
        lines.append(f"- **{scenario}**: " + "; ".join(examples))
    lines.append("")
    return "\n".join(lines)


def render_findings_html(markdown_text: str) -> str:
    """Small self-contained responsive HTML companion without external assets."""
    import html

    blocks = []
    in_list = False
    for raw in markdown_text.splitlines():
        line = raw.rstrip()
        if line.startswith("# "):
            if in_list:
                blocks.append("</ul>")
                in_list = False
            blocks.append(f"<h1>{html.escape(line[2:])}</h1>")
        elif line.startswith("## "):
            if in_list:
                blocks.append("</ul>")
                in_list = False
            blocks.append(f"<h2>{html.escape(line[3:])}</h2>")
        elif line.startswith("- "):
            if not in_list:
                blocks.append("<ul>")
                in_list = True
            blocks.append(f"<li>{html.escape(line[2:])}</li>")
        elif line.startswith("|"):
            if in_list:
                blocks.append("</ul>")
                in_list = False
            blocks.append(f"<pre>{html.escape(line)}</pre>")
        elif line:
            if in_list:
                blocks.append("</ul>")
                in_list = False
            blocks.append(f"<p>{html.escape(line)}</p>")
    if in_list:
        blocks.append("</ul>")
    body = "\n".join(blocks)
    return f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>UX34 baseline usability findings</title>
<style>
body {{ font: 16px/1.5 system-ui, sans-serif; margin: 0; padding: 2rem; max-width: 70rem;
       background: #f6f7f9; color: #111; }}
main {{ background: #fff; padding: 2rem; border-radius: 0.75rem; box-shadow: 0 1px 6px #0002; }}
code, pre {{ font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.9em; }}
pre {{ overflow-x: auto; padding: 0.4rem; background: #f0f2f5; border-radius: 0.3rem; }}
h1, h2 {{ line-height: 1.2; }} li {{ margin: 0.25rem 0; }}
@media (prefers-color-scheme: dark) {{
  body {{ background: #11151a; color: #e6e9ef; }}
  main {{ background: #171c23; box-shadow: none; }}
  pre {{ background: #222a33; }}
}}
</style></head><body><main>
{body}
</main></body></html>
"""


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument(
        "--expected-sha256", default=EXPECTED_BINARY_SHA256
    )
    parser.add_argument(
        "--sizes",
        default=",".join(f"{c}x{r}" for c, r in DEFAULT_SIZES),
        help="comma-separated COLSxROWS list (default: all four baseline sizes)",
    )
    parser.add_argument(
        "--key-sizes-all",
        default="review-no-checks",
        help="comma-separated scenarios that get the key suite at every size; "
        "all other scenarios get it at --key-size-default",
    )
    parser.add_argument("--key-size-default", default="80x24")
    parser.add_argument("--fixture-root", type=Path, default=DEFAULT_FIXTURE_ROOT)
    parser.add_argument(
        "--only", default="", help="comma-separated scenario subset for debugging"
    )
    parser.add_argument(
        "--overwrite", action="store_true", help="remove existing --out before capture"
    )
    parser.add_argument(
        "--keep-fixtures",
        action="store_true",
        help="keep disposable synthetic fixtures after the run",
    )
    parser.add_argument(
        "--skip-keys",
        action="store_true",
        help="capture main Agents/Overview/Review screens only",
    )
    args = parser.parse_args()

    binary = args.binary.resolve()
    if not binary.is_file():
        raise SystemExit(f"baseline binary not found: {binary}")
    bin_dir = binary.parent
    for required in ["agenturm-opencode-harness", "agenturm-pi-harness", "agenturm-plugin-host"]:
        if not (bin_dir / required).is_file():
            raise SystemExit(f"missing synthetic fixture sibling binary: {bin_dir / required}")
    actual_sha = sha256_file(binary)
    if args.expected_sha256 and actual_sha != args.expected_sha256:
        raise SystemExit(
            f"baseline binary SHA-256 mismatch: got {actual_sha}, "
            f"expected {args.expected_sha256}"
        )

    sizes: list[tuple[int, int]] = []
    for part in args.sizes.split(","):
        part = part.strip()
        if not part:
            continue
        m = re.fullmatch(r"(\d+)x(\d+)", part)
        if not m:
            raise SystemExit(f"bad size {part!r}; expected COLSxROWS")
        sizes.append((int(m.group(1)), int(m.group(2))))
    if not sizes:
        raise SystemExit("no sizes selected")

    scenarios = SCENARIOS
    if args.only.strip():
        wanted = [item.strip() for item in args.only.split(",") if item.strip()]
        unknown = [item for item in wanted if item not in SCENARIOS]
        if unknown:
            raise SystemExit(f"unknown scenarios: {unknown}")
        scenarios = [item for item in SCENARIOS if item in wanted]

    out_root = args.out.resolve()
    if out_root.exists() and any(out_root.iterdir()):
        if args.overwrite:
            shutil.rmtree(out_root)
        else:
            raise SystemExit(
                f"output root {out_root} is not empty; pass --overwrite or a new --out"
            )
    out_root.mkdir(parents=True, exist_ok=True)

    fixture_root = args.fixture_root.resolve()
    if fixture_root.exists():
        shutil.rmtree(fixture_root)
    fixture_root.mkdir(parents=True, exist_ok=True)
    if fixture_root == Path("/") or fixture_root == Path.home():
        raise SystemExit("refusing to use an unsafe fixture root")

    now = datetime.now(UTC).replace(microsecond=0)
    key_sizes_all = {
        item.strip()
        for item in args.key_sizes_all.split(",")
        if item.strip()
    }
    key_size_default = args.key_size_default.strip()
    size_strings = [f"{c}x{r}" for c, r in sizes]

    manifest: dict = {
        "task": "UX34-01 baseline",
        "role": "A",
        "kind": "automated_offscreen_vte_baseline",
        "is_human_result": False,
        "created_at": datetime.now(UTC).isoformat(),
        "anchor_now": now.isoformat(),
        "baseline_binary": {
            "path": str(binary),
            "sha256": actual_sha,
            "expected_sha256": args.expected_sha256,
            "version": "--version captured separately",
        },
        "synthetic_only": True,
        "fixture_root": str(fixture_root),
        "fixture_policy": (
            "disposable synthetic histories built by fixture modules; no personal "
            "histories or operator databases read"
        ),
        "fixture_modules": [
            {
                "path": str((SCRIPT_DIR / name).resolve()),
                "sha256": sha256_file(SCRIPT_DIR / name),
            }
            for name in ["fixture.py", "ux33_fixtures.py"]
        ],
        "script": {
            "path": str(Path(__file__).resolve()),
            "sha256": sha256_file(Path(__file__).resolve()),
        },
        "sizes": size_strings,
        "key_test_coverage": {
            "all_sizes_scenarios": sorted(key_sizes_all),
            "default_key_size": key_size_default,
            "skip_keys": args.skip_keys,
        },
        "scenarios": {},
        "verification": {},
        "frame_count": 0,
        "key_test_count": 0,
        "errors": [],
    }

    fixture_cache: dict[str, tuple[object, dict, dict]] = {}
    for scenario in scenarios:
        root = fixture_root / scenario
        try:
            f, meta, builder_name = build_fixture(scenario, root, bin_dir, now)
        except Exception as exc:  # noqa: BLE001
            manifest["errors"].append(f"fixture {scenario}: {exc}")
            raise
        meta_summary = summarize_fixture_meta(
            scenario, builder_name, meta, root, f.db
        )
        meta_dir = out_root / "fixture-metadata"
        meta_dir.mkdir(parents=True, exist_ok=True)
        meta_path = meta_dir / f"{scenario}.json"
        meta_path.write_text(json.dumps(meta_summary, indent=2) + "\n")
        scenario_entry = {
            "scenario": scenario,
            "title": meta["title"],
            "metadata": meta_summary,
            "metadata_file": str(meta_path.relative_to(out_root)),
            "metadata_sha256": sha256_file(meta_path),
            "frames": [],
            "key_tests": [],
            "errors": [],
            "quit_ok": None,
        }
        manifest["scenarios"][scenario] = scenario_entry
        fixture_cache[scenario] = (f, meta, meta_summary)
        print(f"[fixture] {scenario}: {meta['title']} ({builder_name})", flush=True)

    for scenario in scenarios:
        fixture = fixture_cache[scenario]
        f, meta, meta_summary = fixture
        scenario_entry = manifest["scenarios"][scenario]
        for cols, rows in sizes:
            size = f"{cols}x{rows}"
            run_keys = (
                not args.skip_keys
                and (
                    scenario in key_sizes_all
                    or size == key_size_default
                )
            )
            print(
                f"[capture] {scenario} {size} keys={run_keys}",
                flush=True,
            )
            started = time.monotonic()
            try:
                capture = capture_scenario_size(
                    scenario=scenario,
                    fixture=(f, meta),
                    meta_summary=meta_summary,
                    binary=binary,
                    cols=cols,
                    rows=rows,
                    out_root=out_root,
                    run_keys=run_keys,
                )
            except Exception as exc:  # noqa: BLE001
                scenario_entry["errors"].append(f"{size}: {exc}")
                manifest["errors"].append(f"{scenario} {size}: {exc}")
                continue
            for frame in capture.frames:
                scenario_entry["frames"].append(frame)
            for test in capture.key_tests:
                test["size"] = size
                scenario_entry["key_tests"].append(test)
            scenario_entry["errors"].extend(capture.errors)
            if capture.key_tests and any(t.get("key") == "q" for t in capture.key_tests):
                scenario_entry["quit_ok"] = any(
                    t.get("key") == "q" and t.get("exited")
                    for t in capture.key_tests
                )
            elapsed = time.monotonic() - started
            print(
                f"  -> {len(capture.frames)} frames, {len(capture.key_tests)} key tests, "
                f"{len(capture.errors)} errors, {elapsed:.1f}s",
                flush=True,
            )

    # Read frame text for verification and findings analysis. Do not put full
    # visible text into the manifest; text lives in the .txt frames.
    for scenario, entry in manifest["scenarios"].items():
        for frame in entry["frames"]:
            text_path = out_root / frame["text"]
            frame["_text"] = (
                text_path.read_text(errors="replace") if text_path.is_file() else ""
            )
    missing: list[str] = []
    agents_all = True
    overview_all = True
    review_all = True
    verification_by_scenario: dict[str, dict] = {}
    for scenario in scenarios:
        entry = manifest["scenarios"][scenario]
        by_label: dict[tuple[str, str], dict] = {
            (frame["size"], frame["label"]): frame for frame in entry["frames"]
        }
        scenario_verify = {}
        for cols, rows in sizes:
            size = f"{cols}x{rows}"
            title = entry["title"]
            agents = by_label.get((size, "agents"))
            overview = by_label.get((size, "overview"))
            review = by_label.get((size, "review"))
            agents_ok = bool(
                agents
                and "command center" in agents["_text"]
                and title in agents["_text"]
            )
            overview_ok = bool(
                overview
                and title in overview["_text"]
                and "Overview Prompts Changes Activity Usage" in overview["_text"]
                and any(
                    marker in overview["_text"]
                    for marker in [
                        "You asked",
                        "Agent reported",
                        "Latest reply",
                        "Current work",
                    ]
                )
                and "Loading" not in overview["_text"]
            )
            review_ok = bool(
                review
                and "Review" in review["_text"]
                and (
                    "Review ─" in review["_text"]
                    or "Copy selected view" in review["_text"]
                    or "Export selected view" in review["_text"]
                    or "Review controls" in review["_text"]
                )
            )
            if not agents_ok:
                missing.append(f"{scenario} {size} Agents")
                agents_all = False
            if not overview_ok:
                missing.append(f"{scenario} {size} Overview")
                overview_all = False
            if not review_ok:
                missing.append(f"{scenario} {size} Review")
                review_all = False
            scenario_verify[size] = {
                "agents": agents_ok,
                "overview": overview_ok,
                "review": review_ok,
                "agents_frame": agents["png"] if agents else None,
                "overview_frame": overview["png"] if overview else None,
                "review_frame": review["png"] if review else None,
            }
        verification_by_scenario[scenario] = scenario_verify
    manifest["verification"] = {
        "key_sizes": size_strings,
        "agents_all_present": agents_all,
        "overview_all_present": overview_all,
        "review_all_present": review_all,
        "missing": missing,
        "by_scenario": verification_by_scenario,
    }

    # Frame count and key count.
    manifest["frame_count"] = sum(
        len(entry["frames"]) for entry in manifest["scenarios"].values()
    )
    manifest["key_test_count"] = sum(
        len(entry["key_tests"]) for entry in manifest["scenarios"].values()
    )
    manifest["quit_ok_by_scenario"] = {
        scenario: entry.get("quit_ok")
        for scenario, entry in manifest["scenarios"].items()
    }

    # Findings analyze text before we strip _text from manifest.
    findings_core = analyze_findings(
        scenarios_manifest={**manifest["scenarios"], "__out_root__": str(out_root)},
        verification=manifest["verification"],
        binary_sha256=actual_sha,
        sizes=size_strings,
    )
    key_results_by_scenario = {
        scenario: [
            {
                "size": t["size"],
                "context": t["context"],
                "key": t["key"],
                "advertised": t["advertised"],
                "advertised_label": t["advertised_label"],
                "task_key": t["task_key"],
                "changed": t["changed"],
                "destination": t["destination"],
                "first_line_after": t["first_line_after"],
                "note": t["note"],
            }
            for t in entry["key_tests"]
        ]
        for scenario, entry in manifest["scenarios"].items()
    }
    # Strip temporary frame text from manifest before writing.
    for entry in manifest["scenarios"].values():
        for frame in entry["frames"]:
            frame.pop("_text", None)

    findings = {
        "task": "UX34-01 baseline",
        "created_at": manifest["created_at"],
        "baseline_binary": manifest["baseline_binary"],
        "sizes": size_strings,
        "scenarios": scenarios,
        "frame_count": manifest["frame_count"],
        "key_test_count": manifest["key_test_count"],
        "verification": manifest["verification"],
        "observations": findings_core["observations"],
        "footer_hint_visibility": findings_core["footer_hint_visibility"],
        "task_keys_without_visible_change": findings_core[
            "task_keys_without_visible_change"
        ],
        "advertised_keys_without_visible_destination": findings_core[
            "advertised_keys_without_visible_destination"
        ],
        "advertised_key_no_change_occurrences": findings_core[
            "advertised_key_no_change_occurrences"
        ],
        "key_results_by_scenario": key_results_by_scenario,
        "quit_ok_by_scenario": manifest["quit_ok_by_scenario"],
        "limitations": [
            "Automated offscreen Linux VTE captures; not a human usability study.",
            "Baseline binary is the previous CI-qualified candidate; no product changes were made.",
            "Fixtures are disposable synthetic histories; no personal or operator histories were read.",
            "The live-updating fixture is a static synthetic active/no-completion-boundary snapshot, not a running collector.",
            "Key tests are driven by synthetic synthetic-session captures; some task keys are not advertised in every context.",
        ],
    }

    manifest["findings_file"] = "findings.json"
    findings_path = out_root / "findings.json"
    findings_path.write_text(json.dumps(findings, indent=2) + "\n")
    findings_md = render_findings_md(findings)
    md_path = out_root / "findings.md"
    md_path.write_text(findings_md)
    html_path = out_root / "findings.html"
    html_path.write_text(render_findings_html(findings_md))
    manifest["findings_files"] = {
        "json": findings_path.name,
        "md": md_path.name,
        "html": html_path.name,
        "json_sha256": sha256_file(findings_path),
        "md_sha256": sha256_file(md_path),
        "html_sha256": sha256_file(html_path),
    }
    manifest_path = out_root / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n")

    if not args.keep_fixtures:
        shutil.rmtree(fixture_root, ignore_errors=True)
        manifest["fixtures_cleaned"] = True
    else:
        manifest["fixtures_cleaned"] = False
    # Update manifest after cleaning marker.
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n")

    print(
        "verification:",
        json.dumps(
            {
                "agents_all_present": agents_all,
                "overview_all_present": overview_all,
                "review_all_present": review_all,
                "missing": missing,
                "frames": manifest["frame_count"],
                "key_tests": manifest["key_test_count"],
            },
            indent=2,
        ),
        flush=True,
    )
    print(f"manifest: {manifest_path}", flush=True)
    print(f"findings: {findings_path} / {md_path} / {html_path}", flush=True)
    return 0 if not missing else 1


if __name__ == "__main__":
    raise SystemExit(main())
