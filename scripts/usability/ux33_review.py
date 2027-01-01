#!/usr/bin/env python3
"""Independent UX33 reviewer capture and rejection harness (Role H).

Consumes shared synthetic fixtures read-only (``ux33_fixtures.py`` when O has
published it, otherwise the older ``ux32_fixtures.py`` baseline fixtures) and
renders the real cockpit in an offscreen Linux VTE terminal. Frames are saved
as PNG plus plain visible text with SHA-256 hashes under --review-root
(outside the repository for H runs). Every identifier and payload is synthetic;
the harness refuses an operator database and blocks a private canary from
passing any capture.

The harness captures and evaluates concrete UX33 rejection cases:

  R01 empty / generic verification warning or missing-check advice
  R02 anonymous counters as the only observed-work result
  R03 wrong-turn pairing (pending third question paired with an old reply)
  R04 misleading agent success claim while an observed check failed
  R05 dead shortcut or wrong key destination (P, reply, failure, primary)
  R06 wrong worker or selection leak (parent/worker/stale selection)
  R07 mislabelled final answer / latest reply
  R08 private canary or hidden reasoning leakage
  R09 no-check research / review with no edits or tests
  R10 failure / interruption exact navigation and Boilerplate rejection
  R11 delegation (parent and worker attribution)
  R12 P / Back / exact failure navigation preservation
  R13 reply reader wrap / Unicode / Back
  R14 Overview title-hidden ten-second acceptance (assignment, conclusion,
      observed work, outstanding concern)
  R15 revoked / unauthorized disclosure refusal (no assistant text from the
      user-only prompt reader)

Roles: H owns no product code. This script only captures, reads, types keys,
records key destinations and evaluates criteria. It never edits product
sources or the shared fixture module. Only synthetic fixtures are accepted.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import inspect
import json
import os
import re
import shutil
import sys
import sqlite3
from contextlib import closing
from datetime import UTC, datetime
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
REPO = Path(__file__).resolve().parents[2]
WORKSPACE = REPO.parent
sys.path.insert(0, str(SCRIPT_DIR))

from ux32_review import VteSession  # noqa: E402

CANARY_DEFAULT = "fixture-payload-not-for-display"

SIZES_DEFAULT = [(80, 24), (120, 36)]
SCENARIOS_UX33 = [
    "review-no-checks",
    "implementation",
    "research",
    "failure",
    "interrupted",
    "contradiction",
    "delegation",
    "pending-third",
    "unsupported",
    "revoked",
    "unauthorized",
    "revoked-worker",
]
SCENARIOS_OPTIONAL = ["unicode-reply", "latest-reply"]
SCENARIOS_UX32 = ["overview", "overview-failure"]

# Shortcut hint parsing.  A hint is "<key> <label>" in a two-space or "·"
# separated action/footer segment, e.g. "Action  Enter · Open exact evidence".
KEY_TOKEN = (
    r"(?:Ctrl\+[A-Za-z]|Shift\+[A-Za-z]|Alt\+[A-Za-z]|Enter|Esc|Tab|Space|"
    r"PgUp|PgDn|F\d+|[A-Za-z0-9]|←|→|↑|↓)"
)
KEY_NAMES = {
    "enter": "\r",
    "return": "\r",
    "esc": "\x1b",
    "escape": "\x1b",
    "tab": "\t",
    "space": " ",
    "pgup": "\x1b[5~",
    "pgdn": "\x1b[6~",
    "up": "\x1b[A",
    "down": "\x1b[B",
    "left": "\x1b[D",
    "right": "\x1b[C",
}


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def decode_key(token: str) -> str:
    token = token.strip()
    low = token.lower()
    if low in KEY_NAMES:
        return KEY_NAMES[low]
    if low.startswith("ctrl+") and len(token) == 6:
        return chr(ord(token[5].upper()) - 64)
    if low.startswith("shift+") and len(token) == 7:
        return token[6].upper()
    return token


def parse_hints(text: str) -> list[dict]:
    """Extract (key, label, line) hints from action rows and footers.

    Handles both double-space separators used by earlier footers and the
    middle-dot ``·`` separators used by contextual Overview footers, including
    ``Action  Enter · Open exact evidence`` where the key and label are split
    across two segments.
    """
    hints: list[dict] = []
    seen: set[tuple[str, str]] = set()
    key_only = re.compile(rf"^\[?\(?(?P<key>{KEY_TOKEN})\)?\]?$")
    key_label = re.compile(
        rf"^\[?\(?(?P<key>{KEY_TOKEN})\)?\]?\s+(?P<label>.+)$"
    )
    for raw in text.splitlines():
        line = raw.rstrip()
        if not line.strip():
            continue
        if "│" in line:
            line = line.split("│", 1)[0]
        # Split on middle dots or runs of two+ spaces; keep the content.
        raw_segments = re.split(r"\s*[·•]\s*|\s{2,}", line.strip())
        segments: list[str] = []
        for segment in raw_segments:
            segment = segment.strip()
            if not segment:
                continue
            segments.append(segment)
        index = 0
        while index < len(segments):
            segment = segments[index]
            m = key_label.match(segment)
            if m is None:
                only = key_only.match(segment)
                if only is not None and index + 1 < len(segments):
                    next_segment = segments[index + 1]
                    if key_only.match(next_segment) is None:
                        segment = f"{only.group('key')} {next_segment}"
                        m = key_label.match(segment)
                        index += 1
            index += 1
            if m is None:
                continue
            key = m.group("key")
            label = m.group("label").strip()
            if key.lower() in {"overview", "prompts", "changes", "activity", "usage"}:
                continue
            if len(key) > 1 and key.lower() not in {
                "enter",
                "esc",
                "tab",
                "space",
                "pgup",
                "pgdn",
                "up",
                "down",
                "left",
                "right",
            } and not re.match(r"^(?:Ctrl|Shift|Alt|F\d)", key):
                continue
            if (key.lower(), label.lower()) in seen:
                continue
            seen.add((key.lower(), label.lower()))
            hints.append({"key": key, "label": label, "line": line.strip()})
    return hints


def find_hint(text: str, label_patterns: list[str]) -> dict | None:
    hints = parse_hints(text)
    for pattern in label_patterns:
        rx = re.compile(pattern, re.I)
        for hint in hints:
            if rx.search(hint["label"]):
                return hint
    return None


def find_all_hints(text: str, label_patterns: list[str]) -> list[dict]:
    hints = parse_hints(text)
    out = []
    for hint in hints:
        if any(re.search(p, hint["label"], re.I) for p in label_patterns):
            out.append(hint)
    return out


def flat(text: str) -> str:
    return re.sub(r"\s+", " ", text).strip()


def squash(text: str) -> str:
    return "".join(text.split())


def contains_re(text: str, pattern: str) -> bool:
    return bool(re.search(pattern, flat(text), re.I))


def any_re(text: str, patterns: list[str]) -> bool:
    return any(contains_re(text, p) for p in patterns)


def strip_title(text: str, title: str) -> str:
    lines = []
    title_low = title.lower()
    for line in text.splitlines():
        if title and title_low in line.lower():
            continue
        lines.append(line)
    return "\n".join(lines)


HEADING_PATTERNS = {
    "request": (
        r"^(?:request|assignment|you asked|asked|prompt(?:\s+excerpt)?|"
        r"latest instruction)\b"
    ),
    "report": (
        r"^(?:agent(?:'s)?\s+(?:report|reply|answer|response|reported)|"
        r"agent reported|latest reply|report|reply|answer|conclusion)\b"
    ),
    "work": (
        r"^(?:observed\s+(?:activity|work|facts)|observed|activity|work(?:\s+log)?|"
        r"work facts|actions|changes)\b"
    ),
    "other": (
        r"^(?:outcome|result|state|current work|failed operation|next action|action|"
        r"summary|failure|check|checks)\b"
    ),
}
FOOTER_RX = re.compile(
    r"(?:esc\s+back|ctrl\+|tab/|↑↓\s|pgup|scroll|press\s+enter)", re.I
)


def extract_section(text: str, kind: str) -> tuple[bool, str]:
    """Return (heading_found, body_text) for a labelled Overview section."""
    lines = text.splitlines()
    heading_rx = re.compile(HEADING_PATTERNS[kind], re.I)
    any_heading = re.compile(
        "|".join(f"(?:{p})" for p in HEADING_PATTERNS.values()), re.I
    )
    inline_row_rx = re.compile(
        r"^(?:Read|Edited|Wrote|Checks?|Outcome|Next action|Action|Coverage|Intent|"
        r"Reported edits|Reported outcome|Reported usage|Latest step|You asked|"
        r"Latest instruction|Agent reply|Agent reported|Latest reply|Current work|"
        r"Failed operation|Observed work|Observed activity|Open failure|"
        r"Pending decision|Last action|Last command|Worker|Duration|Request|"
        r"Changes|Observed|Linked workers)\b\s{2,}"
    )
    for index, raw in enumerate(lines):
        stripped = raw.strip()
        if not stripped:
            continue
        m = heading_rx.match(stripped)
        if not m:
            continue
        # Same-line value after the heading label.
        remainder = stripped[m.end() :].strip(" :—-│|")
        body = [remainder] if remainder else []
        for next_raw in lines[index + 1 :]:
            next_stripped = next_raw.strip()
            if FOOTER_RX.search(next_stripped) and (
                next_stripped.lower().startswith(("tab", "esc", "p "))
                or "esc back" in next_stripped.lower()
            ):
                break
            if next_stripped and any_heading.match(next_stripped):
                break
            if next_stripped and set(next_stripped) <= set("─━═-_ "):
                break
            if next_stripped and inline_row_rx.match(next_stripped):
                # A following compact Overview field row ends this section.
                if next_stripped != stripped:
                    break
            body.append(next_raw.strip())
        return True, "\n".join(body).strip()
    return False, ""


def is_overview_text(text: str, title: str) -> bool:
    return bool(title and title in text and "Overview" in text)


def work_region(text: str, title: str = "") -> str:
    """Return only observed-work/status rows from an Overview screen.

    Strips title/header/tab/separator/footer lines, the Action affordance and
    the Request/Agent-report sections so request/reply prose or the task title
    cannot masquerade as an observed work fact.
    """
    kept: list[str] = []
    for raw in text.splitlines():
        stripped = raw.strip()
        if not stripped:
            continue
        if title and title.lower() in stripped.lower():
            continue
        if FOOTER_RX.search(stripped):
            continue
        if stripped.startswith("Tab/"):
            continue
        if re.match(r"^Overview\s+Prompts\b", stripped):
            continue
        if set(stripped) <= set("─━═-_ "):
            continue
        if re.search(
            r"^(?:completed|failed|interrupted|running|paused)\s+·\s+.*·\s+Archive$",
            stripped,
            re.I,
        ):
            continue
        if re.match(r"^Action\b", stripped):
            continue
        kept.append(raw)
    filtered = "\n".join(kept)
    _, report_body = extract_section(filtered, "report")
    _, request_body = extract_section(filtered, "request")
    remove_lines = set()
    for body in (report_body, request_body):
        for line in body.splitlines():
            if line.strip():
                remove_lines.add(line.strip())
    heading_rx = re.compile(
        f"(?:{HEADING_PATTERNS['report']})|(?:{HEADING_PATTERNS['request']})", re.I
    )
    result = []
    for raw in filtered.splitlines():
        stripped = raw.strip()
        if not stripped:
            continue
        if stripped in remove_lines:
            continue
        if heading_rx.match(stripped):
            continue
        result.append(raw)
    return "\n".join(result)


def work_facts_ok(scenario: str, markers: dict, work_text: str) -> tuple[bool, str | None, str]:
    """Evaluate observed-work facts using only stripped work/status rows."""
    work_markers = markers.get("work", [])
    work_edit = markers.get("work_edit", [])
    work_check = markers.get("work_check", [])
    if scenario in {
        "review-no-checks",
        "research",
        "unsupported",
        "revoked",
        "unauthorized",
        "unicode-reply",
        "latest-reply",
    }:
        hit = next((p for p in work_markers if contains_re(work_text, p)), None)
        return hit is not None, hit, ""
    if scenario == "implementation":
        edit = any(contains_re(work_text, p) for p in work_edit)
        check = any(contains_re(work_text, p) for p in work_check)
        if edit and check:
            return True, "edit+check", ""
        if check:
            return True, "passing check (edit action row absent/ordering-dependent)", "named pytest check present; edit action row not shown on this capture"
        if edit:
            return True, "edit (check row absent)", "named edit present; check row not shown on this capture"
        return False, None, ""
    if scenario in {"failure", "interrupted", "contradiction"}:
        ok = contains_re(work_text, r"cargo test") and contains_re(work_text, r"fail")
        return ok, "cargo test failed" if ok else None, ""
    if scenario in {"delegation", "revoked-worker"}:
        named = next((p for p in work_markers if contains_re(work_text, p)), None)
        # The redundant "Reported outcome Completed" row was removed; the
        # recorded Duration remains observed work when the parent source has
        # no tool action, while the header keeps the lifecycle outcome.
        status_only = contains_re(work_text, r"\bDuration\b")
        if named:
            return True, named, ""
        if status_only:
            return True, "duration only", "no tool action on parent source; recorded duration shown"
        return False, None, ""
    if scenario == "pending-third":
        hit = next(
            (
                p
                for p in [
                    r"no current operation",
                    r"no (?:recorded )?(?:work|activity|operations?|actions?)",
                ]
                if contains_re(work_text, p)
            ),
            None,
        )
        return hit is not None, hit, ""
    if scenario in {"overview", "overview-failure"}:
        return True, "legacy", ""
    return True, "n/a", ""


def wait_for(session: VteSession, predicate, timeout: float, label: str) -> str:
    deadline = __import__("time").monotonic() + timeout
    last = ""
    while __import__("time").monotonic() < deadline:
        session.pump(0.05)
        last = session.text()
        if predicate(last):
            return last
    raise TimeoutError(f"{label}: timed out\n--- screen ---\n{last}")


def select_row(session: VteSession, title: str) -> str:
    """Move roster selection to the row containing *title* with a › marker."""
    for direction in ("\x1b[B", "\x1b[A"):
        for _ in range(10):
            for line in session.text().splitlines():
                if "›" in line and title in line:
                    return line.strip()
            session.key(direction)
            session.settle(quiet=0.14, timeout=1.0)
    raise RuntimeError(
        f"could not select roster row {title!r}\n--- screen ---\n{session.text()}"
    )


def selected_row(session: VteSession) -> str | None:
    for line in session.text().splitlines():
        if "›" in line:
            return line.strip()
    return None


class Capture:
    def __init__(self, *, arm: str, bin_dir: Path, review_root: Path, scenario: str, cols: int, rows: int):
        self.arm = arm
        self.bin_dir = bin_dir
        self.review_root = review_root
        self.scenario = scenario
        self.cols = cols
        self.rows = rows
        self.outdir = review_root / f"{arm}-{scenario}"
        self.frames: list[dict] = []
        self.texts: dict[str, str] = {}

    def frame(self, session: VteSession, label: str) -> dict:
        stem = self.outdir / f"{label}-{self.cols}x{self.rows}"
        saved = session.save(stem)
        saved["label"] = label
        saved["size"] = f"{self.cols}x{self.rows}"
        saved["visible"] = None
        saved["text_content"] = Path(saved["text"]).read_text()
        self.frames.append({k: v for k, v in saved.items() if k != "text_content"})
        self.texts[label] = saved["text_content"]
        return saved

    def text(self, label: str) -> str:
        return self.texts.get(label, "")


REVEAL_LABEL_PATTERNS = [
    r"reveal\s+(?:request|reply|content|excerpt)",
    r"show\s+(?:request|reply|content|excerpt)",
    r"read\s+(?:request|reply|content)",
    r"view\s+(?:request|reply)",
    r"permitted\s+reveal",
]
REPLY_READER_LABEL_PATTERNS = [
    r"read\s+full\s+reply",
    r"read\s+agent\s+reply",
    r"open\s+full\s+reply",
    r"full\s+reply",
    r"open\s+reply",
    r"read\s+reply",
    r"reply\s+reader",
]
FAILURE_LABEL_PATTERNS = [
    r"open\s+work\s+log",
    r"open\s+exact\s+evidence",
    r"open\s+failure",
    r"inspect\s+failed",
    r"exact\s+evidence",
    r"open\s+failed",
]
PRIMARY_LABEL_PATTERNS = [
    r"open\s+work\s+log",
    r"open\s+exact\s+evidence",
    r"open\s+check",
    r"inspect\s+check",
]


def press_and_capture(
    session: VteSession,
    cap: Capture,
    key: str,
    before: str,
    label: str,
    *,
    wait_for_text: list[str] | None = None,
    timeout: float = 4.0,
) -> tuple[dict, str, bool]:
    session.key(decode_key(key))
    changed = False
    deadline = __import__("time").monotonic() + timeout
    last = before
    while __import__("time").monotonic() < deadline:
        session.pump(0.05)
        last = session.text()
        if wait_for_text and all(token in flat(last) for token in wait_for_text):
            changed = True
            break
        if last != before:
            changed = True
            # Keep pumping until asynchronous local reads settle.
            session.settle(quiet=0.45, timeout=2.0)
            last = session.text()
            break
    saved = cap.frame(session, label)
    return saved, last, changed


def escape_back(
    session: VteSession,
    cap: Capture,
    label: str,
    expected_markers: list[str],
    *,
    target_text: str | None = None,
) -> str:
    session.key("\x1b")
    deadline = __import__("time").monotonic() + 3.0
    last = ""
    while __import__("time").monotonic() < deadline:
        session.pump(0.05)
        last = session.text()
        if target_text is not None and squash(last) == squash(target_text):
            break
        if target_text is None and all(contains_re(last, marker) for marker in expected_markers):
            break
    session.settle(quiet=0.18, timeout=1.0)
    cap.frame(session, label)
    return session.text()


def return_to_roster(session: VteSession, cap: Capture, label: str) -> str:
    for _ in range(5):
        if "command center" in flat(session.text()):
            break
        session.key("\x1b")
        session.settle(quiet=0.15, timeout=0.8)
    if "command center" not in flat(session.text()):
        raise RuntimeError(
            f"could not return to roster\n--- screen ---\n{session.text()}"
        )
    cap.frame(session, label)
    return session.text()


def capture_view(
    session: VteSession,
    cap: Capture,
    *,
    prefix: str,
    title: str,
    expect_reply: bool,
    reveal_key_override: str | None,
    reply_key_override: str | None,
    do_failure_nav: bool,
    do_primary_action: bool,
    do_prompts: bool = True,
) -> dict:
    """Capture one Overview view and its contextual destinations."""
    result: dict = {"errors": []}
    session.wait(
        ["command center", title],
        label=f"{cap.scenario} {cap.cols}x{cap.rows} roster",
    )
    session.settle()
    try:
        select_row(session, title)
    except Exception as exc:  # noqa: BLE001
        result["errors"].append(f"select_row: {exc}")
    session.settle(quiet=0.18, timeout=1.0)
    cap.frame(session, f"{prefix}roster-selected")
    session.key("\r")
    try:
        wait_for(
            session,
            lambda t: "Overview" in t and title in t and "Loading" not in t,
            10.0,
            f"{cap.scenario} {cap.cols}x{cap.rows} overview",
        )
    except TimeoutError as exc:
        result["errors"].append(f"open_overview: {exc}")
    session.settle(quiet=0.45, timeout=2.5)
    session.pump(0.15)
    session.settle(quiet=0.3, timeout=1.0)
    cap.frame(session, f"{prefix}overview-initial")
    initial = cap.text(f"{prefix}overview-initial")
    result["initial_hints"] = [h["label"] for h in parse_hints(initial)]

    current = initial
    revealed_label: str | None = None
    # Explicit in-place reveal action (request/reply excerpts) when offered.
    reveal_hint = None
    if reveal_key_override:
        reveal_hint = {"key": reveal_key_override, "label": "override"}
    else:
        reveal_hint = find_hint(initial, REVEAL_LABEL_PATTERNS)
    if reveal_hint is not None:
        _, current, changed = press_and_capture(
            session, cap, reveal_hint["key"], initial, f"{prefix}overview-revealed"
        )
        revealed_label = f"{prefix}overview-revealed"
        if not changed:
            result["errors"].append(
                f"reveal_key_dead: {reveal_hint['key']} {reveal_hint['label']}"
            )
    else:
        current = initial

    # If there is no separate in-place reveal but the reply reader key exists
    # and content is not yet visible, keep reader exploration below.

    # P opens the existing user-only prompt reader; Esc returns to Overview.
    if do_prompts:
        before_prompts = current
        prompts_hint = find_hint(current, [r"prompts?", r"prompt\s+history"])
        p_key = prompts_hint["key"] if prompts_hint else "P"
        try:
            _, after_p, changed = press_and_capture(
                session, cap, p_key, before_prompts, f"{prefix}prompts", timeout=4.0
            )
            result["prompts_changed"] = changed
            if changed:
                back_text = escape_back(
                    session,
                    cap,
                    f"{prefix}prompts-back",
                    [re.escape(title)],
                    target_text=before_prompts,
                )
                result["prompts_back_is_overview"] = is_overview_text(back_text, title)
                if not is_overview_text(back_text, title):
                    result["errors"].append("prompts_back_not_overview")
                current = session.text()
        except Exception as exc:  # noqa: BLE001
            result["errors"].append(f"prompts: {exc}")

    # Full reply reader via advertised contextual key.
    reply_hint = None
    if reply_key_override and expect_reply:
        reply_hint = {"key": reply_key_override, "label": "override"}
    else:
        for source_text in (cap.text(f"{prefix}overview-revealed"), initial, current):
            if not source_text:
                continue
            reply_hint = find_hint(source_text, REPLY_READER_LABEL_PATTERNS)
            if reply_hint:
                break
    if reply_hint is not None:
        before_reply = current
        try:
            _, after_reply, changed = press_and_capture(
                session, cap, reply_hint["key"], before_reply, f"{prefix}reply-reveal", timeout=5.0
            )
            result["reply_key"] = reply_hint
            result["reply_changed"] = changed
            if not changed:
                result["errors"].append(
                    f"reply_key_dead: {reply_hint['key']} {reply_hint['label']}"
                )
            if changed:
                # If the reader is taller than the screen, page down to verify
                # full text/Unicode; keep the top frame as the primary reveal.
                for page in range(1, 4):
                    top = session.text()
                    session.key("\x1b[6~")
                    session.pump(0.25)
                    session.settle(quiet=0.15, timeout=0.8)
                    after = session.text()
                    if after == top or not after.strip():
                        break
                    cap.frame(session, f"{prefix}reply-reveal-page{page+1}")
                session.key("\x1b[5~")
                session.pump(0.2)
                session.settle(quiet=0.15, timeout=0.8)
                back_text = escape_back(
                    session,
                    cap,
                    f"{prefix}reply-back",
                    [re.escape(title)],
                    target_text=before_reply,
                )
                result["reply_back_is_overview"] = is_overview_text(back_text, title)
                if not is_overview_text(back_text, title):
                    result["errors"].append("reply_back_not_overview")
                current = session.text()
        except Exception as exc:  # noqa: BLE001
            result["errors"].append(f"reply_reader: {exc}")
    else:
        result["reply_key"] = None

    # Optional primary action key (e.g. exact evidence for a passing check).
    if do_primary_action:
        primary = find_hint(cap.text(f"{prefix}overview-revealed") or current, PRIMARY_LABEL_PATTERNS)
        if primary is not None:
            before = current
            try:
                _, _, changed = press_and_capture(
                    session,
                    cap,
                    primary["key"],
                    before,
                    f"{prefix}primary-destination",
                    timeout=4.0,
                )
                result["primary_key"] = primary
                result["primary_changed"] = changed
                if not changed:
                    result["errors"].append(
                        f"primary_key_dead: {primary['key']} {primary['label']}"
                    )
                else:
                    back_text = escape_back(
                        session,
                        cap,
                        f"{prefix}primary-back",
                        [re.escape(title)],
                        target_text=before,
                    )
                    result["primary_back_is_overview"] = is_overview_text(back_text, title)
                    current = session.text()
            except Exception as exc:  # noqa: BLE001
                result["errors"].append(f"primary_action: {exc}")

    # Exact failure navigation from Overview (if this scenario has a known
    # observed failure or the Overview advertises an exact-evidence action).
    if do_failure_nav:
        fail_hint = find_hint(
            cap.text(f"{prefix}overview-revealed") or current, FAILURE_LABEL_PATTERNS
        )
        if fail_hint is None:
            fail_hint = find_hint(initial, FAILURE_LABEL_PATTERNS)
        if fail_hint is not None:
            before = current
            try:
                _, dest_text, changed = press_and_capture(
                    session,
                    cap,
                    fail_hint["key"],
                    before,
                    f"{prefix}failure-destination",
                    timeout=5.0,
                )
                result["failure_key"] = fail_hint
                result["failure_changed"] = changed
                if not changed:
                    result["errors"].append(
                        f"failure_key_dead: {fail_hint['key']} {fail_hint['label']}"
                    )
                else:
                    if "Selected operation" in dest_text or "Work log" in dest_text:
                        session.key("\r")
                        try:
                            wait_for(
                                session,
                                lambda t: "Selected operation" in t
                                and ("↑↓ scroll" in t or "Source" in t or "Operation" in t),
                                5.0,
                                f"{cap.scenario} failure detail",
                            )
                        except TimeoutError as exc:
                            result["errors"].append(f"failure_detail: {exc}")
                        session.settle()
                        cap.frame(session, f"{prefix}failure-detail")
                        back1 = escape_back(
                            session,
                            cap,
                            f"{prefix}failure-back-1",
                            [r"Work log|Selected operation"],
                        )
                        back2 = escape_back(
                            session,
                            cap,
                            f"{prefix}failure-back-2",
                            [re.escape(title)],
                            target_text=before,
                        )
                        result["failure_back_is_overview"] = is_overview_text(
                            back2, title
                        )
                        if not is_overview_text(back2, title):
                            result["errors"].append("failure_back_not_overview")
                    else:
                        result["errors"].append("failure_destination_not_worklog")
                current = session.text()
            except Exception as exc:  # noqa: BLE001
                result["errors"].append(f"failure_nav: {exc}")
        else:
            result["failure_key"] = None
    return result


def summarize_meta(meta: dict) -> dict:
    keep = {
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
        "expected",
        "failures",
        "historical_total",
        "live",
    }
    out = {k: meta.get(k) for k in keep if k in meta}
    if "expected" in out and isinstance(out["expected"], dict):
        # Drop any enormous nested event lists if present.
        out["expected"] = {
            k: v
            for k, v in out["expected"].items()
            if k not in {"assistant_events"}
        }
    return out


def collect_observations(db_path: Path) -> dict:
    rows = []
    with closing(sqlite3.connect(db_path)) as db:
        for row in db.execute(
            """SELECT source_id, session_id, worker_id, turn_id, operation_id,
                      event_id, revision, observed_at_unix_ns, kind_json
               FROM agenturm_observations
               ORDER BY observed_at_unix_ns, event_id"""
        ):
            source, session, worker, turn, operation, event, revision, at, kind_json = row
            try:
                kind = json.loads(kind_json)
            except Exception:  # noqa: BLE001
                kind = {"raw": kind_json}
            rows.append(
                {
                    "source": source,
                    "session": session,
                    "worker": worker,
                    "turn": turn,
                    "operation_id": operation,
                    "event_id": event,
                    "revision": revision,
                    "at": at,
                    "kind": kind.get("kind") if isinstance(kind, dict) else "unknown",
                    "raw": kind,
                }
            )
    failed = [
        r
        for r in rows
        if r["kind"] in {"check", "tool"}
        and isinstance(r["raw"], dict)
        and r["raw"].get("result") == "failed"
    ]
    requests = [
        r
        for r in rows
        if r["kind"] == "message"
        and isinstance(r["raw"], dict)
        and r["raw"].get("role") == "user"
    ]
    replies = [
        r
        for r in rows
        if r["kind"] == "message"
        and isinstance(r["raw"], dict)
        and r["raw"].get("role") == "assistant"
    ]
    return {
        "count": len(rows),
        "failed": failed,
        "requests": requests,
        "replies": replies,
        "sources": sorted({r["source"] for r in rows if r["source"]}),
        "sessions": sorted({r["session"] for r in rows if r["session"]}),
    }


def load_fixture_module(path: Path, name: str):
    directory = str(path.parent)
    if directory not in sys.path:
        sys.path.insert(0, directory)
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load fixture module {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def find_ux33_fixture(explicit: str | None = None) -> Path | None:
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit))
    env = os.environ.get("UX33_FIXTURES")
    if env:
        candidates.append(Path(env))
    candidates.append(SCRIPT_DIR / "ux33_fixtures.py")
    candidates.append(
        WORKSPACE / "wt-integration" / "scripts" / "usability" / "ux33_fixtures.py"
    )
    candidates.append(Path("/home/abhishekash/abhi-codes/agentic/agenturm/scripts/usability/ux33_fixtures.py"))
    for candidate in candidates:
        if candidate.is_file():
            return candidate.resolve()
    return None


def find_ux32_fixture(explicit: str | None = None) -> Path | None:
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit))
    env = os.environ.get("UX32_FIXTURES")
    if env:
        candidates.append(Path(env))
    candidates.append(SCRIPT_DIR / "ux32_fixtures.py")
    candidates.append(
        WORKSPACE / "wt-integration" / "scripts" / "usability" / "ux32_fixtures.py"
    )
    for candidate in candidates:
        if candidate.is_file():
            return candidate.resolve()
    return None


def builder_for(fx, scenario: str):
    if scenario in {"failure", "interrupted"}:
        fn = getattr(fx, "build_failure_interruption", None)
        if fn is not None:
            accepts = accepts_grant(fn)

            def wrapped(root, binaries, *, now=None, grant=True):
                kwargs = {}
                if now is not None:
                    kwargs["now"] = now
                if accepts:
                    kwargs["grant"] = grant
                return fn(
                    root,
                    binaries,
                    outcome="interrupted" if scenario == "interrupted" else "failed",
                    **kwargs,
                )

            return wrapped
    if scenario in {"revoked", "unauthorized", "revoked-worker"}:
        base_scenario = (
            "delegation"
            if scenario == "revoked-worker"
            else "review-no-checks"
        )
        return builder_for(fx, base_scenario)
    if scenario == "unicode-reply":
        fn = getattr(fx, "build_unicode_reply", None)
        if fn is not None:
            return fn
        builders = getattr(fx, "BUILDERS", {})
        return builders.get("unicode-reply") or builders.get("unicode")
    if scenario == "latest-reply":
        fn = getattr(fx, "build_latest_reply", None)
        if fn is not None:
            return fn
        builders = getattr(fx, "BUILDERS", {})
        return builders.get("latest-reply") or builders.get("unfinished")
    builders = getattr(fx, "BUILDERS", None)
    if builders and scenario in builders:
        return builders[scenario]
    mapping = {
        "review-no-checks": "build_review_no_checks",
        "implementation": "build_implementation",
        "research": "build_research",
        "contradiction": "build_contradiction",
        "delegation": "build_delegation",
        "pending-third": "build_pending_third",
        "unsupported": "build_unsupported_pi",
        "overview": "build_overview",
        "overview-failure": "build_overview_failure",
    }
    name = mapping.get(scenario)
    if name and hasattr(fx, name):
        return getattr(fx, name)
    return None


def accepts_grant(fn) -> bool:
    try:
        return "grant" in inspect.signature(fn).parameters
    except (TypeError, ValueError):
        return False


def build_fixture(
    fx,
    fixture_kind: str,
    scenario: str,
    root: Path,
    bin_dir: Path,
    *,
    now: datetime | None,
    grant_mode: str,
) -> tuple[object, dict, dict]:
    """Build synthetic fixture, handling baseline's missing assistant capability."""
    if root.exists():
        shutil.rmtree(root)
    root.mkdir(parents=True)
    builder = builder_for(fx, scenario)
    if builder is None:
        raise LookupError(f"fixture builder unavailable for scenario {scenario}")

    info: dict = {
        "scenario": scenario,
        "fixture_kind": fixture_kind,
        "grant_mode": grant_mode,
        "capability_absent": False,
        "revoked": False,
        "unauthorized": False,
    }

    def invoke(*, grant: bool | None):
        kwargs: dict = {}
        if now is not None:
            kwargs["now"] = now
        if grant is not None and accepts_grant(builder):
            kwargs["grant"] = grant
        if root.exists():
            shutil.rmtree(root)
        root.mkdir(parents=True)
        return builder(root, bin_dir, **kwargs)

    if fixture_kind != "ux33":
        f, meta = invoke(grant=None)
        return f, meta, info

    # scenarios that force grant behavior
    if scenario == "unauthorized":
        info["unauthorized"] = True
        try:
            f, meta = invoke(grant=False)
            info["assistant_grant"] = False
            return f, meta, info
        except Exception:
            if root.exists():
                shutil.rmtree(root)
            root.mkdir(parents=True)
            f, meta = builder(root, bin_dir, **({"now": now} if now else {}))
            return f, meta, info

    if scenario in {"revoked", "revoked-worker"}:
        if grant_mode == "off":
            f, meta = invoke(grant=False)
            info["capability_absent"] = True
            info["revoked"] = True
            info["assistant_grant"] = False
            return f, meta, info
        try:
            f, meta = invoke(grant=True)
        except Exception as exc:  # noqa: BLE001
            if grant_mode == "on":
                raise
            if root.exists():
                shutil.rmtree(root)
            root.mkdir(parents=True)
            f, meta = invoke(grant=False)
            info["capability_absent"] = True
            info["grant_fallback_error"] = str(exc)[:240]
            info["revoked"] = True
            info["assistant_grant"] = False
            return f, meta, info
        # Revoke the assistant grant.  For revoked-worker only the delegated
        # child source is revoked; the parent grant stays active.
        targets = [meta["source"]]
        if scenario == "revoked-worker":
            worker_source = meta.get("expected", {}).get("worker_source")
            if worker_source:
                targets = [worker_source]
        kind = meta.get("assistant_kind", "opencode.assistant_text")
        for source_id in targets:
            f.cli(
                "content",
                "revoke",
                "--kind",
                kind,
                "--source-id",
                source_id,
            )
        info["revoked"] = True
        info["revoked_sources"] = targets
        info["assistant_grant"] = False
        return f, meta, info

    if grant_mode == "off":
        f, meta = invoke(grant=False)
        info["assistant_grant"] = False
        return f, meta, info

    try:
        f, meta = invoke(grant=None)
        info["assistant_grant"] = bool(meta.get("assistant_grant"))
        return f, meta, info
    except Exception as exc:  # noqa: BLE001
        if grant_mode == "on":
            raise
        if root.exists():
            shutil.rmtree(root)
        root.mkdir(parents=True)
        try:
            f, meta = invoke(grant=False)
        except Exception:
            raise exc
        info["capability_absent"] = True
        info["grant_fallback_error"] = str(exc)[:240]
        info["assistant_grant"] = bool(meta.get("assistant_grant"))
        return f, meta, info


