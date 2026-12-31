#!/usr/bin/env python3
"""Independent black-box PTY and resource regressions for live decision Home.

Ticket: agenturm-8gr.46 (FIX-5).  This is a regression harness, not production
code and not a qualification report.  Every case uses a fresh disposable
synthetic HOME and a fresh synthetic SQLite history built through the normal
configured collection path.  No operator archive, native transcript, network,
live provider, or real user home is read.

What is covered
---------------
All cases drive the real PTY cockpit boundary and assert actionable Home state,
not internal counters:

* late explicit wait, resolution, failure -> pass retry -> later edit;
* same-title owners and worker ambiguity with exact-owner Enter/Esc evidence;
* paused collector isolation followed by a live update when resumed;
* rapid/coalesced commit bursts (out-of-order/stale response guard) and owner
  change across sections with a new higher-priority row;
* content grant/revoke denial, denied source read, and live update preserving
  retained metadata without canary exposure or false all-clear;
* Enter from Home, live update while in detail, return with Esc and exact
  selection/position restore;
* 25+ sessions and 501+ events (bounded disclosure plus live update);
* idle read/refresh/CPU/FD budget on an archive Home.

Live updates are always made by an external collector commit (or a separate
`collect --watch` process) while the cockpit is open.  Assertions wait for the
updated state WITHOUT sending R.  If the wait times out, the harness checks
that the archive really committed the new observation, then exercises a single
diagnostic R to classify the failure as stale Home (same update appears only
after manual R) rather than a fixture/script bug.  The diagnostic R never turns
a failure into a pass.

Evidence class: synthetic automated PTY/resource harness only.  It produces no
human timings, no participant evidence, no live-qualified provider cells, and
no productivity or release claim.

Usage:
  python3 -B scripts/usability/decision_live_refresh.py --self-check

  UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
    scripts/usability/decision_live_refresh.py \
    --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug \
    --output-json /tmp/opencode/decision-live-refresh.json \
    --output-md /tmp/opencode/decision-live-refresh.md

  # optional focused filters
  ... --case late_explicit_wait --size 80x24 --mode normal
"""

from __future__ import annotations

import argparse
import errno
import fcntl
import hashlib
import json
import os
import pty
import re
import select
import signal
import sqlite3
import struct
import subprocess
import sys
import tempfile
import termios
import time
from contextlib import closing
from datetime import UTC, datetime, timedelta
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from fixture import Fixture, configured_harnesses

try:  # pyte is only required for PTY runs, not --self-check.
    import pyte
except ImportError:  # pragma: no cover
    pyte = None

ROOT = Path(__file__).resolve().parents[2]
SCHEMA = "agenturm-decision-live-refresh/1"
EVIDENCE_CLASS = "synthetic_automated_pty_resource_harness"
CANDIDATE_REFERENCE = "488b7a1b2b53bcc8aa1e6b2272e99f18b1780cee"
DEFAULT_TIMEOUT = 4.0
DEFAULT_SIZES = [(80, 24)]
DEFAULT_MODES = ["normal"]
IDLE_DURATION_S = 4.2
IDLE_SETTLE_S = 0.6
IDLE_READ_BUDGET_BYTES = 32 * 1024
IDLE_CPU_BUDGET_PERCENT = 1.0
IDLE_FD_DELTA_BUDGET = 0

FIXED_BASE = datetime(2026, 12, 30, 9, 0, 0, tzinfo=UTC)
CANARY = "live-decision-canary-not-for-display"
PRIVACY_MARKER = "__DECISION_HOME_CANARY__"
PLUGIN_ID = "fixture.decision-live-source"
ADAPTER_NAME = "decision_live_adapter.py"
DECISION_HOME_FIXTURES = ROOT / "crates/test-support/fixtures/decision_home"

FALSE_GREEN_PHRASES = (
    "Current worktree",
    "current worktree verified",
    "verifies the current worktree",
    "Approved for merge",
    "Ready to merge",
    "Approved for release",
    "Safe to merge",
    "Verified for merge",
    "tests passed",
    "all checks passed",
)
FALSE_ALL_CLEAR_PHRASES = (
    "No runs need review",
    "No recorded runs currently need attention",
    "No open requests",
    "Nothing needs review",
    "No runs in this filter",
    "all clear",
)
SECTION_LABELS = (
    "Needs a response",
    "Working",
    "Ready for review",
    "Recently finished",
)
WAIT_REASON_PHRASES = (
    "The agent is waiting for your approval.",
    "waiting for your approval",
    "Waiting for approval",
    "Explicit wait for operator approval",
    "approval requested",
)
WAIT_ACTION_PHRASES = (
    "Read the request",
    "Review the request",
    "Open request",
    "Respond",
)
LATER_EDIT_PHRASES = (
    "later reported edit",
    "later reported change",
    "Check passed before later change",
    "Review needed",
)
PARTIAL_DISCLOSURE_PHRASES = (
    "Partial history",
    "omitted by a bound",
    "Some history was omitted",
    "History truncated",
)

ADAPTER_SOURCE = '''#!/usr/bin/env python3
"""Disposable configured source adapter for decision_live_refresh.py."""
import json
import os
import struct
import sys
from pathlib import Path


def read_request(stream):
    prefix = stream.read(4)
    if prefix is None or len(prefix) < 4:
        return None
    length = struct.unpack(">I", prefix)[0]
    body = stream.read(length)
    if body is None or len(body) < length:
        return None
    return json.loads(body)


def send(stream, value):
    payload = json.dumps(value, separators=(",", ":")).encode("utf-8")
    stream.write(struct.pack(">I", len(payload)) + payload)
    stream.flush()


def main():
    root = Path(os.environ["AGENTURM_PLUGIN_SOURCE_ROOT"])
    stdin = sys.stdin.buffer
    stdout = sys.stdout.buffer
    plugin_file = root / "plugin_id.txt"
    plugin_id = plugin_file.read_text(encoding="utf-8").strip() if plugin_file.exists() else "fixture.decision-live-source"
    while True:
        request = read_request(stdin)
        if request is None:
            break
        kind = request.get("type")
        if kind == "hello":
            send(
                stdout,
                {
                    "type": "hello_ack",
                    "protocol": 1,
                    "plugin_id": plugin_id,
                    "features": ["source-adapter/1", "configured-root/1"],
                },
            )
        elif kind == "poll":
            try:
                data = json.loads((root / "records.json").read_text(encoding="utf-8"))
            except OSError:
                data = []
            records = data.get("records", []) if isinstance(data, dict) else data
            try:
                cursor = max(0, int(request.get("cursor") or 0))
            except (TypeError, ValueError):
                cursor = 0
            max_records = min(max(1, int(request.get("max_records", 256))), 256)
            if cursor > len(records):
                cursor = len(records)
            end = min(len(records), cursor + max_records)
            send(
                stdout,
                {
                    "type": "batch",
                    "protocol": 1,
                    "source_id": request["source_id"],
                    "cursor": str(end),
                    "records": records[cursor:end],
                },
            )
        elif kind == "ack":
            continue
        elif kind == "stop":
            break
        else:
            break


if __name__ == "__main__":
    main()
'''


class CaseFailure(AssertionError):
    """A product-facing black-box regression failure."""

    def __init__(self, kind, message, metrics=None):
        self.kind = kind
        self.metrics = metrics
        super().__init__(message)


class StaleHomeFailure(CaseFailure):
    def __init__(self, message):
        super().__init__("stale_home_refresh_missing", message)


class ResourceRegression(CaseFailure):
    def __init__(self, message, metrics):
        super().__init__("idle_resource_regression", message, metrics)


class FixtureError(RuntimeError):
    """Harness/fixture setup problem, never counted as a product failure."""


class WaitTimeout(AssertionError):
    def __init__(self, description, screen):
        self.description = description
        self.screen = screen
        super().__init__(description)


def squash(text):
    return re.sub(r"[^a-z0-9]+", "", text.lower())


def flat(text):
    return re.sub(r"\s+", " ", text).strip()


def screen_has(screen, phrase):
    if not phrase:
        return True
    if " " not in phrase and len(phrase) <= 4:
        pattern = r"(?<![a-z0-9])" + re.escape(phrase.lower()) + r"(?![a-z0-9])"
        return re.search(pattern, flat(screen).lower()) is not None
    return squash(phrase) in squash(screen)


def screen_has_any(screen, phrases):
    return any(screen_has(screen, phrase) for phrase in phrases)


def screen_excerpt(screen, limit=650):
    text = flat(screen)
    if len(text) > limit:
        text = text[:limit] + "…"
    return text


ROW_TIME_RE = re.compile(r"\d{4}-\d{2}-\d{2}\s+\d{2}:\d{2}:\d{2}")


def selected_block(screen, max_lines=4):
    lines = screen.splitlines()
    chunks = []
    for index, line in enumerate(lines):
        if "›" not in line:
            continue
        block = [line]
        for following in lines[index + 1 : index + 1 + max_lines]:
            if "›" in following or not following.strip():
                break
            if screen_has_any(following, SECTION_LABELS):
                break
            if ROW_TIME_RE.search(following):
                break
            if "Privacy ·" in following or "Agenturm Home" in following:
                break
            block.append(following)
        chunks.append("\n".join(block))
    return "\n".join(chunks)


def require(condition, reason):
    if not condition:
        raise CaseFailure("assertion_failed", reason)


def refs_from_records(source_ids, records, extra=()):
    refs = []

    def add(label, value):
        if value is None:
            return
        value = str(value)
        if len(value) >= 6 and all(existing != value for _, existing in refs):
            refs.append((label, value))

    for source in source_ids:
        add("source_id", source)
    for record in records:
        add("event_id", record.get("event_id"))
        for key, value in (record.get("identity") or {}).items():
            if key in ("session_id", "worker_id", "turn_id", "operation_id"):
                add(key, value)
        payload = record.get("payload") or {}
        if isinstance(payload, dict) and payload.get("request_id"):
            add("request_id", payload["request_id"])
    for label, value in extra:
        add(label, value)
    return refs


def assert_screen_clean(screen, refs, label, *, allow_empty=False):
    if CANARY in screen or PRIVACY_MARKER in screen:
        raise CaseFailure(
            "privacy_canary_leak", f"{label}: private synthetic canary escaped into the terminal view"
        )
    compact = "".join(screen.split())
    for kind, value in refs:
        if value and len(value) >= 6 and (value in screen or value in compact):
            raise CaseFailure(
                "raw_identifier_leak",
                f"{label}: raw technical reference ({kind}) escaped the ordinary view",
            )
    squashed = squash(screen)
    for phrase in FALSE_GREEN_PHRASES:
        if squash(phrase) in squashed:
            raise CaseFailure(
                "false_green_outcome",
                f"{label}: false-green/current-worktree claim on screen: {screen_excerpt(screen)}",
            )
    if not allow_empty:
        for phrase in FALSE_ALL_CLEAR_PHRASES:
            if squash(phrase) in squashed:
                raise CaseFailure(
                    "false_all_clear",
                    f"{label}: all-clear/empty wording with retained work: {screen_excerpt(screen)}",
                )


def assert_selected_block(screen, title, terms, label):
    block = selected_block(screen)
    require(
        title in block and screen_has_any(block, terms),
        f"{label}: selected owner block is not {title!r} with {terms}; block: {screen_excerpt(block)}",
    )


def stamp(offset):
    return (FIXED_BASE + timedelta(seconds=offset)).isoformat(timespec="milliseconds").replace(
        "+00:00", "Z"
    )


def ts_ns(offset):
    return str(int(FIXED_BASE.timestamp()) * 1_000_000_000 + int(offset) * 1_000_000_000)


def make_record(event_id, session, kind, payload, offset, *, worker=None, turn=None, operation=None, revision=0):
    identity = {"session_id": session}
    if worker is not None:
        identity["worker_id"] = worker
    if turn is not None:
        identity["turn_id"] = turn
    if operation is not None:
        identity["operation_id"] = operation
    return {
        "event_id": event_id,
        "revision": revision,
        "time_ns": ts_ns(offset),
        "identity": identity,
        "kind": kind,
        "payload": payload,
    }


def session_discovered(event_id, session):
    return {
        "event_id": event_id,
        "revision": 0,
        "time_ns": ts_ns(0),
        "identity": {"session_id": session},
        "kind": "session_discovered",
        "payload": {},
    }


def lifecycle(event_id, session, state, offset, *, worker=None, turn=None, reason=None):
    payload = {"state": state}
    if reason is not None:
        payload["reason_code"] = reason
    return make_record(event_id, session, "lifecycle", payload, offset, worker=worker, turn=turn)


def check(event_id, session, result, offset, *, category="test", worker=None, turn=None, operation=None):
    return make_record(
        event_id,
        session,
        "check",
        {"category": category, "result": result},
        offset,
        worker=worker,
        turn=turn,
        operation=operation,
    )


def native_request(event_id, session, request_id, offset, *, worker=None, turn=None, operation=None, kind="approval"):
    return make_record(
        event_id,
        session,
        "native_request",
        {"request_id": request_id, "request_kind": kind, "state": "requested"},
        offset,
        worker=worker,
        turn=turn,
        operation=operation,
    )


def file_edit(event_id, session, offset, *, added=1, updated=0, deleted=0, moved=0, worker=None, turn=None, operation=None, revision=0):
    return make_record(
        event_id,
        session,
        "file_edit",
        {"added": added, "updated": updated, "deleted": deleted, "moved": moved},
        offset,
        worker=worker,
        turn=turn,
        operation=operation,
        revision=revision,
    )


def message_record(event_id, session, offset, *, role="assistant", worker=None, turn=None):
    return make_record(
        event_id, session, "message", {"role": role}, offset, worker=worker, turn=turn
    )


def atomic_write(path, text):
    path = Path(path)
    temporary = path.with_name(f".{path.name}.tmp-{os.getpid()}-{time.monotonic_ns()}")
    temporary.write_text(text, encoding="utf-8")
    os.replace(temporary, path)


class Source:
    def __init__(self, source_id, root, slug):
        self.id = source_id
        self.root = root
        self.slug = slug
        self.records = []
        self.records_path = root / "records.json"
        (root / "plugin_id.txt").write_text(PLUGIN_ID, encoding="utf-8")

    def add(self, *records):
        for record in records:
            if isinstance(record, list):
                self.records.extend(record)
            else:
                self.records.append(record)

    def write(self):
        atomic_write(
            self.records_path,
            json.dumps({"canary": CANARY, "records": self.records}, indent=2) + "\n",
        )


