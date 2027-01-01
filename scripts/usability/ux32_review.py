#!/usr/bin/env python3
"""Independent UX32 reviewer capture/replay harness (Role H).

Consumes the shared synthetic fixtures read-only (``ux32_fixtures.py``) and
renders the real cockpit in an offscreen Linux VTE terminal. Frames are saved
as PNG plus plain visible text under the review directory, outside the repo.
All inputs are synthetic; no operator history or inherited terminal state is
used.

Roles: H owns no product code. This script only captures, reads, types keys,
records destinations/timings and prints a manifest. It never edits product
sources or the shared fixture module.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import re
import shutil
import signal
import sys
import tempfile
import time
from contextlib import closing
from datetime import UTC, datetime, timedelta
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
WORKSPACE = REPO.parent

SIZES_PRIMARY = [(80, 24), (120, 36)]
SIZES_SMOKE = [(60, 18), (160, 48)]
SIZES_ALL = SIZES_PRIMARY + SIZES_SMOKE

SCENARIOS = ["overview", "overview-failure", "classic", "work-log"]

FRAME_TIMEOUT = 12.0
QUIET_SECONDS = 0.32


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def find_fixture_module(explicit: str | None = None) -> Path:
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit))
    env = os.environ.get("UX32_FIXTURES")
    if env:
        candidates.append(Path(env))
    candidates.append(Path(__file__).resolve().parent / "ux32_fixtures.py")
    # O committed the shared module on ux32/integration; consume read-only.
    candidates.append(
        WORKSPACE / "wt-integration" / "scripts" / "usability" / "ux32_fixtures.py"
    )
    for candidate in candidates:
        if candidate.is_file():
            return candidate.resolve()
    raise FileNotFoundError(
        "ux32_fixtures.py not found; pass --fixtures or set UX32_FIXTURES"
    )


def load_fixtures(path: Path):
    """Load the shared fixture builders with their sibling fixture.py first."""
    directory = str(path.parent)
    if directory not in sys.path:
        sys.path.insert(0, directory)
    spec = importlib.util.spec_from_file_location("ux32_shared_fixtures", path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load fixture module {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _require_gtk():
    import gi

    gi.require_version("Gtk", "3.0")
    gi.require_version("Vte", "2.91")
    from gi.repository import GLib, Gtk, Pango, Vte

    return GLib, Gtk, Pango, Vte


class VteSession:
    """One cockpit process rendered in an offscreen VTE terminal."""

    def __init__(self, binary: Path, home: Path, db: Path, cols: int, rows: int):
        self.GLib, self.Gtk, self.Pango, self.Vte = _require_gtk()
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
        out = []
        for line in self.text().splitlines():
            out.append(line.rstrip())
        while out and not out[-1]:
            out.pop()
        return out

    def wait(
        self,
        present: list[str] | None = None,
        absent: list[str] | None = None,
        timeout: float = FRAME_TIMEOUT,
        label: str = "screen",
    ) -> str:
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
                # The PTY owns the child; if it has not exited yet, reap it.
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


def collect_observation_index(f, *, markers: list[str] | None = None) -> dict:
    """Read exact synthetic observation/diagnostics identities from the fixture DB."""
    index = {
        "observations": [],
        "diagnostics": [],
    }
    with closing(__import__("sqlite3").connect(f.db)) as db:
        for row in db.execute(
            "SELECT source_id, event_id, session_id, worker_id, turn_id, operation_id, "
            "observed_at_unix_ns, kind_json FROM agenturm_observations "
            "ORDER BY observed_at_unix_ns, event_id"
        ):
            source, event_id, session, worker, turn, operation, at, kind_json = row
            try:
                kind = json.loads(kind_json)
            except Exception:
                kind = {"raw": kind_json}
            if kind.get("kind") == "diagnostic" or (
                isinstance(kind.get("payload"), dict)
                and "code" in kind["payload"]
            ):
                index["diagnostics"].append(
                    {
                        "source": source,
                        "event_id": event_id,
                        "session": session,
                        "worker": worker,
                        "turn": turn,
                        "operation": operation,
                        "observed_at_unix_ns": str(at),
                        "kind": kind,
                    }
                )
            index["observations"].append(
                {
                    "source": source,
                    "event_id": event_id,
                    "session": session,
                    "worker": worker,
                    "turn": turn,
                    "operation": operation,
                    "observed_at_unix_ns": str(at),
                    "kind": kind.get("kind", kind.get("kind_json", "unknown")),
                    "raw_kind": kind,
                }
            )
    if markers:
        matched = {}
        for marker in markers:
            matched[marker] = [
                row
                for row in index["observations"]
                if marker in row["event_id"] or marker in (row["operation"] or "")
            ]
        index["markers"] = matched
    return index


def selected_failure_from_screen(text: str, failures: list[dict]) -> dict | None:
    """Identify the failure title marked selected in a captured Classic frame."""
    titles = sorted(failures, key=lambda item: len(item["title"]), reverse=True)
    for line in text.splitlines():
        if "›" not in line:
            continue
        for item in titles:
            if item["title"] in line:
                return item
    return None


class Runner:
    def __init__(
        self,
        *,
        arm: str,
        bin_dir: Path,
        fixtures_module,
        fixture_path: Path,
        review_root: Path,
        now: datetime | None,
    ):
        self.arm = arm
        self.bin_dir = bin_dir.resolve()
        self.fixtures = fixtures_module
        self.fixture_path = fixture_path
        self.review_root = review_root
        self.now = now
        self.fixture_root = Path(
            os.environ.get("UX32_FIXTURE_ROOT", "/tmp/opencode/ux32-review-fixtures")
        )
        self.fixtures_cache: dict[str, tuple[object, dict]] = {}
        self.manifest: dict = {
            "role": "H",
            "arm": arm,
            "kind": "automated_offscreen_vte_capture",
            "is_human_result": False,
            "created_at": datetime.now(UTC).isoformat(),
            "anchor_now": (now or datetime.now(UTC)).isoformat(),
            "bin_dir": str(self.bin_dir),
            "binary": {
                "path": str(self.bin_dir / "agenturm"),
                "sha256": sha256_file(self.bin_dir / "agenturm"),
                "mtime": datetime.fromtimestamp(
                    (self.bin_dir / "agenturm").stat().st_mtime, UTC
                ).isoformat(),
            },
            "fixture_module": {
                "path": str(self.fixture_path),
                "sha256": sha256_file(self.fixture_path),
            },
            "scenarios": {},
        }

    def output_dir(self, scenario: str) -> Path:
        return self.review_root / f"{self.arm}-{scenario}"

    def fixture(self, kind: str):
        if kind not in self.fixtures_cache:
            root = self.fixture_root / kind
            if root.exists():
                shutil.rmtree(root)
            root.mkdir(parents=True)
            builder = {
                "overview": self.fixtures.build_overview,
                "overview-failure": self.fixtures.build_overview_failure,
                "classic": self.fixtures.build_classic,
                "work-log": self.fixtures.build_work_log,
            }[kind]
            f, meta = builder(root, self.bin_dir, now=self.now)
            self.fixtures_cache[kind] = (f, meta)
        return self.fixtures_cache[kind]

    def with_session(self, f, cols: int, rows: int, fn):
        session = VteSession(self.bin_dir / "agenturm", f.home, f.db, cols, rows)
        session.private_sentinels = [getattr(self.fixtures, "CANARY", "fixture-payload-not-for-display")]
        try:
            return fn(session)
        finally:
            session.close()

    def _save_frame(self, session: VteSession, scenario: str, stem: str, cols: int, rows: int):
        out = self.output_dir(scenario) / f"{stem}-{cols}x{rows}"
        saved = session.save(out)
        saved["size"] = f"{cols}x{rows}"
        saved["visible"] = None  # keep manifests small; text lives in the .txt file
        return saved

    # ------------------------------------------------------------------
    # Scenario 1a: Overview (completed delegated review, partial history)
    # ------------------------------------------------------------------
    def capture_overview(self, sizes):
        f, meta = self.fixture("overview")
        index = collect_observation_index(
            f, markers=[meta["earlier_failure_marker"], "ux32-overview-edit"]
        )
        entry = {
            "scenario": "overview",
            "fixture_metadata": meta,
            "observation_index_summary": {
                "observation_count": len(index["observations"]),
                "diagnostic_count": len(index["diagnostics"]),
                "markers": index.get("markers", {}),
            },
            "frames": [],
            "actions": [],
            "destination_identity": {
                "agent_source": meta["source"],
                "agent_session": meta["session"],
                "agent_worker": None,
                "overview_title": meta["title"],
                "incident_marker": meta["earlier_failure_marker"],
            },
        }
        for cols, rows in sizes:
            def run(session: VteSession):
                session.wait(
                    ["command center", meta["title"], "Agents"],
                    label=f"overview {cols}x{rows} classic roster",
                )
                session.settle()
                frame_roster = self._save_frame(session, "overview", "roster", cols, rows)
                session.key("\r")
                session.wait(
                    ["Overview", meta["title"], "completed"],
                    absent=["Loading session evidence", "Loading Overview…"],
                    label=f"overview {cols}x{rows} overview",
                )
                session.settle()
                frame = self._save_frame(session, "overview", "overview", cols, rows)
                back_key = "\x1b"
                session.key(back_key)
                session.wait(
                    ["command center", meta["title"], "State"],
                    absent=["Session overview"],
                    label=f"overview {cols}x{rows} back roster",
                )
                session.settle()
                back = self._save_frame(session, "overview", "back", cols, rows)
                return [
                    {
                        "name": "open-overview",
                        "key": "Enter",
                        "from": "Classic Agents roster",
                        "destination": {
                            "source": meta["source"],
                            "session": meta["session"],
                            "worker": None,
                            "title": meta["title"],
                            "screen": "Overview",
                        },
                        "frame": frame,
                        "roster_frame": frame_roster,
                        "back": {
                            "key": "Escape",
                            "restored": "Classic Agents roster",
                            "frame": back,
                        },
                        "assessment": "baseline_observed",
                    }
                ]
            entry["actions"].extend(self.with_session(f, cols, rows, run))
        return entry

    # ------------------------------------------------------------------
    # Scenario 1b: Overview failure navigation fixture
    # ------------------------------------------------------------------
    def capture_overview_failure(self, sizes, action_key: str | None):
        f, meta = self.fixture("overview-failure")
        index = collect_observation_index(
            f, markers=[meta["native_operation"], "ux32-failure"]
        )
        entry = {
            "scenario": "overview-failure",
            "fixture_metadata": meta,
            "observation_index": index,
            "frames": [],
            "actions": [],
            "destination_identity": {
                "source": meta["source"],
                "session": meta["session"],
                "worker": None,
                "turn_request": meta["expected"]["turn_request"],
                "native_operation": meta["native_operation"],
            },
        }
        for cols, rows in sizes:
            def run(session: VteSession):
                session.wait(
                    ["command center", meta["title"], "Agents"],
                    label=f"overview-failure {cols}x{rows} classic roster",
                )
                session.settle()
                session.key("\r")
                session.wait(
                    ["Overview", meta["title"], "completed"],
                    absent=["Loading session evidence", "Loading Overview…"],
                    label=f"overview-failure {cols}x{rows} overview",
                )
                session.settle()
                frame = self._save_frame(
                    session, "overview-failure", "overview-failure", cols, rows
                )
                actions = [
                    {
                        "name": "open-overview",
                        "key": "Enter",
                        "from": "Classic Agents roster",
                        "destination": {
                            "source": meta["source"],
                            "session": meta["session"],
                            "worker": None,
                            "title": meta["title"],
                            "screen": "Overview",
                        },
                        "frame": frame,
                    }
                ]
                if action_key is not None:
                    key = decode_key(action_key)
                    session.key(key)
                    session.settle()
                    session.pump(0.35)
                    opened = self._save_frame(
                        session,
                        "overview-failure",
                        "evidence-open",
                        cols,
                        rows,
                    )
                    actions.append(
                        {
                            "name": meta["native_operation"],
                            "key": display_key(action_key),
                            "from": "Overview",
                            "frame": opened,
                            "pressed_key_hex": key.encode("utf-8").hex(),
                        }
                    )
                    # Escape returns to the exact Overview selection.
                    session.key("\x1b")
                    session.wait(
                        ["Overview", meta["title"]],
                        absent=["Loading session evidence"],
                        label=f"overview-failure {cols}x{rows} back",
                    )
                    session.settle()
                    back = self._save_frame(
                        session, "overview-failure", "evidence-back", cols, rows
                    )
                    actions[-1]["back"] = {
                        "key": "Escape",
                        "restored": "Overview",
                        "frame": back,
                    }
                # Return to Classic roster.
                session.key("\x1b")
                session.wait(
                    ["command center", meta["title"], "State"],
                    absent=["Session overview"],
                    label=f"overview-failure {cols}x{rows} back roster",
                )
                session.settle()
                back_roster = self._save_frame(
                    session, "overview-failure", "back", cols, rows
                )
                actions[0]["back"] = {
                    "key": "Escape",
                    "restored": "Classic Agents roster",
                    "frame": back_roster,
                }
                return actions
            entry["actions"].extend(self.with_session(f, cols, rows, run))
        return entry

    # ------------------------------------------------------------------
    # Scenario 2: Classic Agents with E failed/interrupted filter active
    # ------------------------------------------------------------------
    def capture_classic(self, sizes):
        f, meta = self.fixture("classic")
        index = collect_observation_index(f, markers=[])
        entry = {
            "scenario": "classic",
            "fixture_metadata": meta,
            "observation_index_summary": {
                "observation_count": len(index["observations"]),
                "diagnostic_count": len(index["diagnostics"]),
            },
            "frames": [],
            "actions": [],
            "expected_counts": meta["expected"],
            "classification_notes": [
                "22 historical OpenCode runs: 16 failed and 6 interrupted.",
                "1 separate live Codex session has a pending approval request and is not failed/interrupted.",
                "E toggles only the failed/interrupted-run facet; it does not create, resolve or mark attention.",
            ],
        }
        for cols, rows in sizes:
            def run(session: VteSession):
                session.wait(
                    ["command center", meta["live"]["title"], "State"],
                    label=f"classic {cols}x{rows} roster all",
                )
                session.settle()
                all_frame = None
                if (cols, rows) in SIZES_PRIMARY:
                    all_frame = self._save_frame(
                        session, "classic", "classic-all", cols, rows
                    )
                    actions_all = {
                        "name": "all-scope-with-live-request",
                        "key": "none",
                        "frame": all_frame,
                        "destination": {
                            "screen": "Classic Agents",
                            "filter": "All",
                            "live_title": meta["live"]["title"],
                            "live_source": meta["live"]["source"],
                            "live_session": meta["live"]["session"],
                            "live_turn": meta["live"]["turn"],
                        },
                    }
                session.key("E")
                session.wait(
                    ["[E Failed/interrupted runs"],
                    label=f"classic {cols}x{rows} E active",
                )
                session.settle()
                frame = self._save_frame(session, "classic", "classic", cols, rows)
                actions = []
                if all_frame is not None:
                    actions.append(actions_all)
                actions.append(
                    {
                        "name": "filter-failed-interrupted",
                        "key": "E",
                        "from": "Classic Agents All",
                        "destination": {
                            "screen": "Classic Agents",
                            "filter": "Failed/interrupted runs",
                            "active_chip": "[E Failed/interrupted runs 22]",
                            "visible_scope": "22 shown · recorded states",
                            "expected_count": meta["historical_total"],
                            "live_source": meta["live"]["source"],
                            "live_session": meta["live"]["session"],
                        },
                        "frame": frame,
                    }
                )
                if (cols, rows) in SIZES_PRIMARY:
                    selected = selected_failure_from_screen(
                        Path(frame["text"]).read_text(), meta["failures"]
                    )
                    if selected is None:
                        raise RuntimeError(
                            "classic selected failure row could not be identified"
                        )
                    session.key("\r")
                    session.wait(
                        ["Overview", selected["title"]],
                        absent=["command center"],
                        label=f"classic {cols}x{rows} selected run overview",
                    )
                    session.settle()
                    entered = self._save_frame(
                        session, "classic", "classic-enter", cols, rows
                    )
                    session.key("\x1b")
                    session.wait(
                        ["command center", "[E Failed/interrupted runs"],
                        label=f"classic {cols}x{rows} selected run back",
                    )
                    session.settle()
                    restored = self._save_frame(
                        session, "classic", "classic-enter-back", cols, rows
                    )
                    actions[-1]["behavior_check"] = {
                        "name": "select-historical-run",
                        "key": "Enter",
                        "from": {
                            "screen": "Classic Agents",
                            "filter": "Failed/interrupted runs",
                        },
                        "destination": {
                            "screen": "Session Overview",
                            "source": selected["source"],
                            "session": selected["session"],
                            "title": selected["title"],
                            "worker": None,
                        },
                        "frame": entered,
                        "back": {
                            "key": "Escape",
                            "restored": "Classic Agents · Failed/interrupted runs filter",
                            "frame": restored,
                        },
                    }
                # E again clears the facet, restoring the unfiltered roster.
                session.key("E")
                session.wait(
                    ["command center", meta["live"]["title"], "State"],
                    absent=["[E Failed/interrupted runs"],
                    label=f"classic {cols}x{rows} E cleared",
                )
                session.settle()
                cleared = self._save_frame(
                    session, "classic", "classic-cleared", cols, rows
                )
                actions[-1]["back"] = {
                    "key": "E",
                    "restored": "Classic Agents All (22 historical + 1 live)",
                    "frame": cleared,
                }
                return actions
            entry["actions"].extend(self.with_session(f, cols, rows, run))
        return entry

    # ------------------------------------------------------------------
    # Scenario 3: Workspace Work log
    # ------------------------------------------------------------------
    def capture_work_log(self, sizes, inspect_key: str | None, findings_key: str | None = None):
        f, meta = self.fixture("work-log")
        index = collect_observation_index(f, markers=[])
        failed_checks = [
            row
            for row in index["observations"]
            if row["kind"] == "check"
            and isinstance(row.get("raw_kind"), dict)
            and row["raw_kind"].get("result") == "failed"
        ]
        selected_failure = failed_checks[-1] if failed_checks else None
        entry = {
            "scenario": "work-log",
            "fixture_metadata": meta,
            "observation_index_summary": {
                "observation_count": len(index["observations"]),
                "diagnostic_count": len(index["diagnostics"]),
                "diagnostics": [
                    {
                        "source": d["source"],
                        "session": d["session"],
                        "event_id": d["event_id"],
                        "raw_kind": d["kind"],
                    }
                    for d in index["diagnostics"]
                ],
                "observations": [
                    {
                        "source": row["source"],
                        "session": row["session"],
                        "worker": row["worker"],
                        "turn": row["turn"],
                        "operation": row["operation"],
                        "event_id": row["event_id"],
                        "kind": row["kind"],
                        "detail": row.get("raw_kind"),
                        "observed_at_unix_ns": row["observed_at_unix_ns"],
                    }
                    for row in index["observations"]
                ],
            },
            "frames": [],
            "actions": [],
            "destination_identity": {
                "screen": "Workspace Work log",
                "source": meta["source"],
                "session": meta["session"],
                "title": meta["title"],
                "selected_failure": selected_failure,
            },
        }
        for cols, rows in sizes:
            def run(session: VteSession):
                session.wait(
                    ["command center", meta["title"], "Agents"],
                    label=f"work-log {cols}x{rows} classic roster",
                )
                session.settle()
                session.key("2")
                session.wait(
                    ["Work log"],
                    absent=["Agenturm command center"],
                    label=f"work-log {cols}x{rows} workspace work log",
                )
                session.settle()
                frame = self._save_frame(session, "work-log", "work-log", cols, rows)
                actions = [
                    {
                        "name": "open-workspace-work-log",
                        "key": "2",
                        "from": "Classic Agents roster",
                        "destination": {
                            "screen": "Workspace Work log",
                            "source": meta["source"],
                            "session": meta["session"],
                            "title": meta["title"],
                        },
                        "frame": frame,
                    }
                ]
                if inspect_key is not None:
                    key = decode_key(inspect_key)
                    session.key(key)
                    session.settle()
                    session.pump(0.35)
                    detail = self._save_frame(
                        session, "work-log", "work-log-detail", cols, rows
                    )
                    actions.append(
                        {
                            "name": "work-log-inspect",
                            "key": display_key(inspect_key),
                            "from": "Workspace Work log",
                            "destination": {
                                "screen": "Selected operation",
                                "selected_failure": selected_failure,
                            },
                            "frame": detail,
                            "pressed_key_hex": key.encode("utf-8").hex(),
                        }
                    )
                    session.key("\x1b")
                    session.settle()
                    back = self._save_frame(
                        session, "work-log", "work-log-back", cols, rows
                    )
                    actions[-1]["back"] = {
                        "key": "Escape",
                        "restored": "Workspace Work log",
                        "frame": back,
                    }
                    # Escape leaves Work log for the Classic roster when no
                    # inner detail layer is open.
                    session.key("\x1b")
                    session.wait(
                        ["Agenturm command center"],
                        absent=["Selected operation"],
                        label=f"work-log {cols}x{rows} roster back",
                    )
                    session.settle()
                    roster_back = self._save_frame(
                        session, "work-log", "work-log-roster-back", cols, rows
                    )
                    actions[0]["back"] = {
                        "key": "Escape",
                        "restored": "Classic Agents roster (Checkout work log selected)",
                        "frame": roster_back,
                    }
                    if (cols, rows) in SIZES_PRIMARY:
                        session.key("2")
                        session.wait(
                            ["Work log"],
                            absent=["Agenturm command center"],
                            label=f"work-log {cols}x{rows} reopen work log",
                        )
                        session.settle()
                else:
                    session.key("\x1b")
                    session.settle()
                    # Escape leaves the workspace Work log for the roster when
                    # no layer is open; record whatever layer it restores.
                    back = self._save_frame(
                        session, "work-log", "work-log-back", cols, rows
                    )
                    actions[0]["back"] = {
                        "key": "Escape",
                        "restored": "Classic Agents roster (Checkout work log selected)",
                        "frame": back,
                    }
                if (cols, rows) in SIZES_PRIMARY:
                    session.key("d")
                    session.wait(
                        ["Collection diagnostics"],
                        label=f"work-log {cols}x{rows} diagnostics route",
                    )
                    session.settle()
                    diag = self._save_frame(
                        session, "work-log", "work-log-diagnostics", cols, rows
                    )
                    session.key("\x1b")
                    session.wait(
                        ["Work log"],
                        absent=["Collection diagnostics"],
                        label=f"work-log {cols}x{rows} diagnostics back",
                    )
                    session.settle()
                    diag_back = self._save_frame(
                        session, "work-log", "work-log-diagnostics-back", cols, rows
                    )
                    actions.append(
                        {
                            "name": "diagnostics-route",
                            "key": "d",
                            "from": "Workspace Work log",
                            "destination": {"screen": "Collection diagnostics"},
                            "frame": diag,
                            "back": {
                                "key": "Escape",
                                "restored": "Workspace Work log",
                                "frame": diag_back,
                            },
                        }
                    )
                if findings_key is not None and (cols, rows) in SIZES_PRIMARY:
                    fkey = decode_key(findings_key)
                    session.key(fkey)
                    session.wait(
                        ["Findings", "Selected impact", "Impact"],
                        absent=["Agenturm command center"],
                        label=f"work-log {cols}x{rows} findings route",
                    )
                    session.settle()
                    findings = self._save_frame(
                        session, "work-log", "work-log-findings", cols, rows
                    )
                    # Move from the failure impact to the retained diagnostic impact.
                    session.key("\x1b[B")
                    session.wait(
                        ["unsupported_opencode_message"],
                        label=f"work-log {cols}x{rows} findings warning",
                    )
                    session.settle()
                    warning = self._save_frame(
                        session, "work-log", "work-log-findings-warning", cols, rows
                    )
                    session.key("\r")
                    session.wait(
                        ["Occurrences", "unsupported_opencode_message"],
                        label=f"work-log {cols}x{rows} findings occurrences",
                    )
                    session.settle()
                    occurrences = self._save_frame(
                        session, "work-log", "work-log-findings-occurrences", cols, rows
                    )
                    session.key("\x1b")
                    session.wait(
                        ["Selected impact"],
                        absent=["Occurrences"],
                        label=f"work-log {cols}x{rows} findings back",
                    )
                    session.settle()
                    findings_back = self._save_frame(
                        session, "work-log", "work-log-findings-back", cols, rows
                    )
                    session.key("\x1b")
                    session.wait(
                        ["Agenturm command center"],
                        label=f"work-log {cols}x{rows} findings roster back",
                    )
                    session.settle()
                    roster_back = self._save_frame(
                        session, "work-log", "work-log-findings-roster-back", cols, rows
                    )
                    actions.append(
                        {
                            "name": "findings-diagnostic-route",
                            "key": display_key(findings_key),
                            "from": "Workspace Work log",
                            "destination": {
                                "screen": "Findings",
                                "retained_diagnostic": "unsupported_opencode_message",
                                "severity": "warning",
                            },
                            "frame": findings,
                            "warning_selected": warning,
                            "occurrences": {
                                "key": "Enter",
                                "frame": occurrences,
                                "title": "Occurrences · unsupported_opencode_message",
                            },
                            "back": {
                                "key": "Escape",
                                "restored": "Findings",
                                "frame": findings_back,
                            },
                            "roster_back": {
                                "key": "Escape",
                                "restored": "Classic Agents roster (global destination)",
                                "frame": roster_back,
                            },
                        }
                    )
                return actions
            entry["actions"].extend(self.with_session(f, cols, rows, run))
        return entry


def display_key(spec: str) -> str:
    if spec in ("\\r", "Enter"):
        return "Enter"
    if spec in ("\\x1b", "Esc", "Escape"):
        return "Escape"
    return spec


def decode_key(spec: str) -> str:
    if spec in ("\\r", "Enter"):
        return "\r"
    if spec in ("\\x1b", "Esc", "Escape"):
        return "\x1b"
    return spec.replace("\\r", "\r").replace("\\x1b", "\x1b").replace("\\t", "\t")


def select_sizes(names: list[str]) -> list[tuple[int, int]]:
    mapping = {
        "80x24": (80, 24),
        "120x36": (120, 36),
        "60x18": (60, 18),
        "160x48": (160, 48),
    }
    if "all" in names:
        return SIZES_ALL
    out = []
    for name in names:
        if name not in mapping:
            raise ValueError(f"unknown size {name}")
        out.append(mapping[name])
    return out


def _normalize_age_text(text: str) -> str:
    """Normalize only relative-age tokens for diagnosing time-boundary drift."""
    return re.sub(r"\b(?:<1m|\d+[smhd]) ago\b", "<age>", text)


def _wait_safe_clock_window(base_sec: float, *, margin: float = 3.4, lead: float = 0.15):
    """Wait until just after a classic-age rollover boundary.

    The 22 staggered fixture timestamps roll the relative minute label at wall
    seconds congruent to (base_sec + 2) mod 5. Capturing in a fresh 5-second
    window keeps baseline and candidate pixels/text byte-comparable.
    """
    residue = (int(base_sec) + 2) % 5
    deadline = time.monotonic() + 12.0
    while time.monotonic() < deadline:
        now = time.time()
        cur = int(now)
        next_boundary = cur + ((residue - cur) % 5)
        if next_boundary <= now:
            next_boundary += 5
        previous_boundary = next_boundary - 5
        if (now - previous_boundary) >= lead and (next_boundary - now) >= margin:
            return
        time.sleep(max(0.0, (next_boundary + lead) - now))
    raise TimeoutError("could not find an age-stable classic capture window")


def _save_png_text(session: VteSession, directory: Path, label: str, cols: int, rows: int):
    out = directory / f"{label}-{cols}x{rows}"
    return session.save(out)


def capture_classic_pair(
    *,
    arm: str,
    baseline_bin_dir: Path,
    candidate_bin_dir: Path,
    fixtures_module,
    fixture_path: Path,
    review_root: Path,
    sizes: list[tuple[int, int]],
    now: datetime | None,
):
    """Capture baseline and candidate Classic frames in the same age window."""
    baseline_bin_dir = baseline_bin_dir.resolve()
    candidate_bin_dir = candidate_bin_dir.resolve()
    anchor = now or datetime.now(UTC)
    fixture_root = Path(
        os.environ.get("UX32_FIXTURE_ROOT", "/tmp/opencode/ux32-review-fixtures")
    )
    source_root = fixture_root / "classic"
    if source_root.exists():
        shutil.rmtree(source_root)
    source_root.mkdir(parents=True)
    f, meta = fixtures_module.build_classic(source_root, baseline_bin_dir, now=anchor)

    base = anchor - timedelta(minutes=30)
    if base.astimezone().date() != anchor.astimezone().date():
        base = anchor - timedelta(seconds=30)
    base_sec = base.timestamp()

    candidate_dir = review_root / f"{arm}-classic-pair-candidate"
    baseline_dir = review_root / f"{arm}-classic-pair-baseline"
    for directory in (candidate_dir, baseline_dir):
        if directory.exists():
            shutil.rmtree(directory)
        directory.mkdir(parents=True)

    canary = getattr(fixtures_module, "CANARY", "fixture-payload-not-for-display")
    pair = {
        "role": "H",
        "comparison": "classic_candidate_vs_baseline_matched_clock",
        "kind": "automated_offscreen_vte_pair_capture",
        "is_human_result": False,
        "created_at": datetime.now(UTC).isoformat(),
        "anchor_now": anchor.isoformat(),
        "baseline_binary": {
            "path": str(baseline_bin_dir / "agenturm"),
            "sha256": sha256_file(baseline_bin_dir / "agenturm"),
        },
        "candidate_binary": {
            "path": str(candidate_bin_dir / "agenturm"),
            "sha256": sha256_file(candidate_bin_dir / "agenturm"),
        },
        "fixture_module": {
            "path": str(fixture_path),
            "sha256": sha256_file(fixture_path),
        },
        "expected_counts": meta["expected"],
        "sizes": {},
    }

    for cols, rows in sizes:
        attempts = []
        size_result = None
        for attempt in range(1, 5):
            _wait_safe_clock_window(base_sec)
            base_sess = VteSession(
                baseline_bin_dir / "agenturm", source_root, f.db, cols, rows
            )
            # Both binaries read the same synthetic fixture path so stored
            # project paths and workspace-ledger task bindings stay identical.
            cand_sess = VteSession(
                candidate_bin_dir / "agenturm",
                source_root,
                f.db,
                cols,
                rows,
            )
            base_sess.private_sentinels = [canary]
            cand_sess.private_sentinels = [canary]
            try:
                for label, sess in (("baseline", base_sess), ("candidate", cand_sess)):
                    sess.wait(
                        ["command center", meta["live"]["title"], "State"],
                        label=f"classic pair {label} {cols}x{rows} roster",
                    )
                    sess.settle(quiet=0.18)
                frames = {}

                def snap(frame_name: str):
                    b = _save_png_text(base_sess, baseline_dir, frame_name, cols, rows)
                    c = _save_png_text(cand_sess, candidate_dir, frame_name, cols, rows)
                    b_text = Path(b["text"]).read_text()
                    c_text = Path(c["text"]).read_text()
                    same_png = b["png_sha256"] == c["png_sha256"]
                    same_text = b["text_sha256"] == c["text_sha256"]
                    same_normalized = _normalize_age_text(b_text) == _normalize_age_text(
                        c_text
                    )
                    frames[frame_name] = {
                        "baseline": b,
                        "candidate": c,
                        "png_equal": same_png,
                        "text_equal": same_text,
                        "normalized_age_text_equal": same_normalized,
                    }
                    return same_png and same_text, same_normalized

                all_raw, all_norm = snap("classic-all")
                for sess in (base_sess, cand_sess):
                    sess.key("E")
                for label, sess in (("baseline", base_sess), ("candidate", cand_sess)):
                    sess.wait(
                        ["[E Failed/interrupted runs"],
                        label=f"classic pair {label} {cols}x{rows} E active",
                    )
                    sess.settle(quiet=0.18)
                e_raw, e_norm = snap("classic")
                for sess in (base_sess, cand_sess):
                    sess.key("E")
                for label, sess in (("baseline", base_sess), ("candidate", cand_sess)):
                    sess.wait(
                        ["command center", meta["live"]["title"], "State"],
                        absent=["[E Failed/interrupted runs"],
                        label=f"classic pair {label} {cols}x{rows} E cleared",
                    )
                    sess.settle(quiet=0.18)
                cleared_raw, cleared_norm = snap("classic-cleared")
                attempt_result = {
                    "attempt": attempt,
                    "frames": frames,
                    "raw_equal": all_raw and e_raw and cleared_raw,
                    "normalized_text_equal": all_norm and e_norm and cleared_norm,
                }
                attempts.append(attempt_result)
                if attempt_result["raw_equal"]:
                    size_result = {
                        "size": f"{cols}x{rows}",
                        "attempts": attempts,
                        "identical": True,
                        "frames": frames,
                    }
                    break
                if not attempt_result["normalized_text_equal"]:
                    size_result = {
                        "size": f"{cols}x{rows}",
                        "attempts": attempts,
                        "identical": False,
                        "reason": "non_time_text_or_render_mismatch",
                        "frames": frames,
                    }
                    break
                # Only relative-age drift occurred; retry in a fresh clock window.
                size_result = {
                    "size": f"{cols}x{rows}",
                    "attempts": attempts,
                    "identical": False,
                    "reason": "relative_age_clock_boundary",
                    "frames": frames,
                }
            finally:
                base_sess.close()
                cand_sess.close()
        pair["sizes"][f"{cols}x{rows}"] = size_result
        if size_result is None:
            raise RuntimeError(f"classic pair capture failed at {cols}x{rows}")
    pair["all_identical"] = all(
        item is not None and item.get("identical", False)
        for item in pair["sizes"].values()
    )
    out = review_root / f"{arm}-classic-pair.json"
    out.write_text(json.dumps(pair, indent=2, default=str))
    print(f"[ux32-review] wrote {out} all_identical={pair['all_identical']}")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arm", default="baseline")
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--review-root", type=Path, required=True)
    parser.add_argument("--fixtures", default=None)
    parser.add_argument("--now", default=None, help="fixed ISO timestamp for fixtures")
    parser.add_argument(
        "--scenarios",
        nargs="+",
        default=SCENARIOS,
        choices=SCENARIOS,
        help="scenario ids to capture",
    )
    parser.add_argument(
        "--sizes",
        nargs="+",
        default=["all"],
        help="80x24 120x36 60x18 160x48 or all",
    )
    parser.add_argument(
        "--failure-action-key",
        default=None,
        help="primary action key on known-failure Overview (e.g. Enter or a char)",
    )
    parser.add_argument(
        "--worklog-inspect-key",
        default=None,
        help="primary action key in Work log (e.g. Enter)",
    )
    parser.add_argument(
        "--worklog-findings-key",
        default=None,
        help="Findings navigation key from Work log (e.g. 7) to capture retained diagnostics",
    )
    parser.add_argument(
        "--pair-baseline-bin-dir",
        type=Path,
        default=None,
        help="capture Classic baseline+candidate pair in the same age-stable window",
    )
    parser.add_argument(
        "--no-save",
        action="store_true",
        help="run without writing frames (unused; kept for explicit safety)",
    )
    args = parser.parse_args()
    if args.no_save:
        parser.error("review harness always saves under --review-root")

    fixture_path = find_fixture_module(args.fixtures)
    fixtures_module = load_fixtures(fixture_path)
    now = datetime.fromisoformat(args.now) if args.now else None
    if now is not None and now.tzinfo is None:
        now = now.replace(tzinfo=UTC)
    sizes = select_sizes(args.sizes)
    args.review_root.mkdir(parents=True, exist_ok=True)
    if args.pair_baseline_bin_dir is not None:
        if args.scenarios != ["classic"]:
            parser.error("--pair-baseline-bin-dir requires --scenarios classic")
        return capture_classic_pair(
            arm=args.arm,
            baseline_bin_dir=args.pair_baseline_bin_dir,
            candidate_bin_dir=args.bin_dir,
            fixtures_module=fixtures_module,
            fixture_path=fixture_path,
            review_root=args.review_root,
            sizes=sizes,
            now=now,
        )
    runner = Runner(
        arm=args.arm,
        bin_dir=args.bin_dir,
        fixtures_module=fixtures_module,
        fixture_path=fixture_path,
        review_root=args.review_root,
        now=now,
    )
    dispatch = {
        "overview": lambda: runner.capture_overview(sizes),
        "overview-failure": lambda: runner.capture_overview_failure(
            sizes, args.failure_action_key
        ),
        "classic": lambda: runner.capture_classic(sizes),
        "work-log": lambda: runner.capture_work_log(
            sizes, args.worklog_inspect_key, args.worklog_findings_key
        ),
    }
    for scenario in args.scenarios:
        print(f"[ux32-review] capturing {args.arm} scenario {scenario} ...", flush=True)
        entry = dispatch[scenario]()
        entry["captured_at"] = datetime.now(UTC).isoformat()
        entry["capture_anchor"] = (
            runner.manifest["anchor_now"] if now is not None else None
        )
        entry["fixture_module_sha256"] = sha256_file(fixture_path)
        runner.manifest["scenarios"][scenario] = entry
    manifest_path = args.review_root / f"{args.arm}-manifest.json"
    if manifest_path.exists():
        try:
            existing = json.loads(manifest_path.read_text())
        except Exception:
            existing = None
        if isinstance(existing, dict) and existing.get("arm") == args.arm:
            previous_scenarios = dict(existing.get("scenarios", {}))
            previous_scenarios.update(runner.manifest["scenarios"])
            existing["updated_at"] = datetime.now(UTC).isoformat()
            existing["binary"] = runner.manifest["binary"]
            existing["fixture_module"] = runner.manifest["fixture_module"]
            existing["scenarios"] = previous_scenarios
            existing["last_capture"] = {
                "completed_at": existing["updated_at"],
                "scenarios": list(args.scenarios),
                "anchor_now": runner.manifest["anchor_now"],
                "fixture_module": runner.manifest["fixture_module"],
            }
            if now is not None:
                existing["anchor_now"] = runner.manifest["anchor_now"]
            runner.manifest = existing
    manifest_path.write_text(json.dumps(runner.manifest, indent=2, default=str))
    print(f"[ux32-review] wrote {manifest_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