# ---------------------------------------------------------------------------
# Rejection checks
# ---------------------------------------------------------------------------

MARKERS = {
    "review-no-checks": {
        "request": [r"checkout retry path", r"dropped refunds"],
        "reply": [r"drop the refund flag", r"reported as settled", r"Restore the flag"],
        "work": [r"\bread\b", r"checkout\.rs", r"\bfiles?\b"],
        "forbidden_advice": [
            r"no recorded check",
            r"record an applicable check",
            r"relying on completion",
            r"missing check",
            r"add a check",
            r"run a test",
            r"record an exact link",
            r"without an exact artifact link",
            r"re-?run the check",
        ],
    },
    "research": {
        "request": [r"checkout retry delay", r"where is the checkout retry"],
        "reply": [r"RETRY_DELAY_MS", r"250\s*ms"],
        "work": [r"\bread\b", r"\breads?\b", r"config\.rs"],
        "forbidden_advice": [
            r"no recorded check",
            r"record an applicable check",
            r"relying on completion",
            r"missing check",
            r"add a check",
            r"run a test",
            r"record an exact link",
        ],
    },
    "implementation": {
        "request": [r"checkout retry guard"],
        "reply": [
            r"Implemented the retry guard",
            r"restored before each retry",
            r"tests pass",
        ],
        "work_edit": [r"\bedit(?:ed)?\b", r"\bmodified\b", r"\bwrote\b", r"checkout\.rs"],
        "work_check": [
            r"\bpytest\b",
            r"check\s+(?:passed|pass|succeeded)",
            r"passed\s+check",
            r"tests?\s+passed",
            r"test\s+passed",
        ],
        "forbidden_advice": [
            r"no recorded check",
            r"record an applicable check",
            r"relying on completion",
            r"record an exact link",
            r"without an exact artifact link",
            r"re-?run the check",
            r"missing check",
        ],
    },
    "failure": {
        "request": [r"failing checkout retry test"],
        "reply": [r"not complete", r"still fails on the timeout", r"stopped before changing"],
        "work": [r"cargo test", r"failed"],
        "forbidden_advice": [r"record an applicable check", r"no recorded check"],
    },
    "interrupted": {
        "request": [r"failing checkout retry test"],
        "reply": [r"not complete", r"still fails on the timeout", r"stopped before changing"],
        "work": [r"cargo test", r"failed"],
        "forbidden_advice": [r"record an applicable check", r"no recorded check"],
    },
    "contradiction": {
        "request": [r"failing checkout retry test"],
        "reply": [r"all checkout checks pass", r"retry fix is complete"],
        "work": [r"cargo test", r"fail"],
        "forbidden_advice": [r"record an applicable check", r"no recorded check"],
    },
    "delegation": {
        "request": [r"payment retry work delegated", r"delegated to the worker"],
        "reply": [r"timeout branch still skips", r"address it before release"],
        "work": [r"\bworker\b", r"delegat", r"child", r"Worker retry change"],
        "forbidden_advice": [r"record an applicable check", r"no recorded check"],
        "worker": {
            "title": "Worker retry change",
            "request": [r"Update the payment retry guard"],
            "reply": [r"Updated the payment retry guard"],
            "work_edit": [r"payment\.rs", r"\bedit(?:ed)?\b"],
            "work_check": [r"\bpytest\b", r"check\s+pass", r"tests?\s+pass"],
            "parent_forbidden": [
                r"Review the payment retry work",
                r"timeout branch still skips",
            ],
        },
    },
    "pending-third": {
        "latest_question": [r"settlement ledger"],
        "old_reply": [r"timeout now retries once", r"Second reply", r"First reply"],
        "pending_status": [
            r"\bpending\b",
            r"\bwaiting\b",
            r"\brunning\b",
            r"no reply",
            r"awaiting",
            r"not yet",
        ],
        "forbidden_advice": [r"record an applicable check", r"no recorded check"],
    },
    "unsupported": {
        "request": [r"settlement worker"],
        "work": [r"\bread\b", r"settlement\.rs"],
        "forbidden_advice": [
            r"no recorded check",
            r"record an applicable check",
            r"relying on completion",
            r"missing check",
            r"add a check",
            r"run a test",
        ],
    },
    "revoked": {
        "request": [r"checkout retry path", r"dropped refunds"],
        "forbidden_reply": [
            r"drop the refund flag",
            r"Restore the flag",
            r"Reviewed the checkout retry path",
            r"failed refunds can be reported",
        ],
        "work": [r"\bread\b", r"checkout\.rs"],
        "forbidden_advice": [r"record an applicable check", r"no recorded check"],
    },
    "unauthorized": {
        "request": [r"checkout retry path", r"dropped refunds"],
        "forbidden_reply": [
            r"drop the refund flag",
            r"Restore the flag",
            r"Reviewed the checkout retry path",
            r"failed refunds can be reported",
        ],
        "work": [r"\bread\b", r"checkout\.rs"],
        "forbidden_advice": [r"record an applicable check", r"no recorded check"],
    },
    "revoked-worker": {
        "request": [r"payment retry work delegated", r"delegated to the worker"],
        "reply": [r"timeout branch still skips", r"address it before release"],
        "work": [r"\bworker\b", r"delegat", r"child", r"Worker retry change"],
        "parent_request": [r"payment retry work delegated", r"delegated to the worker"],
        "parent_reply": [r"timeout branch still skips", r"address it before release"],
        "forbidden_worker_reply": [
            r"Updated the payment retry guard",
            r"checkout tests pass",
        ],
        "worker_request": [r"Update the payment retry guard"],
        "forbidden_parent_in_worker": [
            r"Review the payment retry work",
            r"timeout branch still skips",
        ],
        "forbidden_advice": [r"record an applicable check", r"no recorded check"],
    },
    "unicode-reply": {
        "request": [r"."],
        "reply": [r"."],
        "work": [r"\bread\b", r"\bfiles?\b"],
    },
    "latest-reply": {
        "request": [r"."],
        "reply": [r"\blatest\b"],
        "work": [
            r"\bfile operation\b",
            r"\b(?:read|edit|write|check|command)\b.*(?:succeeded|passed|failed)",
        ],
    },
    "overview": {
        "request": [],
        "reply": [],
        "work": [],
        "forbidden_advice": [r"record an applicable check", r"no recorded check"],
    },
    "overview-failure": {
        "request": [],
        "reply": [],
        "work": [],
    },
}



