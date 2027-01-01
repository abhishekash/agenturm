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
            "SELECT source_id, event_id, revision, session_id, worker_id, turn_id, operation_id, "
            "observed_at_unix_ns, kind_json FROM agenturm_observations "
            "ORDER BY observed_at_unix_ns, event_id"
        ):
            source, event_id, revision, session, worker, turn, operation, at, kind_json = row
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
                        "revision": revision,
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
                    "revision": revision,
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


def squash_text(text: str) -> str:
    return "".join(text.split())


def selected_row_text(text: str) -> str | None:
    for line in text.splitlines():
        if "›" in line:
            return line.strip()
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
    def capture_overview(self, sizes, action_key: str | None = None, worker_check: bool = False):
        f, meta = self.fixture("overview")
        index = collect_observation_index(
            f, markers=[meta["earlier_failure_marker"], "ux32-overview-edit"]
        )
        marker_rows = index.get("markers", {}).get(meta["earlier_failure_marker"], [])
        failed_obs = next(
            (
                row
                for row in marker_rows
                if row["kind"] == "tool"
                and isinstance(row.get("raw_kind"), dict)
                and row["raw_kind"].get("result") == "failed"
            ),
            marker_rows[0] if marker_rows else None,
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
                "expected_failed_observation": failed_obs,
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
                        "roster_frame": frame_roster,
                    }
                ]
                if action_key is not None:
                    key = decode_key(action_key)
                    session.key(key)
                    session.wait(
                        ["Work log", "Selected operation"],
                        absent=["Next action"],
                        label=f"overview {cols}x{rows} action destination",
                    )
                    session.settle()
                    opened = self._save_frame(
                        session, "overview", "overview-open", cols, rows
                    )
                    # Open the selected operation detail so the full exact
                    # references fit at 80x24 as well as larger sizes.
                    session.key("\r")
                    session.wait(
                        ["Selected operation", "↑↓ scroll"],
                        absent=["Time"],
                        label=f"overview {cols}x{rows} action detail",
                    )
                    session.settle()
                    detail = self._save_frame(
                        session, "overview", "overview-open-detail", cols, rows
                    )
                    open_text = Path(detail["text"]).read_text()
                    sq = squash_text(open_text)
                    selected = selected_row_text(
                        Path(opened["text"]).read_text()
                    )
                    verification = {
                        "source_visible": meta["source"] in sq,
                        "session_visible": meta["session"] in sq,
                        "operation_visible": (
                            bool(failed_obs and failed_obs.get("operation"))
                            and failed_obs["operation"] in sq
                        ),
                        "invocation_event_visible": (
                            bool(failed_obs and failed_obs.get("event_id"))
                            and failed_obs["event_id"] in sq
                        ),
                        "revision_zero_visible": "revision0" in sq,
                        "selected_row_text": selected,
                        "selected_row_is_failed_shell": bool(
                            selected
                            and "Shell command" in selected
                            and "Failed" in selected
                        ),
                        "expected": {
                            "source": meta["source"],
                            "session": meta["session"],
                            "worker": None,
                            "turn": failed_obs.get("turn") if failed_obs else None,
                            "operation": failed_obs.get("operation") if failed_obs else None,
                            "event_id": failed_obs.get("event_id") if failed_obs else None,
                            "revision": failed_obs.get("revision") if failed_obs else None,
                        },
                    }
                    action_action = {
                        "name": "overview-primary-action",
                        "key": display_key(action_key),
                        "from": "Overview",
                        "destination": {
                            "screen": "Session Work log / Selected operation",
                            "source": meta["source"],
                            "session": meta["session"],
                            "worker": None,
                            "turn": failed_obs.get("turn") if failed_obs else None,
                            "operation": failed_obs.get("operation") if failed_obs else None,
                            "event_id": failed_obs.get("event_id") if failed_obs else None,
                            "revision": failed_obs.get("revision") if failed_obs else None,
                        },
                        "frame": opened,
                        "detail_frame": detail,
                        "detail_key": "Enter",
                        "rendered_verification": verification,
                        "pressed_key_hex": key.encode("utf-8").hex(),
                    }
                    session.key("\x1b")
                    session.wait(
                        ["Work log", "Time"],
                        absent=["↑↓ scroll"],
                        label=f"overview {cols}x{rows} detail back to work log",
                    )
                    session.settle()
                    session.key("\x1b")
                    session.wait(
                        ["Overview", meta["title"], "Next action", "Action"],
                        absent=["Time"],
                        label=f"overview {cols}x{rows} action back overview",
                    )
                    session.settle()
                    opened_back = self._save_frame(
                        session, "overview", "overview-open-back", cols, rows
                    )
                    action_action["back"] = {
                        "key": "Escape (detail -> Work log -> Overview)",
                        "restored": "Overview (Action row and lead restored)",
                        "frame": opened_back,
                    }
                    actions.append(action_action)
                session.key("\x1b")
                session.wait(
                    ["command center", meta["title"], "State"],
                    absent=["Session overview"],
                    label=f"overview {cols}x{rows} back roster",
                )
                session.settle()
                back = self._save_frame(session, "overview", "back", cols, rows)
                back_text = Path(back["text"]).read_text()
                actions[0]["back"] = {
                    "key": "Escape",
                    "restored": "Classic Agents roster",
                    "selected_row": selected_row_text(back_text),
                    "selection_restored": bool(
                        selected_row_text(back_text)
                        and meta["title"] in selected_row_text(back_text)
                    ),
                    "frame": back,
                }
                if worker_check and (cols, rows) in SIZES_PRIMARY:
                    selected_worker = False
                    for _ in range(3):
                        selected_line = selected_row_text(session.text()) or ""
                        if "worker" in selected_line.lower():
                            selected_worker = True
                            break
                        session.key("\x1b[B")
                        session.settle()
                    if not selected_worker:
                        raise RuntimeError("could not select worker row for no-action check")
                    session.key("\r")
                    session.wait(
                        ["Overview", "Pi worker"],
                        absent=["Loading session evidence", "Loading Overview…"],
                        label=f"overview {cols}x{rows} worker overview",
                    )
                    session.settle()
                    worker_frame = self._save_frame(
                        session, "overview", "worker-overview", cols, rows
                    )
                    worker_text = Path(worker_frame["text"]).read_text()
                    action_row = any(
                        line.strip().startswith("Action") for line in worker_text.splitlines()
                    )
                    worker_action = {
                        "name": "overview-worker-no-action-check",
                        "from": "Classic Agents roster",
                        "selection": {
                            "source": meta.get("worker_source"),
                            "session": meta.get("worker_session"),
                            "worker": meta.get("worker_id"),
                        },
                        "key": "Enter",
                        "destination": {
                            "screen": "Worker Session Overview",
                            "title": "Pi worker",
                        },
                        "action_row_present": action_row,
                        "frame": worker_frame,
                    }
                    session.key("\r")
                    session.pump(0.45)
                    session.settle()
                    worker_enter = self._save_frame(
                        session, "overview", "worker-overview-enter", cols, rows
                    )
                    enter_text = Path(worker_enter["text"]).read_text()
                    worker_action["enter_result"] = {
                        "key": "Enter",
                        "stayed_on_overview": "Next action" in enter_text
                        and "Action" in enter_text,
                        "local_message_visible": "stayed on Overview" in enter_text,
                        "navigated": "Work log" in enter_text
                        and "Selected operation" in enter_text,
                        "frame": worker_enter,
                    }
                    actions.append(worker_action)
                    for _ in range(3):
                        if "Agenturm command center" in session.text():
                            break
                        session.key("\x1b")
                        session.settle()
                    if "Agenturm command center" not in session.text():
                        raise RuntimeError("did not return to roster after worker check")
                return actions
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
        tool_rows = [
            row
            for row in index["observations"]
            if row["kind"] == "tool"
            and row["source"] == meta["source"]
            and row["session"] == meta["session"]
            and row["operation"] == meta["native_operation"]
        ]
        failed_ev = next(
            (
                row
                for row in reversed(tool_rows)
                if isinstance(row.get("raw_kind"), dict)
                and row["raw_kind"].get("result") == "failed"
            ),
            None,
        )
        started_ev = next(
            (
                row
                for row in tool_rows
                if isinstance(row.get("raw_kind"), dict)
                and row["raw_kind"].get("result") == "started"
            ),
            None,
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
                "expected_failed_observation": failed_ev,
                "started_observation": started_ev,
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
                    session.wait(
                        ["Work log", "Selected operation"],
                        absent=["Next action"],
                        label=f"overview-failure {cols}x{rows} evidence destination",
                    )
                    session.settle()
                    opened = self._save_frame(
                        session,
                        "overview-failure",
                        "evidence-open",
                        cols,
                        rows,
                    )
                    session.key("\r")
                    session.wait(
                        ["Selected operation", "↑↓ scroll"],
                        absent=["Time"],
                        label=f"overview-failure {cols}x{rows} evidence detail",
                    )
                    session.settle()
                    detail = self._save_frame(
                        session,
                        "overview-failure",
                        "evidence-detail",
                        cols,
                        rows,
                    )
                    open_text = Path(detail["text"]).read_text()
                    sq = squash_text(open_text)
                    selected = selected_row_text(Path(opened["text"]).read_text())
                    verification = {
                        "source_visible": meta["source"] in sq,
                        "session_visible": meta["session"] in sq,
                        "turn_request_visible": meta["expected"]["turn_request"] in sq,
                        "operation_visible": meta["native_operation"] in sq,
                        "failed_result_event_visible": bool(
                            failed_ev and failed_ev.get("event_id") in sq
                        ),
                        "started_event_visible": bool(
                            started_ev and started_ev.get("event_id") in sq
                        ),
                        "revision_zero_visible": "revision0" in sq,
                        "selected_row_text": selected,
                        "selected_row_is_failed": bool(selected and "Failed" in selected),
                        "selected_row_is_started": bool(selected and "Started" in selected),
                        "expected_failed": {
                            "source": meta["source"],
                            "session": meta["session"],
                            "worker": None,
                            "turn": failed_ev.get("turn") if failed_ev else None,
                            "operation": meta["native_operation"],
                            "event_id": failed_ev.get("event_id") if failed_ev else None,
                            "revision": failed_ev.get("revision") if failed_ev else None,
                        },
                        "started_observation": {
                            "source": started_ev.get("source") if started_ev else None,
                            "session": started_ev.get("session") if started_ev else None,
                            "turn": started_ev.get("turn") if started_ev else None,
                            "operation": started_ev.get("operation") if started_ev else None,
                            "event_id": started_ev.get("event_id") if started_ev else None,
                            "revision": started_ev.get("revision") if started_ev else None,
                        },
                    }
                    action_record = {
                        "name": meta["native_operation"],
                        "key": display_key(action_key),
                        "from": "Overview",
                        "destination": {
                            "screen": "Session Work log / Selected operation",
                            "source": meta["source"],
                            "session": meta["session"],
                            "worker": None,
                            "operation": meta["native_operation"],
                            "failed_result_event": failed_ev.get("event_id")
                            if failed_ev
                            else None,
                            "started_event": started_ev.get("event_id")
                            if started_ev
                            else None,
                        },
                        "frame": opened,
                        "detail_frame": detail,
                        "detail_key": "Enter",
                        "rendered_verification": verification,
                        "pressed_key_hex": key.encode("utf-8").hex(),
                    }
                    session.key("\x1b")
                    session.wait(
                        ["Work log", "Time"],
                        absent=["↑↓ scroll"],
                        label=f"overview-failure {cols}x{rows} detail back work log",
                    )
                    session.settle()
                    session.key("\x1b")
                    session.wait(
                        ["Overview", meta["title"], "Next action", "Action"],
                        absent=["Time"],
                        label=f"overview-failure {cols}x{rows} back overview",
                    )
                    session.settle()
                    back = self._save_frame(
                        session, "overview-failure", "evidence-back", cols, rows
                    )
                    action_record["back"] = {
                        "key": "Escape (detail -> Work log -> Overview)",
                        "restored": "Overview",
                        "frame": back,
                    }
                    actions.append(action_record)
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
                        "revision": row["revision"],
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
                default_text = Path(frame["text"]).read_text()
                has_group = bool(re.search(r"\d+×", default_text))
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
                    session.wait(
                        ["Selected operation", "Recorded result", "↑↓ scroll"],
                        label=f"work-log {cols}x{rows} failure detail",
                    )
                    session.settle()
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
                    session.wait(
                        ["Work log", "Time"],
                        absent=["↑↓ scroll"],
                        label=f"work-log {cols}x{rows} detail back",
                    )
                    session.settle()
                    back = self._save_frame(
                        session, "work-log", "work-log-back", cols, rows
                    )
                    actions[-1]["back"] = {
                        "key": "Escape",
                        "restored": "Workspace Work log",
                        "frame": back,
                    }
                if has_group and (cols, rows) in SIZES_PRIMARY:
                    # Move from the selected failure row to the repeated-success group.
                    selected_group = False
                    for _ in range(4):
                        line = selected_row_text(session.text()) or ""
                        if "×" in line:
                            selected_group = True
                            break
                        session.key("\x1b[A")
                        session.settle()
                    if not selected_group:
                        raise RuntimeError("could not select grouped work-log row")
                    session.wait(
                        ["First", "Record 1"],
                        label=f"work-log {cols}x{rows} group selected",
                    )
                    session.settle()
                    group_selected = self._save_frame(
                        session, "work-log", "work-log-group-selected", cols, rows
                    )
                    group_text = Path(group_selected["text"]).read_text()
                    group_label_match = re.search(r"\d+×\s+[A-Za-z0-9_.-]+", group_text)
                    time_range_match = re.search(
                        r"\d{2}:\d{2}:\d{2}–\d{2}:\d{2}:\d{2}", group_text
                    )
                    records_selected = [
                        line.strip()
                        for line in group_text.splitlines()
                        if "Record " in line
                    ]
                    group_actions = {
                        "name": "work-log-group-select",
                        "keys": ["Up", "Up"],
                        "from": "Workspace Work log default failure selection",
                        "destination": {
                            "screen": "Work log repeated-success group",
                            "group_label": group_label_match.group(0)
                            if group_label_match
                            else None,
                            "time_range": time_range_match.group(0)
                            if time_range_match
                            else None,
                            "selected_row_text": selected_row_text(group_text),
                            "records": records_selected,
                        },
                        "frame": group_selected,
                    }
                    actions.append(group_actions)
                    session.key("\r")
                    session.wait(
                        ["Selected operation", "Record 1", "Record 3"],
                        absent=["Time"],
                        label=f"work-log {cols}x{rows} group expanded",
                    )
                    session.settle()
                    expanded = self._save_frame(
                        session, "work-log", "work-log-group-expanded", cols, rows
                    )
                    expanded_text = Path(expanded["text"]).read_text()
                    expanded_records = [
                        line.strip()
                        for line in expanded_text.splitlines()
                        if "Record " in line
                    ]
                    group_actions["expansion"] = {
                        "key": "Enter",
                        "frame": expanded,
                        "records": expanded_records,
                        "record_count": len(expanded_records),
                        "has_first_last": "First" in expanded_text
                        and "Last" in expanded_text,
                        "has_pytest_records": "pytest" in expanded_text and len(expanded_records) == 3,
                    }
                    # References on the expanded group screen expose every exact record.
                    session.key("#")
                    session.wait(
                        ["References shown"],
                        label=f"work-log {cols}x{rows} expanded group references",
                    )
                    session.settle()
                    expanded_refs = self._save_frame(
                        session, "work-log", "work-log-group-expanded-refs", cols, rows
                    )
                    group_actions["expansion"]["references"] = {
                        "key": "#",
                        "frame": expanded_refs,
                        "references_shown": "References shown" in Path(expanded_refs["text"]).read_text(),
                    }
                    session.key("#")
                    session.settle()
                    session.key("\x1b")
                    session.wait(
                        ["Work log", "Time", "First", "Record 1"],
                        absent=["↑↓ scroll"],
                        label=f"work-log {cols}x{rows} group back",
                    )
                    session.settle()
                    group_back = self._save_frame(
                        session, "work-log", "work-log-group-back", cols, rows
                    )
                    back_text = Path(group_back["text"]).read_text()
                    group_actions["back"] = {
                        "key": "Escape",
                        "restored": "Work log group selected (All filter)",
                        "frame": group_back,
                        "selected_row_text": selected_row_text(back_text),
                        "same_group_selected": "×" in (selected_row_text(back_text) or ""),
                    }
                    # References on the group row.
                    session.key("#")
                    session.wait(
                        ["references shown"],
                        label=f"work-log {cols}x{rows} group references",
                    )
                    session.settle()
                    refs = self._save_frame(
                        session, "work-log", "work-log-group-refs", cols, rows
                    )
                    group_actions["references"] = {
                        "key": "#",
                        "frame": refs,
                        "message": "Work log references shown",
                    }
                    session.key("#")
                    session.settle()
                    # Worker scope cycle.
                    session.key("W")
                    session.pump(0.3)
                    session.settle()
                    worker_frame = self._save_frame(
                        session, "work-log", "work-log-group-worker", cols, rows
                    )
                    worker_text = Path(worker_frame["text"]).read_text()
                    group_actions["worker"] = {
                        "key": "W",
                        "frame": worker_frame,
                        "status_lines": [
                            line.strip()
                            for line in worker_text.splitlines()
                            if line.strip().startswith("Work log worker")
                        ],
                    }
                    # Filter cycle: All -> Changes -> Commands -> Failures -> Requests.
                    filter_actions = []
                    for token, name in [
                        ("Work log · Changes · loaded actions only", "changes"),
                        ("Work log · Commands · loaded actions only", "commands"),
                        ("Work log · Failures · loaded actions only", "failures"),
                        ("Work log · Requests · loaded actions only", "requests"),
                    ]:
                        session.key("f")
                        session.wait(
                            [token],
                            label=f"work-log {cols}x{rows} filter {name}",
                        )
                        session.settle()
                        fframe = self._save_frame(
                            session, "work-log", f"work-log-filter-{name}", cols, rows
                        )
                        ftext = Path(fframe["text"]).read_text()
                        filter_actions.append(
                            {
                                "key": "f",
                                "filter": name,
                                "frame": fframe,
                                "selected_row_text": selected_row_text(ftext),
                                "group_visible": "× pytest" in ftext,
                                "failure_visible": "cargo test" in ftext
                                and "Failed" in ftext,
                                "status_visible": token in ftext.replace("  ", " ")
                                or token in " ".join(ftext.split()),
                            }
                        )
                    group_actions["filters"] = filter_actions
                    # Escape clears the active filter and should return to All.
                    session.key("\x1b")
                    session.wait(
                        ["3× pytest", "cargo build"],
                        label=f"work-log {cols}x{rows} filter cleared",
                    )
                    session.settle()
                    cleared = self._save_frame(
                        session, "work-log", "work-log-filter-esc", cols, rows
                    )
                    cleared_text = Path(cleared["text"]).read_text()
                    group_actions["filter_escape"] = {
                        "key": "Escape",
                        "frame": cleared,
                        "selected_row_text": selected_row_text(cleared_text),
                        "all_rows_visible": all(
                            token in cleared_text
                            for token in ["User request", "3× pytest", "cargo build", "cargo test"]
                        ),
                        "stale_filter_status": [
                            line.strip()
                            for line in cleared_text.splitlines()
                            if "Work log ·" in line
                        ],
                        "same_group_selected": "×" in (selected_row_text(cleared_text) or ""),
                    }
                # Escape from Work log list returns to the Classic roster.
                session.key("\x1b")
                session.wait(
                    ["Agenturm command center", "State"],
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
                    "selected_row_text": selected_row_text(
                        Path(roster_back["text"]).read_text()
                    ),
                }
                if (cols, rows) in SIZES_PRIMARY:
                    session.key("2")
                    session.wait(
                        ["Work log"],
                        absent=["Agenturm command center"],
                        label=f"work-log {cols}x{rows} reopen work log",
                    )
                    session.settle()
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
                # Attention and To-review shortcut filters, matched in the same window.
                for sess in (base_sess, cand_sess):
                    sess.key("!")
                for label, sess in (("baseline", base_sess), ("candidate", cand_sess)):
                    sess.wait(["[Attention 23]"], label=f"classic pair {label} {cols}x{rows} attention")
                    sess.settle(quiet=0.15)
                att_raw, att_norm = snap("classic-attention")
                for sess in (base_sess, cand_sess):
                    sess.key("a")
                for label, sess in (("baseline", base_sess), ("candidate", cand_sess)):
                    sess.wait(["[All 23]"], label=f"classic pair {label} {cols}x{rows} reset all")
                    sess.settle(quiet=0.15)
                for sess in (base_sess, cand_sess):
                    sess.key("Y")
                for label, sess in (("baseline", base_sess), ("candidate", cand_sess)):
                    sess.wait(["[To review 22]"], label=f"classic pair {label} {cols}x{rows} to review")
                    sess.settle(quiet=0.15)
                review_raw, review_norm = snap("classic-to-review")
                attempt_result = {
                    "attempt": attempt,
                    "frames": frames,
                    "raw_equal": all_raw and e_raw and cleared_raw and att_raw and review_raw,
                    "normalized_text_equal": all_norm
                    and e_norm
                    and cleared_norm
                    and att_norm
                    and review_norm,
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


def _send_and_time(
    session: VteSession,
    key: str,
    present: list[str],
    absent: list[str] | None = None,
    timeout: float = 12.0,
) -> dict:
    absent = absent or []
    payload = key.encode("utf-8")
    t0 = time.perf_counter()
    session.term.feed_child(payload)
    t_write = time.perf_counter()
    deadline = t0 + timeout
    while True:
        while session.Gtk.events_pending():
            session.Gtk.main_iteration_do(False)
        text = session.text()
        if all(token in text for token in present) and not any(
            token in text for token in absent
        ):
            end = time.perf_counter()
            return {
                "total_ms": round((end - t0) * 1000.0, 3),
                "key_write_ms": round((t_write - t0) * 1000.0, 3),
                "detect_ms": round((end - t_write) * 1000.0, 3),
            }
        if time.perf_counter() >= deadline:
            raise TimeoutError(
                f"timing target {present!r} absent {absent!r}\n--- screen ---\n{text}"
            )
        time.sleep(0.001)


def _calibrate_driver(session: VteSession, iterations: int = 120) -> dict:
    samples = []
    for _ in range(iterations):
        t0 = time.perf_counter()
        while session.Gtk.events_pending():
            session.Gtk.main_iteration_do(False)
        session.text()
        time.sleep(0.001)
        samples.append((time.perf_counter() - t0) * 1000.0)
    samples.sort()

    def pct(p: float) -> float:
        return round(samples[min(len(samples) - 1, int(len(samples) * p))], 3)

    return {
        "iterations": iterations,
        "poll_loop_overhead_ms_median": round(samples[len(samples) // 2], 3),
        "poll_loop_overhead_ms_p95": pct(0.95),
        "poll_sleep_ms": 1.0,
        "text_read_included": True,
    }


def _summarize_samples(samples: list[float]) -> dict:
    ordered = sorted(samples)
    return {
        "samples_ms": [round(v, 3) for v in samples],
        "median_ms": round(ordered[len(ordered) // 2], 3),
        "min_ms": round(ordered[0], 3),
        "max_ms": round(ordered[-1], 3),
        "range_ms": [round(ordered[0], 3), round(ordered[-1], 3)],
    }


def run_timings(
    *,
    arm: str,
    bin_dir: Path,
    fixtures_module,
    fixture_path: Path,
    review_root: Path,
    now: datetime | None,
) -> int:
    """Measure one cold + five warm automated key-to-useful-frame samples."""
    anchor = now or datetime.now(UTC)
    fixture_root = Path(
        os.environ.get("UX32_FIXTURE_ROOT", "/tmp/opencode/ux32-review-fixtures")
    ) / "timing"
    if fixture_root.exists():
        shutil.rmtree(fixture_root)
    fixture_root.mkdir(parents=True)
    canary = getattr(fixtures_module, "CANARY", "fixture-payload-not-for-display")
    report = {
        "role": "H",
        "arm": arm,
        "kind": "automated_vte_key_to_useful_frame_timings",
        "is_human_result": False,
        "note": (
            "Automated offscreen VTE key-to-visible-text timings at 120x36. "
            "Not human response/task timings. Driver overhead is the measured "
            "1 ms polling loop + text read + key write; both are reported."
        ),
        "created_at": datetime.now(UTC).isoformat(),
        "anchor_now": anchor.isoformat(),
        "candidate_binary": {
            "path": str(bin_dir / "agenturm"),
            "sha256": sha256_file(bin_dir / "agenturm"),
        },
        "fixture_module": {
            "path": str(fixture_path),
            "sha256": sha256_file(fixture_path),
        },
        "viewport": "120x36",
        "driver": {
            "type": "offscreen_linux_vte_python",
            "sleep_quantum_ms": 1.0,
            "text_extraction": "Vte.Terminal.get_text_format(TEXT)",
        },
        "scenarios": {},
    }
    cols, rows = 120, 36

    def measure_block(
        session: VteSession,
        key: str,
        present: list[str],
        absent: list[str] | None,
        *,
        back_key: str,
        back_wait_present: list[str],
        back_wait_absent: list[str] | None,
        warm_cycles: int = 5,
        prepare=None,
    ) -> dict:
        samples = [_send_and_time(session, key, present, absent)]
        for _ in range(warm_cycles):
            session.key(back_key)
            session.wait(back_wait_present, absent=back_wait_absent or [])
            session.settle(quiet=0.08, timeout=0.6)
            if prepare is not None:
                prepare(session)
            samples.append(_send_and_time(session, key, present, absent))
        cold = samples[0]["total_ms"]
        warm = [sample["total_ms"] for sample in samples[1:]]
        return {
            "cold_ms": round(cold, 3),
            "cold_sample": samples[0],
            "warm": _summarize_samples(warm),
            "warm_samples_detail": samples[1:],
            "key": "Enter" if key == "\r" else key,
            "useful_frame_tokens": present,
            "useful_frame_absent_tokens": absent or [],
        }

    # Overview key-to-useful-frame.
    ov_dir = fixture_root / "overview"
    ov_dir.mkdir()
    ov_f, ov_meta = fixtures_module.build_overview(ov_dir, bin_dir, now=anchor)
    session = VteSession(bin_dir / "agenturm", ov_f.home, ov_f.db, cols, rows)
    session.private_sentinels = [canary]
    try:
        session.wait(
            ["command center", ov_meta["title"], "State"],
            label="timing overview roster",
        )
        session.settle(quiet=0.1, timeout=0.6)
        overview = measure_block(
            session,
            "\r",
            ["Next action", "Open exact evidence"],
            ["Loading session evidence"],
            back_key="\x1b",
            back_wait_present=["command center", ov_meta["title"], "State"],
            back_wait_absent=["Session overview"],
            prepare=lambda s: s.settle(quiet=0.08, timeout=0.5),
        )
        overview["driver_calibration"] = _calibrate_driver(session)
        report["scenarios"]["overview"] = overview
    finally:
        session.close()

    # Work log / Activity key-to-useful-frame and group expansion.
    wl_dir = fixture_root / "work-log"
    wl_dir.mkdir()
    wl_f, wl_meta = fixtures_module.build_work_log(wl_dir, bin_dir, now=anchor)
    session = VteSession(bin_dir / "agenturm", wl_f.home, wl_f.db, cols, rows)
    session.private_sentinels = [canary]
    try:
        session.wait(
            ["command center", wl_meta["title"], "State"],
            label="timing work-log roster",
        )
        session.settle(quiet=0.1, timeout=0.6)
        worklog = measure_block(
            session,
            "2",
            ["Work log", "3× pytest", "cargo build", "cargo test"],
            ["Agenturm command center"],
            back_key="\x1b",
            back_wait_present=["command center", wl_meta["title"], "State"],
            back_wait_absent=["Selected operation"],
            prepare=lambda s: s.settle(quiet=0.08, timeout=0.5),
        )
        # Select the repeated-success group outside the measured interval.
        for _ in range(4):
            line = selected_row_text(session.text()) or ""
            if "×" in line:
                break
            session.key("\x1b[A")
            session.settle()
        session.wait(["First", "Record 1"], label="timing group selected")
        session.settle(quiet=0.08, timeout=0.5)
        expansion = measure_block(
            session,
            "\r",
            ["Selected operation", "↑↓ scroll", "Record 3"],
            ["Time"],
            back_key="\x1b",
            back_wait_present=["Work log", "Time", "First", "Record 1"],
            back_wait_absent=["↑↓ scroll"],
            prepare=lambda s: s.settle(quiet=0.08, timeout=0.5),
        )
        worklog["driver_calibration"] = _calibrate_driver(session)
        report["scenarios"]["work_log_activity"] = worklog
        report["scenarios"]["group_expansion"] = expansion
    finally:
        session.close()

    # Failure navigation key-to-useful-frame.
    fail_dir = fixture_root / "overview-failure"
    fail_dir.mkdir()
    fail_f, fail_meta = fixtures_module.build_overview_failure(
        fail_dir, bin_dir, now=anchor
    )
    session = VteSession(bin_dir / "agenturm", fail_f.home, fail_f.db, cols, rows)
    session.private_sentinels = [canary]
    try:
        session.wait(
            ["command center", fail_meta["title"], "State"],
            label="timing failure roster",
        )
        session.settle(quiet=0.1, timeout=0.6)
        session.key("\r")
        session.wait(
            ["Overview", fail_meta["title"], "Next action", "Action"],
            absent=["Loading session evidence"],
            label="timing failure overview",
        )
        session.settle(quiet=0.08, timeout=0.5)
        failure = measure_block(
            session,
            "\r",
            ["Work log", "Selected operation", "Invocation"],
            ["Next action"],
            back_key="\x1b",
            back_wait_present=["Overview", fail_meta["title"], "Next action", "Action"],
            back_wait_absent=["Selected operation"],
            prepare=lambda s: s.settle(quiet=0.08, timeout=0.5),
        )
        failure["driver_calibration"] = _calibrate_driver(session)
        report["scenarios"]["failure_navigation"] = failure
    finally:
        session.close()

    out = review_root / f"{arm}-timings.json"
    out.write_text(json.dumps(report, indent=2, default=str))
    print(f"[ux32-review] wrote {out}")
    for name, block in report["scenarios"].items():
        print(
            f"[ux32-timing] {name}: cold={block['cold_ms']:.3f}ms "
            f"warm_median={block['warm']['median_ms']:.3f}ms "
            f"range={block['warm']['range_ms']}"
        )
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
        "--overview-action-key",
        default=None,
        help="primary contextual action key on Overview (e.g. Enter)",
    )
    parser.add_argument(
        "--overview-worker-check",
        action="store_true",
        help="also check the delegated worker Overview with/without an Action row",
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
        "--timings",
        action="store_true",
        help="measure one cold + five warm automated VTE key-to-useful-frame timings",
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
    if args.timings:
        return run_timings(
            arm=args.arm,
            bin_dir=args.bin_dir.resolve(),
            fixtures_module=fixtures_module,
            fixture_path=fixture_path,
            review_root=args.review_root,
            now=now,
        )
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
        "overview": lambda: runner.capture_overview(
            sizes, args.overview_action_key, args.overview_worker_check
        ),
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
