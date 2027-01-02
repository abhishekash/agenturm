#!/usr/bin/env python3
"""UX34 candidate validation harness (synthetic-only, offscreen Linux VTE).

Builds disposable synthetic histories and drives the real cockpit through
actual keyboard input in an offscreen VTE terminal. Designed for the eventual
integrated UX34 candidate (binary path + expected SHA-256 supplied by caller),
while remaining tolerant of the previous classic Agents/Overview/Review UI for
baseline smoke runs.

Covers:
  - 8 required workflows, 10-agent multi-session fixture, permission-denied and
    revoked synthetic cases;
  - 160x45, 120x36, 80x24, 60x18 captures for Agents, Review (wide split or
    compact full-screen), Overview where applicable, Activity when reachable;
  - keyboard sequences for Up/Down, Enter, Esc, Tab, /, Space, r, c, s, a, ?,
    Ctrl+P and safe q, plus rapid navigation, loading-window keys, search typing
    isolation, permission modal, reply reader scrolling, failed evidence in
    <=2 actions, one-action return, and resize preservation;
  - manifest hashes, no-private-sentinel checks, JSON/MD/HTML summary.

Every fixture is synthetic and disposable; no personal/operator history is read.
This is an automated validation harness, not a human usability study.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import time
from datetime import UTC, datetime
from pathlib import Path

import sys

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from ux32_review import _require_gtk, sha256_file  # noqa: E402
from ux34_validate_fixtures import (  # noqa: E402
    ASSISTANT_KIND,
    BUILDERS,
    CANARY,
    SCENARIOS,
    SYNTHETIC_LABEL,
    build_fixture,
    summarize_meta,
)

DEFAULT_OUT = Path(
    "/home/abhishekash/abhi-codes/agentic/agenturm-decision-plan/ux34/candidate"
)
DEFAULT_FIXTURE_ROOT = Path("/tmp/opencode/ux34-validate-fixtures")
DEFAULT_SIZES = [(160, 45), (120, 36), (80, 24), (60, 18)]
FRAME_TIMEOUT = 12.0
QUIET_SECONDS = 0.30

TASK_KEYS = [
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
    "Left": "\x1b[D",
    "Right": "\x1b[C",
    "Enter": "\r",
    "Esc": "\x1b",
    "Tab": "\t",
    "Space": " ",
    "PgUp": "\x1b[5~",
    "PgDn": "\x1b[6~",
    "End": "\x1b[F",
    "Home": "\x1b[H",
    "/": "/",
    "?": "?",
    "F1": "\x1bOP",
    "F2": "\x1bOQ",
}

LOADING_MARKERS = [
    "Loading decision home",
    "Loading review inbox",
    "Loading session evidence",
    "Loading Overview",
    "Loading…",
    "Loading...",
]

REVIEW_MARKERS = [
    "REQUEST",
    "FOLLOW-UP",
    "FOLLOW UP",
    "AGENT REPORTED",
    "OBSERVED WORK",
    "Follow-up",
    "Observed work",
    "Agent reply hidden",
    "Enable replies",
]

AGENTS_STATUS_MARKERS = [
    "NEEDS ATTENTION",
    "Needs attention",
    "Needs a response",
    "WORKING",
    "Working",
    "COMPLETED",
    "Completed",
    "Ready for review",
    "Recently finished",
    "Suggested next",
]


def flat(text: str) -> str:
    return re.sub(r"\s+", " ", text).strip()


def nonempty_lines(text: str) -> list[str]:
    return [line.rstrip() for line in text.splitlines() if line.strip()]


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def key_bytes(token: str) -> str:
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
        "end",
        "home",
    }:
        names = {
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
            "end": "\x1b[F",
            "home": "\x1b[H",
        }
        return names[low]
    m = re.fullmatch(r"ctrl\+([A-Za-z])", token, re.I)
    if m:
        return chr(ord(m.group(1).upper()) - 64)
    if len(token) == 1:
        return token
    raise ValueError(f"unsupported key {token!r}")


def safe_key(token: str) -> str:
    return (
        token.replace("+", "-")
        .replace("/", "slash")
        .replace("?", "question")
        .replace(" ", "space")
    )


class ValidationSession:
    """VteSession-compatible offscreen terminal with optional extra env."""

    def __init__(
        self,
        binary: Path,
        home: Path,
        db: Path,
        cols: int,
        rows: int,
        extra_env: dict[str, str] | None = None,
    ):
        GLib, Gtk, Pango, Vte = _require_gtk()
        self.GLib, self.Gtk, self.Pango, self.Vte = GLib, Gtk, Pango, Vte
        self.binary = Path(binary)
        self.home = Path(home)
        self.db = Path(db)
        self.cols = cols
        self.rows = rows
        self.pid = None
        self.private_sentinels: list[str] = []

        self.term = self.Vte.Terminal()
        self.term.set_font(self.Pango.FontDescription("DejaVu Sans Mono 11"))
        self.term.set_scrollback_lines(0)
        self.win = self.Gtk.OffscreenWindow()
        self.win.add(self.term)
        self.win.show_all()
        self.pump(0.12)
        pad = self.term.get_style_context().get_padding(self.Gtk.StateFlags.NORMAL)
        size = (
            self.term.get_char_width() * cols + pad.left + pad.right,
            self.term.get_char_height() * rows + pad.top + pad.bottom,
        )
        self.term.set_size_request(*size)
        self.win.resize(*size)
        self.pump(0.12)
        got = (self.term.get_column_count(), self.term.get_row_count())
        if got != (cols, rows):
            raise RuntimeError(f"VTE could not allocate {cols}x{rows}: got {got}")

        env = {
            "PATH": os.defpath,
            "LANG": "C.UTF-8",
            "HOME": str(self.home),
            "TERM": "xterm-256color",
            "COLORTERM": "truecolor",
        }
        for name, rel in [
            ("XDG_CONFIG_HOME", ".config"),
            ("XDG_STATE_HOME", ".local/state"),
            ("XDG_DATA_HOME", ".local/share"),
            ("XDG_CACHE_HOME", ".cache"),
            ("XDG_RUNTIME_DIR", "runtime"),
            ("TMPDIR", "tmp"),
        ]:
            path = self.home / rel
            path.mkdir(mode=0o700, parents=True, exist_ok=True)
            env[name] = str(path)
        if extra_env:
            env.update({str(k): str(v) for k, v in extra_env.items()})
        argv = [
            "/usr/bin/env",
            "-i",
            *(f"{k}={v}" for k, v in env.items()),
            str(self.binary),
            "cockpit",
            "--db",
            str(self.db),
        ]
        self.pid = self.term.spawn_sync(
            self.Vte.PtyFlags.DEFAULT,
            str(self.home),
            argv,
            None,
            self.GLib.SpawnFlags.DEFAULT,
            None,
            None,
            None,
        )[1]
        self._deadline = time.monotonic() + FRAME_TIMEOUT

    def pump(self, duration: float) -> None:
        end = time.monotonic() + duration
        while time.monotonic() < end:
            while self.Gtk.events_pending():
                self.Gtk.main_iteration_do(False)
            time.sleep(0.004)

    def text(self) -> str:
        return self.term.get_text_format(self.Vte.Format.TEXT) or ""

    def visible_lines(self) -> list[str]:
        out = [line.rstrip() for line in self.text().splitlines()]
        while out and not out[-1]:
            out.pop()
        return out

    def wait(self, present=None, absent=None, timeout=FRAME_TIMEOUT, label="screen"):
        present = present or []
        absent = absent or []
        deadline = time.monotonic() + timeout
        last = ""
        while time.monotonic() < deadline:
            self.pump(0.05)
            last = self.text()
            if all(token in last for token in present) and not any(
                token in last for token in absent
            ):
                return last
        raise TimeoutError(
            f"{label}: missing {present!r} / absent {absent!r}\n--- screen ---\n{last}"
        )

    def settle(self, quiet: float = QUIET_SECONDS, timeout: float = 2.5) -> str:
        deadline = time.monotonic() + timeout
        previous = self.text()
        stable_since = time.monotonic()
        while time.monotonic() < deadline:
            self.pump(0.05)
            current = self.text()
            if current != previous:
                previous = current
                stable_since = time.monotonic()
            elif time.monotonic() - stable_since >= quiet:
                break
        return previous

    def key(self, value: str) -> None:
        self.term.feed_child(value.encode("utf-8"))
        self.pump(0.03)

    def resize(self, cols: int, rows: int) -> None:
        self.cols, self.rows = cols, rows
        pad = self.term.get_style_context().get_padding(self.Gtk.StateFlags.NORMAL)
        size = (
            self.term.get_char_width() * cols + pad.left + pad.right,
            self.term.get_char_height() * rows + pad.top + pad.bottom,
        )
        self.term.set_size_request(*size)
        self.win.resize(*size)
        self.pump(0.25)
        got = (self.term.get_column_count(), self.term.get_row_count())
        if got != (cols, rows):
            raise RuntimeError(f"VTE could not resize to {cols}x{rows}: got {got}")

    def save(self, output: Path) -> dict:
        text = self.text()
        for sentinel in self.private_sentinels:
            if sentinel and sentinel in text:
                raise RuntimeError(
                    f"private synthetic sentinel visible; refusing capture: {sentinel!r}"
                )
        output.parent.mkdir(parents=True, exist_ok=True)
        png_path = output.with_suffix(".png")
        txt_path = output.with_suffix(".txt")
        pixbuf = self.win.get_pixbuf()
        if pixbuf is None:
            raise RuntimeError("offscreen window has no pixbuf")
        pixbuf.savev(str(png_path), "png", [], [])
        txt_path.write_text("\n".join(self.visible_lines()) + "\n")
        return {
            "png": str(png_path),
            "text": str(txt_path),
            "png_sha256": sha256_file(png_path),
            "text_sha256": sha256_file(txt_path),
            "visible": "\n".join(self.visible_lines()),
        }

    def close(self) -> None:
        try:
            self.key("q")
            self.pump(0.2)
        except Exception:
            pass
        try:
            if self.pid:
                import signal

                for _ in range(20):
                    try:
                        os.kill(self.pid, 0)
                    except ProcessLookupError:
                        break
                    self.pump(0.02)
                try:
                    os.kill(self.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
        finally:
            self.win.destroy()


def is_classic_overview(text: str) -> bool:
    # Only the previous classic Overview layout; UX34's full-screen Review
    # ("Review Prompts Changes Activity" with REQUEST/FOLLOW-UP/etc.) is a
    # real Review screen and must not be reopened with Ctrl+R as legacy Review.
    return (
        "Overview Prompts Changes Activity Usage" in text
        or ("You asked" in text and "Agent reported" in text and "Overview" in text)
    )


def has_review_markers(text: str) -> bool:
    # NEEDS ATTENTION also appears as an Agents group heading, so Review
    # detection relies on the conversation/detail headings or hidden-reply
    # marker rather than that shared status alone.
    return any(marker in text for marker in REVIEW_MARKERS)


def screen_kind(text: str) -> str:
    raw = text or ""
    low_flat = flat(raw).lower()
    if not low_flat:
        return "blank"
    if "agent reply access" in low_flat or "permits:" in low_flat:
        return "permission_modal"
    if "command palette" in low_flat:
        return "palette"
    if "╭ help" in low_flat or re.match(r"^\s*help\s+·", low_flat):
        return "help"
    if "╭ inspect" in low_flat or "inspect destinations" in low_flat:
        return "inspect"
    if "╭ appearance" in low_flat:
        return "themes"
    if (
        "search sessions" in low_flat
        or "search loaded prompts" in low_flat
        or "no loaded prompt matches" in low_flat
        or "search this view" in low_flat
        or "esc clears search" in low_flat
        or "no sessions match this search" in low_flat
        or re.search(r"(?m)^\s*/\s+.*\b\d+\s+shown\s*$", raw)
    ):
        return "search"
    if "agent reply ·" in low_flat or "agent reply · readable" in low_flat:
        return "reply_reader"
    if "request ·" in low_flat or "prompt ·" in low_flat or "enter to read this prompt" in low_flat:
        return "prompt_reader"
    if (
        "agenturm" in low_flat
        and ("/ search" in low_flat or "| needs attention" in low_flat)
        and ("need attention" in low_flat or "needs attention" in low_flat)
    ):
        return "agents"
    if "review ─" in low_flat or "review controls" in low_flat or "copy selected view" in low_flat:
        return "review"
    if "changes ─" in low_flat:
        return "changes"
    if re.search(
        r"(?m)^\s*(?:work log|activity)\s*(?:─|.*session details)",
        raw,
        re.IGNORECASE,
    ):
        return "activity"
    if re.search(r"(?m)^\s*Traces\s*$", raw):
        return "traces"
    if "usage  ·" in low_flat or "usage ·" in low_flat:
        return "usage"
    if is_classic_overview(raw):
        return "overview"
    # UX34's wide Agents screen embeds a persistent Review inspector, so the
    # Review headings are present beside the filter row. Classify by the
    # Agents shell chrome first; a compact/full-screen Review has no filter
    # row or AGENTURM header with counts.
    if (
        "agenturm" in low_flat
        and ("/ search" in low_flat or "| needs attention" in low_flat)
        and ("need attention" in low_flat or "needs attention" in low_flat)
    ):
        return "agents"
    if "command center" in low_flat:
        return "agents"
    if has_review_markers(raw):
        return "review"
    if "recorded failures" in low_flat and raw.lstrip().lower().startswith("recorded failures"):
        return "recorded_failures"
    if "agenturm" in low_flat and (
        "agents" in low_flat
        or any(marker in raw for marker in AGENTS_STATUS_MARKERS)
        or " / " in low_flat
    ):
        return "agents"
    if any(marker in raw for marker in AGENTS_STATUS_MARKERS):
        return "agents"
    return "other"


def destination_of(text: str, context: str = "") -> str:
    kind = screen_kind(text)
    mapping = {
        "agents": "Agents",
        "review": "Review",
        "overview": "Review",
        "activity": "Activity",
        "changes": "Changes",
        "usage": "Usage",
        "traces": "Traces",
        "reply_reader": "Reply reader",
        "prompt_reader": "Prompts/Prompt reader",
        "permission_modal": "Permission modal",
        "help": "Help",
        "palette": "Command palette",
        "inspect": "Inspect picker",
        "themes": "Themes modal",
        "search": "Search",
        "recorded_failures": "Recorded failures",
        "blank": "blank/quit",
    }
    if kind in mapping:
        return mapping[kind]
    lines = nonempty_lines(text)
    return lines[0][:80] if lines else "unknown"


def wait_for(
    session: ValidationSession,
    predicate,
    timeout: float,
    label: str,
    *,
    record_loading: list | None = None,
) -> str:
    deadline = time.monotonic() + timeout
    last = ""
    while time.monotonic() < deadline:
        session.pump(0.04)
        last = session.text()
        if record_loading is not None and any(m in last for m in LOADING_MARKERS):
            record_loading.append(flat(last)[:160])
        if predicate(last):
            return last
    raise TimeoutError(f"{label}: timed out\n--- screen ---\n{last}")


def wait_agents(
    session: ValidationSession,
    titles: list[str] | None = None,
    *,
    timeout: float = 12.0,
    loading_observed: list | None = None,
    label: str = "Agents",
) -> str:
    def predicate(text: str) -> bool:
        if not text.strip():
            return False
        if any(marker in text for marker in LOADING_MARKERS):
            return False
        if screen_kind(text) not in {"agents"}:
            return False
        if titles and not any(title in text for title in titles):
            return False
        return True

    text = wait_for(session, predicate, timeout, label, record_loading=loading_observed)
    session.settle(quiet=0.20, timeout=1.2)
    return session.text()


def wait_opened(
    session: ValidationSession,
    title: str,
    *,
    timeout: float = 10.0,
    label: str = "Review",
) -> str:
    def predicate(text: str) -> bool:
        if not text.strip() or any(marker in text for marker in LOADING_MARKERS):
            return False
        kind = screen_kind(text)
        if kind in {"overview", "review"}:
            return title in text or has_review_markers(text) or is_classic_overview(text)
        return False

    text = wait_for(session, predicate, timeout, label)
    session.settle(quiet=0.30, timeout=1.8)
    return session.text()


def overlay_present(text: str) -> bool:
    low = flat(text).lower()
    return any(
        marker in low
        for marker in [
            "agent reply access",
            "permits:",
            "command palette",
            "╭ help",
            "╭ inspect",
            "╭ appearance",
            "search sessions",
            "search loaded prompts",
            "esc clears search",
            "no sessions match this search",
            "request ·",
            "agent reply ·",
        ]
    )


def ensure_agents(session: ValidationSession, titles: list[str]) -> str:
    for attempt in range(12):
        text = session.text()
        kind = screen_kind(text)
        if kind == "agents" and not overlay_present(text) and not any(
            marker in text for marker in LOADING_MARKERS
        ):
            if any(title in text for title in titles):
                session.settle(quiet=0.16, timeout=0.8)
                return session.text()
            # A prior Tab/filter action can hide every row. Reset roster filters
            # with the registered Shift+A reset key; lowercase `a` now means
            # reply access in the CommandCenter context.
            session.key("A")
            session.pump(0.12)
            session.settle(quiet=0.15, timeout=0.9)
            if any(title in session.text() for title in titles):
                return session.text()
        if attempt >= 4 and kind != "agents":
            session.key("1")
            session.pump(0.12)
            session.settle(quiet=0.16, timeout=0.8)
            continue
        session.key("\x1b")
        session.pump(0.10)
        session.settle(quiet=0.12, timeout=0.7)
    text = session.text()
    if not any(title in text for title in titles) and screen_kind(text) == "agents":
        session.key("A")
        session.pump(0.12)
        session.settle(quiet=0.15, timeout=0.9)
        if any(title in session.text() for title in titles):
            return session.text()
    raise RuntimeError(f"could not restore Agents for {titles!r}:\n{session.text()[:1000]}")


def selected_block(session: ValidationSession) -> str:
    lines = session.text().splitlines()
    out = []
    for index, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith("›"):
            out.append(stripped)
            if index + 1 < len(lines):
                out.append(lines[index + 1].strip())
            break
    return " ".join(out)


def selected_title(session: ValidationSession, titles: list[str]) -> str | None:
    block = selected_block(session)
    for title in titles:
        if title and title in block:
            return title
    return None


def select_record(
    session: ValidationSession,
    title: str,
    *,
    max_steps: int = 36,
) -> bool:
    block = selected_block(session)
    if title in block:
        return True
    for direction in ("Down", "Up"):
        seq = key_bytes(direction)
        for _ in range(max_steps):
            if title in selected_block(session):
                return True
            session.key(seq)
            session.pump(0.04)
            session.settle(quiet=0.06, timeout=0.35)
        if title in selected_block(session):
            return True
    # Optional search fallback for candidates that filter the list, unless a
    # search/overlay is already active (do not type over existing input).
    if overlay_present(session.text()) or screen_kind(session.text()) != "agents":
        return False
    try:
        session.key("/")
        session.pump(0.12)
        session.settle(quiet=0.12, timeout=0.6)
        session.key(re.sub(r"[^A-Za-z0-9 ]", "", title)[:24])
        session.pump(0.12)
        session.settle(quiet=0.15, timeout=0.8)
        for _ in range(12):
            if title in selected_block(session):
                return True
            session.key("\x1b[B")
            session.pump(0.04)
            session.settle(quiet=0.06, timeout=0.35)
        session.key("\x1b")
        session.pump(0.12)
        session.settle(quiet=0.12, timeout=0.6)
    except Exception:
        pass
    return title in selected_block(session)


def ensure_review(
    session: ValidationSession,
    title: str,
    titles: list[str],
) -> str:
    text = session.text()
    kind = screen_kind(text)
    if kind == "review":
        return text
    if kind == "overview":
        return open_review_from_overview(session)
    ensure_agents(session, titles)
    if not select_record(session, title):
        raise RuntimeError(f"could not select {title!r}:\n{session.text()[:1000]}")
    session.key("\r")
    opened = wait_opened(session, title)
    kind = screen_kind(opened)
    if kind == "overview":
        return open_review_from_overview(session)
    if kind == "review":
        return opened
    raise RuntimeError(f"unexpected opened screen for {title!r}:\n{opened[:1000]}")


def open_review_from_overview(session: ValidationSession) -> str:
    session.key("\x12")  # Ctrl+R
    try:
        text = wait_for(
            session,
            lambda text: screen_kind(text) == "review"
            and not any(marker in text for marker in LOADING_MARKERS),
            6.0,
            "Review from Overview",
        )
    except Exception:
        text = session.text()
    session.settle(quiet=0.25, timeout=1.5)
    return session.text()


def ensure_activity_return(
    session: ValidationSession, title: str, titles: list[str]
) -> str:
    return ensure_review(session, title, titles)


def capture_frame(
    session: ValidationSession,
    out_root: Path,
    *,
    directory: str,
    label: str,
    size: str,
    cols: int,
    rows: int,
    kind: str,
    extra: dict | None = None,
) -> dict:
    stem = out_root / directory / size / label
    saved = session.save(stem)
    frame = {
        "label": label,
        "kind": kind,
        "size": size,
        "cols": cols,
        "rows": rows,
        "png": str(Path(saved["png"]).relative_to(out_root)),
        "text": str(Path(saved["text"]).relative_to(out_root)),
        "png_sha256": saved["png_sha256"],
        "text_sha256": saved["text_sha256"],
        "first_line": (nonempty_lines(saved["visible"])[0][:140] if nonempty_lines(saved["visible"]) else ""),
    }
    if extra:
        frame.update(extra)
    return {**frame, "visible": saved["visible"]}


def review_layout(text: str, cols: int, fixture_titles: list[str]) -> str:
    if cols < 110:
        return "compact-full-screen"
    visible_titles = sum(1 for title in fixture_titles if title in text)
    if visible_titles >= 2 or ("Agents" in text and "Review" in text and cols >= 110):
        return "wide-split"
    return "wide-full-screen"


def wait_change(
    session: ValidationSession, before: str, timeout: float = 0.75
) -> tuple[str, bool]:
    deadline = time.monotonic() + timeout
    last = before
    while time.monotonic() < deadline:
        session.pump(0.04)
        last = session.text()
        if last != before:
            session.settle(quiet=0.12, timeout=0.8)
            return session.text(), True
    return last, False


def test_key(
    session: ValidationSession,
    *,
    context: str,
    token: str,
    before: str,
    out_root: Path,
    scenario: str,
    size: str,
    key_tests: list[dict],
    save_changed: bool = True,
) -> None:
    session.key(key_bytes(token))
    after, changed = wait_change(session, before)
    frame = None
    if changed and save_changed:
        try:
            saved = capture_frame(
                session,
                out_root,
                directory=f"keys/{scenario}",
                label=f"{context}-{safe_key(token)}",
                size=size,
                cols=session.cols,
                rows=session.rows,
                kind="key",
            )
            saved.pop("visible", None)
            frame = saved
        except Exception as exc:  # noqa: BLE001
            frame = {"error": str(exc)}
    entry = {
        "scenario": scenario,
        "size": size,
        "context": context,
        "key": token,
        "changed": changed,
        "no_op": not changed,
        "destination": destination_of(after, context) if changed else destination_of(after, context),
        "before_sha256": sha256_text(before),
        "after_sha256": sha256_text(after),
        "after_frame": frame,
        "first_line_after": (nonempty_lines(after)[0][:140] if nonempty_lines(after) else ""),
    }
    key_tests.append(entry)


def test_failed_evidence(
    session: ValidationSession,
    title: str,
    titles: list[str],
    out_root: Path,
    scenario: str,
    size: str,
    frames: list[dict],
) -> dict:
    ensure_agents(session, titles)
    select_record(session, title)
    session.key("\r")
    first = wait_opened(session, title)
    markers = [
        "failed",
        "failure",
        "cargo test",
        "pytest",
        "failed operation",
        "exact retained failure",
        "inspect retained failure",
        "needs attention",
        "not complete",
    ]
    visible = [m for m in markers if m in first.lower()]
    actions = 1
    after = first
    if not visible:
        # Find an advertised failure/evidence/work-log action in hints.
        hint = None
        for line in nonempty_lines(first):
            low = line.lower()
            if any(k in low for k in ["failed", "failure", "evidence", "retained failure", "work log", "inspect"]):
                for token in ["Enter", "n", "N", "s", "2", "v", "V"]:
                    if re.search(rf"(^|\s){re.escape(token)}(\s|$|·)", line):
                        hint = token
                        break
            if hint:
                break
        if hint:
            session.key(key_bytes(hint))
            after, changed = wait_change(session, first, timeout=1.0)
            actions = 2
            visible = [m for m in markers if m in after.lower()]
    frame = None
    try:
        saved = capture_frame(
            session,
            out_root,
            directory=f"checks/{scenario}",
            label="failed-evidence",
            size=size,
            cols=session.cols,
            rows=session.rows,
            kind="check",
        )
        saved.pop("visible", None)
        frame = saved
    except Exception as exc:  # noqa: BLE001
        frame = {"error": str(exc)}
    return {
        "scenario": scenario,
        "size": size,
        "actions": actions,
        "within_two_actions": actions <= 2 and bool(visible),
        "visible_markers": sorted(set(visible))[:8],
        "frame": frame,
    }


def scroll_reply_to_end(
    session: ValidationSession,
    expect_text: str | None = None,
    *,
    max_pages: int = 18,
) -> dict:
    """Scroll a reader screen to its end with real PageDown/Down/End keys."""
    start_text = session.text()
    changed_count = 0
    found = bool(expect_text and expect_text in start_text)
    previous = start_text
    for _ in range(max_pages):
        if found:
            break
        session.key(key_bytes("PgDn"))
        session.pump(0.05)
        session.settle(quiet=0.12, timeout=0.7)
        current = session.text()
        if current != previous:
            changed_count += 1
            previous = current
        if expect_text and expect_text in current:
            found = True
            break
    if expect_text and not found:
        # Some compact readers only bind line scroll/End; try real keys.
        session.key(key_bytes("End"))
        session.pump(0.05)
        session.settle(quiet=0.12, timeout=0.7)
        current = session.text()
        if current != previous:
            changed_count += 1
            previous = current
        if expect_text in current:
            found = True
    if expect_text and not found:
        for _ in range(6):
            session.term.feed_child(("\x1b[B" * 25).encode())
            session.pump(0.04)
            session.settle(quiet=0.10, timeout=0.6)
            current = session.text()
            if current != previous:
                changed_count += 1
                previous = current
            if expect_text in current:
                found = True
                break
    end_text = session.text()
    return {
        "scroll_changes": changed_count,
        "conclusion_visible": found,
        "end_text": end_text,
        "text_changed": end_text != start_text,
        "method": "real PgDn loop, then End, then Down batches if needed",
    }


def test_reply_reader(
    session: ValidationSession,
    out_root: Path,
    scenario: str,
    size: str,
    *,
    expect_conclusion: bool = False,
) -> dict:
    before = session.text()
    session.key("r")
    after, changed = wait_change(session, before, timeout=1.2)
    if not changed:
        return {
            "scenario": scenario,
            "size": size,
            "opened": False,
            "no_op": True,
            "destination": destination_of(after),
        }
    top = capture_frame(
        session,
        out_root,
        directory=f"checks/{scenario}",
        label="reply-reader-top",
        size=size,
        cols=session.cols,
        rows=session.rows,
        kind="check",
    )
    top.pop("visible", None)
    scroll = scroll_reply_to_end(
        session, "Do not deploy" if expect_conclusion else None
    )
    bottom_text = scroll["end_text"]
    bottom = capture_frame(
        session,
        out_root,
        directory=f"checks/{scenario}",
        label="reply-reader-bottom",
        size=size,
        cols=session.cols,
        rows=session.rows,
        kind="check",
    )
    bottom.pop("visible", None)
    return {
        "scenario": scenario,
        "size": size,
        "opened": True,
        "destination": destination_of(after),
        "scroll_changes": scroll["scroll_changes"],
        "conclusion_visible": scroll["conclusion_visible"],
        "scroll_method": scroll["method"],
        "top_frame": top,
        "bottom_frame": bottom,
        "bottom_text_sha256": sha256_text(bottom_text),
    }


def capture_scenario_size(
    *,
    scenario: str,
    fixture,
    meta_summary: dict,
    binary: Path,
    cols: int,
    rows: int,
    out_root: Path,
    extra_env: dict[str, str],
    run_keys: bool,
    run_checks: bool,
) -> dict:
    f, meta = fixture
    size = f"{cols}x{rows}"
    titles = meta.get("expected", {}).get("titles") if isinstance(meta.get("expected"), dict) else None
    if not titles:
        titles = [meta["title"]]
    primary_title = titles[0]
    if scenario == "ten-agent-review":
        primary_title = "Checkout verification failure"
    if scenario == "delegated-worker-failure":
        primary_title = meta["title"]
    secondary_titles = []
    if scenario == "delegated-worker-failure":
        secondary_titles = ["Worker retry failure"]

    session = ValidationSession(
        binary, f.home, f.db, cols, rows, extra_env=extra_env
    )
    session.private_sentinels = [CANARY]
    result = {
        "scenario": scenario,
        "size": size,
        "cols": cols,
        "rows": rows,
        "frames": [],
        "key_tests": [],
        "checks": {},
        "errors": [],
    }
    frames = result["frames"]
    try:
        loading_seen: list[str] = []
        wait_agents(
            session,
            titles,
            loading_observed=loading_seen,
            label=f"{scenario} {size} Agents",
        )
        result["loading_markers_during_start"] = loading_seen[:3]
        raw_agents_state = session.text()
        agents_layout = (
            "wide-split-with-review"
            if cols >= 110
            and has_review_markers(raw_agents_state)
            and "AGENTURM" in flat(raw_agents_state)
            else ("compact" if cols < 110 else "wide-list-only")
        )
        agents_frame = capture_frame(
            session,
            out_root,
            directory=f"frames/{scenario}",
            label="agents",
            size=size,
            cols=cols,
            rows=rows,
            kind="agents",
            extra={"layout": agents_layout},
        )
        frames.append({k: v for k, v in agents_frame.items() if k != "visible"})

        if scenario == "ten-agent-review":
            visible_titles = [t for t in titles if t in agents_frame["visible"]]
            result["agents_visible_titles"] = visible_titles
            result["agents_visible_title_count"] = len(visible_titles)

        if not select_record(session, primary_title):
            result["errors"].append(f"could not select primary {primary_title!r}")
        else:
            selected = capture_frame(
                session,
                out_root,
                directory=f"frames/{scenario}",
                label="agents-selected",
                size=size,
                cols=cols,
                rows=rows,
                kind="agents",
            )
            frames.append({k: v for k, v in selected.items() if k != "visible"})
            result["selected_after_navigation"] = selected_title(session, titles)

        session.key("\r")
        opened = wait_opened(session, primary_title, label=f"{scenario} {size} open record")
        opened_kind = screen_kind(opened)
        opened_frame = capture_frame(
            session,
            out_root,
            directory=f"frames/{scenario}",
            label="overview" if opened_kind == "overview" else "review",
            size=size,
            cols=cols,
            rows=rows,
            kind=opened_kind,
            extra={"layout": review_layout(opened, cols, titles)},
        )
        frames.append({k: v for k, v in opened_frame.items() if k != "visible"})
        result["opened_kind"] = opened_kind

        def reopen_primary() -> str:
            ensure_agents(session, titles)
            if not select_record(session, primary_title):
                raise RuntimeError(f"could not select primary {primary_title!r}")
            session.key("\r")
            return wait_opened(session, primary_title)

        # One-action return test from the opened primary Review/Overview.
        session.key("\x1b")
        try:
            back = wait_agents(session, titles, timeout=4.0, label=f"return from {opened_kind}")
            selected_back = selected_title(session, titles)
            result["return_one_action"] = {
                "returned": screen_kind(back) == "agents",
                "selected_preserved": selected_back == primary_title,
                "selected_title": selected_back,
            }
        except Exception as exc:  # noqa: BLE001
            result["return_one_action"] = {"returned": False, "error": str(exc)}

        # Activity capture via `s` from the primary Review/Overview.
        try:
            primary_opened = reopen_primary()
            before_activity = session.text()
            session.key("s")
            activity_text, activity_changed = wait_change(session, before_activity, timeout=0.9)
            if activity_changed:
                activity_frame = capture_frame(
                    session,
                    out_root,
                    directory=f"frames/{scenario}",
                    label="activity",
                    size=size,
                    cols=cols,
                    rows=rows,
                    kind="activity",
                )
                frames.append({k: v for k, v in activity_frame.items() if k != "visible"})
                result["activity_destination"] = destination_of(activity_text)
                session.key("\x1b")
                session.pump(0.10)
                session.settle(quiet=0.12, timeout=0.7)
            else:
                result["activity_destination"] = "no-op"
        except Exception as exc:  # noqa: BLE001
            result["activity_destination"] = f"error: {exc}"

        # Capture classic Review via Ctrl+R when Enter opened classic Overview.
        if opened_kind == "overview":
            try:
                ensure_agents(session, titles)
                select_record(session, primary_title)
                session.key("\r")
                wait_opened(session, primary_title)
                review_opened = open_review_from_overview(session)
                review_frame = capture_frame(
                    session,
                    out_root,
                    directory=f"frames/{scenario}",
                    label="review",
                    size=size,
                    cols=cols,
                    rows=rows,
                    kind="review",
                    extra={"layout": review_layout(review_opened, cols, titles)},
                )
                frames.append({k: v for k, v in review_frame.items() if k != "visible"})
                result["review_layout"] = review_layout(review_opened, cols, titles)
            except Exception as exc:  # noqa: BLE001
                result["errors"].append(f"classic review capture: {exc}")
        else:
            result["review_layout"] = review_layout(opened, cols, titles)

        # Reopen primary/review for workflow-specific checks.
        try:
            if scenario in {"permission-denied", "revoked"}:
                reopen_primary()
                primary_text = session.text()
                hidden_markers = [
                    marker
                    for marker in [
                        "Agent reply hidden",
                        "a Enable replies",
                        "Permission required",
                        "Reply access",
                        "Not shared",
                        "Unavailable",
                    ]
                    if marker in primary_text
                ]
                before_a = session.text()
                session.key("a")
                modal_text, modal_changed = wait_change(session, before_a, timeout=1.0)
                modal_frame = None
                modal_open = (
                    "Agent reply access" in modal_text
                    or "Permits:" in modal_text
                    or screen_kind(modal_text) == "permission_modal"
                )
                if modal_changed or modal_open:
                    try:
                        saved = capture_frame(
                            session,
                            out_root,
                            directory=f"frames/{scenario}",
                            label="permission-modal",
                            size=size,
                            cols=cols,
                            rows=rows,
                            kind="permission_modal",
                        )
                        saved.pop("visible", None)
                        modal_frame = saved
                        frames.append(dict(saved))
                    except Exception as exc:  # noqa: BLE001
                        modal_frame = {"error": str(exc)}
                session.key("\x1b")
                session.pump(0.10)
                session.settle(quiet=0.12, timeout=0.8)
                result["permission"] = {
                    "hidden_markers": hidden_markers,
                    "modal_opened": modal_open,
                    "modal_changed": modal_changed,
                    "modal_frame": modal_frame,
                    "reply_canary_visible": CANARY in session.text(),
                }
            elif scenario == "long-reply-conclusion":
                reopen_primary()
                result["reply_reader"] = test_reply_reader(
                    session, out_root, scenario, size, expect_conclusion=True
                )
                session.key("\x1b")
                session.pump(0.10)
                session.settle(quiet=0.12, timeout=0.8)
        except Exception as exc:  # noqa: BLE001
            result["errors"].append(f"workflow check: {exc}")

        # Failed evidence <=2 actions for failed verification scenario and
        # delegated worker failure (parent record).
        if run_checks and scenario in {"failed-verification", "delegated-worker-failure"}:
            try:
                result["failed_evidence"] = test_failed_evidence(
                    session, primary_title, titles, out_root, scenario, size, frames
                )
            except Exception as exc:  # noqa: BLE001
                result["errors"].append(f"failed evidence: {exc}")
            ensure_agents(session, titles)

        # Secondary delegated worker record frames.
        if secondary_titles:
            for extra in secondary_titles:
                ensure_agents(session, titles)
                if not select_record(session, extra):
                    result["errors"].append(f"could not select secondary {extra!r}")
                    continue
                session.key("\r")
                extra_opened = wait_opened(session, extra)
                suffix = "worker"
                extra_kind = screen_kind(extra_opened)
                extra_label = f"{suffix}-overview" if extra_kind == "overview" else f"{suffix}-review"
                extra_frame = capture_frame(
                    session,
                    out_root,
                    directory=f"frames/{scenario}",
                    label=extra_label,
                    size=size,
                    cols=cols,
                    rows=rows,
                    kind=extra_kind,
                )
                frames.append({k: v for k, v in extra_frame.items() if k != "visible"})
                if extra_kind == "overview":
                    extra_review = open_review_from_overview(session)
                    review_frame = capture_frame(
                        session,
                        out_root,
                        directory=f"frames/{scenario}",
                        label=f"{suffix}-review",
                        size=size,
                        cols=cols,
                        rows=rows,
                        kind="review",
                    )
                    frames.append({k: v for k, v in review_frame.items() if k != "visible"})
                    result["secondary_opened_kind"] = screen_kind(extra_review)
                else:
                    result["secondary_opened_kind"] = extra_kind
                ensure_agents(session, titles)

        # Key suite on Agents and primary Review at 80x24 (caller controls).
        if run_keys:
            ensure_agents(session, titles)
            for token in TASK_KEYS:
                try:
                    reset_text = ensure_agents(session, titles)
                    test_key(
                        session,
                        context="agents",
                        token=token,
                        before=reset_text,
                        out_root=out_root,
                        scenario=scenario,
                        size=size,
                        key_tests=result["key_tests"],
                    )
                except Exception as exc:  # noqa: BLE001
                    result["errors"].append(f"agents key {token}: {exc}")
                    try:
                        ensure_agents(session, titles)
                    except Exception:
                        pass
            for token in TASK_KEYS:
                try:
                    reset_text = ensure_review(session, primary_title, titles)
                    test_key(
                        session,
                        context="review",
                        token=token,
                        before=reset_text,
                        out_root=out_root,
                        scenario=scenario,
                        size=size,
                        key_tests=result["key_tests"],
                    )
                except Exception as exc:  # noqa: BLE001
                    result["errors"].append(f"review key {token}: {exc}")
                    try:
                        ensure_agents(session, titles)
                    except Exception:
                        pass
            # q last.
            try:
                ensure_agents(session, titles)
                before_q = session.text()
                session.key("q")
                session.pump(0.35)
                after_q = session.text()
                exited = not after_q.strip() or (
                    screen_kind(after_q) not in {"agents", "review", "overview"}
                )
                result["key_tests"].append(
                    {
                        "scenario": scenario,
                        "size": size,
                        "context": "agents",
                        "key": "q",
                        "changed": after_q != before_q,
                        "no_op": False,
                        "destination": "quit" if exited else destination_of(after_q),
                        "exited": exited,
                        "after_frame": None,
                    }
                )
            except Exception as exc:  # noqa: BLE001
                result["errors"].append(f"quit: {exc}")
    except Exception as exc:  # noqa: BLE001
        result["errors"].append(f"{type(exc).__name__}: {exc}")
        try:
            error_frame = capture_frame(
                session,
                out_root,
                directory=f"frames/{scenario}",
                label="error-state",
                size=size,
                cols=cols,
                rows=rows,
                kind="error",
            )
            frames.append({k: v for k, v in error_frame.items() if k != "visible"})
        except Exception:
            pass
    finally:
        try:
            session.close()
        except Exception:
            pass
    return result


def run_special_checks(
    *,
    fixtures: dict,
    binary: Path,
    out_root: Path,
    extra_env: dict[str, str],
    loading_check: dict | None = None,
) -> dict:
    checks: dict = {}

    def fresh_session(fixture, cols, rows):
        f, meta = fixture
        titles = meta.get("expected", {}).get("titles") or [meta["title"]]
        session = ValidationSession(binary, f.home, f.db, cols, rows, extra_env=extra_env)
        session.private_sentinels = [CANARY]
        return session, titles

    # 1. Rapid navigation on the 10-agent fixture.
    if "ten-agent-review" in fixtures:
        fixture = fixtures["ten-agent-review"]
        session, titles = fresh_session(fixture, 80, 24)
        try:
            wait_agents(session, titles)
            select_record(session, titles[0])
            before = session.text()
            before_selected = selected_title(session, titles)
            session.term.feed_child(("\x1b[B" * 5).encode())
            session.pump(0.05)
            session.term.feed_child(("\x1b[A" * 2).encode())
            session.pump(0.05)
            session.settle(quiet=0.2, timeout=1.5)
            after = session.text()
            selected_after = selected_title(session, titles)
            frame = capture_frame(
                session,
                out_root,
                directory="checks/rapid-navigation",
                label="after-rapid-down-up",
                size="80x24",
                cols=80,
                rows=24,
                kind="check",
            )
            frame.pop("visible", None)
            checks["rapid_navigation"] = {
                "executed": True,
                "before_selected": before_selected,
                "after_selected": selected_after,
                "changed": before != after,
                "selection_changed": before_selected != selected_after,
                "frame": frame,
                "method": "5 Down + 2 Up sent via PTY without waiting for each frame",
            }
        except Exception as exc:  # noqa: BLE001
            checks["rapid_navigation"] = {"executed": False, "error": str(exc)}
        finally:
            session.close()
    else:
        checks["rapid_navigation"] = {"executed": False, "reason": "ten-agent-review fixture omitted"}

    # 2. Search typing isolation on 10-agent fixture.
    if "ten-agent-review" in fixtures:
        fixture = fixtures["ten-agent-review"]
        session, titles = fresh_session(fixture, 80, 24)
        try:
            wait_agents(session, titles)
            ensure_agents(session, titles)
            before = session.text()
            session.key("/")
            opened_text, opened = wait_change(session, before, timeout=0.9)
            query = "r s a q c ?"
            session.key(query)
            session.pump(0.08)
            session.settle(quiet=0.18, timeout=1.0)
            typed_text = session.text()
            visible_query = query in typed_text or query.replace(" ", "") in typed_text.replace(" ", "")
            frame = capture_frame(
                session,
                out_root,
                directory="checks/search-isolation",
                label="typed-query",
                size="80x24",
                cols=80,
                rows=24,
                kind="check",
            )
            frame.pop("visible", None)
            kind_after = screen_kind(typed_text)
            isolation_ok = (
                bool(typed_text.strip())
                and kind_after in {"agents", "search"}
                and "Help ·" not in typed_text
                and "KEY ACTIONS" not in typed_text
                and "Command palette" not in typed_text
                and "Agent reply ·" not in typed_text
                and "Agent reply access" not in typed_text
                and "Request ·" not in typed_text
                and screen_kind(typed_text) not in
                {"help", "palette", "reply_reader", "permission_modal", "prompt_reader", "blank"}
            )
            # First Esc closes the text draft/filter layer; a second Esc clears
            # the committed search filter on the candidate Search screen.
            session.key("\x1b")
            session.pump(0.12)
            session.settle(quiet=0.15, timeout=0.8)
            first_escape = session.text()
            first_frame = capture_frame(
                session,
                out_root,
                directory="checks/search-isolation",
                label="after-esc-first",
                size="80x24",
                cols=80,
                rows=24,
                kind="check",
            )
            first_frame.pop("visible", None)
            if screen_kind(first_escape) == "search" or overlay_present(first_escape):
                session.key("\x1b")
                session.pump(0.12)
                session.settle(quiet=0.15, timeout=0.8)
            restored = session.text()
            restore_frame = capture_frame(
                session,
                out_root,
                directory="checks/search-isolation",
                label="after-esc",
                size="80x24",
                cols=80,
                rows=24,
                kind="check",
            )
            restore_frame.pop("visible", None)
            checks["search_typing_isolation"] = {
                "executed": True,
                "search_opened": opened,
                "query": query,
                "query_visible": visible_query,
                "screen_kind_after_typing": kind_after,
                "no_shortcut_side_effects": isolation_ok,
                "typed_frame": frame,
                "first_escape_frame": first_frame,
                "escaped_frame": restore_frame,
                "first_escape_screen_kind": screen_kind(first_escape),
                "restored_agents": screen_kind(restored) == "agents",
            }
        except Exception as exc:  # noqa: BLE001
            checks["search_typing_isolation"] = {"executed": False, "error": str(exc)}
        finally:
            session.close()
    else:
        checks["search_typing_isolation"] = {"executed": False, "reason": "ten-agent-review fixture omitted"}

    # 3. Navigation while loading / immediate startup key.
    if "ten-agent-review" in fixtures and loading_check is None:
        fixture = fixtures["ten-agent-review"]
        f, meta = fixture
        titles = meta.get("expected", {}).get("titles") or [meta["title"]]
        session = ValidationSession(binary, f.home, f.db, 80, 24, extra_env=extra_env)
        session.private_sentinels = [CANARY]
        try:
            session.key("\x1b[B")
            loading_seen: list[str] = []
            wait_agents(session, titles, loading_observed=loading_seen)
            selected_after = selected_title(session, titles)
            frame = capture_frame(
                session,
                out_root,
                directory="checks/loading-navigation",
                label="after-immediate-down",
                size="80x24",
                cols=80,
                rows=24,
                kind="check",
            )
            frame.pop("visible", None)
            checks["navigation_while_loading"] = {
                "executed": True,
                "loading_marker_observed": bool(loading_seen),
                "loading_observations": loading_seen[:3],
                "selected_after_load": selected_after,
                "alive_and_usable": screen_kind(session.text()) == "agents",
                "frame": frame,
                "method": "Down sent immediately after PTY spawn before waiting for Agents",
            }
        except Exception as exc:  # noqa: BLE001
            checks["navigation_while_loading"] = {"executed": False, "error": str(exc)}
        finally:
            session.close()

    # 4. Resize preserving selection and search/filter on 10-agent fixture.
    if "ten-agent-review" in fixtures:
        fixture = fixtures["ten-agent-review"]
        f, meta = fixture
        titles = meta.get("expected", {}).get("titles") or [meta["title"]]
        session = ValidationSession(binary, f.home, f.db, 120, 36, extra_env=extra_env)
        session.private_sentinels = [CANARY]
        try:
            wait_agents(session, titles)
            target = "Retry configuration research"
            select_record(session, target)
            # Apply a page search/filter; type "Retry".
            session.key("/")
            session.pump(0.12)
            session.key("Retry")
            session.pump(0.12)
            session.settle(quiet=0.2, timeout=1.0)
            # Commit/keep the search filter if the view requires Enter, then
            # select the exact target within the filtered list.
            session.key("\r")
            session.pump(0.10)
            session.settle(quiet=0.16, timeout=0.8)
            select_record(session, target)
            before_text = session.text()
            before_selected = selected_title(session, titles)
            before_frame = capture_frame(
                session,
                out_root,
                directory="checks/resize-preservation",
                label="before-120x36",
                size="120x36",
                cols=120,
                rows=36,
                kind="check",
            )
            before_frame.pop("visible", None)
            outcomes = {}
            for cols, rows in [(80, 24), (60, 18), (120, 36)]:
                session.resize(cols, rows)
                session.settle(quiet=0.25, timeout=1.2)
                text = session.text()
                selected = selected_title(session, titles)
                frame = capture_frame(
                    session,
                    out_root,
                    directory="checks/resize-preservation",
                    label=f"resized-{cols}x{rows}",
                    size=f"{cols}x{rows}",
                    cols=cols,
                    rows=rows,
                    kind="check",
                )
                frame.pop("visible", None)
                outcomes[f"{cols}x{rows}"] = {
                    "selected_title": selected,
                    "selection_preserved": selected == target,
                    "filter_text_visible": "Retry" in text or "retry" in text.lower(),
                    "frame": frame,
                }
            checks["resize_selection_filter_preservation"] = {
                "executed": True,
                "target": target,
                "before_selected": before_selected,
                "before_frame": before_frame,
                "outcomes": outcomes,
            }
        except Exception as exc:  # noqa: BLE001
            checks["resize_selection_filter_preservation"] = {"executed": False, "error": str(exc)}
        finally:
            session.close()
    else:
        checks["resize_selection_filter_preservation"] = {"executed": False, "reason": "ten-agent-review fixture omitted"}

    # 5. Resize preserving scroll in long reply reader.
    long_fixture = fixtures.get("long-reply-conclusion")
    if long_fixture:
        f, meta = long_fixture
        title = meta["title"]
        session = ValidationSession(binary, f.home, f.db, 120, 36, extra_env=extra_env)
        session.private_sentinels = [CANARY]
        try:
            wait_agents(session, [title])
            select_record(session, title)
            session.key("\r")
            wait_opened(session, title)
            if screen_kind(session.text()) == "overview":
                open_review_from_overview(session)
            before = session.text()
            session.key("r")
            reader_text, opened = wait_change(session, before, timeout=1.2)
            if opened:
                scroll = scroll_reply_to_end(session, "Do not deploy")
                before_resize = scroll["end_text"]
                conclusion_before = scroll["conclusion_visible"]
                before_frame = capture_frame(
                    session,
                    out_root,
                    directory="checks/reply-scroll-resize",
                    label="before-120x36",
                    size="120x36",
                    cols=120,
                    rows=36,
                    kind="check",
                )
                before_frame.pop("visible", None)
                session.resize(80, 24)
                session.settle(quiet=0.22, timeout=1.0)
                after_resize = session.text()
                after_frame = capture_frame(
                    session,
                    out_root,
                    directory="checks/reply-scroll-resize",
                    label="after-80x24",
                    size="80x24",
                    cols=80,
                    rows=24,
                    kind="check",
                )
                after_frame.pop("visible", None)

                def scroll_anchor(text: str) -> str:
                    for line in text.splitlines():
                        stripped = line.strip()
                        if stripped.startswith("Section "):
                            return stripped.split(":", 1)[0]
                    if "Do not deploy" in text:
                        return "conclusion"
                    return "top"

                anchor_before = scroll_anchor(before_resize)
                anchor_after = scroll_anchor(after_resize)
                # Shrinking the viewport shows fewer wrapped lines from the same
                # scroll anchor; confirm the conclusion is still reachable with
                # further real scrolling keys after resize.
                if "Do not deploy" not in after_resize:
                    scroll_after = scroll_reply_to_end(session, "Do not deploy")
                    conclusion_after_reachable = scroll_after["conclusion_visible"]
                    after_scroll_text = scroll_after["end_text"]
                else:
                    conclusion_after_reachable = True
                    after_scroll_text = after_resize
                checks["reply_scroll_resize_preservation"] = {
                    "executed": True,
                    "opened": True,
                    "conclusion_before_resize": conclusion_before,
                    "conclusion_after_resize": "Do not deploy" in after_resize,
                    "conclusion_reachable_after_resize": conclusion_after_reachable,
                    "scroll_anchor_before": anchor_before,
                    "scroll_anchor_after": anchor_after,
                    "scroll_preserved": anchor_before == anchor_after,
                    "conclusion_after_resize_text": "Do not deploy" in after_scroll_text,
                    "before_frame": before_frame,
                    "after_frame": after_frame,
                }
            else:
                checks["reply_scroll_resize_preservation"] = {
                    "executed": True,
                    "opened": False,
                    "no_op": True,
                }
        except Exception as exc:  # noqa: BLE001
            checks["reply_scroll_resize_preservation"] = {"executed": False, "error": str(exc)}
        finally:
            session.close()
    else:
        checks["reply_scroll_resize_preservation"] = {"executed": False, "reason": "fixture omitted"}

    return checks


def read_text_frames(out_root: Path, manifest: dict) -> None:
    for entry in manifest["scenarios"].values():
        for frame in entry.get("frames", []):
            p = out_root / frame["text"]
            frame["_text"] = p.read_text(errors="replace") if p.is_file() else ""


def recompute_verification(manifest: dict, out_root: Path, sizes: list[str]) -> dict:
    read_text_frames(out_root, manifest)
    missing = []
    agents_all = review_all = True
    by_scenario = {}
    for scenario, entry in manifest["scenarios"].items():
        by_label = {(fr["size"], fr["label"]): fr for fr in entry["frames"]}
        sv = {}
        for size in sizes:
            agents = by_label.get((size, "agents"))
            review = by_label.get((size, "review"))
            overview = by_label.get((size, "overview"))
            activity = by_label.get((size, "activity"))
            agents_ok = bool(agents and agents.get("_text", "").strip())
            review_ok = bool(review and review.get("_text", "").strip())
            if not agents_ok:
                missing.append(f"{scenario} {size} Agents")
                agents_all = False
            if not review_ok:
                missing.append(f"{scenario} {size} Review")
                review_all = False
            sv[size] = {
                "agents": agents_ok,
                "review": review_ok,
                "overview": bool(overview),
                "activity": bool(activity),
                "agents_frame": agents["png"] if agents else None,
                "review_frame": review["png"] if review else None,
                "overview_frame": overview["png"] if overview else None,
                "activity_frame": activity["png"] if activity else None,
            }
        by_scenario[scenario] = sv
    return {
        "sizes": sizes,
        "agents_all_present": agents_all,
        "review_all_present": review_all,
        "missing": missing,
        "by_scenario": by_scenario,
    }


def analyze_summary(manifest: dict, out_root: Path) -> dict:
    observations = {}
    target_labels = [
        "NEEDS ATTENTION",
        "Needs attention",
        "WORKING",
        "Working",
        "COMPLETED",
        "Completed",
        "REQUEST",
        "Request",
        "FOLLOW-UP",
        "Follow-up",
        "AGENT REPORTED",
        "Agent reported",
        "OBSERVED WORK",
        "Observed work",
        "Agent reply hidden",
        "a Enable replies",
        "Permission required",
        "Reply access",
    ]
    for scenario, entry in manifest["scenarios"].items():
        hits = {}
        for marker in target_labels:
            frames = []
            for frame in entry.get("frames", []):
                text = frame.get("_text", "")
                if marker in text:
                    frames.append(f"{frame['size']}:{frame['label']}")
            if frames:
                hits[marker] = frames[:6]
        by_size = entry.get("by_size") or {}
        observations[scenario] = {
            "labels": hits,
            "agents_visible_title_count": entry.get("agents_visible_title_count"),
            "agents_visible_title_count_by_size": {
                size: data.get("agents_visible_title_count")
                for size, data in by_size.items()
                if "agents_visible_title_count" in data
            },
            "activity_frames": sorted(
                f"{fr['size']}" for fr in entry.get("frames", []) if fr["label"] == "activity"
            ),
            "permission": entry.get("permission")
            or {
                size: data.get("permission")
                for size, data in by_size.items()
                if "permission" in data
            },
            "reply_reader": entry.get("reply_reader")
            or {
                size: data.get("reply_reader")
                for size, data in by_size.items()
                if "reply_reader" in data
            },
            "return_one_action": {
                size: data.get("return_one_action")
                for size, data in by_size.items()
                if "return_one_action" in data
            },
            "failed_evidence": {
                size: data.get("failed_evidence")
                for size, data in by_size.items()
                if "failed_evidence" in data
            },
            "review_layout_by_size": {
                size: data.get("review_layout")
                for size, data in by_size.items()
                if "review_layout" in data
            },
            "errors": entry.get("errors", []),
        }
    # Remove temporary _text.
    for entry in manifest["scenarios"].values():
        for frame in entry.get("frames", []):
            frame.pop("_text", None)
    return observations


def write_summary(
    manifest: dict,
    observations: dict,
    checks: dict,
    out_root: Path,
    baseline_manifest: dict | None,
    measure_json: dict | None,
) -> tuple[Path, Path, Path]:
    summary = {
        "task": "UX34 candidate validation",
        "created_at": manifest["created_at"],
        "label": manifest["label"],
        "binary": manifest["binary"],
        "synthetic_only": True,
        "synthetic_label": SYNTHETIC_LABEL,
        "sizes": manifest["sizes"],
        "scenarios": list(manifest["scenarios"]),
        "frame_count": manifest["frame_count"],
        "key_test_count": manifest["key_test_count"],
        "verification": manifest["verification"],
        "observations": observations,
        "checks": checks,
        "key_summary": {
            "by_scenario": {
                sc: {
                    "tests": len(entry["key_tests"]),
                    "no_ops": [
                        {
                            "context": t["context"],
                            "key": t["key"],
                            "destination": t.get("destination"),
                        }
                        for t in entry["key_tests"]
                        if t.get("no_op")
                    ],
                }
                for sc, entry in manifest["scenarios"].items()
            }
        },
        "measure": measure_json,
        "limitations": [
            "Automated offscreen Linux VTE captures; not a human usability study.",
            "Synthetic disposable fixtures only; no personal/operator history read.",
            "Keyboard timing results are debug/automation proxies and are not p95 or human timings.",
            "Layout labels are heuristic; inspect captured frames for final visual judgment.",
            "Navigation-while-loading may not observe a visible loading marker on fast local fixtures.",
        ],
    }
    if baseline_manifest:
        comparison = {
            "baseline_binary": baseline_manifest.get("baseline_binary")
            or baseline_manifest.get("binary"),
            "candidate_binary": manifest["binary"],
            "baseline_scenarios": list(baseline_manifest.get("scenarios", {})),
            "candidate_scenarios": list(manifest["scenarios"]),
            "baseline_frames": baseline_manifest.get("frame_count"),
            "candidate_frames": manifest["frame_count"],
            "baseline_verification": baseline_manifest.get("verification"),
            "candidate_verification": manifest["verification"],
            "checks_present_in_candidate": sorted(
                name for name, data in checks.items() if data.get("executed")
            ),
            "target_label_comparison": {
                scenario: {
                    "baseline_labels": (baseline_manifest.get("observations") or {})
                    .get(scenario, {})
                    .get("labels")
                    if isinstance((baseline_manifest.get("observations") or {}).get(scenario), dict)
                    else None,
                    "candidate_labels": observations.get(scenario, {}).get("labels"),
                }
                for scenario in manifest["scenarios"]
            },
        }
        summary["comparison"] = comparison
        (out_root / "comparison.json").write_text(json.dumps(comparison, indent=2) + "\n")

    summary_json = out_root / "summary.json"
    summary_json.write_text(json.dumps(summary, indent=2) + "\n")
    lines = [
        f"# UX34 candidate validation summary — {manifest['label']}",
        "",
        f"- Binary: `{manifest['binary']['path']}`",
        f"- SHA-256: `{manifest['binary']['sha256']}` (expected `{manifest['binary']['expected_sha256']}`)",
        f"- Synthetic-only: yes (`{SYNTHETIC_LABEL}`); no personal histories read.",
        f"- Captured: {manifest['created_at']}",
        f"- Sizes: {', '.join(manifest['sizes'])}",
        f"- Workflows: {', '.join(manifest['scenarios'])}",
        f"- Artifact root: `{out_root}`",
        f"- Frames: {manifest['frame_count']}; key tests: {manifest['key_test_count']}",
        "",
        "## Verification",
        "",
        f"- Agents frames present for all scenario/size pairs: {manifest['verification']['agents_all_present']}",
        f"- Review frames present for all scenario/size pairs: {manifest['verification']['review_all_present']}",
        f"- Missing required frames: {len(manifest['verification']['missing'])}",
    ]
    for item in manifest["verification"]["missing"]:
        lines.append(f"  - missing: `{item}`")
    lines.extend(["", "## Workflow observations", ""])
    for scenario, obs in observations.items():
        lines.append(f"- **{scenario}**")
        labels = obs.get("labels") or {}
        if labels:
            lines.append(
                "  - labels: "
                + "; ".join(f"`{k}`" for k in sorted(labels))
            )
        if obs.get("activity_frames"):
            lines.append(f"  - Activity frames: {', '.join(obs['activity_frames'])}")
        if obs.get("permission"):
            p = obs["permission"]
            entries = (
                [("", p)]
                if isinstance(p, dict) and "modal_opened" in p
                else list(p.items())
            )
            for size_label, item in entries:
                if not isinstance(item, dict):
                    continue
                lines.append(
                    f"  - permission modal{(' at ' + size_label) if size_label else ''} opened: "
                    f"{item.get('modal_opened')}; hidden markers: "
                    + ", ".join(f"`{m}`" for m in item.get("hidden_markers", []))
                )
        if obs.get("reply_reader"):
            rr = obs["reply_reader"]
            entries = (
                [("", rr)]
                if isinstance(rr, dict) and "opened" in rr
                else list(rr.items())
            )
            for size_label, item in entries:
                if not isinstance(item, dict):
                    continue
                if item.get("opened"):
                    lines.append(
                        f"  - reply reader{(' at ' + size_label) if size_label else ''} opened; "
                        f"scroll changes: {item.get('scroll_changes')}; "
                        f"conclusion visible: {item.get('conclusion_visible')}"
                    )
                else:
                    lines.append(
                        f"  - reply reader{(' at ' + size_label) if size_label else ''}: no-op"
                    )
        if obs.get("return_one_action"):
            for size_label, r in obs["return_one_action"].items():
                if not isinstance(r, dict):
                    continue
                lines.append(
                    f"  - one-action return at {size_label}: returned={r.get('returned')}, "
                    f"selection preserved={r.get('selected_preserved')}"
                )
        if obs.get("failed_evidence"):
            for size_label, f in obs["failed_evidence"].items():
                if not isinstance(f, dict):
                    continue
                lines.append(
                    f"  - failed evidence at {size_label} in <=2 actions: "
                    f"{f.get('within_two_actions')} (actions={f.get('actions')}, "
                    f"markers={f.get('visible_markers')})"
                )
        if obs.get("errors"):
            lines.append(f"  - errors: {len(obs['errors'])}")
    lines.extend(["", "## Interactive checks", ""])
    for name, data in checks.items():
        summary_bits = {k: v for k, v in data.items() if k not in {"frame", "typed_frame", "escaped_frame", "before_frame", "after_frame", "outcomes"}}
        lines.append(f"- **{name}**: `{json.dumps(summary_bits, default=str)[:500]}`")
        if data.get("outcomes"):
            for size, out in data["outcomes"].items():
                lines.append(
                    f"  - at {size}: selection preserved={out.get('selection_preserved')}, "
                    f"filter visible={out.get('filter_text_visible')}"
                )
    if measure_json:
        timing = measure_json.get("timing") or {}
        idle = measure_json.get("idle") or {}
        lines.extend(
            [
                "",
                "## Responsiveness / idle measurement",
                "",
                f"- Cold key-to-visible-frame: `{timing.get('cold_ms')}` ms; "
                f"warm samples: `{timing.get('warm_ms')}` ms; "
                f"warm median: `{timing.get('warm_median_ms')}` ms",
                f"- Idle CPU % samples: `{idle.get('cpu_percent_samples')}`; "
                f"RSS KiB min/median/max: `{idle.get('rss_kib_min')}` / "
                f"`{idle.get('rss_kib_median')}` / `{idle.get('rss_kib_max')}`",
                "- See `measure.json` / `measure.md` for method and limits.",
            ]
        )
    if baseline_manifest:
        c = summary.get("comparison", {})
        lines.extend(
            [
                "",
                "## Baseline comparator",
                "",
                f"- Baseline binary: `{c.get('baseline_binary')}`",
                f"- Baseline frames: {c.get('baseline_frames')}; candidate frames: {c.get('candidate_frames')}",
                "- See `comparison.json` for per-workflow target-label comparison.",
            ]
        )
    lines.extend(
        [
            "",
            "## Limitations",
            "",
            "- Automated offscreen VTE captures only; not a human usability study.",
            "- Synthetic disposable fixtures only; no personal or operator histories read.",
            "- Layout labels are heuristic; inspect frames before final UI judgment.",
            "- Navigation while loading may not show a loading frame on fast local fixtures.",
            "- No p95 claims; measurement script reports tiny-sample ranges and method/limits.",
            "",
        ]
    )
    md = "\n".join(lines)
    summary_md = out_root / "summary.md"
    summary_md.write_text(md)
    summary_html = out_root / "summary.html"
    summary_html.write_text(render_html(md))
    return summary_json, summary_md, summary_html


def scan_labels_from_frames(root: Path, manifest: dict) -> dict:
    labels = [
        "NEEDS ATTENTION",
        "Needs attention",
        "WORKING",
        "Working",
        "COMPLETED",
        "Completed",
        "REQUEST",
        "Request",
        "FOLLOW-UP",
        "Follow-up",
        "AGENT REPORTED",
        "Agent reported",
        "OBSERVED WORK",
        "Observed work",
        "Agent reply hidden",
        "a Enable replies",
        "Permission required",
        "Reply access",
    ]
    out = {}
    for scenario, entry in manifest.get("scenarios", {}).items():
        found: dict[str, list[str]] = {}
        for frame in entry.get("frames", []):
            text_rel = frame.get("text")
            if not text_rel:
                continue
            p = root / str(text_rel)
            if not p.is_file():
                continue
            text = p.read_text(errors="replace")
            for marker in labels:
                if marker in text:
                    found.setdefault(marker, []).append(
                        f"{frame.get('size')}:{frame.get('label')}"
                    )
        out[scenario] = {"labels": {k: v[:6] for k, v in found.items()}}
    return out


def render_html(md: str) -> str:
    import html

    blocks = []
    in_list = False
    for raw in md.splitlines():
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
        elif line.startswith("  - "):
            blocks.append(f"<li>{html.escape(line.strip())}</li>")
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
<title>UX34 candidate validation summary</title>
<style>
body {{ font: 16px/1.5 system-ui, sans-serif; margin: 0; padding: 2rem; max-width: 72rem;
       background: #f6f7f9; color: #111; }}
main {{ background: #fff; padding: 2rem; border-radius: 0.75rem; box-shadow: 0 1px 6px #0002; }}
code {{ font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.9em; }}
h1, h2 {{ line-height: 1.2; }} li {{ margin: 0.25rem 0; }}
@media (prefers-color-scheme: dark) {{
  body {{ background: #11151a; color: #e6e9ef; }}
  main {{ background: #171c23; box-shadow: none; }}
}}
</style></head><body><main>
{body}
</main></body></html>
"""


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--expected-sha256", required=True)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--label", default="")
    parser.add_argument("--sizes", default=",".join(f"{c}x{r}" for c, r in DEFAULT_SIZES))
    parser.add_argument("--only", default="", help="comma-separated scenario subset")
    parser.add_argument("--fixture-root", type=Path, default=DEFAULT_FIXTURE_ROOT)
    parser.add_argument("--overwrite", action="store_true")
    parser.add_argument("--keep-fixtures", action="store_true")
    parser.add_argument("--skip-keys", action="store_true")
    parser.add_argument("--skip-checks", action="store_true")
    parser.add_argument("--quick", action="store_true", help="skip key suite and special checks")
    parser.add_argument("--env", action="append", default=[], help="extra KEY=VALUE for cockpit")
    parser.add_argument("--baseline-manifest", type=Path, default=None)
    parser.add_argument("--measure-json", type=Path, default=None)
    args = parser.parse_args()

    binary = args.binary.resolve()
    if not binary.is_file():
        raise SystemExit(f"binary not found: {binary}")
    bin_dir = binary.parent
    for required in [
        "agenturm-opencode-harness",
        "agenturm-pi-harness",
        "agenturm-plugin-host",
    ]:
        if not (bin_dir / required).is_file():
            raise SystemExit(f"missing fixture sibling binary: {bin_dir / required}")
    actual_sha = sha256_file(binary)
    if actual_sha != args.expected_sha256:
        raise SystemExit(
            f"binary SHA-256 mismatch: got {actual_sha}, expected {args.expected_sha256}"
        )

    sizes = []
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
    size_strings = [f"{c}x{r}" for c, r in sizes]

    scenarios = SCENARIOS
    if args.only.strip():
        wanted = [x.strip() for x in args.only.split(",") if x.strip()]
        unknown = [x for x in wanted if x not in SCENARIOS]
        if unknown:
            raise SystemExit(f"unknown scenarios: {unknown}")
        scenarios = [x for x in SCENARIOS if x in wanted]

    extra_env: dict[str, str] = {}
    for item in args.env:
        if "=" not in item:
            raise SystemExit(f"bad --env {item!r}; expected KEY=VALUE")
        key, value = item.split("=", 1)
        extra_env[key] = value

    label = args.label.strip() or f"{binary.parent.name}-{actual_sha[:8]}"
    out_root = args.out.resolve()
    if out_root.exists() and any(out_root.iterdir()):
        if args.overwrite:
            shutil.rmtree(out_root)
        else:
            raise SystemExit(
                f"output root {out_root} is not empty; pass --overwrite or new --out"
            )
    out_root.mkdir(parents=True, exist_ok=True)

    fixture_root = args.fixture_root.resolve()
    if fixture_root.exists():
        shutil.rmtree(fixture_root)
    fixture_root.mkdir(parents=True, exist_ok=True)
    if fixture_root == Path("/") or fixture_root == Path.home():
        raise SystemExit("refusing unsafe fixture root")

    now = datetime.now(UTC).replace(microsecond=0)
    manifest: dict = {
        "task": "UX34 candidate validation",
        "role": "validate",
        "kind": "automated_offscreen_vte_validation",
        "is_human_result": False,
        "synthetic_only": True,
        "synthetic_label": SYNTHETIC_LABEL,
        "created_at": datetime.now(UTC).isoformat(),
        "anchor_now": now.isoformat(),
        "label": label,
        "binary": {
            "path": str(binary),
            "sha256": actual_sha,
            "expected_sha256": args.expected_sha256,
        },
        "env": extra_env,
        "fixture_root": str(fixture_root),
        "fixture_modules": [
            {
                "path": str((SCRIPT_DIR / name).resolve()),
                "sha256": sha256_file(SCRIPT_DIR / name),
            }
            for name in ["fixture.py", "ux33_fixtures.py", "ux34_validate_fixtures.py"]
        ],
        "script": {
            "path": str(Path(__file__).resolve()),
            "sha256": sha256_file(Path(__file__).resolve()),
        },
        "sizes": size_strings,
        "scenarios": {},
        "checks": {},
        "errors": [],
        "frame_count": 0,
        "key_test_count": 0,
    }
    manifest["script"]["sha256"] = sha256_file(Path(__file__).resolve())

    fixtures: dict = {}
    for scenario in scenarios:
        root = fixture_root / scenario
        try:
            f, meta, builder_name = build_fixture(scenario, root, bin_dir, now)
        except Exception as exc:  # noqa: BLE001
            manifest["errors"].append(f"fixture {scenario}: {exc}")
            raise
        meta_summary = summarize_meta(scenario, builder_name, meta, root, f.db)
        meta_dir = out_root / "fixture-metadata"
        meta_dir.mkdir(parents=True, exist_ok=True)
        meta_path = meta_dir / f"{scenario}.json"
        meta_path.write_text(json.dumps(meta_summary, indent=2) + "\n")
        fixtures[scenario] = (f, meta)
        manifest["scenarios"][scenario] = {
            "scenario": scenario,
            "title": meta.get("title"),
            "titles": meta.get("expected", {}).get("titles") or [meta.get("title")],
            "metadata": meta_summary,
            "metadata_file": str(meta_path.relative_to(out_root)),
            "metadata_sha256": sha256_file(meta_path),
            "frames": [],
            "key_tests": [],
            "checks": {},
            "errors": [],
        }
        print(f"[fixture] {scenario}: {meta.get('title')} ({builder_name})", flush=True)

    run_keys = not args.skip_keys and not args.quick
    run_checks = not args.skip_checks and not args.quick
    for scenario in scenarios:
        entry = manifest["scenarios"][scenario]
        for cols, rows in sizes:
            size = f"{cols}x{rows}"
            # Generic key suite only at 80x24 by default; functional checks at all sizes.
            scenario_run_keys = run_keys and size == "80x24"
            print(
                f"[capture] {scenario} {size} keys={scenario_run_keys} checks={run_checks}",
                flush=True,
            )
            started = time.monotonic()
            try:
                result = capture_scenario_size(
                    scenario=scenario,
                    fixture=fixtures[scenario],
                    meta_summary=entry["metadata"],
                    binary=binary,
                    cols=cols,
                    rows=rows,
                    out_root=out_root,
                    extra_env=extra_env,
                    run_keys=scenario_run_keys,
                    run_checks=run_checks,
                )
            except Exception as exc:  # noqa: BLE001
                entry["errors"].append(f"{size}: {exc}")
                manifest["errors"].append(f"{scenario} {size}: {exc}")
                continue
            entry["frames"].extend(result["frames"])
            entry["key_tests"].extend(result["key_tests"])
            entry["errors"].extend(result["errors"])
            for key in [
                "loading_markers_during_start",
                "agents_visible_titles",
                "agents_visible_title_count",
                "selected_after_navigation",
                "opened_kind",
                "review_layout",
                "activity_destination",
                "permission",
                "reply_reader",
                "return_one_action",
                "failed_evidence",
                "secondary_opened_kind",
            ]:
                if key in result:
                    entry.setdefault("by_size", {}).setdefault(size, {})[key] = result[key]
                    if key in {"permission", "reply_reader", "agents_visible_title_count", "review_layout", "failed_evidence"}:
                        entry[key] = result[key]
            elapsed = time.monotonic() - started
            print(
                f"  -> {len(result['frames'])} frames, {len(result['key_tests'])} keys, "
                f"{len(result['errors'])} errors, {elapsed:.1f}s",
                flush=True,
            )

    if run_checks:
        print("[checks] interactive sequence checks", flush=True)
        try:
            checks = run_special_checks(
                fixtures=fixtures,
                binary=binary,
                out_root=out_root,
                extra_env=extra_env,
            )
        except Exception as exc:  # noqa: BLE001
            checks = {"error": str(exc)}
            manifest["errors"].append(f"special checks: {exc}")
        manifest["checks"] = checks
    else:
        manifest["checks"] = {}

    manifest["frame_count"] = sum(len(e["frames"]) for e in manifest["scenarios"].values())
    manifest["key_test_count"] = sum(len(e["key_tests"]) for e in manifest["scenarios"].values())
    manifest["verification"] = recompute_verification(manifest, out_root, size_strings)
    observations = analyze_summary(manifest, out_root)

    baseline_manifest = None
    baseline_manifest_path = None
    if args.baseline_manifest:
        baseline_manifest_path = args.baseline_manifest.resolve()
        baseline_manifest = json.loads(baseline_manifest_path.read_text())
    elif (out_root.parent / "baseline" / "manifest.json").is_file() and actual_sha != "79baa7667142ca61a3d128ee250dc16c3d61f9c3d37d82d33b0d1be20a05d2f8":
        baseline_manifest_path = out_root.parent / "baseline" / "manifest.json"
        baseline_manifest = json.loads(baseline_manifest_path.read_text())
    if baseline_manifest is not None and baseline_manifest_path is not None:
        baseline_manifest.setdefault(
            "observations",
            scan_labels_from_frames(baseline_manifest_path.parent, baseline_manifest),
        )
    measure_json = None
    if args.measure_json and args.measure_json.is_file():
        measure_json = json.loads(args.measure_json.read_text())
    elif (out_root / "measure.json").is_file():
        measure_json = json.loads((out_root / "measure.json").read_text())

    summary_json, summary_md, summary_html = write_summary(
        manifest,
        observations,
        manifest["checks"],
        out_root,
        baseline_manifest,
        measure_json,
    )
    manifest["summary_files"] = {
        "json": summary_json.name,
        "md": summary_md.name,
        "html": summary_html.name,
        "json_sha256": sha256_file(summary_json),
        "md_sha256": sha256_file(summary_md),
        "html_sha256": sha256_file(summary_html),
    }
    manifest_path = out_root / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n")
    if not args.keep_fixtures:
        shutil.rmtree(fixture_root, ignore_errors=True)
    print(
        "verification:",
        json.dumps(
            {
                "agents_all_present": manifest["verification"]["agents_all_present"],
                "review_all_present": manifest["verification"]["review_all_present"],
                "missing": manifest["verification"]["missing"],
                "frames": manifest["frame_count"],
                "key_tests": manifest["key_test_count"],
            },
            indent=2,
        ),
        flush=True,
    )
    print(f"manifest: {manifest_path}", flush=True)
    print(f"summary: {summary_json} / {summary_md} / {summary_html}", flush=True)
    return 0 if not manifest["verification"]["missing"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