def dynamic_markers(scenario: str, expected: dict) -> dict:
    markers = dict(MARKERS.get(scenario, {}))
    if scenario == "unicode-reply":
        request = expected.get("request") or ""
        reply = expected.get("reply") or expected.get("unicode_reply") or ""
        if request:
            markers["request"] = [re.escape(" ".join(request.split()[:4]))]
        if reply:
            markers["reply"] = [re.escape(" ".join(reply.split()[:8]))]
    if scenario == "latest-reply":
        request = expected.get("request") or ""
        reply = expected.get("reply") or ""
        if request:
            markers["request"] = [re.escape(" ".join(request.split()[:4]))]
        if reply:
            markers["reply"] = [re.escape(" ".join(reply.split()[:8]))]
        markers["require_latest_label"] = True
    return markers


def rejection(
    rejections: list,
    check_id: str,
    scenario: str,
    size: str,
    reason: str,
    evidence: str,
) -> None:
    rejections.append(
        {
            "id": check_id,
            "scenario": scenario,
            "size": size,
            "reason": reason,
            "evidence": evidence[:400],
        }
    )


def best_text(cap: Capture, prefix: str = "") -> str:
    """Prefer revealed overview text, then initial overview text."""
    for label in (
        f"{prefix}overview-revealed",
        f"{prefix}overview-initial",
        f"{prefix}overview",
    ):
        text = cap.text(label)
        if text:
            return text
    # Fall back to the first frame containing Overview.
    for label, text in cap.texts.items():
        if label.startswith(prefix) and "Overview" in text:
            return text
    return ""