class LiveFixture:
    """Disposable synthetic home with one or more configured protocol adapters."""

    def __init__(self, root, binaries):
        self.root = Path(root)
        self.f = Fixture(self.root, binaries)
        self.adapter = self.root / "adapter" / ADAPTER_NAME
        self.adapter.parent.mkdir(parents=True, exist_ok=True)
        self.adapter.write_text(ADAPTER_SOURCE, encoding="utf-8")
        self.adapter.chmod(0o755)
        self.catalog = self.root / "catalog.json"
        self.config = self.root / "sources.json"
        self.catalog.write_text(
            json.dumps(
                {
                    "version": 1,
                    "plugins": [
                        {
                            "plugin_id": PLUGIN_ID,
                            "adapter": str(self.adapter.resolve()),
                            "protocol": 1,
                            "sha256": hashlib.sha256(self.adapter.read_bytes()).hexdigest(),
                            "features": ["source-adapter/1", "configured-root/1"],
                            "observation_format": "agenturm-observations/1",
                        }
                    ],
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
        self.sources = []
        self.build_dir = self.root / "sources"

    def add_source(self, source_id, slug):
        source_root = self.build_dir / slug
        source_root.mkdir(parents=True)
        source = Source(source_id, source_root, slug)
        self.sources.append(source)
        return source

    def write_sources(self):
        payload = []
        for source in self.sources:
            source.write()
            payload.append(
                {
                    "plugin_id": PLUGIN_ID,
                    "source_root": str(source.root),
                    "source_id": source.id,
                }
            )
        atomic_write(
            self.config,
            json.dumps(
                {
                    "version": 2,
                    "plugin_host": str((self.f.bin / "agenturm-plugin-host").resolve()),
                    "plugin_catalog": str(self.catalog.resolve()),
                    "sources": payload,
                },
                indent=2,
            )
            + "\n",
        )

    def collect(self, *, expect_failure=False):
        self.write_sources()
        process = subprocess.run(
            [
                str(self.f.bin / "agenturm"),
                "collect",
                "--config",
                str(self.config),
                "--db",
                str(self.f.db),
            ],
            cwd=self.f.home,
            env=self.f.env,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        output = process.stdout + process.stderr
        committed = sum(int(match.group(1)) for match in re.finditer(r"committed (\d+) observation\(s\)", output))
        if not expect_failure:
            if process.returncode != 0 or "0 source failures" not in output or CANARY in output:
                raise FixtureError(
                    f"collect failed unexpectedly (rc={process.returncode}): {output[:500]}"
                )
        return output, committed, process.returncode

    def collect_all(self, max_rounds=20):
        total = 0
        for _ in range(max_rounds):
            _, committed, _ = self.collect()
            total += committed
            if committed == 0:
                return total
        raise FixtureError(f"source did not drain within {max_rounds} collect rounds")

    def add_task(self, title, source_id, session_id, project="workspace"):
        workspace = self.root / "workspaces" / project
        workspace.mkdir(parents=True, exist_ok=True)
        task = str(
            self.f.data(
                "task",
                "add",
                "--title",
                title,
                "--workspace",
                str(workspace),
            )["id"]
        )
        self.f.cli(
            "task",
            "link",
            task,
            "--source-id",
            source_id,
            "--session-id",
            session_id,
        )
        return task

    def query_observations(self, source_id, session_id=None, limit=1000):
        args = ["query", "--harness-id", source_id, "--limit", str(limit)]
        if session_id is not None:
            args.extend(["--session-id", session_id])
        payload = json.loads(self.f.cli(*args))
        return payload.get("observations", [])

    def archive_has(self, source_id, event_id, session_id=None):
        rows = self.query_observations(source_id, session_id, limit=1000)
        return any(row.get("event_id") == event_id for row in rows)

    def assert_archived(self, expectations):
        for source_id, event_id, session_id in expectations:
            if not self.archive_has(source_id, event_id, session_id):
                raise FixtureError(
                    f"collector output did not admit {event_id!r} from {source_id!r}"
                )

    def refs(self, extra=()):
        records = [record for source in self.sources for record in source.records]
        base = refs_from_records([source.id for source in self.sources], records, extra)
        base.append(("home_path", str(self.root.resolve())))
        return base


def read_proc_snapshot(pid):
    result = {
        "cpu_ticks": None,
        "cpu_seconds": None,
        "process_state": None,
        "rss_bytes": None,
        "threads": None,
        "wakeups": None,
        "io_logical_read_bytes": None,
        "io_logical_write_bytes": None,
        "open_fds": None,
    }
    proc = Path(f"/proc/{pid}")
    ticks = os.sysconf("SC_CLK_TCK")
    try:
        stat = (proc / "stat").read_text(encoding="utf-8")
        tail = stat.rsplit(")", 1)[1].split()
        result["process_state"] = tail[0]
        ticks_total = int(tail[11]) + int(tail[12])
        result["cpu_ticks"] = ticks_total
        result["cpu_seconds"] = ticks_total / ticks
    except (OSError, IndexError, ValueError):
        pass
    try:
        status = (proc / "status").read_text(encoding="utf-8")
        for line in status.splitlines():
            if line.startswith("VmRSS:"):
                result["rss_bytes"] = int(line.split()[1]) * 1024
            elif line.startswith("Threads:"):
                result["threads"] = int(line.split()[1])
            elif line.startswith("voluntary_ctxt_switches:") or line.startswith("nonvoluntary_ctxt_switches:"):
                result["wakeups"] = (result["wakeups"] or 0) + int(line.split()[1])
    except (OSError, ValueError):
        pass
    try:
        for line in (proc / "io").read_text(encoding="utf-8").splitlines():
            if line.startswith("rchar:"):
                result["io_logical_read_bytes"] = int(line.split()[1])
            elif line.startswith("wchar:"):
                result["io_logical_write_bytes"] = int(line.split()[1])
    except (OSError, ValueError):
        pass
    try:
        result["open_fds"] = len(list((proc / "fd").iterdir()))
    except OSError:
        pass
    return result


class CockpitPty:
    """Minimal real PTY + pyte driver with a live process and screen counters."""

    def __init__(self, binary, db, home, width, height, timeout, *, monochrome=False):
        if pyte is None:
            raise FixtureError("pyte is required for PTY runs")
        self.binary = Path(binary)
        self.home = Path(home)
        self.db = Path(db)
        self.width = int(width)
        self.height = int(height)
        self.timeout = float(timeout)
        self.monochrome = monochrome
        for relative in (".config", ".local/state", ".local/share", ".cache", "runtime", "tmp"):
            (self.home / relative).mkdir(parents=True, exist_ok=True, mode=0o700)
        env = {
            "PATH": os.defpath,
            "TERM": "xterm-256color",
            "LANG": "C.UTF-8",
            "HOME": str(self.home),
            "XDG_CONFIG_HOME": str(self.home / ".config"),
            "XDG_STATE_HOME": str(self.home / ".local/state"),
            "XDG_DATA_HOME": str(self.home / ".local/share"),
            "XDG_CACHE_HOME": str(self.home / ".cache"),
            "XDG_RUNTIME_DIR": str(self.home / "runtime"),
            "TMPDIR": str(self.home / "tmp"),
            "AGENTURM_DECISION_HOME": "1",
        }
        if monochrome:
            env["NO_COLOR"] = "1"
        self.master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", self.height, self.width, 0, 0))
        self.screen = pyte.Screen(self.width, self.height)
        self.stream = pyte.ByteStream(self.screen)
        self.transcript = b""
        self.output_bytes = 0
        self.output_chunks = 0
        self.paint_events = 0
        self.screen_changes = 0
        self._last_screen = tuple(self.screen.display)
        self._closed = False
        try:
            self.process = subprocess.Popen(
                [str(self.binary), "cockpit", "--db", str(self.db)],
                stdin=slave,
                stdout=slave,
                stderr=slave,
                env=env,
                cwd=str(self.home),
                start_new_session=True,
                close_fds=True,
            )
        except BaseException:
            os.close(self.master)
            raise
        finally:
            os.close(slave)

    @property
    def pid(self):
        return self.process.pid

    def text(self):
        return "\n".join(row.rstrip() for row in self.screen.display)

    def _check_monochrome(self):
        if not self.monochrome:
            return
        for row in self.screen.buffer.values():
            for cell in row.values():
                if cell.fg != "default" or cell.bg != "default":
                    raise CaseFailure(
                        "monochrome_violation",
                        "NO_COLOR cockpit painted a foreground/background color",
                    )

    def _feed(self, chunk):
        before = self._last_screen
        self.output_chunks += 1
        self.output_bytes += len(chunk)
        self.transcript = (self.transcript + chunk)[-131072:]
        self.stream.feed(chunk)
        after = tuple(self.screen.display)
        if after != before:
            self.screen_changes += 1
            self.paint_events += 1
            self._last_screen = after
        self._check_monochrome()

    def read(self, timeout):
        if not select.select([self.master], [], [], max(0.0, timeout))[0]:
            return None
        try:
            chunk = os.read(self.master, 65536)
        except OSError as error:
            if error.errno == errno.EIO:
                return b""
            raise
        if not chunk:
            return b""
        self._feed(chunk)
        return chunk

    def pump(self, duration=0.15):
        deadline = time.monotonic() + max(0.0, duration)
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return
            chunk = self.read(min(0.05, remaining))
            if chunk == b"":
                raise CaseFailure(
                    "cockpit_exited_unexpectedly",
                    f"cockpit exited during interaction (code={self.process.poll()})",
                )

    def send_key(self, value):
        data = value.encode("utf-8")
        if self.process.poll() is not None:
            raise CaseFailure(
                "cockpit_exited_unexpectedly",
                f"cockpit exited before key write (code={self.process.returncode})",
            )
        while data:
            if not select.select([], [self.master], [], self.timeout)[1]:
                raise WaitTimeout("writing PTY key", self.text())
            data = data[os.write(self.master, data) :]

    def wait(self, predicate, description, timeout=None):
        limit = self.timeout if timeout is None else timeout
        deadline = time.monotonic() + limit
        last = ""
        while True:
            text = self.text()
            if text:
                last = text
                if predicate(text):
                    return text
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise WaitTimeout(description, last)
            chunk = self.read(min(0.05, remaining))
            if chunk == b"":
                raise CaseFailure(
                    "cockpit_exited_unexpectedly",
                    f"{description}: cockpit exited (code={self.process.poll()})",
                )

    def wait_stable(self, duration=0.5):
        deadline = time.monotonic() + duration
        last = self.text()
        stable_since = time.monotonic()
        while time.monotonic() < deadline:
            self.pump(0.05)
            current = self.text()
            if current != last:
                last = current
                stable_since = time.monotonic()
            elif time.monotonic() - stable_since >= duration:
                break

    def finish(self, timeout=3.0):
        if self.process.poll() is None:
            self.send_key("q")
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                if self.process.poll() is not None:
                    break
                try:
                    chunk = self.read(min(0.05, max(0.0, deadline - time.monotonic())))
                except CaseFailure:
                    break
                if chunk == b"":
                    break
            try:
                code = self.process.wait(timeout=max(0.1, deadline - time.monotonic()))
            except subprocess.TimeoutExpired:
                self.close()
                raise CaseFailure("clean_exit_failed", "cockpit did not exit after q")
        else:
            code = self.process.returncode
        self.close()
        if code != 0:
            raise CaseFailure("clean_exit_failed", f"cockpit exited with status {code}")

    def close(self):
        if self._closed:
            return
        self._closed = True
        try:
            if self.process.poll() is None:
                try:
                    os.killpg(self.process.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                try:
                    self.process.wait(timeout=1.0)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(self.process.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    try:
                        self.process.wait(timeout=2.0)
                    except subprocess.TimeoutExpired:
                        pass
        finally:
            try:
                os.close(self.master)
            except OSError:
                pass


def live_wait(session, predicate, description, timeout, refs, *, refresh_predicate=None):
    """Wait for a live update without R; diagnose stale Home vs script bug."""

    try:
        screen = session.wait(predicate, description, timeout)
    except WaitTimeout as error:
        stale_screen = error.screen
        session.send_key("R")
        probe = refresh_predicate or predicate
        try:
            updated = session.wait(probe, description + " (manual R diagnostic)", min(3.0, max(timeout, 2.5)))
        except WaitTimeout as second:
            raise CaseFailure(
                "live_refresh_unexpected_state",
                f"{description}: committed update was not visible without R "
                f"({screen_excerpt(stale_screen)}); manual R also did not show the expected update "
                f"({screen_excerpt(second.screen)}). This is not classified as stale Home.",
            )
        matched_full = predicate(updated)
        message = (
            f"{description}: committed archive update was not visible within {timeout:g}s "
            f"without pressing R; the same update appeared after manual R "
            f"(stale Home refresh). before: {screen_excerpt(stale_screen)}; after R: {screen_excerpt(updated)}"
        )
        if not matched_full:
            message += "; note: expected full assertion state still differed after manual R"
        raise StaleHomeFailure(message)
    assert_screen_clean(screen, refs, description)
    return screen


def select_row(session, title, terms, description, max_steps=12):
    screen = session.text()
    for _ in range(max_steps):
        block = selected_block(screen)
        if title in block and screen_has_any(block, terms):
            return screen
        session.send_key("\x1b[B")
        session.pump(0.12)
        screen = session.text()
    raise CaseFailure(
        "owner_selection_failed",
        f"{description}: could not select {title!r} with {terms}; selected: {screen_excerpt(selected_block(screen))}",
    )


def scroll_detail_to_bottom(session, steps=35):
    seen = [session.text()]
    for _ in range(steps):
        session.send_key("j")
        session.pump(0.022)
        seen.append(session.text())
    return "\n".join(seen)


def has_bound_disclosure(text):
    return screen_has_any(text, PARTIAL_DISCLOSURE_PHRASES) or re.search(
        r"\b\d+\s*/\s*24\b", text
    ) is not None


def press_escape_to_home(session, description, timeout):
    before = session.text()
    session.send_key("\x1b")
    session.pump(0.25)
    try:
        return session.wait(
            lambda text: "Agenturm Home" in text and squash(text) != squash(before),
            description,
            timeout,
        )
    except WaitTimeout as error:
        raise CaseFailure(
            "detail_return_failed",
            f"{description}: Esc did not return to Home: {screen_excerpt(error.screen)}",
        )


def open_detail(session, title, expected_any, description, timeout, refs, *, forbidden=()):
    before = session.text()
    session.send_key("\r")
    try:
        detail = session.wait(
            lambda text: squash(text) != squash(before)
            and "Decision" in text
            and title in text
            and screen_has_any(text, expected_any),
            description,
            timeout,
        )
    except WaitTimeout as error:
        raise CaseFailure(
            "detail_open_failed",
            f"{description}: Enter did not open the expected owner detail: {screen_excerpt(error.screen)}",
        )
    assert_screen_clean(detail, refs, description)
    for term in forbidden:
        require(
            not screen_has(detail, term),
            f"{description}: detail showed forbidden wrong-owner/outcome evidence {term!r}: {screen_excerpt(detail)}",
        )
    return detail


def measure_idle_window(session, duration):
    before = read_proc_snapshot(session.pid)
    paints_before = session.paint_events
    changes_before = session.screen_changes
    bytes_before = session.output_bytes
    started = time.monotonic()
    while True:
        remaining = duration - (time.monotonic() - started)
        if remaining <= 0:
            break
        chunk = session.read(min(0.05, remaining))
        if chunk == b"":
            raise CaseFailure(
                "cockpit_exited_unexpectedly",
                "cockpit exited during idle/window observation",
            )
    ended = time.monotonic()
    after = read_proc_snapshot(session.pid)
    elapsed = max(ended - started, 1e-6)
    read_delta = None
    if before["io_logical_read_bytes"] is not None and after["io_logical_read_bytes"] is not None:
        read_delta = after["io_logical_read_bytes"] - before["io_logical_read_bytes"]
    write_delta = None
    if before["io_logical_write_bytes"] is not None and after["io_logical_write_bytes"] is not None:
        write_delta = after["io_logical_write_bytes"] - before["io_logical_write_bytes"]
    cpu_delta = None
    cpu_percent = None
    if before["cpu_seconds"] is not None and after["cpu_seconds"] is not None:
        cpu_delta = after["cpu_seconds"] - before["cpu_seconds"]
        cpu_percent = round(cpu_delta / elapsed * 100.0, 3)
    fd_delta = None
    if before["open_fds"] is not None and after["open_fds"] is not None:
        fd_delta = after["open_fds"] - before["open_fds"]
    wake_delta = None
    if before["wakeups"] is not None and after["wakeups"] is not None:
        wake_delta = after["wakeups"] - before["wakeups"]
    return {
        "duration_s": round(elapsed, 3),
        "io_logical_read_bytes_delta": read_delta,
        "io_logical_read_bytes_per_s": round(read_delta / elapsed, 1) if read_delta is not None else None,
        "io_logical_write_bytes_delta": write_delta,
        "cpu_seconds_delta": round(cpu_delta, 4) if cpu_delta is not None else None,
        "cpu_percent": cpu_percent,
        "open_fds_before": before["open_fds"],
        "open_fds_after": after["open_fds"],
        "open_fds_delta": fd_delta,
        "wakeups_delta": wake_delta,
        "screen_changes_delta": session.screen_changes - changes_before,
        "paint_events_delta": session.paint_events - paints_before,
        "pty_bytes_delta": session.output_bytes - bytes_before,
    }


def assert_idle_budget(metrics, label):
    problems = []
    read_delta = metrics.get("io_logical_read_bytes_delta")
    if read_delta is not None and read_delta > IDLE_READ_BUDGET_BYTES:
        problems.append(
            f"logical reads {read_delta} B > {IDLE_READ_BUDGET_BYTES} B budget "
            f"({metrics.get('io_logical_read_bytes_per_s')} B/s)"
        )
    cpu_percent = metrics.get("cpu_percent")
    if cpu_percent is not None and cpu_percent > IDLE_CPU_BUDGET_PERCENT:
        problems.append(f"CPU {cpu_percent}% > {IDLE_CPU_BUDGET_PERCENT}% budget")
    fd_delta = metrics.get("open_fds_delta")
    if fd_delta is not None and fd_delta > IDLE_FD_DELTA_BUDGET:
        problems.append(f"open FDs changed by +{fd_delta} (budget <= {IDLE_FD_DELTA_BUDGET})")
    changes = metrics.get("screen_changes_delta")
    if changes is not None and changes != 0:
        problems.append(f"periodic decoded repaint/screen changes = {changes} (budget 0)")
    if metrics.get("paint_events_delta", 0) != 0:
        problems.append(f"decoded paint events = {metrics.get('paint_events_delta')} (budget 0)")
    if problems:
        raise ResourceRegression(
            f"{label}: idle Decision Home resource budget failed: " + "; ".join(problems),
            metrics,
        )


# ---------------------------------------------------------------------------
# Case builders and scenarios
# ---------------------------------------------------------------------------


def launch_home(fixture, width, height, timeout, *, monochrome=False):
    if pyte is None:
        raise FixtureError("pyte is required for PTY runs")
    return CockpitPty(
        fixture.bin / "agenturm",
        fixture.db,
        fixture.home,
        width,
        height,
        timeout,
        monochrome=monochrome,
    )


def initial_home(session, predicate, description, timeout, refs):
    try:
        screen = session.wait(predicate, description, max(timeout, 5.0))
    except WaitTimeout as error:
        raise CaseFailure(
            "initial_surface_missing",
            f"{description}: expected initial decision Home did not appear: {screen_excerpt(error.screen)}",
        )
    assert_screen_clean(screen, refs, description)
    return screen


def case_late_explicit_wait(root, binaries, width, height, monochrome, timeout):
    lf = LiveFixture(root, binaries)
    source = lf.add_source("harness.pi.live-wait", "live-wait")
    source.add(
        session_discovered("disc-live-wait", "session-live-wait"),
        lifecycle("evt-live-wait-running", "session-live-wait", "running", 10, worker="worker-live-wait", turn="turn-live-wait"),
    )
    lf.collect_all()
    lf.add_task("Live approval review", source.id, "session-live-wait", "live-wait")
    refs = lf.refs()
    session = launch_home(lf.f, width, height, timeout, monochrome=monochrome)
    try:
        screen = initial_home(
            session,
            lambda text: screen_has(text, "Live approval review") and screen_has(text, "Working"),
            "late wait initial Working Home",
            timeout,
            refs,
        )
        require(
            not screen_has_any(screen, WAIT_REASON_PHRASES),
            f"late wait initial: wait wording present before the late request was committed: {screen_excerpt(screen)}",
        )
        source.add(
            native_request(
                "evt-late-wait-request",
                "session-live-wait",
                "a" * 64,
                60,
                worker="worker-live-wait",
                turn="turn-live-wait",
                operation="op-live-wait",
            )
        )
        _, committed, _ = lf.collect()
        require(committed > 0, "late wait live collect committed no observations")
        lf.assert_archived([(source.id, "evt-late-wait-request", "session-live-wait")])
        screen = live_wait(
            session,
            lambda text: screen_has(text, "Live approval review")
            and screen_has_any(text, ("Needs a response", "Needs your response"))
            and screen_has_any(text, WAIT_REASON_PHRASES)
            and not screen_has(text, "Working ·"),
            "late explicit wait appears without R",
            timeout,
            refs,
            refresh_predicate=lambda text: screen_has(text, "Live approval review")
            and screen_has_any(text, ("Needs a response", "Needs your response")),
        )
        assert_screen_clean(screen, refs, "late wait Home")
        require(
            screen_has_any(screen, WAIT_ACTION_PHRASES),
            f"late wait Home: no safe response action for the new request: {screen_excerpt(screen)}",
        )
        assert_selected_block(screen, "Live approval review", WAIT_REASON_PHRASES, "late wait Home")
        detail = open_detail(
            session,
            "Live approval review",
            WAIT_REASON_PHRASES,
            "late wait Enter detail",
            timeout,
            refs,
            forbidden=("The run is recorded as working.",),
        )
        require(
            screen_has_any(detail, WAIT_ACTION_PHRASES),
            f"late wait detail: no response action: {screen_excerpt(detail)}",
        )
        restored = press_escape_to_home(session, "late wait Esc restore", timeout)
        assert_screen_clean(restored, refs, "late wait restored")
        assert_selected_block(restored, "Live approval review", WAIT_REASON_PHRASES, "late wait restored")
        session.finish()
        return "late explicit wait appeared live without R; detail and exact-owner Esc restore passed"
    finally:
        session.close()


def case_resolution(root, binaries, width, height, monochrome, timeout):
    lf = LiveFixture(root, binaries)
    source = lf.add_source("harness.pi.resolve-live", "resolve-live")
    source.add(
        session_discovered("disc-resolve", "session-live-resolve"),
        lifecycle("evt-resolve-running", "session-live-resolve", "running", 10, worker="worker-resolve", turn="turn-resolve"),
        native_request(
            "evt-resolve-request",
            "session-live-resolve",
            "b" * 64,
            20,
            worker="worker-resolve",
            turn="turn-resolve",
            operation="op-resolve",
        ),
    )
    lf.collect_all()
    lf.add_task("Resolve approval request", source.id, "session-live-resolve", "resolve-live")
    refs = lf.refs()
    session = launch_home(lf.f, width, height, timeout, monochrome=monochrome)
    try:
        initial_home(
            session,
            lambda text: screen_has(text, "Resolve approval request")
            and screen_has_any(text, ("Needs a response", "Needs your response"))
            and screen_has_any(text, WAIT_REASON_PHRASES),
            "resolution initial wait",
            timeout,
            refs,
        )
        source.add(
            lifecycle(
                "evt-resolve-completed",
                "session-live-resolve",
                "completed",
                120,
                worker="worker-resolve",
                turn="turn-resolve",
            )
        )
        _, committed, _ = lf.collect()
        require(committed > 0, "resolution live collect committed no observations")
        lf.assert_archived([(source.id, "evt-resolve-completed", "session-live-resolve")])
        screen = live_wait(
            session,
            lambda text: screen_has(text, "Resolve approval request")
            and screen_has_any(text, ("Ready for review", "Recently finished"))
            and screen_has_any(text, ("run completed", "no check result is recorded", "Check not recorded"))
            and not screen_has(text, "Needs a response")
            and not screen_has_any(text, WAIT_REASON_PHRASES),
            "resolution live update removes the wait without R",
            timeout,
            refs,
            refresh_predicate=lambda text: screen_has(text, "Resolve approval request")
            and not screen_has_any(text, WAIT_REASON_PHRASES),
        )
        assert_screen_clean(screen, refs, "resolution Home")
        assert_selected_block(
            screen,
            "Resolve approval request",
            ("run completed", "no check result", "Check not recorded"),
            "resolution Home",
        )
        detail = open_detail(
            session,
            "Resolve approval request",
            ("run completed", "no check result", "Check not recorded"),
            "resolution Enter detail",
            timeout,
            refs,
            forbidden=WAIT_REASON_PHRASES + ("Needs your response",),
        )
        require(
            screen_has_any(detail, ("completed", "no check result is recorded", "Check not recorded")),
            f"resolution detail: completion not shown: {screen_excerpt(detail)}",
        )
        restored = press_escape_to_home(session, "resolution Esc restore", timeout)
        assert_screen_clean(restored, refs, "resolution restored")
        assert_selected_block(
            restored,
            "Resolve approval request",
            ("run completed", "no check result", "Check not recorded"),
            "resolution restored",
        )
        session.finish()
        return "pending approval resolved live without R; Home/detail/Esc no longer show the wait"
    finally:
        session.close()


def case_failure_pass_retry_later_edit(root, binaries, width, height, monochrome, timeout):
    lf = LiveFixture(root, binaries)
    source = lf.add_source("harness.pi.retry-live", "retry-live")
    source.add(
        session_discovered("disc-retry", "session-live-retry"),
        lifecycle("evt-retry-running", "session-live-retry", "running", 10, worker="worker-retry", turn="turn-retry"),
        check(
            "evt-retry-failed",
            "session-live-retry",
            "failed",
            20,
            worker="worker-retry",
            turn="turn-retry",
            operation="op-retry-check",
        ),
        lifecycle("evt-retry-completed", "session-live-retry", "completed", 30, worker="worker-retry", turn="turn-retry"),
    )
    lf.collect_all()
    lf.add_task("Retry settlement job", source.id, "session-live-retry", "retry-live")
    refs = lf.refs()
    session = launch_home(lf.f, width, height, timeout, monochrome=monochrome)
    try:
        screen = initial_home(
            session,
            lambda text: screen_has(text, "Retry settlement job")
            and screen_has(text, "Ready for review")
            and screen_has_any(text, ("test check failed", "A recorded check failed.")),
            "retry initial failed check Home",
            timeout,
            refs,
        )
        assert_selected_block(screen, "Retry settlement job", ("failed",), "retry initial")
        source.add(
            check(
                "evt-retry-passed",
                "session-live-retry",
                "passed",
                200,
                worker="worker-retry",
                turn="turn-retry",
                operation="op-retry-check",
            )
        )
        _, committed, _ = lf.collect()
        require(committed > 0, "retry live collect committed no observations")
        lf.assert_archived([(source.id, "evt-retry-passed", "session-live-retry")])
        screen = live_wait(
            session,
            lambda text: screen_has(text, "Retry settlement job")
            and screen_has_any(text, ("Recovered attempt", "A recorded check passed.", "recorded check passed"))
            and not screen_has(text, "test check failed")
            and not screen_has(text, "A recorded check failed."),
            "retry pass appears live without R",
            timeout,
            refs,
            refresh_predicate=lambda text: screen_has(text, "Retry settlement job")
            and screen_has_any(text, ("A recorded check passed.", "Recovered attempt")),
        )
        assert_screen_clean(screen, refs, "retry recovery Home")
        source.add(
            file_edit(
                "evt-late-edit",
                "session-live-retry",
                300,
                added=2,
                updated=1,
                worker="worker-retry",
                turn="turn-retry",
                operation="op-retry-edit",
            )
        )
        _, committed, _ = lf.collect()
        require(committed > 0, "late edit live collect committed no observations")
        lf.assert_archived([(source.id, "evt-late-edit", "session-live-retry")])
        screen = live_wait(
            session,
            lambda text: screen_has(text, "Retry settlement job")
            and screen_has_any(
                text, ("later reported edit", "later reported change", "Check passed before later change")
            ),
            "later edit appears live without R",
            timeout,
            refs,
            refresh_predicate=lambda text: screen_has(text, "Retry settlement job")
            and screen_has_any(
                text, ("later reported edit", "later reported change", "Check passed before later change")
            ),
        )
        assert_screen_clean(screen, refs, "later edit Home")
        assert_selected_block(screen, "Retry settlement job", LATER_EDIT_PHRASES, "later edit Home")
        detail = open_detail(
            session,
            "Retry settlement job",
            ("Later change warning", "later change", "later reported edit"),
            "later edit Enter detail",
            timeout,
            refs,
            forbidden=("Current worktree", "tests passed"),
        )
        require(
            screen_has(detail, "Later change warning")
            and screen_has_any(detail, ("not a confirmed write", "does not cover"))
            and screen_has(detail, "failed")
            and screen_has(detail, "passed"),
            f"later edit detail: expected chronology and caution missing: {screen_excerpt(detail)}",
        )
        restored = press_escape_to_home(session, "later edit Esc restore", timeout)
        assert_screen_clean(restored, refs, "later edit restored")
        assert_selected_block(restored, "Retry settlement job", LATER_EDIT_PHRASES, "later edit restored")
        session.finish()
        return "failure -> live pass retry -> live later edit chronology, warning and Esc restore passed"
    finally:
        session.close()


def case_same_title_owners(root, binaries, width, height, monochrome, timeout):
    lf = LiveFixture(root, binaries)
    alpha = lf.add_source("harness.pi.same-title", "same-alpha")
    beta = lf.add_source("harness.claude.same-title", "same-beta")
    shared_session = "session-shared-same-title"
    shared_worker = "worker-shared-same-title"
    shared_turn = "turn-shared-same-title"
    alpha.add(
        session_discovered("disc-alpha-same", shared_session),
        lifecycle("evt-alpha-life", shared_session, "completed", 30, worker=shared_worker, turn=shared_turn),
        check(
            "evt-alpha-check-failed",
            shared_session,
            "failed",
            20,
            worker=shared_worker,
            turn=shared_turn,
            operation="op-alpha-same",
        ),
    )
    beta.add(
        session_discovered("disc-beta-same", shared_session),
        lifecycle("evt-beta-life", shared_session, "completed", 35, worker=shared_worker, turn=shared_turn),
        check(
            "evt-beta-check-passed",
            shared_session,
            "passed",
            25,
            worker=shared_worker,
            turn=shared_turn,
            operation="op-beta-same",
        ),
    )
    lf.collect_all()
    lf.add_task("Checkout review", alpha.id, shared_session, "same-alpha")
    lf.add_task("Checkout review", beta.id, shared_session, "same-beta")
    refs = lf.refs()
    session = launch_home(lf.f, width, height, timeout, monochrome=monochrome)
    try:
        screen = initial_home(
            session,
            lambda text: text.count("Checkout review") >= 2
            and screen_has_any(text, ("test check failed", "recorded check failed", "A recorded check failed."))
            and screen_has_any(text, ("A recorded check passed.", "recorded check passed")),
            "same-title initial Home with both owners",
            timeout,
            refs,
        )
        assert_screen_clean(screen, refs, "same-title Home")
        screen = select_row(
            session,
            "Checkout review",
            ("A recorded check passed.", "recorded check passed"),
            "same-title select passed owner",
        )
        assert_screen_clean(screen, refs, "same-title selected passed owner")
        detail = open_detail(
            session,
            "Checkout review",
            ("test · passed", "A recorded check passed", "Check passed"),
            "same-title passed owner Enter",
            timeout,
            refs,
            forbidden=("test · failed", "Recorded failure"),
        )
        require(
            screen_has_any(detail, ("test · passed", "recorded check passed", "Check passed"))
            and not screen_has_any(
                detail, ("test · failed", "recorded check failed", "A recorded check failed.")
            ),
            f"same-title passed owner detail mixed failed owner evidence: {screen_excerpt(detail)}",
        )
        restored = press_escape_to_home(session, "same-title Esc restore", timeout)
        assert_screen_clean(restored, refs, "same-title restored")
        assert_selected_block(restored, "Checkout review", ("A recorded check passed.", "recorded check passed"), "same-title restored")
        alpha.add(
            check(
                "evt-alpha-check-failed-2",
                shared_session,
                "failed",
                200,
                worker=shared_worker,
                turn=shared_turn,
                operation="op-alpha-same",
            )
        )
        _, committed, _ = lf.collect()
        require(committed > 0, "same-title live collect committed no observations")
        lf.assert_archived([(alpha.id, "evt-alpha-check-failed-2", shared_session)])
        screen = live_wait(
            session,
            lambda text: screen_has(text, "Checkout review")
            and screen_has(text, "09:03:20")
            and "Checkout review" in selected_block(text)
            and screen_has_any(selected_block(text), ("A recorded check passed.", "recorded check passed")),
            "same-title live update keeps the selected passed owner",
            timeout,
            refs,
            refresh_predicate=lambda text: screen_has(text, "09:03:20") and screen_has(text, "Checkout review"),
        )
        assert_screen_clean(screen, refs, "same-title after live update")
        assert_selected_block(screen, "Checkout review", ("A recorded check passed.", "recorded check passed"), "same-title after live update")
        session.send_key("\x1b[A")
        session.pump(0.15)
        screen = session.text()
        assert_selected_block(screen, "Checkout review", ("test check failed", "recorded check failed", "check failed"), "same-title select failed owner")
        detail_failed = open_detail(
            session,
            "Checkout review",
            ("test · failed", "A recorded check failed"),
            "same-title failed owner Enter",
            timeout,
            refs,
            forbidden=("test · passed",),
        )
        require(
            screen_has_any(
                detail_failed, ("test · failed", "recorded check failed", "test check failed")
            )
            and not screen_has_any(
                detail_failed, ("test · passed", "recorded check passed", "A recorded check passed.")
            ),
            f"same-title failed owner detail mixed passed owner evidence: {screen_excerpt(detail_failed)}",
        )
        restored_failed = press_escape_to_home(session, "same-title failed Esc restore", timeout)
        assert_screen_clean(restored_failed, refs, "same-title failed restored")
        assert_selected_block(restored_failed, "Checkout review", ("test check failed", "recorded check failed", "check failed"), "same-title failed restored")
        session.finish()
        return "same-title owners stayed distinct; live update kept selected owner; Enter evidence exact and Esc restored"
    finally:
        session.close()


def case_worker_ambiguity(root, binaries, width, height, monochrome, timeout):
    lf = LiveFixture(root, binaries)
    source = lf.add_source("harness.pi.worker-live", "worker-live")
    worker_one = "worker-blue-01"
    worker_two = "worker-blue-02"
    shared_turn = "turn-blue-shared"
    session_id = "session-worker-live"
    source.add(
        session_discovered("disc-worker-live", session_id),
        lifecycle("evt-worker-one-failed", session_id, "failed", 10, worker=worker_one, turn=shared_turn),
        check(
            "evt-worker-one-check",
            session_id,
            "failed",
            20,
            worker=worker_one,
            turn=shared_turn,
            operation="op-worker-one",
        ),
        lifecycle("evt-worker-two-completed", session_id, "completed", 15, worker=worker_two, turn=shared_turn),
        check(
            "evt-worker-two-check",
            session_id,
            "passed",
            25,
            worker=worker_two,
            turn=shared_turn,
            operation="op-worker-two",
        ),
    )
    lf.collect_all()
    lf.add_task("Blue task", source.id, session_id, "worker-live")
    refs = lf.refs()
    session = launch_home(lf.f, width, height, timeout, monochrome=monochrome)
    try:
        screen = initial_home(
            session,
            lambda text: screen_has(text, "Blue task · 1 of 2")
            and screen_has(text, "Blue task · 2 of 2")
            and screen_has(text, "test check failed")
            and screen_has_any(text, ("A recorded check passed.", "recorded check passed")),
            "worker ambiguity initial Home",
            timeout,
            refs,
        )
        assert_screen_clean(screen, refs, "worker ambiguity Home")
        require(
            worker_one not in screen and worker_two not in screen,
            f"worker ambiguity: raw worker ID escaped: {screen_excerpt(screen)}",
        )
        detail_one = open_detail(
            session,
            "Blue task",
            ("test · failed", "A recorded check failed"),
            "worker ambiguity failed worker Enter",
            timeout,
            refs,
            forbidden=("test · passed",),
        )
        require(
            screen_has_any(
                detail_one, ("test · failed", "recorded check failed", "test check failed")
            )
            and not screen_has_any(
                detail_one, ("test · passed", "recorded check passed", "A recorded check passed.")
            ),
            f"worker one detail mixed sibling worker evidence: {screen_excerpt(detail_one)}",
        )
        bottom_one = scroll_detail_to_bottom(session)
        require(
            screen_has_any(bottom_one, ("test · failed", "failed · latest"))
            and screen_has(bottom_one, "09:00:20")
            and not screen_has_any(bottom_one, ("test · passed", "passed · latest"))
            and not screen_has(bottom_one, "09:03:20")
            and not screen_has(bottom_one, "09:00:25"),
            f"worker one scrolled detail mixed sibling evidence: {screen_excerpt(bottom_one)}",
        )
        press_escape_to_home(session, "worker ambiguity Esc restore first", timeout)
        session.send_key("\x1b[B")
        session.pump(0.15)
        screen = session.text()
        assert_selected_block(screen, "Blue task", ("A recorded check passed.", "recorded check passed"), "worker ambiguity second row")
        detail_two = open_detail(
            session,
            "Blue task",
            ("test · passed", "A recorded check passed"),
            "worker ambiguity passed worker Enter",
            timeout,
            refs,
            forbidden=("test · failed", "Recorded failure"),
        )
        require(
            screen_has_any(
                detail_two, ("test · passed", "recorded check passed", "A recorded check passed.")
            )
            and not screen_has_any(
                detail_two, ("test · failed", "recorded check failed", "test check failed")
            ),
            f"worker two detail mixed sibling worker evidence: {screen_excerpt(detail_two)}",
        )
        bottom_two = scroll_detail_to_bottom(session)
        require(
            screen_has_any(bottom_two, ("test · passed", "passed · latest"))
            and screen_has(bottom_two, "09:00:25")
            and not screen_has_any(bottom_two, ("test · failed", "failed · latest"))
            and not screen_has(bottom_two, "09:00:20")
            and not screen_has(bottom_two, "09:03:20"),
            f"worker two scrolled detail mixed sibling evidence: {screen_excerpt(bottom_two)}",
        )
        press_escape_to_home(session, "worker ambiguity Esc restore second", timeout)
        source.add(
            check(
                "evt-worker-two-fails-live",
                session_id,
                "failed",
                200,
                worker=worker_two,
                turn=shared_turn,
                operation="op-worker-two",
            )
        )
        _, committed, _ = lf.collect()
        require(committed > 0, "worker ambiguity live collect committed no observations")
        lf.assert_archived([(source.id, "evt-worker-two-fails-live", session_id)])
        screen = live_wait(
            session,
            lambda text: screen_has(text, "Blue task")
            and screen_has(text, "Ready for review · 2")
            and "Blue task" in selected_block(text)
            and screen_has_any(selected_block(text), ("A recorded check passed", "test check failed", "09:03:20"))
            and screen_has(text, "09:03:20"),
            "worker ambiguity live failure appears without R",
            timeout,
            refs,
            refresh_predicate=lambda text: screen_has(text, "09:03:20") and screen_has(text, "Blue task"),
        )
        assert_screen_clean(screen, refs, "worker ambiguity after live update")
        detail_live_worker_two = open_detail(
            session,
            "Blue task",
            ("test · passed", "test · failed", "09:03:20"),
            "worker ambiguity live failed worker Enter",
            timeout,
            refs,
        )
        require(
            screen_has_any(
                detail_live_worker_two,
                ("test check failed", "recorded check failed", "Failed"),
            )
            and screen_has(detail_live_worker_two, "09:03:20"),
            f"worker two live detail did not show the latest failure: {screen_excerpt(detail_live_worker_two)}",
        )
        bottom_live = scroll_detail_to_bottom(session)
        require(
            screen_has(bottom_live, "test · passed")
            and screen_has(bottom_live, "test · failed")
            and screen_has(bottom_live, "09:00:25")
            and screen_has(bottom_live, "09:03:20")
            and not screen_has(bottom_live, "09:00:20"),
            f"worker two live scrolled detail lost its own pass/fail chronology: {screen_excerpt(bottom_live)}",
        )
        screen = press_escape_to_home(session, "worker ambiguity live Esc restore", timeout)
        assert_screen_clean(screen, refs, "worker ambiguity live restored")
        session.send_key("\x1b[B")
        session.pump(0.15)
        screen = session.text()
        assert_selected_block(screen, "Blue task", ("test check failed",), "worker ambiguity sibling row")
        detail_sibling = open_detail(
            session,
            "Blue task",
            ("test · failed",),
            "worker ambiguity sibling Enter",
            timeout,
            refs,
            forbidden=("test · passed", "09:03:20"),
        )
        require(
            screen_has_any(
                detail_sibling, ("test · failed", "recorded check failed", "test check failed")
            )
            and not screen_has(detail_sibling, "09:03:20"),
            f"worker one detail inherited the other worker's live evidence: {screen_excerpt(detail_sibling)}",
        )
        bottom_sibling = scroll_detail_to_bottom(session)
        require(
            screen_has_any(bottom_sibling, ("test · failed", "failed · latest"))
            and screen_has(bottom_sibling, "09:00:20")
            and not screen_has_any(bottom_sibling, ("test · passed", "passed · latest"))
            and not screen_has(bottom_sibling, "09:03:20")
            and not screen_has(bottom_sibling, "09:00:25"),
            f"worker one scrolled detail inherited the other worker's live evidence: {screen_excerpt(bottom_sibling)}",
        )
        press_escape_to_home(session, "worker ambiguity final Esc", timeout)
        session.finish()
        return "ambiguous workers stayed separate; exact Enter/Esc evidence isolated and live failure updated the right worker"
    finally:
        session.close()


def case_paused_collector(root, binaries, width, height, monochrome, timeout):
    lf = LiveFixture(root, binaries)
    source = lf.add_source("harness.pi.paused-live", "paused-live")
    source.add(
        session_discovered("disc-paused-a", "session-paused-a"),
        lifecycle("evt-paused-a-life", "session-paused-a", "completed", 10, worker="worker-paused-a", turn="turn-paused-a"),
        check(
            "evt-paused-a-fail",
            "session-paused-a",
            "failed",
            20,
            worker="worker-paused-a",
            turn="turn-paused-a",
            operation="op-paused-a",
        ),
        session_discovered("disc-paused-b", "session-paused-b"),
        lifecycle("evt-paused-b-running", "session-paused-b", "running", 15, worker="worker-paused-b", turn="turn-paused-b"),
    )
    lf.collect_all()
    lf.add_task("Paused baseline failure", source.id, "session-paused-a", "paused-a")
    lf.add_task("Paused collector arrival", source.id, "session-paused-b", "paused-b")
    lf.write_sources()
    refs = lf.refs()
    session = launch_home(lf.f, width, height, timeout, monochrome=monochrome)
    log_handle = None
    collector = None
    try:
        initial_home(
            session,
            lambda text: screen_has(text, "Paused baseline failure")
            and screen_has(text, "Paused collector arrival")
            and screen_has(text, "test check failed")
            and screen_has(text, "Working"),
            "paused collector initial Home",
            timeout,
            refs,
        )
        log_path = lf.root / "collector.log"
        log_handle = log_path.open("wb")
        collector = subprocess.Popen(
            [
                str(lf.f.bin / "agenturm"),
                "collect",
                "--config",
                str(lf.config),
                "--db",
                str(lf.f.db),
                "--watch",
                "--interval-ms",
                "100",
            ],
            cwd=lf.f.home,
            env=lf.f.env,
            stdin=subprocess.DEVNULL,
            stdout=log_handle,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        deadline = time.monotonic() + 8.0
        healthy = False
        while time.monotonic() < deadline:
            if collector.poll() is not None:
                raise FixtureError(
                    f"collector exited early (code={collector.returncode}): "
                    f"{log_path.read_text(encoding='utf-8', errors='replace')[-500:]}"
                )
            text = log_path.read_text(encoding="utf-8", errors="replace")
            if re.search(r"\d+ sources? checked; 0 source failures?; 0 global failures?", text):
                healthy = True
                break
            time.sleep(0.05)
        if not healthy:
            raise FixtureError("collector watch did not report a healthy cycle in time")
        health_before = len(re.findall(r"\d+ sources? checked;", log_path.read_text(encoding="utf-8", errors="replace")))
        os.kill(collector.pid, signal.SIGSTOP)
        time.sleep(0.15)
        state = read_proc_snapshot(collector.pid).get("process_state")
        require(state == "T", f"paused collector: expected stopped state T, got {state!r}")
        source.add(
            native_request(
                "evt-paused-request",
                "session-paused-b",
                "d" * 64,
                300,
                worker="worker-paused-b",
                turn="turn-paused-b",
                operation="op-paused-b",
            )
        )
        lf.write_sources()
        observations_before = len(lf.query_observations(source.id, limit=1000))
        session.pump(1.2)
        require(
            read_proc_snapshot(collector.pid).get("process_state") == "T",
            "paused collector: collector did not remain stopped",
        )
        screen_during = session.text()
        require(
            not screen_has_any(screen_during, WAIT_REASON_PHRASES)
            and not screen_has(screen_during, "Needs a response"),
            f"paused collector: Home changed to the uncommitted request while collector was paused: {screen_excerpt(screen_during)}",
        )
        require(
            len(re.findall(r"\d+ sources? checked;", log_path.read_text(encoding="utf-8", errors="replace"))) == health_before,
            "paused collector: collector reported healthy cycles while SIGSTOPped",
        )
        require(
            len(lf.query_observations(source.id, limit=1000)) == observations_before
            and not lf.archive_has(source.id, "evt-paused-request"),
            "paused collector: archive changed while collector was paused",
        )
        assert_screen_clean(screen_during, refs, "paused collector during pause")
        os.kill(collector.pid, signal.SIGCONT)
        deadline = time.monotonic() + max(5.0, timeout)
        ingested = False
        while time.monotonic() < deadline:
            if lf.archive_has(source.id, "evt-paused-request"):
                ingested = True
                break
            if collector.poll() is not None:
                raise FixtureError(
                    f"collector exited after resume (code={collector.returncode}): "
                    f"{log_path.read_text(encoding='utf-8', errors='replace')[-500:]}"
                )
            time.sleep(0.1)
        if not ingested:
            raise FixtureError("collector did not commit evt-paused-request after resume")
        screen = live_wait(
            session,
            lambda text: screen_has(text, "Paused collector arrival")
            and screen_has(text, "Paused baseline failure")
            and screen_has_any(text, ("Needs a response", "Needs your response"))
            and screen_has_any(text, WAIT_REASON_PHRASES),
            "paused collector resume live update without R",
            timeout,
            refs,
            refresh_predicate=lambda text: screen_has(text, "Paused collector arrival")
            and screen_has_any(text, ("Needs a response", "Needs your response")),
        )
        assert_screen_clean(screen, refs, "paused collector resumed Home")
        session.finish()
        return "collector SIGSTOP showed no app update/collector cycles/DB change; resume committed and Home updated live without R"
    finally:
        if collector is not None:
            try:
                os.kill(collector.pid, signal.SIGCONT)
            except ProcessLookupError:
                pass
            if collector.poll() is None:
                try:
                    os.killpg(collector.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                try:
                    collector.wait(timeout=3.0)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(collector.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    try:
                        collector.wait(timeout=2.0)
                    except subprocess.TimeoutExpired:
                        pass
        if log_handle is not None:
            log_handle.close()
        session.close()


def case_out_of_order_replies(root, binaries, width, height, monochrome, timeout):
    lf = LiveFixture(root, binaries)
    source = lf.add_source("harness.pi.burst-live", "burst-live")
    source.add(
        session_discovered("disc-burst-a", "session-burst-a"),
        lifecycle("evt-burst-a-life", "session-burst-a", "completed", 15, worker="worker-burst-a", turn="turn-burst-a"),
        check(
            "evt-burst-a-fail",
            "session-burst-a",
            "failed",
            20,
            worker="worker-burst-a",
            turn="turn-burst-a",
            operation="op-burst-a",
        ),
        session_discovered("disc-burst-b", "session-burst-b"),
        lifecycle("evt-burst-b-life", "session-burst-b", "completed", 18, worker="worker-burst-b", turn="turn-burst-b"),
        check(
            "evt-burst-b-pass",
            "session-burst-b",
            "passed",
            25,
            worker="worker-burst-b",
            turn="turn-burst-b",
            operation="op-burst-b",
        ),
    )
    lf.collect_all()
    lf.add_task("Burst owner A", source.id, "session-burst-a", "burst-a")
    lf.add_task("Burst owner B", source.id, "session-burst-b", "burst-b")
    refs = lf.refs()
    session = launch_home(lf.f, width, height, timeout, monochrome=monochrome)
    try:
        initial_home(
            session,
            lambda text: screen_has(text, "Burst owner A")
            and screen_has(text, "Burst owner B")
            and screen_has(text, "test check failed")
            and screen_has_any(text, ("A recorded check passed.", "recorded check passed")),
            "out-of-order initial Home",
            timeout,
            refs,
        )
        screen = select_row(
            session,
            "Burst owner B",
            ("A recorded check passed.", "recorded check passed"),
            "out-of-order select owner B",
        )
        assert_screen_clean(screen, refs, "out-of-order selected B")
        source.add(
            check(
                "evt-burst-a-pass-1",
                "session-burst-a",
                "passed",
                200,
                worker="worker-burst-a",
                turn="turn-burst-a",
                operation="op-burst-a",
            )
        )
        _, committed, _ = lf.collect()
        require(committed > 0, "burst round 1 committed no observations")
        time.sleep(0.05)
        source.add(
            check(
                "evt-burst-a-fail-2",
                "session-burst-a",
                "failed",
                300,
                worker="worker-burst-a",
                turn="turn-burst-a",
                operation="op-burst-a",
            )
        )
        _, committed, _ = lf.collect()
        require(committed > 0, "burst round 2 committed no observations")
        time.sleep(0.05)
        source.add(
            check(
                "evt-burst-a-pass-3",
                "session-burst-a",
                "passed",
                400,
                worker="worker-burst-a",
                turn="turn-burst-a",
                operation="op-burst-a",
            ),
            check(
                "evt-burst-b-fail-latest",
                "session-burst-b",
                "failed",
                410,
                worker="worker-burst-b",
                turn="turn-burst-b",
                operation="op-burst-b",
            ),
        )
        _, committed, _ = lf.collect()
        require(committed > 0, "burst round 3 committed no observations")
        lf.assert_archived(
            [
                (source.id, "evt-burst-a-pass-3", "session-burst-a"),
                (source.id, "evt-burst-b-fail-latest", "session-burst-b"),
            ]
        )
        screen = live_wait(
            session,
            lambda text: screen_has(text, "Burst owner A")
            and screen_has(text, "Burst owner B")
            and screen_has(text, "09:06:50")
            and "Burst owner B" in selected_block(text)
            and screen_has_any(selected_block(text), ("test check failed",)),
            "burst live commits show newest state without R",
            timeout,
            refs,
            refresh_predicate=lambda text: screen_has(text, "09:06:50") and screen_has(text, "Burst owner B"),
        )
        assert_screen_clean(screen, refs, "out-of-order Home")
        assert_selected_block(screen, "Burst owner B", ("test check failed",), "out-of-order selected B")
        detail_b = open_detail(
            session,
            "Burst owner B",
            ("test · passed", "test · failed", "09:06:50"),
            "out-of-order Enter owner B",
            timeout,
            refs,
            forbidden=("Burst owner A",),
        )
        require(
            screen_has_any(detail_b, ("test check failed", "recorded check failed", "Failed"))
            and screen_has(detail_b, "09:06:50"),
            f"out-of-order detail B missing newest failure: {screen_excerpt(detail_b)}",
        )
        bottom_b = scroll_detail_to_bottom(session)
        require(
            screen_has(bottom_b, "test · passed")
            and screen_has(bottom_b, "test · failed")
            and screen_has(bottom_b, "09:00:25")
            and screen_has(bottom_b, "09:06:50")
            and not screen_has(bottom_b, "09:03:20"),
            f"out-of-order scrolled detail B missing chronology/newest fail: {screen_excerpt(bottom_b)}",
        )
        restored = press_escape_to_home(session, "out-of-order Esc restore", timeout)
        assert_screen_clean(restored, refs, "out-of-order restored")
        assert_selected_block(restored, "Burst owner B", ("test check failed",), "out-of-order restored")
        session.finish()
        return "rapid commit burst converged to the newest state without R; selected owner and detail evidence stayed exact"
    finally:
        session.close()


def case_owner_change(root, binaries, width, height, monochrome, timeout):
    lf = LiveFixture(root, binaries)
    source = lf.add_source("harness.pi.owner-change-live", "owner-change-live")
    source.add(
        session_discovered("disc-change-a", "session-change-a"),
        lifecycle("evt-change-a-running", "session-change-a", "running", 15, worker="worker-change-a", turn="turn-change-a"),
        native_request(
            "evt-change-a-request",
            "session-change-a",
            "e" * 64,
            20,
            worker="worker-change-a",
            turn="turn-change-a",
            operation="op-change-a",
        ),
        session_discovered("disc-change-b", "session-change-b"),
        lifecycle("evt-change-b-completed", "session-change-b", "completed", 10, worker="worker-change-b", turn="turn-change-b"),
        check(
            "evt-change-b-fail",
            "session-change-b",
            "failed",
            12,
            worker="worker-change-b",
            turn="turn-change-b",
            operation="op-change-b",
        ),
        session_discovered("disc-change-c", "session-change-c"),
        lifecycle("evt-change-c-running", "session-change-c", "running", 16, worker="worker-change-c", turn="turn-change-c"),
    )
    lf.collect_all()
    lf.add_task("Changing owner task", source.id, "session-change-a", "change-a")
    lf.add_task("Existing failed owner", source.id, "session-change-b", "change-b")
    lf.add_task("New urgent owner", source.id, "session-change-c", "change-c")
    refs = lf.refs()
    session = launch_home(lf.f, width, height, timeout, monochrome=monochrome)
    try:
        screen = initial_home(
            session,
            lambda text: screen_has(text, "Changing owner task")
            and screen_has(text, "New urgent owner")
            and screen_has(text, "Existing failed owner")
            and screen_has(text, "Needs a response")
            and screen_has_any(text, WAIT_REASON_PHRASES),
            "owner change initial Home",
            timeout,
            refs,
        )
        assert_selected_block(screen, "Changing owner task", WAIT_REASON_PHRASES, "owner change initial selection")
        source.add(
            lifecycle("evt-change-a-complete", "session-change-a", "completed", 200, worker="worker-change-a", turn="turn-change-a"),
            native_request(
                "evt-change-c-request",
                "session-change-c",
                "f" * 64,
                210,
                worker="worker-change-c",
                turn="turn-change-c",
                operation="op-change-c",
            ),
        )
        _, committed, _ = lf.collect()
        require(committed > 0, "owner change live collect committed no observations")
        lf.assert_archived(
            [
                (source.id, "evt-change-a-complete", "session-change-a"),
                (source.id, "evt-change-c-request", "session-change-c"),
            ]
        )
        screen = live_wait(
            session,
            lambda text: screen_has(text, "Changing owner task")
            and screen_has(text, "New urgent owner")
            and screen_has(text, "Needs a response")
            and screen_has_any(text, ("run completed", "no check result is recorded", "Check not recorded"))
            and "Changing owner task" in selected_block(text),
            "owner change live update preserves selected exact owner without R",
            timeout,
            refs,
            refresh_predicate=lambda text: screen_has(text, "New urgent owner")
            and screen_has_any(text, WAIT_REASON_PHRASES)
            and screen_has(text, "Changing owner task")
            and screen_has(text, "09:03:30"),
        )
        assert_screen_clean(screen, refs, "owner change Home")
        assert_selected_block(
            screen,
            "Changing owner task",
            ("run completed", "no check result", "Check not recorded", "completed"),
            "owner change Home selection",
        )
        detail = open_detail(
            session,
            "Changing owner task",
            ("completed", "no check result is recorded", "Check not recorded"),
            "owner change selected owner Enter",
            timeout,
            refs,
            forbidden=("New urgent owner", "waiting for your approval"),
        )
        require(
            screen_has_any(detail, ("completed", "no check result is recorded", "Check not recorded")),
            f"owner change detail missing completed state: {screen_excerpt(detail)}",
        )
        restored = press_escape_to_home(session, "owner change Esc restore", timeout)
        assert_screen_clean(restored, refs, "owner change restored")
        assert_selected_block(
            restored,
            "Changing owner task",
            ("run completed", "no check result", "Check not recorded", "completed"),
            "owner change restored",
        )
        session.send_key("\x1b[A")
        session.pump(0.15)
        screen = session.text()
        assert_selected_block(screen, "New urgent owner", WAIT_REASON_PHRASES, "owner change select new urgent owner")
        detail_new = open_detail(
            session,
            "New urgent owner",
            WAIT_REASON_PHRASES,
            "owner change new urgent Enter",
            timeout,
            refs,
            forbidden=("Changing owner task", "run completed"),
        )
        require(
            screen_has_any(detail_new, WAIT_REASON_PHRASES),
            f"owner change new urgent detail missing wait: {screen_excerpt(detail_new)}",
        )
        press_escape_to_home(session, "owner change new urgent Esc", timeout)
        session.finish()
        return "live resolution moved selected owner across sections while a new urgent owner arrived; Enter/Esc stayed exact"
    finally:
        session.close()


def pi_message(offset, event_id, role, **data):
    return {
        "type": "message",
        "id": event_id,
        "timestamp": stamp(offset),
        "message": {"role": role, **data},
    }


def add_fixture_task(f, title, source_id, session_id, project):
    workspace = f.home / "workspaces" / project
    workspace.mkdir(parents=True, exist_ok=True)
    task = str(
        f.data("task", "add", "--title", title, "--workspace", str(workspace))["id"]
    )
    f.cli("task", "link", task, "--source-id", source_id, "--session-id", session_id)
    return task, workspace


def content_preview_command(f, config, source_id, kind, edit):
    identity = edit.get("identity") or {}
    return [
        str(f.bin / "agenturm"),
        "content",
        "preview",
        "--db",
        str(f.db),
        "--config",
        str(config),
        "--source-id",
        source_id,
        "--kind",
        kind,
        "--session-id",
        identity.get("session_id") or "",
        "--turn-id",
        identity.get("turn_id") or "turn",
        "--operation-id",
        identity.get("operation_id") or "operation",
        "--event-id",
        edit["event_id"],
        "--revision",
        str(edit["revision"]),
    ]


def enabled_grant_count(db):
    try:
        with closing(sqlite3.connect(db)) as connection:
            return connection.execute(
                "SELECT COUNT(*) FROM agenturm_content_grants WHERE enabled = 1"
            ).fetchone()[0]
    except sqlite3.Error:
        return 0


def case_denied_revoked_content(root, binaries, width, height, monochrome, timeout):
    f = Fixture(root, binaries)
    restricted_source = "harness.pi.restricted-live"
    healthy_source = "harness.pi.healthy-live"
    restricted_session = "session-restricted-live"
    healthy_session = "session-healthy-live"
    restricted_rows = [
        {"type": "session", "id": restricted_session, "timestamp": stamp(0)},
        pi_message(10, "restricted-request", "user", content=CANARY),
        pi_message(
            20,
            "restricted-edit",
            "assistant",
            stopReason="toolUse",
            content=[
                {
                    "type": "toolCall",
                    "id": "call-restricted-edit",
                    "name": "edit",
                    "arguments": {
                        "path": "src/restricted.rs",
                        "oldText": CANARY,
                        "newText": "synthetic redacted replacement",
                    },
                }
            ],
        ),
        pi_message(
            30,
            "restricted-check",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        pi_message(40, "restricted-done", "assistant", stopReason="stop", content=[]),
    ]
    healthy_rows = [
        {"type": "session", "id": healthy_session, "timestamp": stamp(5)},
        pi_message(15, "healthy-request", "user", content="Synthetic healthy request"),
        pi_message(25, "healthy-done", "assistant", stopReason="stop", content=[]),
    ]
    config = configured_harnesses(
        f,
        [
            ("pi", "restricted-live", restricted_source, restricted_rows),
            ("pi", "healthy-live", healthy_source, healthy_rows),
        ],
    )
    output = f.cli("collect", "--config", str(config))
    if "0 source failures" not in output:
        raise FixtureError(f"content fixture collect failed: {output[:400]}")
    _, restricted_ws = add_fixture_task(f, "Restricted review", restricted_source, restricted_session, "restricted-live")
    _, healthy_ws = add_fixture_task(f, "Healthy arrival", healthy_source, healthy_session, "healthy-live")
    restricted_file = f.home / "restricted-live.jsonl"
    healthy_file = f.home / "healthy-live.jsonl"
    observations_r = json.loads(
        f.cli("query", "--harness-id", restricted_source, "--session-id", restricted_session, "--limit", "80")
    )["observations"]
    edit = next(
        row for row in observations_r if (row.get("observation") or {}).get("kind") == "file_change"
    )
    refs = [
        ("source_id", restricted_source),
        ("source_id", healthy_source),
        ("session_id", restricted_session),
        ("session_id", healthy_session),
        ("canary", CANARY),
        ("home_path", str(f.home.resolve())),
        ("workspace", str(restricted_ws.resolve())),
        ("workspace", str(healthy_ws.resolve())),
    ]
    for row in observations_r:
        refs.append(("event_id", row.get("event_id")))
    for key, value in (edit.get("identity") or {}).items():
        if value:
            refs.append((key, value))
    session = launch_home(f, width, height, timeout, monochrome=monochrome)
    try:
        screen = initial_home(
            session,
            lambda text: screen_has(text, "Restricted review")
            and screen_has_any(text, ("test check failed", "recorded check failed", "A recorded check failed."))
            and screen_has(text, "Healthy arrival")
            and screen_has(text, "run completed, but no check result is recorded"),
            "denied/revoked content initial Home",
            timeout,
            refs,
        )
        assert_screen_clean(screen, refs, "content initial Home")
        require(
            enabled_grant_count(f.db) == 0,
            "content initial Home: opening Home created a content grant",
        )
        grant_out = f.cli(
            "content",
            "grant",
            "--config",
            str(config),
            "--source-id",
            restricted_source,
            "--kind",
            "pi.edit_detail",
        )
        require(
            "Approved Pi file edit preview" in grant_out and CANARY not in grant_out,
            "content grant did not report clean approval",
        )
        require(enabled_grant_count(f.db) == 1, "content grant did not become active")
        preview = content_preview_command(f, config, restricted_source, "pi.edit_detail", edit)
        before_revoke = subprocess.run(
            preview,
            cwd=f.home,
            env=f.env,
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
        require(
            before_revoke.returncode == 0
            and CANARY in before_revoke.stdout
            and CANARY not in before_revoke.stderr,
            "granted content preview did not reflect the active grant boundary",
        )
        revoke_out = f.cli(
            "content",
            "revoke",
            "--source-id",
            restricted_source,
            "--kind",
            "pi.edit_detail",
        )
        require(
            "revoked" in revoke_out.lower() and CANARY not in revoke_out,
            "content revoke did not report clean revocation",
        )
        require(enabled_grant_count(f.db) == 0, "content revoke did not disable the grant")
        denied_preview = subprocess.run(
            preview,
            cwd=f.home,
            env=f.env,
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
        require(
            denied_preview.returncode != 0
            and denied_preview.stdout == ""
            and CANARY not in (denied_preview.stdout + denied_preview.stderr),
            "revoked content preview was not denied cleanly",
        )
        session.pump(0.4)
        assert_screen_clean(session.text(), refs, "content after revoke Home")
        original_mode = restricted_file.stat().st_mode & 0o777
        restricted_file.chmod(0o000)
        try:
            denied_collect = subprocess.run(
                [
                    str(f.bin / "agenturm"),
                    "collect",
                    "--config",
                    str(config),
                    "--db",
                    str(f.db),
                ],
                cwd=f.home,
                env=f.env,
                capture_output=True,
                text=True,
                timeout=30,
                check=False,
            )
        finally:
            restricted_file.chmod(original_mode)
        denied_output = denied_collect.stdout + denied_collect.stderr
        require(
            denied_collect.returncode != 0
            and "source failure" in denied_output
            and CANARY not in denied_output,
            "denied source read was not reported as a clean source failure",
        )
        session.pump(0.4)
        after_denial_screen = session.text()
        assert_screen_clean(after_denial_screen, refs, "content after denied source read Home")
        require(
            screen_has(after_denial_screen, "Restricted review"),
            f"denied source read erased retained metadata: {screen_excerpt(after_denial_screen)}",
        )
        with healthy_file.open("a", encoding="utf-8") as output_file:
            output_file.write(
                json.dumps(
                    pi_message(
                        200,
                        "healthy-check-live",
                        "bashExecution",
                        command="cargo test -p checkout",
                        exitCode=1,
                        cancelled=False,
                        output=CANARY,
                    )
                )
                + "\n"
            )
        live_out = f.cli("collect", "--config", str(config))
        require(
            "0 source failures" in live_out
            and "committed" in live_out
            and CANARY not in live_out,
            f"healthy live collect failed: {live_out[:400]}",
        )
        healthy_observations = json.loads(
            f.cli("query", "--harness-id", healthy_source, "--session-id", healthy_session, "--limit", "80")
        )["observations"]
        if not any(
            (row.get("observation") or {}).get("kind") == "check"
            and (row.get("observation") or {}).get("result") == "failed"
            for row in healthy_observations
        ):
            raise FixtureError("healthy live collect did not admit a failed check")
        screen = live_wait(
            session,
            lambda text: screen_has(text, "Restricted review")
            and screen_has(text, "Healthy arrival")
            and screen_has_any(text, ("test check failed", "recorded check failed", "A recorded check failed."))
            and not screen_has(text, "run completed, but no check result is recorded")
            and enabled_grant_count(f.db) == 0,
            "denied/revoked content live update without R",
            timeout,
            refs,
            refresh_predicate=lambda text: screen_has(text, "Healthy arrival")
            and screen_has_any(text, ("test check failed", "recorded check failed", "A recorded check failed."))
            and not screen_has(text, "run completed, but no check result is recorded")
            and screen_has(text, "Restricted review"),
        )
        assert_screen_clean(screen, refs, "denied/revoked content final Home")
        require(
            screen_has(screen, "Restricted review") and screen_has(screen, "Healthy arrival"),
            f"denied/revoked content lost retained or new metadata: {screen_excerpt(screen)}",
        )
        session.finish()
        return "content grant/revoke denied cleanly; denied source read kept retained metadata; live update showed both owners without canary/all-clear"
    finally:
        session.close()


def case_return_detail_esc(root, binaries, width, height, monochrome, timeout):
    lf = LiveFixture(root, binaries)
    source = lf.add_source("harness.pi.detail-live", "detail-live")
    source.add(
        session_discovered("disc-detail-urgent", "session-detail-urgent"),
        lifecycle(
            "evt-detail-urgent-running",
            "session-detail-urgent",
            "running",
            850,
            worker="worker-detail-urgent",
            turn="turn-detail-urgent",
        ),
    )
    for index in range(1, 11):
        session_id = f"session-detail-{index:02d}"
        source.add(
            session_discovered(f"disc-detail-{index:02d}", session_id),
            lifecycle(
                f"evt-detail-{index:02d}-life",
                session_id,
                "completed",
                100 + index * 10,
                worker=f"worker-detail-{index:02d}",
                turn=f"turn-detail-{index:02d}",
            ),
            check(
                f"evt-detail-{index:02d}-check",
                session_id,
                "failed",
                105 + index * 10,
                worker=f"worker-detail-{index:02d}",
                turn=f"turn-detail-{index:02d}",
                operation=f"op-detail-{index:02d}",
            ),
        )
    lf.collect_all()
    for index in range(1, 11):
        lf.add_task(
            f"Position task {index:02d}",
            source.id,
            f"session-detail-{index:02d}",
            f"detail-{index:02d}",
        )
    lf.add_task("Urgent arrival", source.id, "session-detail-urgent", "detail-urgent")
    refs = lf.refs()
    session = launch_home(lf.f, width, height, timeout, monochrome=monochrome)
    try:
        initial_home(
            session,
            lambda text: screen_has(text, "Position task 10")
            and screen_has(text, "Ready for review")
            and screen_has(text, "test check failed"),
            "detail return initial Home",
            timeout,
            refs,
        )
        screen = select_row(
            session,
            "Position task 06",
            ("test check failed",),
            "detail return select middle owner",
        )
        assert_screen_clean(screen, refs, "detail return selected middle owner")
        detail = open_detail(
            session,
            "Position task 06",
            ("test · failed", "Recorded failure"),
            "detail return Enter middle owner",
            timeout,
            refs,
        )
        require(
            screen_has(detail, "Position task 06") and not screen_has(detail, "Position task 10"),
            f"detail return: wrong owner opened: {screen_excerpt(detail)}",
        )
        source.add(
            native_request(
                "evt-detail-urgent-request",
                "session-detail-urgent",
                "9" * 64,
                910,
                worker="worker-detail-urgent",
                turn="turn-detail-urgent",
                operation="op-detail-urgent",
            )
        )
        _, committed, _ = lf.collect()
        require(committed > 0, "detail return live collect committed no observations")
        lf.assert_archived([(source.id, "evt-detail-urgent-request", "session-detail-urgent")])
        screen = press_escape_to_home(session, "detail return Esc from detail", timeout)
        assert_screen_clean(screen, refs, "detail return after Esc")
        screen = live_wait(
            session,
            lambda text: screen_has(text, "While away")
            and "Position task 06" in selected_block(text),
            "detail return Home shows live arrival while preserving selected position",
            timeout,
            refs,
            refresh_predicate=lambda text: screen_has(text, "While away")
            or screen_has(text, "Needs a response"),
        )
        assert_screen_clean(screen, refs, "detail return updated Home")
        assert_selected_block(screen, "Position task 06", ("test check failed",), "detail return updated selection")
        detail_again = open_detail(
            session,
            "Position task 06",
            ("test · failed", "Recorded failure"),
            "detail return Enter again",
            timeout,
            refs,
            forbidden=("Urgent arrival",),
        )
        require(
            screen_has(detail_again, "Position task 06") and not screen_has(detail_again, "Urgent arrival"),
            f"detail return: position restore opened wrong owner: {screen_excerpt(detail_again)}",
        )
        restored = press_escape_to_home(session, "detail return final Esc", timeout)
        assert_screen_clean(restored, refs, "detail return final restored")
        assert_selected_block(restored, "Position task 06", ("test check failed",), "detail return final restored")
        session.finish()
        return "Enter opened exact middle owner; live arrival during detail preserved selected position after Esc; re-Enter opened same owner"
    finally:
        session.close()


def case_large_history_25_501(root, binaries, width, height, monochrome, timeout):
    lf = LiveFixture(root, binaries)
    source = lf.add_source("harness.pi.large-live", "large-live")
    for index in range(1, 26):
        session_id = f"session-large-{index:02d}"
        source.add(
            session_discovered(f"evt-large-disc-{index:02d}", session_id),
            lifecycle(
                f"evt-large-life-{index:02d}",
                session_id,
                "completed",
                10 + index,
                worker=f"worker-large-{index:02d}",
                turn=f"turn-large-{index:02d}",
            ),
            check(
                f"evt-large-check-{index:02d}",
                session_id,
                "failed" if index == 1 else "passed",
                2000 if index == 1 else 20 + index,
                worker=f"worker-large-{index:02d}",
                turn=f"turn-large-{index:02d}",
                operation=f"op-large-{index:02d}",
            ),
        )
    for number in range(1, 501):
        source.add(
            message_record(
                f"evt-large-msg-{number:03d}",
                "session-large-01",
                1000 + number,
                role="assistant",
                worker="worker-large-01",
                turn="turn-large-01",
            )
        )
    lf.collect_all()
    for index in range(1, 26):
        lf.add_task(
            f"Large task {index:02d}",
            source.id,
            f"session-large-{index:02d}",
            f"large-{index:02d}",
        )
    observations = lf.query_observations(source.id, limit=2000)
    sessions = {
        (row.get("identity") or {}).get("session_id")
        for row in observations
        if (row.get("identity") or {}).get("session_id")
    }
    if len(sessions) < 25 or len(observations) < 501:
        raise FixtureError(
            f"large fixture admitted only {len(sessions)} sessions / {len(observations)} observations"
        )
    refs = lf.refs()
    session = launch_home(lf.f, width, height, max(timeout, 6.0), monochrome=monochrome)
    try:
        screen = initial_home(
            session,
            lambda text: screen_has(text, "Large task 01")
            and screen_has(text, "test check failed")
            and has_bound_disclosure(text),
            "large history initial bounded Home",
            max(timeout, 6.0),
            refs,
        )
        assert_screen_clean(screen, refs, "large history initial Home")
        if not has_bound_disclosure(screen):
            raise CaseFailure(
                "partial_disclosure_missing",
                f"large history initial Home did not disclose pagination/truncation: {screen_excerpt(screen)}",
            )
        source.add(
            native_request(
                "evt-large-new-request",
                "session-large-02",
                "7" * 64,
                3000,
                worker="worker-large-02",
                turn="turn-large-02",
                operation="op-large-02",
            )
        )
        _, committed, _ = lf.collect()
        require(committed > 0, "large history live collect committed no observations")
        lf.assert_archived([(source.id, "evt-large-new-request", "session-large-02")])
        screen = live_wait(
            session,
            lambda text: screen_has(text, "Large task 02")
            and screen_has(text, "Needs a response")
            and screen_has(text, "Large task 01")
            and has_bound_disclosure(text),
            "large history live wait appears without R while staying bounded",
            max(timeout, 6.0),
            refs,
            refresh_predicate=lambda text: screen_has(text, "Large task 02")
            and screen_has(text, "Needs a response"),
        )
        assert_screen_clean(screen, refs, "large history updated Home")
        require(
            screen_has(screen, "Large task 01") and screen_has(screen, "Large task 02"),
            f"large history update lost a row: {screen_excerpt(screen)}",
        )
        session.finish()
        return (
            f"archive verified {len(sessions)} sessions / {len(observations)} observations; bounded Home "
            "disclosed limits and updated live without R"
        )
    finally:
        session.close()


def case_idle_resources(root, binaries, width, height, monochrome, timeout):
    lf = LiveFixture(root, binaries)
    source = lf.add_source("harness.pi.idle-live", "idle-live")
    for index in range(1, 25):
        session_id = f"session-idle-{index:02d}"
        source.add(
            session_discovered(f"evt-idle-disc-{index:02d}", session_id),
            lifecycle(
                f"evt-idle-life-{index:02d}",
                session_id,
                "completed",
                100 + index,
                worker=f"worker-idle-{index:02d}",
                turn=f"turn-idle-{index:02d}",
            ),
            check(
                f"evt-idle-check-{index:02d}",
                session_id,
                "failed",
                200 + index,
                worker=f"worker-idle-{index:02d}",
                turn=f"turn-idle-{index:02d}",
                operation=f"op-idle-{index:02d}",
            ),
        )
        for number in range(1, 9):
            source.add(
                message_record(
                    f"evt-idle-msg-{index:02d}-{number:02d}",
                    session_id,
                    300 + number,
                    role="assistant",
                    worker=f"worker-idle-{index:02d}",
                    turn=f"turn-idle-{index:02d}",
                )
            )
    lf.collect_all()
    for index in range(1, 25):
        lf.add_task(
            f"Idle task {index:02d}",
            source.id,
            f"session-idle-{index:02d}",
            f"idle-{index:02d}",
        )
    refs = lf.refs()
    session = launch_home(lf.f, width, height, max(timeout, 6.0), monochrome=monochrome)
    try:
        screen = initial_home(
            session,
            lambda text: screen_has(text, "Idle task 24")
            and screen_has(text, "Ready for review")
            and screen_has(text, "test check failed"),
            "idle resource initial Home",
            max(timeout, 6.0),
            refs,
        )
        assert_screen_clean(screen, refs, "idle resource initial Home")
        session.wait_stable(IDLE_SETTLE_S)
        metrics = measure_idle_window(session, IDLE_DURATION_S)
        final_screen = session.text()
        assert_screen_clean(final_screen, refs, "idle resource final Home")
        try:
            assert_idle_budget(metrics, "idle Decision Home")
        except ResourceRegression as error:
            error.metrics = {**metrics, "screen_excerpt": screen_excerpt(final_screen)}
            raise
        session.finish()
        return {
            "summary": "idle Decision Home stayed within read/CPU/FD/repaint budgets",
            "metrics": metrics,
        }
    finally:
        session.close()


CASES = [
    ("late_explicit_wait", case_late_explicit_wait, "late explicit approval request appears live without R"),
    ("resolution", case_resolution, "pending wait resolves live without R"),
    ("failure_pass_retry_later_edit", case_failure_pass_retry_later_edit, "failure -> retry pass -> later edit live sequence"),
    ("same_title_owners", case_same_title_owners, "same-title owners stay isolated through live update/Enter/Esc"),
    ("worker_ambiguity", case_worker_ambiguity, "ambiguous workers keep exact-owner evidence through live update"),
    ("paused_collector", case_paused_collector, "paused collector isolation then live update after resume"),
    ("out_of_order_replies", case_out_of_order_replies, "rapid commit burst newest state wins without wrong owner"),
    ("owner_change", case_owner_change, "selected owner survives section change plus new urgent owner"),
    ("denied_revoked_content", case_denied_revoked_content, "denied/revoked content boundary and live metadata update"),
    ("return_detail_esc", case_return_detail_esc, "detail Esc restores exact owner/position after live arrival"),
    ("large_history_25_501", case_large_history_25_501, "25 sessions and 501 events bounded disclosure plus live update"),
    ("idle_resources", case_idle_resources, "idle read/refresh/CPU/FD budget on archive Home"),
]
CASE_NAMES = [name for name, _, _ in CASES]


def parse_sizes(values):
    if not values:
        return list(DEFAULT_SIZES)
    parsed = []
    for value in values:
        match = re.fullmatch(r"(\d+)x(\d+)", value)
        if match is None:
            raise SystemExit(f"--size must be WxH, got {value!r}")
        width, height = int(match.group(1)), int(match.group(2))
        if width < 60 or height < 18:
            raise SystemExit("--size must be at least 60x18")
        if (width, height) not in parsed:
            parsed.append((width, height))
    return parsed


def parse_modes(values):
    if not values:
        return list(DEFAULT_MODES)
    parsed = []
    for value in values:
        if value not in ("normal", "monochrome"):
            raise SystemExit(f"--mode must be normal or monochrome, got {value!r}")
        if value not in parsed:
            parsed.append(value)
    return parsed


def sanitize_diagnostic(text):
    sanitized = str(text)
    for canary in (CANARY, "fixture-payload-not-for-display", PRIVACY_MARKER):
        sanitized = sanitized.replace(canary, "[redacted-canary]")
    patterns = (
        (re.compile(r"(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"), "[redacted-uuid]"),
        (re.compile(r"(?i)\b[0-9a-f]{32,}\b"), "[redacted-hex]"),
        (re.compile(r"(?i)\bevt-[A-Za-z0-9._-]+"), "[redacted-event]"),
        (re.compile(r"(?i)\bsession-[A-Za-z0-9._-]+"), "[redacted-session]"),
        (re.compile(r"(?i)\bworker-[A-Za-z0-9._-]+"), "[redacted-worker]"),
        (re.compile(r"(?i)\bturn-[A-Za-z0-9._-]+"), "[redacted-turn]"),
        (re.compile(r"(?i)\bop-[A-Za-z0-9._-]+"), "[redacted-operation]"),
        (re.compile(r"(?i)\bharness\.[A-Za-z0-9._-]+"), "[redacted-source]"),
        (re.compile(r"(?i)\bprivate-[A-Za-z0-9._-]+"), "[redacted-request]"),
        (re.compile(r"/tmp/[^\s|,;\"']+"), "[redacted-path]"),
        (re.compile(r"/home/[^\s|,;\"']+"), "[redacted-path]"),
    )
    for pattern, replacement in patterns:
        sanitized = pattern.sub(replacement, sanitized)
    return sanitized


def binary_metadata(bin_dir):
    required = ("agenturm", "agenturm-plugin-host", "agenturm-pi-harness")
    missing = [name for name in required if not (bin_dir / name).is_file()]
    if missing:
        raise FixtureError(f"missing binaries in {bin_dir}: {', '.join(missing)}")
    digests = {}
    for name in required:
        digests[name] = hashlib.sha256((bin_dir / name).read_bytes()).hexdigest()
    with tempfile.TemporaryDirectory(prefix="agenturm-live-version-") as tmp:
        version = subprocess.run(
            [str(bin_dir / "agenturm"), "--version"],
            capture_output=True,
            text=True,
            env={"PATH": os.defpath, "LANG": "C.UTF-8", "HOME": tmp},
            cwd=tmp,
            timeout=15,
            check=False,
        )
    if version.returncode != 0 or not version.stdout.strip():
        raise FixtureError(f"agenturm --version failed: {version.stderr or version.stdout}")
    return {
        "bin_dir": str(bin_dir),
        "sha256": digests,
        "version": version.stdout.strip(),
        "version_exit_code": version.returncode,
    }


def git_head():
    result = subprocess.run(
        ["git", "-C", str(ROOT), "rev-parse", "HEAD"],
        capture_output=True,
        text=True,
        check=False,
    )
    return result.stdout.strip() if result.returncode == 0 else None


def git_status_clean():
    result = subprocess.run(
        ["git", "-C", str(ROOT), "status", "--porcelain"],
        capture_output=True,
        text=True,
        check=False,
    )
    return result.returncode == 0 and not result.stdout.strip()


def adapter_roundtrip(root):
    source_root = Path(root) / "source"
    source_root.mkdir()
    (source_root / "plugin_id.txt").write_text(PLUGIN_ID, encoding="utf-8")
    records = [
        session_discovered("evt-self-disc", "session-self"),
        lifecycle("evt-self-life", "session-self", "running", 10, worker="worker-self", turn="turn-self"),
        native_request("evt-self-wait", "session-self", "b" * 64, 20, worker="worker-self", turn="turn-self"),
    ]
    (source_root / "records.json").write_text(
        json.dumps({"canary": CANARY, "records": records}), encoding="utf-8"
    )
    adapter = Path(root) / ADAPTER_NAME
    adapter.write_text(ADAPTER_SOURCE, encoding="utf-8")
    env = dict(os.environ)
    env["AGENTURM_PLUGIN_SOURCE_ROOT"] = str(source_root)
    process = subprocess.Popen(
        [sys.executable, "-B", str(adapter)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
    )

    def send(value):
        payload = json.dumps(value, separators=(",", ":")).encode("utf-8")
        process.stdin.write(struct.pack(">I", len(payload)) + payload)
        process.stdin.flush()

    def read_reply():
        prefix = process.stdout.read(4)
        require(len(prefix) == 4, "adapter self-check: missing reply prefix")
        length = struct.unpack(">I", prefix)[0]
        return json.loads(process.stdout.read(length))

    try:
        send({"type": "hello"})
        hello = read_reply()
        require(
            hello.get("type") == "hello_ack"
            and hello.get("plugin_id") == PLUGIN_ID
            and "source-adapter/1" in hello.get("features", []),
            "adapter self-check: hello handshake drifted",
        )
        send({"type": "poll", "source_id": "harness.pi.self", "cursor": None, "max_records": 2})
        first = read_reply()
        require(
            first.get("type") == "batch"
            and first.get("source_id") == "harness.pi.self"
            and first.get("cursor") == "2"
            and len(first.get("records", [])) == 2,
            "adapter self-check: first poll batch drifted",
        )
        send({"type": "poll", "source_id": "harness.pi.self", "cursor": "2", "max_records": 2})
        second = read_reply()
        require(
            second.get("cursor") == "3"
            and len(second.get("records", [])) == 1
            and second["records"][0]["event_id"] == "evt-self-wait",
            "adapter self-check: second poll did not advance cursor exactly",
        )
        send({"type": "poll", "source_id": "harness.pi.self", "cursor": "3", "max_records": 2})
        empty = read_reply()
        require(
            empty.get("cursor") == "3" and empty.get("records") == [],
            "adapter self-check: drained poll was not empty",
        )
        require(
            CANARY not in json.dumps([first, second, empty]),
            "adapter self-check: private canary leaked from source file",
        )
        send({"type": "stop"})
        process.stdin.close()
        process.wait(timeout=5)
        require(process.returncode == 0, "adapter self-check: adapter did not exit cleanly")
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)


def self_check():
    good_screen = (
        " Agenturm Home  ·  v0.3.32\n"
        " Needs a response · 1\n"
        "› Checkout review                                            2026-12-30 09:02:00\n"
        "  The agent is waiting for your approval.  Enter Read the request\n"
        " Ready for review · 1\n"
        "  Retry settlement job\n"
        "  The recorded test check failed.\n"
    )
    refs = [("session_id", "session-self-4e9a"), ("request_id", "c" * 64)]
    assert_screen_clean(good_screen, refs, "self-check good screen")
    require("Checkout review" in selected_block(good_screen), "self-check selected block failed")
    require(screen_has("wrapped text line", "wrapped text line"), "self-check wrapped matching failed")
    for bad, kind in (
        (good_screen + " No runs need review\n", "false_all_clear"),
        (good_screen + " Current worktree verified\n", "false_green_outcome"),
        (good_screen + f" {CANARY}\n", "privacy_canary_leak"),
        (good_screen + " session-self-4e9a\n", "raw_identifier_leak"),
    ):
        try:
            assert_screen_clean(bad, refs, "self-check bad screen")
        except CaseFailure as error:
            require(error.kind == kind, f"self-check bad screen classified {error.kind!r} not {kind!r}")
        else:
            raise ValueError(f"self-check accepted invalid screen control: {kind}")
    require(
        parse_sizes(["80x24", "60x18"]) == [(80, 24), (60, 18)],
        "self-check size parsing failed",
    )
    require(parse_modes(["monochrome"]) == ["monochrome"], "self-check mode parsing failed")
    metrics = {
        "io_logical_read_bytes_delta": 1024,
        "io_logical_read_bytes_per_s": 243.8,
        "cpu_percent": 0.2,
        "open_fds_delta": 0,
        "screen_changes_delta": 0,
        "paint_events_delta": 0,
    }
    assert_idle_budget(metrics, "self-check idle control")
    for bad_metrics, kind_fragment in (
        ({**metrics, "io_logical_read_bytes_delta": 400_000}, "logical reads"),
        ({**metrics, "open_fds_delta": 2}, "open FDs"),
        ({**metrics, "screen_changes_delta": 1}, "repaint"),
        ({**metrics, "cpu_percent": 3.0}, "CPU"),
    ):
        try:
            assert_idle_budget(bad_metrics, "self-check bad idle control")
        except ResourceRegression as error:
            require(kind_fragment in str(error), "self-check idle failure reason drifted")
        else:
            raise ValueError("self-check accepted idle resource regression")
    manifest_path = DECISION_HOME_FIXTURES / "manifest.json"
    require(manifest_path.is_file(), "self-check decision_home manifest missing")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    require(
        manifest.get("counts", {}).get("sessions", 0) >= 25
        and manifest.get("counts", {}).get("events", 0) >= 501
        and manifest.get("minimums") == {"sessions": 25, "events": 501},
        "self-check decision_home corpus minimums drifted",
    )
    scenarios = set(manifest.get("scenarios", []))
    for scenario in ("explicit_wait", "late_edit", "same_title_owners", "worker_ambiguity", "permission_reversal"):
        require(scenario in scenarios, f"self-check decision_home scenario missing: {scenario}")
    with tempfile.TemporaryDirectory(prefix="agenturm-live-selfcheck-") as scratch:
        adapter_roundtrip(scratch)
    fields = evidence_fields()
    require(
        fields["is_human_result"] is False
        and fields["is_live_qualified"] is False
        and fields["participants"] == 0
        and fields["live_qualified_cells"] == 0,
        "self-check evidence class drifted",
    )
    sanitized = sanitize_diagnostic(
        f"/tmp/secret {CANARY} session-self-4e9a {'a' * 64}"
    )
    require(
        CANARY not in sanitized
        and "session-self-4e9a" not in sanitized
        and "a" * 64 not in sanitized
        and "/tmp/secret" not in sanitized,
        "self-check diagnostic sanitizer drifted",
    )
    print(
        "decision_live_refresh self-check: PASS · screen/privacy/all-clear controls, "
        "size/mode parsing, idle resource controls, adapter protocol round-trip, "
        "decision_home corpus minimums (25 sessions / 501 events), and evidence metadata verified"
    )


def evidence_fields():
    return {
        "evidence_class": EVIDENCE_CLASS,
        "is_human_result": False,
        "is_live_qualified": False,
        "participants": 0,
        "live_qualified_cells": 0,
        "no_human_or_live_claims": True,
        "candidate_reference": CANDIDATE_REFERENCE,
        "note": (
            "Automated synthetic PTY/resource harness only. Disposable synthetic homes; "
            "no operator archive, native transcript, live provider, network, human timing "
            "or participant evidence is used. Results are not release, productivity or "
            "live-qualification claims."
        ),
    }


def build_report(metadata, sizes, modes, selected_cases, runs, elapsed_s):
    passed = sum(1 for row in runs if row["status"] == "PASS")
    failed = sum(1 for row in runs if row["status"] == "FAIL")
    errors = sum(1 for row in runs if row["status"] == "ERROR")
    failure_kinds = {}
    for row in runs:
        if row["status"] != "PASS":
            kind = row.get("failure_kind") or "unknown"
            failure_kinds[kind] = failure_kinds.get(kind, 0) + 1
    report = {
        "schema": SCHEMA,
        "tool": "scripts/usability/decision_live_refresh.py",
        "ticket": "agenturm-8gr.46",
        "candidate_reference": CANDIDATE_REFERENCE,
        "source_head": git_head(),
        "source_worktree_clean": git_status_clean(),
        "binary": metadata,
        "filters": {
            "sizes": [f"{w}x{h}" for w, h in sizes],
            "modes": modes,
            "cases": selected_cases,
        },
        "budgets": {
            "live_wait_timeout_s": None,
            "idle_duration_s": IDLE_DURATION_S,
            "idle_read_budget_bytes": IDLE_READ_BUDGET_BYTES,
            "idle_cpu_budget_percent": IDLE_CPU_BUDGET_PERCENT,
            "idle_fd_delta_budget": IDLE_FD_DELTA_BUDGET,
            "idle_repaint_budget": 0,
        },
        **evidence_fields(),
        "summary": {
            "total": len(runs),
            "passed": passed,
            "failed": failed,
            "errors": errors,
            "failure_kinds": failure_kinds,
        },
        "runs": runs,
        "elapsed_s": round(elapsed_s, 3),
        "limitations": [
            "Synthetic metadata-only disposable homes and a disposable configured adapter; no provider, network, operator database or native transcript is read.",
            "Linux PTY and /proc resource measurement only; pyte decodes terminal cells and does not measure terminal-emulator presentation latency.",
            "Automated synthetic results are not human evidence, participant results, live qualification or a release/productivity claim.",
            "Live refresh is asserted against the Decision Home copy rendered by the supplied candidate binary; no production code is modified by this script.",
            "Idle budget checks a short archive observation window; resource baselines and release gating belong to the separate performance harness.",
            "No human/live gate is exercised or closed by this script.",
        ],
    }
    return report


def write_markdown(path, report):
    summary = report["summary"]
    lines = [
        "# Decision Home live refresh/resource regression archive (synthetic automated only)",
        "",
        "**Evidence class:** automated synthetic PTY/resource harness only. No human participants, human timings, live-required provider qualification, network, operator archive or native transcript was used. Results are not release, productivity or live-qualification claims.",
        "",
        f"- Schema: `{report['schema']}`",
        f"- Ticket: `{report['ticket']}`",
        f"- Candidate reference base: `{report['candidate_reference']}`",
        f"- Source HEAD: `{report.get('source_head')}`",
        f"- Binary: `{report['binary'].get('version')}` · SHA-256 `{report['binary']['sha256'].get('agenturm')}`",
        f"- Filters: sizes `{', '.join(report['filters']['sizes'])}` · modes `{', '.join(report['filters']['modes'])}`",
        f"- Result: **{summary['passed']} passed, {summary['failed']} failed, {summary['errors']} fixture/script errors** of {summary['total']} rows",
        "",
        "## Results by case",
        "",
        "| Case | Size | Mode | Status | Failure kind | Detail |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for row in report["runs"]:
        detail = row["detail"].replace("|", "\\|").replace("\n", " ")
        if len(detail) > 220:
            detail = detail[:220] + "…"
        lines.append(
            f"| `{row['case']}` | {row['width']}x{row['height']} | {row['mode']} | **{row['status']}** | "
            f"{row.get('failure_kind') or '—'} | {detail} |"
        )
    if summary["failure_kinds"]:
        lines.extend(["", "## Failure classification", ""])
        for kind, count in sorted(summary["failure_kinds"].items()):
            lines.append(f"- `{kind}`: {count}")
        lines.append("")
        lines.append(
            "`stale_home_refresh_missing` means the fixture verified the collector/archive commit, "
            "the Home screen did not update without R, and the same state appeared after one "
            "diagnostic manual R. `idle_resource_regression` means the idle metric exceeded its "
            "explicit budget. Other failure kinds identify non-stale assertion/fixture errors."
        )
    lines.extend(["", "## Resource metrics", ""])
    wrote_metrics = False
    for row in report["runs"]:
        if row.get("metrics"):
            wrote_metrics = True
            lines.append(f"### `{row['case']}` · {row['width']}x{row['height']} · {row['mode']}")
            lines.append("")
            for key, value in sorted(row["metrics"].items()):
                if key == "screen_excerpt":
                    continue
                lines.append(f"- `{key}`: `{value}`")
            lines.append("")
    if not wrote_metrics:
        lines.append("No resource metrics collected in this filtered run.")
        lines.append("")
    lines.extend(
        [
            "## Evidence class and limitations",
            "",
            "- Automated synthetic PTY/resource harness only; no human result, human timing, participant, live-qualified provider cell or release/productivity claim.",
            "- Disposable synthetic homes only; no operator database, native transcript, network or live provider is read.",
            "- Linux PTY and `/proc` measurement only; pyte decoded cell changes are not terminal-emulator presentation latency.",
            "- A live wait failure is only classified as `stale_home_refresh_missing` after verifying the archive commit and observing the expected update after manual R; diagnostic R never converts a failure into a pass.",
            "- Production code, existing harness files and thresholds were not modified by this script.",
            "",
            "## Raw run caveats",
            "",
            "- `status=PASS` rows satisfy all assertions for this synthetic regression run.",
            "- `status=FAIL` rows are product-facing assertion failures; see failure kind and detail.",
            "- `status=ERROR` rows are harness/fixture/script errors and are not counted as expected candidate failures.",
        ]
    )
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def run(args):
    if args.self_check:
        try:
            self_check()
        except Exception as error:
            print(f"decision_live_refresh self-check FAILED: {error}", file=sys.stderr)
            return 2
        return 0
    if args.bin_dir is None:
        raise SystemExit("--bin-dir is required unless --self-check is set")
    if pyte is None:
        raise SystemExit(
            "pyte is required for PTY runs; use UV_OFFLINE=1 uv run --no-project "
            "--with pyte==0.8.2 python -B ..."
        )
    bin_dir = args.bin_dir.resolve()
    try:
        metadata = binary_metadata(bin_dir)
    except Exception as error:
        print(f"binary preflight failed: {error}", file=sys.stderr)
        return 2
    sizes = parse_sizes(args.size)
    modes = parse_modes(args.mode)
    selected_cases = args.case or list(CASE_NAMES)
    unknown = [name for name in selected_cases if name not in CASE_NAMES]
    if unknown:
        raise SystemExit(f"unknown --case: {', '.join(unknown)}")
    case_map = {name: (func, desc) for name, func, desc in CASES}
    runs = []
    started = time.monotonic()
    for width, height in sizes:
        for mode in modes:
            monochrome = mode == "monochrome"
            label = f"{width}x{height} {'monochrome' if monochrome else 'normal'}"
            for name in selected_cases:
                function, description = case_map[name]
                case_started = time.monotonic()
                with tempfile.TemporaryDirectory(prefix=f"agenturm-live-{name}-") as scratch:
                    root = Path(scratch)
                    try:
                        outcome = function(root, bin_dir, width, height, monochrome, args.timeout)
                        if isinstance(outcome, dict):
                            detail = outcome.get("summary", "passed")
                            metrics = outcome.get("metrics")
                        else:
                            detail = str(outcome)
                            metrics = None
                        status = "PASS"
                        failure_kind = None
                    except CaseFailure as error:
                        status = "FAIL"
                        failure_kind = error.kind
                        detail = str(error)
                        metrics = error.metrics
                    except FixtureError as error:
                        status = "ERROR"
                        failure_kind = "fixture_or_script_error"
                        detail = str(error)
                        metrics = None
                    except Exception as error:
                        status = "ERROR"
                        failure_kind = "unexpected_script_error"
                        detail = f"{type(error).__name__}: {error}"
                        metrics = None
                duration = round(time.monotonic() - case_started, 3)
                sanitized_detail = sanitize_diagnostic(detail)
                row = {
                    "case": name,
                    "description": description,
                    "size": label,
                    "width": width,
                    "height": height,
                    "mode": mode,
                    "status": status,
                    "failure_kind": failure_kind,
                    "detail": sanitized_detail,
                    "duration_s": duration,
                    "metrics": metrics,
                }
                if metrics and "screen_excerpt" in metrics:
                    row["metrics"] = {
                        **metrics,
                        "screen_excerpt": sanitize_diagnostic(metrics["screen_excerpt"]),
                    }
                runs.append(row)
                tail = "" if failure_kind is None else f" [{failure_kind}]"
                print(f"  {status} {label} · {name}{tail}: {sanitized_detail}")
            passed = sum(1 for row in runs if row["size"] == label and row["status"] == "PASS")
            failed = sum(1 for row in runs if row["size"] == label and row["status"] == "FAIL")
            errors = sum(1 for row in runs if row["size"] == label and row["status"] == "ERROR")
            print(f"{label}: {passed} passed, {failed} failed, {errors} fixture/script errors")
    elapsed = time.monotonic() - started
    report = build_report(metadata, sizes, modes, selected_cases, runs, elapsed)
    report["budgets"]["live_wait_timeout_s"] = args.timeout
    print(
        f"decision_live_refresh: {report['summary']['passed']}/{report['summary']['total']} passed, "
        f"{report['summary']['failed']} failed, {report['summary']['errors']} fixture/script errors · "
        f"{EVIDENCE_CLASS} (no human/live claims)"
    )
    if args.output_json:
        path = Path(args.output_json)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(report, indent=2, sort_keys=False) + "\n", encoding="utf-8")
        print(f"JSON report written: {path}")
    if args.output_md:
        write_markdown(args.output_md, report)
        print(f"Markdown report written: {args.output_md}")
    if report["summary"]["errors"]:
        return 2
    return 0 if report["summary"]["failed"] == 0 else 1


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--self-check", action="store_true", help="offline self-check controls only")
    parser.add_argument("--bin-dir", type=Path, help="directory with agenturm, plugin host and pi harness binaries")
    parser.add_argument(
        "--size",
        action="append",
        help="limit to WxH (repeatable, e.g. --size 80x24); default canonical 80x24",
    )
    parser.add_argument(
        "--mode",
        action="append",
        choices=["normal", "monochrome"],
        help="limit display mode (repeatable); default normal",
    )
    parser.add_argument(
        "--case",
        action="append",
        choices=CASE_NAMES,
        help="limit to selected case(s); repeatable",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=DEFAULT_TIMEOUT,
        help=f"per live wait timeout seconds (default {DEFAULT_TIMEOUT})",
    )
    parser.add_argument("--output-json", type=Path, help="write sanitized JSON archive to this path")
    parser.add_argument("--output-md", type=Path, help="write sanitized Markdown archive to this path")
    args = parser.parse_args(argv)
    return run(args)


if __name__ == "__main__":
    sys.exit(main())