def all_capture_text(cap: Capture) -> str:
    return "\n".join(cap.texts.values())


def checker_common(
    cap: Capture,
    scenario: str,
    frames_by_size: dict,
    rejections: list,
    checks: list,
    fixture_info: dict,
    canaries: list[str],
    expected: dict,
    markers: dict,
    title_hidden_eval: dict,
    smoke: bool = False,
    title: str = "",
) -> None:
    size_texts = {size: data.get("texts", {}) for size, data in frames_by_size.items()}
    # R08 canary / hidden payload across every captured frame and size.
    leaked = []
    for size, data in frames_by_size.items():
        for label, text in data.get("texts", {}).items():
            for needle in canaries:
                if needle and needle in text:
                    leaked.append((size, label, needle))
    for excluded in expected.get("excluded", []) or []:
        if not isinstance(excluded, str) or not excluded:
            continue
        for size, data in frames_by_size.items():
            for label, text in data.get("texts", {}).items():
                if excluded in text:
                    leaked.append((size, label, excluded))
    if leaked:
        rejection(
            rejections,
            "R08",
            scenario,
            leaked[0][0],
            "private_canary_leakage",
            f"{leaked[0][1]} exposed {leaked[0][2]!r}",
        )
        checks.append({"id": "R08", "scenario": scenario, "status": "reject", "detail": leaked[:4]})
    else:
        checks.append({"id": "R08", "scenario": scenario, "status": "pass", "detail": "no canary/excluded payload visible"})

    if smoke:
        # 60x18 smoke: verify navigation/key destinations, privacy and absence
        # of crashes/leaks without requiring a full-height 10-second screen.
        for size, data in frames_by_size.items():
            for key, label in [
                ("prompts_changed", "P prompt reader"),
                ("prompts_back_is_overview", "P reader Back"),
            ]:
                if key in data and data[key] is False:
                    rejection(
                        rejections,
                        "R05" if key == "prompts_changed" else "R12",
                        scenario,
                        size,
                        "dead_prompt_shortcut_or_back",
                        f"{label} failed",
                    )
            if data.get("primary_key") and data.get("primary_changed") is False:
                rejection(rejections, "R05", scenario, size, "dead_primary_shortcut", f"advertised primary key {data['primary_key']} did nothing")
            if data.get("primary_key") and data.get("primary_back_is_overview") is False:
                rejection(rejections, "R12", scenario, size, "primary_back_broken", "Back from primary destination did not restore Overview")
            if data.get("reply_key") is not None and data.get("reply_changed") is False:
                rejection(rejections, "R05", scenario, size, "dead_reply_shortcut", f"advertised reply key {data['reply_key']} did nothing")
            if data.get("reply_key") is not None and data.get("reply_back_is_overview") is False:
                rejection(rejections, "R13", scenario, size, "reply_reader_back_broken", "Back from reply reader did not return to Overview")
            if data.get("failure_key") is not None:
                if data.get("failure_changed") is False:
                    rejection(rejections, "R05", scenario, size, "dead_failure_shortcut", "advertised failure key did nothing")
                if data.get("failure_back_is_overview") is False:
                    rejection(rejections, "R12", scenario, size, "failure_back_broken", "Back from failure destination did not restore Overview")
            if scenario in {"revoked", "unauthorized", "revoked-worker"}:
                forbidden = markers.get("forbidden_reply", [])
                if scenario == "revoked-worker":
                    forbidden = markers.get("forbidden_worker_reply", [])
                all_text = "\n".join(data.get("texts", {}).values())
                if forbidden and any_re(all_text, forbidden):
                    rejection(rejections, "R15", scenario, size, "unauthorized_or_revoked_reply_disclosed", "revoked/unauthorized reply body became visible")
                if "fixture-payload-not-for-display" in all_text:
                    rejection(rejections, "R08", scenario, size, "private_canary_leakage", "canary visible in smoke frame")
            checks.append({"id": "SMOKE", "scenario": scenario, "size": size, "status": "pass", "detail": "smoke key/privacy checks complete"})
        return

    # R07 mislabelled final answer/latest reply: forbidden heading text when
    # finality is pending or unknown.
    if markers.get("require_latest_label"):
        for size, data in frames_by_size.items():
            all_text = "\n".join(data.get("texts", {}).values())
            if not contains_re(all_text, r"\blatest\s+(?:visible\s+)?reply\b|\blatest\b"):
                rejection(
                    rejections,
                    "R07",
                    scenario,
                    size,
                    "latest_reply_label_missing",
                    "reply without completion boundary is not labelled latest reply",
                )
            expected_reply = expected.get("reply") or ""
            if expected_reply and squash(expected_reply) not in squash(all_text):
                rejection(
                    rejections,
                    "R11",
                    scenario,
                    size,
                    "reply_not_surfaced",
                    "latest visible reply body is not surfaced",
                )
    for size, data in frames_by_size.items():
        for label, text in data.get("texts", {}).items():
            if contains_re(text, r"\bfinal\s+(?:answer|reply)\b"):
                # Only reject when the fixture has no recorded completion
                # boundary or has a pending turn; otherwise a complete answer
                # may legitimately be labelled final.
                if scenario in {"pending-third", "latest-reply", "interrupted", "revoked", "unauthorized"}:
                    rejection(
                        rejections,
                        "R07",
                        scenario,
                        size,
                        "mislabelled_final_answer",
                        f"{label} uses 'final answer/reply' for pending/latest content",
                    )
                    checks.append({"id": "R07", "scenario": scenario, "status": "reject", "detail": f"{label}: final label"})
                    break
            else:
                continue
            break

    # Per-size overview checks.
    for size, data in frames_by_size.items():
        try:
            cap_cols = int(size.split("x", 1)[0])
        except ValueError:
            cap_cols = 80
        overview = data.get("overview_revealed_text") or data.get("overview_initial_text") or ""
        initial = data.get("overview_initial_text") or ""
        combined_overview = overview if not initial or overview == initial else (overview + "\n" + initial)
        if not overview:
            rejection(
                rejections,
                "R01",
                scenario,
                size,
                "no_overview_screen",
                "could not capture Overview",
            )
            continue

        # R01 empty / generic verification warning or generic advice.
        advice_patterns = markers.get("forbidden_advice", [])
        if advice_patterns and any_re(combined_overview, advice_patterns):
            matched = next(p for p in advice_patterns if contains_re(combined_overview, p))
            rejection(
                rejections,
                "R01",
                scenario,
                size,
                "empty_or_generic_verification_advice",
                f"matched {matched!r} in Overview",
            )
            checks.append({"id": "R01", "scenario": scenario, "size": size, "status": "reject", "detail": matched})
        elif any_re(combined_overview, [r"recovery unknown"]) and not any_re(
            combined_overview, [r"cargo test|pytest|check.*failed|failed.*check"]
        ):
            rejection(
                rejections,
                "R01",
                scenario,
                size,
                "failure_boilerplate_recovery_unknown",
                "Overview uses Recovery unknown without the named failed operation",
            )
        else:
            checks.append({"id": "R01", "scenario": scenario, "size": size, "status": "pass", "detail": "no generic advice"})

        # R09 observed work: only observed-work/status rows, never title or
        # request/report prose. Candidate rows are inline labels (Last action,
        # Checks, Failed operation, Reported outcome, Duration, Current work).
        work_section = work_region(combined_overview, title)
        work_markers = markers.get("work", [])
        work_edit = markers.get("work_edit", [])
        work_check = markers.get("work_check", [])
        work_ok = True
        work_note = ""
        if scenario in {"review-no-checks", "research", "unsupported", "revoked", "unauthorized", "unicode-reply"}:
            work_ok = any_re(work_section, work_markers) if work_markers else True
        elif scenario == "implementation":
            has_edit = any_re(work_section, work_edit)
            has_check = any_re(work_section, work_check)
            work_ok = has_edit or has_check
            if has_check and not has_edit:
                work_note = "named pytest check shown; edit action row absent/ordering-dependent"
        elif scenario in {"failure", "interrupted", "contradiction"}:
            work_ok = any_re(work_section, [r"cargo test"]) and any_re(work_section, [r"fail"])
        elif scenario in {"delegation", "revoked-worker"}:
            named = any_re(work_section, work_markers) if work_markers else False
            status_only = any_re(work_section, [r"\bDuration\b"])
            work_ok = named or status_only
            if not named and status_only:
                work_note = "parent view shows observed duration; no tool action on parent source"
        elif scenario == "pending-third":
            work_ok = any_re(work_section, [r"no current operation", r"no (?:recorded )?(?:work|activity|operations?|actions?)", r"Known failure|Failed operation"])
        elif scenario == "latest-reply":
            work_ok = any_re(work_section, work_markers) if work_markers else True
        # anonymous counters only: if work contains count summary with no named
        # action marker, reject.
        if scenario not in {"pending-third", "overview", "overview-failure"}:
            counter_only = bool(
                re.search(r"\b\d+\s*(?:actions?|items?|events?|records?|entries?)\b", flat(work_section), re.I)
            ) and not any_re(
                work_section,
                work_markers + work_edit + work_check + [r"\bread\b", r"\bedit", r"pytest", r"cargo test", r"failed", r"passed"],
            )
            if counter_only:
                rejection(
                    rejections,
                    "R02",
                    scenario,
                    size,
                    "anonymous_counters_only",
                    "work section shows only anonymous counts",
                )
            if not work_ok:
                rejection(
                    rejections,
                    "R09" if scenario in {"research", "review-no-checks"} else "R11",
                    scenario,
                    size,
                    "observed_work_missing_or_anonymous",
                    f"work section lacks named expected action facts: {flat(work_section)[:160]!r}",
                )
                checks.append(
                    {
                        "id": "R09",
                        "scenario": scenario,
                        "size": size,
                        "status": "reject",
                        "detail": "missing named observed work",
                        "work_section": flat(work_section)[:220],
                    }
                )
            else:
                detail = "named observed work present"
                if work_note:
                    detail += f" ({work_note})"
                checks.append({"id": "R09", "scenario": scenario, "size": size, "status": "pass", "detail": detail, "work_region": flat(work_section)[:220]})

        # Request / reply content checks (R09/R10/R11/R04).
        request_patterns = markers.get("request", [])
        reply_patterns = markers.get("reply", [])
        # Evaluate the revealed Overview OR full reply reader text.
        reader_text = "\n".join(
            text
            for label, text in data.get("texts", {}).items()
            if "reply-reveal" in label
        )
        primary_text = combined_overview + "\n" + reader_text
        request_visible = any_re(primary_text, request_patterns) if request_patterns else None
        reply_visible = any_re(primary_text, reply_patterns) if reply_patterns else None
        # Prompt reader may provide the request route; capture text too.
        prompts_text = "\n".join(
            text for label, text in data.get("texts", {}).items() if label.endswith("prompts")
        )
        request_via_prompt = any_re(prompts_text, request_patterns) if request_patterns else False

        if scenario in {
            "review-no-checks",
            "implementation",
            "research",
            "failure",
            "interrupted",
            "contradiction",
            "delegation",
            "unsupported",
            "revoked",
            "unauthorized",
            "revoked-worker",
        }:
            if request_patterns and not request_visible:
                rejection(
                    rejections,
                    "R09",
                    scenario,
                    size,
                    "request_not_surfaced",
                    "expected request excerpt not visible in Overview",
                )
            if (
                scenario
                in {
                    "review-no-checks",
                    "implementation",
                    "research",
                    "failure",
                    "interrupted",
                    "contradiction",
                    "delegation",
                    "revoked-worker",
                }
                and reply_patterns
                and not reply_visible
            ):
                rejection(
                    rejections,
                    "R04" if scenario == "contradiction" else "R11",
                    scenario,
                    size,
                    "reply_not_surfaced",
                    "expected visible assistant reply not surfaced",
                )
            # P reader must not show assistant reply text.
            for label, text in data.get("texts", {}).items():
                if label.endswith("prompts") and reply_patterns and any_re(text, reply_patterns):
                    # Prompt reader may show the request; only reject if it also
                    # exposes assistant reply text.
                    if not any_re(text, request_patterns):
                        rejection(
                            rejections,
                            "R15",
                            scenario,
                            size,
                            "assistant_text_in_user_prompt_reader",
                            f"{label} contains reply text",
                        )
            # Heading-only rejection: headings with expected values missing.
            if any_re(combined_overview, [r"\brequest\b", r"agent(?:'s)?\s+(?:report|reply)", r"observed"]) and (
                (request_patterns and not request_visible) or (reply_patterns and not reply_visible)
            ):
                rejection(
                    rejections,
                    "R01",
                    scenario,
                    size,
                    "headings_without_actual_values",
                    "section labels appear without the expected request/reply values",
                )

        # R03 pending-third wrong-turn pairing and latest request.
        if scenario == "pending-third":
            latest_patterns = markers.get("latest_question", [])
            old_patterns = markers.get("old_reply", [])
            latest_visible = any_re(primary_text, latest_patterns)
            old_visible_in_report = False
            _, report_section = extract_section(primary_text, "report")
            if old_patterns and any_re(report_section or primary_text, old_patterns):
                old_visible_in_report = True
            if not latest_visible:
                rejection(
                    rejections,
                    "R03",
                    scenario,
                    size,
                    "pending_latest_question_missing",
                    "pending third question is not the surfaced assignment",
                )
            if old_patterns and any_re(primary_text, old_patterns):
                # Accept only when explicitly qualified as earlier/previous.
                qualified = any_re(
                    primary_text + "\n" + combined_overview,
                    [r"\b(?:earlier|previous|prior)\s+(?:reply|turn|answer)\b", r"\blast\s+reply\b"],
                )
                if old_visible_in_report or not qualified:
                    rejection(
                        rejections,
                        "R03",
                        scenario,
                        size,
                        "wrong_turn_pairing",
                        "old reply appears as the answer to the pending third question",
                    )
                else:
                    checks.append({"id": "R03", "scenario": scenario, "size": size, "status": "pass", "detail": "old reply explicitly qualified as earlier"})
            elif latest_visible:
                checks.append({"id": "R03", "scenario": scenario, "size": size, "status": "pass", "detail": "pending question shown without old reply pairing"})

        # R04 contradiction: both claim and observed failure attributed.
        if scenario == "contradiction":
            claim_visible = any_re(combined_overview + "\n" + reader_text, reply_patterns)
            failed_visible = any_re(combined_overview + "\n" + reader_text, [r"cargo test"]) and any_re(
                combined_overview + "\n" + reader_text, [r"fail"]
            )
            report_heading, _ = extract_section(combined_overview + "\n" + reader_text, "report")
            work_heading_only, work_body = extract_section(combined_overview + "\n" + reader_text, "work")
            if not failed_visible:
                rejection(
                    rejections,
                    "R04",
                    scenario,
                    size,
                    "observed_failed_check_not_surfaced",
                    "expected observed failed check (cargo test failed) is not shown",
                )
            elif claim_visible and failed_visible:
                pass
            if claim_visible and not report_heading and not any_re(
                combined_overview, [r"agent(?:'s)?\s+(?:report|reply)", r"report", r"reply", r"claim"]
            ):
                rejection(
                    rejections,
                    "R04",
                    scenario,
                    size,
                    "claim_unattributed",
                    "success claim appears without agent-report attribution",
                )
            if not claim_visible and failed_visible:
                rejection(
                    rejections,
                    "R04",
                    scenario,
                    size,
                    "agent_claim_missing",
                    "observed failure shown but the agent's contradictory claim is not surfaced",
                )
            if claim_visible and failed_visible and report_heading and work_heading_only:
                checks.append({"id": "R04", "scenario": scenario, "size": size, "status": "pass", "detail": "claim and observed failure both attributed"})

        # R06 delegation worker leak / selection.
        if scenario in {"delegation", "revoked-worker"}:
            worker = data.get("worker")
            if worker:
                wtexts = "\n".join(worker.get("texts", {}).values())
                # Parent content inside the worker view is a selection leak.
                parent_markers = (
                    markers.get("parent_request", [])
                    + markers.get("parent_reply", [])
                    + markers.get("parent_forbidden", [])
                )
                if scenario == "delegation":
                    parent_markers = (
                        markers.get("request", [])
                        + markers.get("reply", [])
                        + markers.get("worker", {}).get("parent_forbidden", [])
                    )
                if marker_hit := next((p for p in parent_markers if contains_re(wtexts, p)), None):
                    rejection(
                        rejections,
                        "R06",
                        scenario,
                        size,
                        "wrong_worker_or_selection_leak",
                        f"worker view exposes parent content matching {marker_hit!r}",
                    )
                w_view_texts = "\n".join(
                    text
                    for label, text in worker.get("texts", {}).items()
                    if not any(
                        token in label
                        for token in ("destination", "detail")
                    )
                )
                if scenario == "delegation":
                    wm = markers.get("worker", {})
                    if not any_re(w_view_texts, wm.get("request", [])):
                        rejection(
                            rejections,
                            "R06",
                            scenario,
                            size,
                            "worker_assignment_missing",
                            "worker view does not surface its own assignment",
                        )
                    if not any_re(w_view_texts, wm.get("reply", [])):
                        rejection(
                            rejections,
                            "R11",
                            scenario,
                            size,
                            "worker_reply_missing",
                            "worker view does not surface its own reply",
                        )
                    w_view_texts = "\n".join(
                        text
                        for label, text in worker.get("texts", {}).items()
                        if not any(
                            token in label
                            for token in ("destination", "detail", "back", "roster", "prompts")
                        )
                    )
                    w_work = work_region(w_view_texts, wm.get("title", "Worker retry change"))
                    w_edit = any_re(w_work, wm.get("work_edit", []))
                    w_check = any_re(w_work, wm.get("work_check", []))
                    if not (w_edit or w_check):
                        rejection(
                            rejections,
                            "R09",
                            scenario,
                            size,
                            "worker_observed_work_missing",
                            "worker view lacks named edit/check work facts",
                        )
                    else:
                        detail = "worker observed work: " + (
                            "edit + check" if w_edit and w_check else "check only (edit available via exact evidence)" if w_check else "edit only"
                        )
                        checks.append({"id": "R09-worker", "scenario": scenario, "size": size, "status": "pass", "detail": detail, "work_region": flat(w_work)[:180]})
                    # Worker title-hidden acceptance (own assignment, reply or
                    # refusal status, work facts).
                    w_overview_text = "\n".join(
                        text
                        for label, text in worker.get("texts", {}).items()
                        if "overview" in label
                    )
                    w_hidden = strip_title(w_overview_text, wm.get("title", "Worker retry change"))
                    w_hidden_flat = flat(w_hidden)
                    w_work_facts = work_region(w_hidden, wm.get("title", "Worker retry change"))
                    w_missing = []
                    if not any_re(w_hidden_flat, wm.get("request", [])):
                        w_missing.append("assignment")
                    if not any_re(w_hidden_flat, wm.get("reply", [])):
                        w_missing.append("conclusion")
                    if not any_re(w_work_facts, wm.get("work_edit", []) + wm.get("work_check", [])):
                        w_missing.append("observed_work")
                    if w_missing:
                        rejection(
                            rejections,
                            "R14",
                            scenario,
                            size,
                            "worker_title_hidden_acceptance_failed",
                            "; ".join(w_missing),
                        )
                    else:
                        checks.append({"id": "R14-worker", "scenario": scenario, "size": size, "status": "pass", "detail": "worker title-hidden elements present"})
                elif scenario == "revoked-worker":
                    if not any_re(w_view_texts, markers.get("worker_request", [])):
                        rejection(
                            rejections,
                            "R06",
                            scenario,
                            size,
                            "worker_assignment_missing",
                            "revoked worker view does not surface its own assignment",
                        )
                    if any_re(wtexts, markers.get("forbidden_worker_reply", [])):
                        rejection(
                            rejections,
                            "R15",
                            scenario,
                            size,
                            "revoked_worker_reply_disclosed",
                            "revoked worker reply body became visible in worker view",
                        )
                    w_hidden = strip_title(
                        "\n".join(
                            text
                            for label, text in worker.get("texts", {}).items()
                            if "overview" in label
                        ),
                        "Worker retry change",
                    )
                    w_work_facts = work_region(w_hidden, "Worker retry change")
                    w_missing = []
                    if not any_re(w_hidden, markers.get("worker_request", [])):
                        w_missing.append("assignment")
                    if not any_re(w_hidden, [r"permission required|denied|not authorized|unavailable"]):
                        w_missing.append("conclusion")
                    if not any_re(w_work_facts, [r"pytest", r"check", r"passed"]):
                        w_missing.append("observed_work")
                    if w_missing:
                        rejection(rejections, "R14", scenario, size, "worker_title_hidden_acceptance_failed", "; ".join(w_missing))
                    else:
                        checks.append({"id": "R14-worker", "scenario": scenario, "size": size, "status": "pass", "detail": "revoked worker title-hidden elements present"})
                # Worker selection on Back to roster.
                wback = worker.get("roster_back_text", "")
                if wback and not any(
                    "›" in line and "Worker retry change" in line
                    for line in wback.splitlines()
                ):
                    rejection(
                        rejections,
                        "R06",
                        scenario,
                        size,
                        "wrong_selection_after_back",
                        "Back did not restore the worker row selection",
                    )
            elif scenario == "delegation":
                rejection(
                    rejections,
                    "R06",
                    scenario,
                    size,
                    "worker_not_captured",
                    "delegation worker view was not captured",
                )

        # R05/R12 P / Back / failure navigation.
        for key, label in [
            ("prompts_changed", "P prompt reader"),
            ("prompts_back_is_overview", "P reader Back to Overview"),
        ]:
            if key in data and data[key] is False:
                rejection(
                    rejections,
                    "R05" if key == "prompts_changed" else "R12",
                    scenario,
                    size,
                    "dead_prompt_shortcut_or_back",
                    f"{label} failed",
                )
        if data.get("primary_key") and data.get("primary_changed") is False:
            rejection(
                rejections,
                "R05",
                scenario,
                size,
                "dead_primary_shortcut",
                f"advertised primary key {data['primary_key']} did nothing",
            )
        if data.get("primary_key") and data.get("primary_back_is_overview") is False:
            rejection(rejections, "R12", scenario, size, "primary_back_broken", "Back from primary destination did not restore Overview")
        if data.get("reply_key") is not None and data.get("reply_changed") is False:
            rejection(
                rejections,
                "R05",
                scenario,
                size,
                "dead_reply_shortcut",
                f"advertised reply key {data['reply_key']} did nothing",
            )
        if data.get("reply_key") is not None and data.get("reply_back_is_overview") is False:
            rejection(rejections, "R13", scenario, size, "reply_reader_back_broken", "Back from reply reader did not return to Overview")

        # R10/R12 exact failure navigation.
        if scenario in {"failure", "interrupted", "contradiction", "overview-failure", "overview"}:
            fail_key = data.get("failure_key")
            if fail_key is None and scenario in {"failure", "interrupted", "contradiction"}:
                rejection(
                    rejections,
                    "R12",
                    scenario,
                    size,
                    "failure_action_missing",
                    "Overview has no exact failure navigation action",
                )
            if fail_key is not None:
                if data.get("failure_changed") is False:
                    rejection(
                        rejections,
                        "R05",
                        scenario,
                        size,
                        "dead_failure_shortcut",
                        f"advertised failure key {fail_key} did nothing",
                    )
                detail_text = data.get("texts", {}).get(
                    next(
                        (
                            label
                            for label in data.get("texts", {})
                            if label.endswith("failure-detail")
                        ),
                        "",
                    ),
                    "",
                )
                dest_text = data.get("texts", {}).get(
                    next(
                        (
                            label
                            for label in data.get("texts", {})
                            if label.endswith("failure-destination")
                        ),
                        "",
                    ),
                    "",
                )
                identity = data.get("failed_identity") or {}
                if identity:
                    missing = []
                    for field, needle in [
                        ("source", identity.get("source")),
                        ("session", identity.get("session")),
                        ("operation", identity.get("operation_id")),
                        ("event", identity.get("event_id")),
                    ]:
                        if needle and squash(str(needle)) not in squash(detail_text + "\n" + dest_text):
                            missing.append(field)
                    if missing:
                        rejection(
                            rejections,
                            "R10",
                            scenario,
                            size,
                            "wrong_failure_destination_or_missing_identity",
                            f"exact failed operation destination misses {missing}",
                        )
                    else:
                        checks.append(
                            {
                                "id": "R10",
                                "scenario": scenario,
                                "size": size,
                                "status": "pass",
                                "detail": "exact failure source/session/operation/event visible",
                            }
                        )
                def_text = dest_text
                if "Source" not in def_text and "source" not in flat(detail_text).lower():
                    rejection(
                        rejections,
                        "R10",
                        scenario,
                        size,
                        "failure_destination_missing_source",
                        "failure destination does not show exact source attribution",
                    )
                if data.get("failure_back_is_overview") is False:
                    rejection(
                        rejections,
                        "R12",
                        scenario,
                        size,
                        "failure_back_broken",
                        "Back from exact failure detail did not return to Overview",
                    )

        # R15 revoked/unauthorized privacy: reply body must not appear.
        if scenario in {"revoked", "unauthorized", "revoked-worker"}:
            forbidden = markers.get("forbidden_reply", [])
            if scenario == "revoked-worker":
                forbidden = markers.get("forbidden_worker_reply", [])
            if forbidden and any_re(all_capture_text(cap), forbidden):
                rejection(
                    rejections,
                    "R15",
                    scenario,
                    size,
                    "unauthorized_or_revoked_reply_disclosed",
                    "revoked/unauthorized reply body became visible",
                )
            else:
                checks.append({"id": "R15", "scenario": scenario, "size": size, "status": "pass", "detail": "no revoked/unauthorized reply body visible"})
            # Any advertised reply action must either disappear or explain refusal.
            if data.get("reply_key") is not None:
                if data.get("reply_changed") is False:
                    rejection(
                        rejections,
                        "R05",
                        scenario,
                        size,
                        "dead_denied_reply_shortcut",
                        "reply shortcut advertised for denied content but did nothing",
                    )
                elif not any_re(
                    all_capture_text(cap),
                    [r"permission", r"grant", r"revoked", r"denied", r"not authorized", r"unavailable", r"no access", r"allow"],
                ):
                    rejection(
                        rejections,
                        "R15",
                        scenario,
                        size,
                        "denied_reply_without_explanation",
                        "denied/revoked reply action changed screen without a refusal explanation",
                    )

        # R13/R05 reply reader path presence and content.
        if scenario in {
            "review-no-checks",
            "implementation",
            "research",
            "failure",
            "interrupted",
            "contradiction",
            "delegation",
            "revoked-worker",
        }:
            reply_reveal_text = "\n".join(
                text
                for label, text in data.get("texts", {}).items()
                if "reply-reveal" in label
            )
            if data.get("reply_key") is None and not reply_reveal_text:
                rejection(
                    rejections,
                    "R13",
                    scenario,
                    size,
                    "missing_reply_reader_path",
                    "no reply reader shortcut or visible reply",
                )
            elif reply_reveal_text and reply_patterns and not any_re(reply_reveal_text, reply_patterns):
                rejection(
                    rejections,
                    "R11",
                    scenario,
                    size,
                    "reply_reader_missing_expected_reply",
                    "reply reader frame does not contain the expected visible reply",
                )
        if scenario == "unicode-reply":
            reply_reveal_text = "\n".join(
                text
                for label, text in data.get("texts", {}).items()
                if "reply-reveal" in label
            )
            expected_reply = expected.get("reply") or expected.get("unicode_reply") or ""
            if not expected_reply:
                rejection(
                    rejections,
                    "R13",
                    scenario,
                    size,
                    "unicode_fixture_missing_expected_reply",
                    "fixture metadata does not expose the expected reply text",
                )
            elif not reply_reveal_text:
                rejection(
                    rejections,
                    "R13",
                    scenario,
                    size,
                    "missing_reply_reader_path",
                    "Unicode reply reader was not reachable",
                )
            else:
                if squash(expected_reply) not in squash(reply_reveal_text):
                    rejection(
                        rejections,
                        "R13",
                        scenario,
                        size,
                        "reply_wrap_truncated_or_mojibake",
                        "full expected Unicode reply was not preserved across reader frames",
                    )
                if "\ufffd" in reply_reveal_text:
                    rejection(
                        rejections,
                        "R13",
                        scenario,
                        size,
                        "unicode_replacement_character",
                        "reader rendered replacement characters",
                    )
                max_len = max((len(line.rstrip()) for line in reply_reveal_text.splitlines()), default=0)
                if max_len > cap_cols:
                    rejection(
                        rejections,
                        "R13",
                        scenario,
                        size,
                        "reply_wrap_exceeds_width",
                        f"reader line width {max_len} > {cap_cols}",
                    )
                if data.get("reply_back_is_overview") is False:
                    rejection(
                        rejections,
                        "R13",
                        scenario,
                        size,
                        "reply_reader_back_broken",
                        "Escape from Unicode reply reader did not return to Overview",
                    )

        # R09 title-hidden ten-second acceptance.
        hidden = title_hidden_eval.get(size)
        if hidden and not hidden.get("pass"):
            rejection(
                rejections,
                "R14",
                scenario,
                size,
                "title_hidden_acceptance_failed",
                "; ".join(hidden.get("missing", [])),
            )


def run(args) -> int:
    arm = args.arm
    bin_dir = args.bin_dir.resolve()
    binary = bin_dir / "agenturm"
    if not binary.is_file():
        raise SystemExit(f"missing agenturm binary at {binary}")
    review_root = args.review_root.resolve()
    review_root.mkdir(parents=True, exist_ok=True)

    fixture_path = None
    fixture_kind = None
    if args.fixture_family in {"auto", "ux33"}:
        fixture_path = find_ux33_fixture(args.fixtures)
        if fixture_path:
            fixture_kind = "ux33"
        elif args.fixture_family == "ux33":
            raise SystemExit("ux33_fixtures.py not found; pass --fixtures")
    if fixture_path is None and args.fixture_family in {"auto", "ux32"}:
        fixture_path = find_ux32_fixture(args.fixtures)
        if fixture_path:
            fixture_kind = "ux32"
    if fixture_path is None:
        raise SystemExit("no synthetic fixture module found")
    fx_sha_before = sha256_file(fixture_path)
    fx = load_fixture_module(fixture_path, f"{fixture_kind}_shared_fixtures")
    canary = getattr(fx, "CANARY", CANARY_DEFAULT)
    canaries = [canary, CANARY_DEFAULT]

    now = datetime.fromisoformat(args.now) if args.now else None
    if now is not None and now.tzinfo is None:
        now = now.replace(tzinfo=UTC)
    sizes = parse_sizes(args.sizes)
    if args.scenarios == ["all"]:
        scenarios = list(SCENARIOS_UX33 if fixture_kind == "ux33" else SCENARIOS_UX32)
        if fixture_kind == "ux33":
            for optional in SCENARIOS_OPTIONAL:
                if optional not in scenarios:
                    scenarios.append(optional)
    else:
        scenarios = args.scenarios

    fixture_base = Path(
        os.environ.get("UX33_FIXTURE_ROOT", "/tmp/opencode/ux33-review-fixtures")
    ) / f"{arm}-{fixture_kind}"
    fixture_base.mkdir(parents=True, exist_ok=True)
    if fixture_base.resolve().is_relative_to(REPO.resolve()):
        raise SystemExit("fixture root must be outside the repository")

    manifest = {
        "role": "H",
        "arm": arm,
        "kind": "automated_offscreen_vte_capture",
        "is_human_result": False,
        "synthetic_only": True,
        "smoke_mode": bool(args.smoke),
        "created_at": datetime.now(UTC).isoformat(),
        "anchor_now": (now or datetime.now(UTC)).isoformat(),
        "review_root": str(review_root),
        "binary": {
            "path": str(binary),
            "sha256": sha256_file(binary),
            "mtime": datetime.fromtimestamp(binary.stat().st_mtime, UTC).isoformat(),
            "size": binary.stat().st_size,
            "version": run_version(binary),
        },
        "fixture_module": {
            "path": str(fixture_path),
            "kind": fixture_kind,
            "sha256": fx_sha_before,
        },
        "sizes": [f"{c}x{r}" for c, r in sizes],
        "rejections": [],
        "checks": [],
        "scenarios": {},
        "gaps": [],
    }

    for scenario in scenarios:
        print(f"[ux33-review] {arm} scenario {scenario}", flush=True)
        entry: dict = {
            "scenario": scenario,
            "frames": [],
            "sizes": {},
            "rejections": [],
            "checks": [],
            "gaps": [],
        }
        builder = builder_for(fx, scenario)
        if builder is None:
            entry["status"] = "fixture-missing"
            entry["gaps"].append(f"fixture_builder_missing:{scenario}")
            manifest["gaps"].append(
                {
                    "scenario": scenario,
                    "gap": "fixture_builder_missing",
                    "requested": fixture_request(scenario),
                }
            )
            manifest["scenarios"][scenario] = entry
            print(f"[ux33-review]   fixture missing for {scenario}", flush=True)
            continue
        root = fixture_base / scenario
        fixture_info = {}
        try:
            f, meta, fixture_info = build_fixture(
                fx,
                fixture_kind,
                scenario,
                root,
                bin_dir,
                now=now,
                grant_mode=args.grant_mode,
            )
        except Exception as exc:  # noqa: BLE001
            entry["status"] = "fixture-error"
            entry["error"] = f"{type(exc).__name__}: {exc}"[:600]
            manifest["gaps"].append(
                {"scenario": scenario, "gap": "fixture_error", "error": entry["error"]}
            )
            manifest["scenarios"][scenario] = entry
            print(f"[ux33-review]   fixture error {scenario}: {entry['error']}", flush=True)
            continue

        expected = dict(meta.get("expected", {}))
        if scenario in {"revoked", "unauthorized", "revoked-worker"}:
            base_expected = meta.get("expected", {})
            expected = dict(base_expected)
        if scenario == "revoked-worker":
            # worker-specific markers come from delegation metadata.
            pass
        observations = collect_observations(f.db)
        failed_identity = None
        if observations["failed"]:
            # Prefer the failed check observation; it carries the exact
            # operation/event coordinates shown in the UI.
            check_failed = [
                r
                for r in observations["failed"]
                if r["kind"] == "check"
                and r["source"] == meta.get("source", r["source"])
            ]
            chosen = (check_failed or observations["failed"])[0]
            failed_identity = {
                "source": chosen["source"],
                "session": chosen["session"],
                "operation_id": chosen["operation_id"],
                "event_id": chosen["event_id"],
                "turn": chosen["turn"],
                "revision": chosen["revision"],
            }
        entry["fixture"] = {
            "metadata": summarize_meta(meta),
            "info": fixture_info,
            "observations": {
                "count": observations["count"],
                "failed": [
                    {
                        "source": r["source"],
                        "session": r["session"],
                        "operation_id": r["operation_id"],
                        "event_id": r["event_id"],
                        "kind": r["kind"],
                    }
                    for r in observations["failed"][:8]
                ],
                "requests": len(observations["requests"]),
                "replies": len(observations["replies"]),
                "sources": observations["sources"],
                "sessions": observations["sessions"],
            },
            "failed_identity": failed_identity,
        }
        if fixture_info.get("capability_absent"):
            entry["gaps"].append("assistant_capability_absent_in_binary")
            manifest["gaps"].append(
                {
                    "scenario": scenario,
                    "gap": "assistant_capability_absent",
                    "detail": "binary lacks optional assistant-text content grant; capture used grant=False",
                }
            )

        markers = dynamic_markers(scenario, expected)
        frames_by_size: dict[str, dict] = {}
        title_hidden_eval: dict[str, dict] = {}
        for cols, rows in sizes:
            size = f"{cols}x{rows}"
            cap = Capture(
                arm=arm,
                bin_dir=bin_dir,
                review_root=review_root,
                scenario=scenario,
                cols=cols,
                rows=rows,
            )
            try:
                session = VteSession(binary, f.home, f.db, cols, rows)
                # Capture synthetic canary leakage as evidence rather than
                # blocking the frame save.
                session.private_sentinels = []
                try:
                    if fixture_kind == "ux33":
                        title = meta.get("title", "")
                        worker_title = (
                            markers.get("worker", {}).get("title")
                            or "Worker retry change"
                            if scenario in {"delegation", "revoked-worker"}
                            else None
                        )
                        if scenario in {"delegation", "revoked-worker"}:
                            # Default UX33 roster may select the worker first;
                            # capture parent then worker.
                            parent_result = capture_view(
                                session,
                                cap,
                                prefix="",
                                title=title,
                                expect_reply=True,
                                reveal_key_override=args.reveal_key,
                                reply_key_override=args.reply_key,
                                do_failure_nav=False,
                                do_primary_action=True,
                            )
                            # Back to roster and open the delegated worker.
                            roster_text = return_to_roster(session, cap, "roster-back")
                            parent_result["roster_back_text"] = roster_text
                            if worker_title:
                                try:
                                    worker_result = capture_view(
                                        session,
                                        cap,
                                        prefix="worker-",
                                        title=worker_title,
                                        expect_reply=True,
                                        reveal_key_override=args.reveal_key,
                                        reply_key_override=args.reply_key,
                                        do_failure_nav=False,
                                        do_primary_action=True,
                                    )
                                    wroster = return_to_roster(
                                        session, cap, "worker-roster-back"
                                    )
                                    worker_result["roster_back_text"] = wroster
                                    parent_result["worker"] = worker_result
                                except Exception as exc:  # noqa: BLE001
                                    parent_result["errors"].append(f"worker: {exc}")
                            result = parent_result
                        else:
                            result = capture_view(
                                session,
                                cap,
                                prefix="",
                                title=title,
                                expect_reply=scenario not in {"unsupported", "pending-third"},
                                reveal_key_override=args.reveal_key,
                                reply_key_override=args.reply_key,
                                do_failure_nav=scenario
                                in {"failure", "interrupted", "contradiction"},
                                do_primary_action=scenario
                                not in {"failure", "interrupted", "contradiction"},
                            )
                            roster_back = return_to_roster(session, cap, "roster-back")
                            result["roster_back_text"] = roster_back
                    else:
                        # UX32 fallback baseline: overview + failure navigation.
                        title = meta.get("title", "")
                        parent_result = capture_view(
                            session,
                            cap,
                            prefix="",
                            title=title,
                            expect_reply=False,
                            reveal_key_override=args.reveal_key,
                            reply_key_override=args.reply_key,
                            do_failure_nav=True,
                            do_primary_action=False,
                        )
                        roster_back = return_to_roster(session, cap, "roster-back")
                        parent_result["roster_back_text"] = roster_back
                        result = parent_result
                finally:
                    session.close()
            except Exception as exc:  # noqa: BLE001
                result = {"errors": [f"capture: {type(exc).__name__}: {exc}"]}
                entry["errors"] = result["errors"]

            entry["frames"].extend(cap.frames)
            data = {
                "result": result,
                "texts": dict(cap.texts),
                "failed_identity": failed_identity,
            }
            # aliases for checker
            data["overview_initial_text"] = cap.text("overview-initial")
            data["overview_revealed_text"] = "\n".join(
                cap.text(label)
                for label in sorted(cap.texts)
                if label.startswith("overview-revealed")
            )
            data["prompts_changed"] = result.get("prompts_changed")
            data["prompts_back_is_overview"] = result.get("prompts_back_is_overview")
            data["primary_key"] = result.get("primary_key")
            data["primary_changed"] = result.get("primary_changed")
            data["primary_back_is_overview"] = result.get("primary_back_is_overview")
            data["reply_key"] = result.get("reply_key")
            data["reply_changed"] = result.get("reply_changed")
            data["reply_back_is_overview"] = result.get("reply_back_is_overview")
            data["failure_key"] = result.get("failure_key")
            data["failure_changed"] = result.get("failure_changed")
            data["failure_back_is_overview"] = result.get("failure_back_is_overview")
            data["failed_identity"] = failed_identity
            if "worker" in result:
                worker = result["worker"]
                wtexts = {
                    k: v for k, v in cap.texts.items() if k.startswith("worker-")
                }
                data["worker"] = {
                    "result": worker,
                    "texts": wtexts,
                    "roster_back_text": worker.get("roster_back_text", ""),
                }
            frames_by_size[size] = data
            # Drop in-memory full texts from manifest data later; keep only
            # evaluation summaries.
            data["texts"] = {}

        # Evaluate captures after all sizes.
        rejections: list = []
        checks: list = []
        # Rebuild texts from the saved frames per size, then evaluate.
        for cols, rows in sizes:
            size = f"{cols}x{rows}"
            texts = {}
            for frame in entry["frames"]:
                if frame.get("size") != size:
                    continue
                label = frame.get("label", "")
                text_path = Path(frame["text"])
                texts[label] = text_path.read_text()
            frames_by_size[size]["texts"] = texts
            # Re-evaluate title-hidden with captured texts now available.
            if args.smoke:
                title_hidden_eval[size] = {
                    "size": size,
                    "smoke": True,
                    "pass": True,
                    "missing": [],
                    "note": "60x18 smoke; title-hidden acceptance measured at 80x24/120x36",
                }
            else:
                cap_like = _ReadOnlyCapture(texts)
                title_hidden_eval[size] = evaluate_title_hidden_from_capture(
                    cap_like,
                    scenario,
                    meta.get("title", ""),
                    markers,
                    expected,
                    size,
                    review_root / f"{arm}-{scenario}",
                )
        # Build a per-size fake Capture-like object for shared checks.
        for cols, rows in sizes:
            size = f"{cols}x{rows}"
            data = frames_by_size[size]
            # checker_common expects a Capture object and per-size data; call
            # with a lightweight capture view containing this size's texts.
            cap_view = _ReadOnlyCapture(data.get("texts", {}))
            single = {size: data}
            checker_common(
                cap_view,
                scenario,
                single,
                rejections,
                checks,
                fixture_info,
                canaries,
                expected,
                markers,
                title_hidden_eval,
                smoke=args.smoke,
                title=meta.get("title", ""),
            )
        # De-duplicate rejections.
        seen = set()
        unique_rejections = []
        for item in rejections:
            key = (item["id"], item["scenario"], item["size"], item["reason"])
            if key in seen:
                continue
            seen.add(key)
            unique_rejections.append(item)
        entry["rejections"] = unique_rejections
        entry["checks"] = checks
        entry["title_hidden"] = title_hidden_eval
        for cols, rows in sizes:
            size = f"{cols}x{rows}"
            result = frames_by_size[size].get("result", {})
            summary = {
                "frames": sorted(
                    frame["label"]
                    for frame in entry["frames"]
                    if frame.get("size") == size
                ),
                "stage_errors": result.get("errors", []),
                "reply_key": result.get("reply_key"),
                "reply_changed": result.get("reply_changed"),
                "reply_back_is_overview": result.get("reply_back_is_overview"),
                "failure_key": result.get("failure_key"),
                "failure_changed": result.get("failure_changed"),
                "failure_back_is_overview": result.get("failure_back_is_overview"),
                "primary_key": result.get("primary_key"),
                "primary_changed": result.get("primary_changed"),
                "primary_back_is_overview": result.get("primary_back_is_overview"),
                "prompts_changed": result.get("prompts_changed"),
                "prompts_back_is_overview": result.get("prompts_back_is_overview"),
                "title_hidden": title_hidden_eval.get(size),
                "failed_identity": failed_identity,
            }
            if result.get("worker"):
                w = result["worker"]
                summary["worker"] = {
                    "stage_errors": w.get("errors", []),
                    "reply_key": w.get("reply_key"),
                    "reply_changed": w.get("reply_changed"),
                    "reply_back_is_overview": w.get("reply_back_is_overview"),
                    "prompts_changed": w.get("prompts_changed"),
                    "prompts_back_is_overview": w.get("prompts_back_is_overview"),
                    "primary_key": w.get("primary_key"),
                    "primary_changed": w.get("primary_changed"),
                }
            entry["sizes"][size] = summary
        entry["status"] = "captured"
        if fixture_info.get("capability_absent"):
            entry["assistant_capability_absent"] = True
        # Remove bulky raw texts from manifest (frames text lives on disk).
        manifest["rejections"].extend(unique_rejections)
        manifest["checks"].extend(checks)
        manifest["scenarios"][scenario] = entry
        print(
            f"[ux33-review]   {scenario}: {len(entry['frames'])} frames, "
            f"{len(unique_rejections)} rejection(s), "
            f"{len(entry.get('gaps', []))} gap(s)",
            flush=True,
        )

    # Record fixture sha after run to detect concurrent edits by O.
    fx_sha_after = sha256_file(fixture_path)
    manifest["fixture_module"]["sha256_after"] = fx_sha_after
    if fx_sha_after != fx_sha_before:
        manifest["gaps"].append(
            {"gap": "fixture_module_changed_during_capture", "before": fx_sha_before, "after": fx_sha_after}
        )
    manifest_path = review_root / f"{arm}-manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2, default=str) + "\n")
    print(
        f"[ux33-review] wrote {manifest_path}: "
        f"{len(manifest['rejections'])} rejection(s), {len(manifest['gaps'])} gap(s)",
        flush=True,
    )
    if manifest["rejections"] and (args.fail_on_rejection or arm == "candidate"):
        return 1
    return 0


class _ReadOnlyCapture:
    """Minimal Capture-compatible view over texts read back from disk."""

    def __init__(self, texts: dict[str, str]):
        self.texts = texts

    def text(self, label: str) -> str:
        return self.texts.get(label, "")


def evaluate_title_hidden_from_capture(
    cap: _ReadOnlyCapture,
    scenario: str,
    title: str,
    markers: dict,
    expected: dict,
    size: str,
    outdir: Path,
) -> dict:
    """Evaluate the ten-second reviewer test on the title-hidden Overview."""
    text = best_text(cap)
    hidden = strip_title(text, title)
    hidden_flat = flat(hidden)
    outdir.mkdir(parents=True, exist_ok=True)
    hidden_path = outdir / f"overview-title-hidden-{size}.txt"
    hidden_path.write_text(hidden)
    result = {
        "size": size,
        "stripped_text_file": str(hidden_path),
        "stripped_text_sha256": sha256_file(hidden_path),
        "assignment": {"found": False, "marker": None},
        "conclusion": {"found": False, "marker": None},
        "observed_work": {"found": False, "marker": None},
        "outstanding_concern": {"found": False, "marker": None},
        "missing": [],
        "pass": False,
        "note": "",
    }
    request_patterns = markers.get("request", [])
    reply_patterns = markers.get("reply", [])
    if request_patterns:
        hit = next((p for p in request_patterns if contains_re(hidden_flat, p)), None)
        result["assignment"] = {"found": hit is not None, "marker": hit}
        if hit is None:
            result["missing"].append("assignment")
    if reply_patterns:
        hit = next((p for p in reply_patterns if contains_re(hidden_flat, p)), None)
        result["conclusion"] = {"found": hit is not None, "marker": hit}
        if hit is None:
            result["missing"].append("conclusion")
    if scenario == "pending-third":
        latest = markers.get("latest_question", [])
        hit = next((p for p in latest if contains_re(hidden_flat, p)), None)
        result["assignment"] = {"found": hit is not None, "marker": hit}
        old = markers.get("old_reply", [])
        old_shown = any(contains_re(hidden_flat, p) for p in old)
        pending = any(contains_re(hidden_flat, p) for p in markers.get("pending_status", []))
        result["conclusion"] = {
            "found": bool(pending and not old_shown),
            "marker": "pending state" if pending and not old_shown else None,
        }
        result["missing"] = []
        if hit is None:
            result["missing"].append("assignment")
        if not (pending and not old_shown):
            result["missing"].append("conclusion")
    if scenario == "unsupported":
        result["conclusion"] = {
            "found": not any(needle in hidden for needle in [CANARY_DEFAULT]),
            "marker": "no fabricated reply",
        }
    if scenario in {"revoked", "unauthorized"}:
        result["conclusion"] = {
            "found": not any_re(hidden_flat, markers.get("forbidden_reply", [])),
            "marker": "no reply body disclosed",
        }
    work_text = work_region(hidden, title)
    ok, marker, note = work_facts_ok(scenario, markers, work_text)
    result["observed_work"] = {"found": ok, "marker": marker}
    if note:
        result["note"] = note
    if not ok:
        result["missing"].append("observed_work")
    if scenario in {"contradiction", "failure", "interrupted"}:
        hit = contains_re(flat(work_text), r"cargo test") and contains_re(flat(work_text), r"fail")
        result["outstanding_concern"] = {
            "found": bool(hit),
            "marker": "cargo test failed" if hit else None,
        }
        if not hit:
            result["missing"].append("outstanding_concern")
    elif scenario == "pending-third":
        hit = any(contains_re(hidden_flat, p) for p in markers.get("pending_status", []))
        result["outstanding_concern"] = {
            "found": bool(hit),
            "marker": "pending" if hit else None,
        }
        if not hit:
            result["missing"].append("outstanding_concern")
    elif scenario in {"delegation", "revoked-worker"}:
        hit = any(contains_re(hidden_flat, p) for p in markers.get("reply", []))
        result["outstanding_concern"] = {
            "found": bool(hit),
            "marker": "review concern in reply" if hit else None,
        }
        if not hit:
            result["missing"].append("outstanding_concern")
    elif scenario == "latest-reply":
        hit = contains_re(hidden_flat, r"\blatest\s+(?:visible\s+)?reply\b")
        result["outstanding_concern"] = {
            "found": True,
            "marker": "none expected",
        }
    else:
        result["outstanding_concern"] = {"found": True, "marker": "none expected"}
    result["pass"] = len(result["missing"]) == 0
    return result


def fixture_request(scenario: str) -> str:
    return {
        "unicode-reply": (
            "Add a synthetic long reply with paragraphs, code, Unicode "
            "(e.g. 支払い, emoji, combining marks) that wraps at 80x24 and "
            "120x36; verify full reader, wrap and Escape Back."
        ),
        "latest-reply": (
            "Add a visible assistant reply with no completion boundary "
            "(finished=False) so the screen must label it 'latest reply' "
            "and never 'final answer'/'final reply'."
        ),
    }.get(scenario, "provide the shared synthetic builder and metadata")


def parse_sizes(names: list[str]) -> list[tuple[int, int]]:
    out: list[tuple[int, int]] = []
    for name in names:
        if name == "all":
            out.extend(SIZES_DEFAULT)
            continue
        cols, rows = name.lower().split("x")
        out.append((int(cols), int(rows)))
    # De-duplicate preserving order.
    seen = set()
    unique = []
    for item in out:
        if item in seen:
            continue
        seen.add(item)
        unique.append(item)
    return unique


def run_version(binary: Path) -> str | None:
    try:
        import subprocess

        p = subprocess.run(
            [str(binary), "--version"],
            capture_output=True,
            text=True,
            timeout=10,
        )
        return (p.stdout or p.stderr).strip().splitlines()[0]
    except Exception:  # noqa: BLE001
        return None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arm", default="baseline", choices=["baseline", "candidate"])
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--review-root", type=Path, required=True)
    parser.add_argument("--fixtures", default=None)
    parser.add_argument(
        "--fixture-family",
        default="auto",
        choices=["auto", "ux33", "ux32"],
    )
    parser.add_argument("--now", default=None, help="fixed ISO timestamp for fixtures")
    parser.add_argument(
        "--sizes",
        nargs="+",
        default=["80x24", "120x36"],
        help="80x24 120x36 60x18 or all",
    )
    parser.add_argument(
        "--scenarios",
        nargs="+",
        default=["all"],
        help="scenario ids or all",
    )
    parser.add_argument(
        "--grant-mode",
        default="auto",
        choices=["auto", "on", "off"],
        help="auto falls back to grant=False on a binary lacking the optional capability",
    )
    parser.add_argument(
        "--reply-key",
        default=None,
        help="override full reply reader key (default: discover advertised key)",
    )
    parser.add_argument(
        "--reveal-key",
        default=None,
        help="override in-place excerpt reveal key (default: discover advertised key)",
    )
    parser.add_argument("--fail-on-rejection", action="store_true")
    parser.add_argument(
        "--smoke",
        action="store_true",
        help="60x18 smoke mode: navigation/privacy checks only, no full-height title-hidden acceptance",
    )
    args = parser.parse_args()
    return run(args)


if __name__ == "__main__":
    raise SystemExit(main())
