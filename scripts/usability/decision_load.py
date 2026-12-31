#!/usr/bin/env python3
"""Reproducible resource-budget and stress harness for the Agenturm cockpit.

This script is a measurement harness, not a source of human-product claims. It
creates disposable, isolated HOME/state trees and synthetic histories through
the normal configured adapter path, then measures a supplied agenturm binary at
the PTY boundary. It never reads an operator archive, native transcript or
running user service.

Workloads
---------
Two workload definitions share the same sizes, seed, session/source layout and
scenario code. Select one with --workload-definition (default: usage-only).

* usage-only (default, stock B8 fixture): every synthetic event is a usage
  observation (`kind: "usage"`). This workload is kept honest: on a usage-only
  history the decision-first Home can legitimately render only a
  capture-attention banner (`Capture attention · N items · existing review
  view · 0 show all runs`) with no selectable row. The harness detects that
  terminal state explicitly and reports `status: "no_selectable_rows"` with
  banner evidence; it never waits for the full timeout, fabricates a row or
  records a fake timing.
* decision-bearing: the last `sessions` events of each configured source (one
  lifecycle `state: "running"` event per synthetic session, placed at the end
  of the source stream so it stays inside the candidate's 500-observation
  per-session page window) are emitted as lifecycle observations instead of
  usage. All other events remain usage observations. Total observation and
  session counts, sources, seed, adapter protocol, scenario parameters, sample
  sizes and digest inputs are recorded; baseline and candidate run identical
  cloned fixtures with the same fixture digest.

Sample sizes (unchanged for both definitions):
* small: 200 sessions / 20,000 observations / 4 configured sources
* large: 400 sessions / 1,000,000 observations / 16 configured sources
* --smoke miniature: small 16 sessions / 120 observations / 2 sources;
  large 24 sessions / 240 observations / 4 sources.

Every history is deterministic from --seed (default 35035). Fixture setup,
catalog/request-index backfill and checkpointing are completed before any timed
interval. Fixture seeding may take several minutes on the large workload on a
shared host; --seed-timeout-s defaults to 1200 s and seeding is never inside a
timed interval. The report records binary/repo SHA, hardware, workload
definition, fixture sizes/digests, cache conditions, raw samples and sampling
noise. Generated measurements must not be committed.

Scenarios
---------
* start_cold / start_warm: first selectable roster on each archive size.
  Cold evicts the history database/WAL/SHM with posix_fadvise(DONTNEED); the
  executable and OS metadata are not evicted and this is not root drop_caches.
* idle_archive: static archive idle CPU/RSS/IO/PTY paint count.
* idle_collector: separate `collect --watch` idle CPU/RSS/IO and refresh-cycle
  count with no source advance.
* scroll_ingest: Down/Up selection scroll while a separate `collect --watch`
  process ingests synthetic events from one configured source.
* scroll_paused_collector: the same separate collector is SIGSTOPped before
  scrolling; zero collector refresh cycles and zero collector CPU delta are
  checked.
* input_thread_probe: optional strace probe of the cockpit main thread during
  scrolling, checking for non-terminal reads.

When a history renders a legitimate no-selectable-row state (usage-only
decision-first Home capture-attention banner), scenarios report that state as
`no_selectable_rows` instead of hanging or inventing rows. Idle measurement of
the rendered banner state is still valid; scroll, startup timing and the
scroll input probe report `unmeasured` in gate evaluation.

Pre-registered gates (evaluated only for a non-smoke release build with enough
samples, and compared against --baseline when supplied)
-------------------------------------------------------------------------------
* no input-thread reads: zero file read/pread syscalls on the cockpit main
  (input) thread for history/WAL/SHM/source/config or other non-terminal files
  during the scrolling probe.
* p95 key-to-paint < 100 ms for scrolling under ingestion and paused collector.
* <= 10% comparable startup or RSS regression versus baseline; warm uses p95
  latency and p95 RSS peak, cold uses median over evicted history files. A
  regression above 10% must be explained and resolved.

Usage and reproducible commands
-------------------------------
  cargo build --release --locked --bin agenturm --bin agenturm-plugin-host

  # stock usage-only workload (default; honest no-selectable-row state)
  UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
    scripts/usability/decision_load.py --workload-definition usage-only \
      --binary target/release/agenturm \
      --report /tmp/decision-load-usage-only.json --label usage-only-candidate

  # matched decision-bearing workload, identical for baseline and candidate
  UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
    scripts/usability/decision_load.py --workload-definition decision-bearing \
      --binary target/release/agenturm \
      --report /tmp/decision-load-decision-bearing-candidate.json \
      --label decision-bearing-candidate

  # comparable gate run against a baseline report from the same definition
  UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
    scripts/usability/decision_load.py --workload-definition decision-bearing \
      --binary target/release/agenturm \
      --baseline /tmp/decision-load-decision-bearing-baseline.json \
      --report /tmp/decision-load-decision-bearing-candidate.json \
      --label decision-bearing-candidate

Smoke wiring check (miniature workloads; not a release/gate result):
  UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
    scripts/usability/decision_load.py --smoke --binary <path/to/agenturm>

The generated report records both workload definitions, sample sizes and these
reproducible commands under metadata.workload_definitions and
metadata.reproducible_commands.
"""

import argparse
from contextlib import closing
from datetime import UTC, datetime
import errno
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import pty
import random
import re
import select
import shutil
import signal
import sqlite3
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time

try:
    import pyte
except ImportError as error:  # pragma: no cover - exercised by missing dep
    pyte = None
    PYTE_ERROR = error


SCHEMA = "agenturm-decision-load/1"
DEFAULT_SEED = 35035
BASE_TIME_NS = 1_800_000_000_000_000_000
PLUGIN_ID = "fixture.decision-load-source"
FIXTURE_ADAPTER_NAME = "decision_load_adapter.py"
WORKLOAD_DEFINITIONS = ("usage-only", "decision-bearing")
DEFAULT_WORKLOAD_DEFINITION = "usage-only"
NO_SELECTABLE_STATUS = "no_selectable_rows"
NO_SELECTABLE_SETTLE_S = 0.25
DEFAULT_SEED_TIMEOUT_S = 1200.0

DEFAULT_WORKLOADS = {
    "small": {"observations": 20_000, "sessions": 200, "sources": 4},
    "large": {"observations": 1_000_000, "sessions": 400, "sources": 16},
}
SMOKE_WORKLOADS = {
    "small": {"observations": 120, "sessions": 16, "sources": 2},
    "large": {"observations": 240, "sessions": 24, "sources": 4},
}
SCENARIOS = (
    "start_cold",
    "start_warm",
    "idle_archive",
    "idle_collector",
    "scroll_ingest",
    "scroll_paused_collector",
    "input_thread_probe",
)
MAX_CONFIGURED_SOURCES = 16
DEFAULT_KEYS = 40

PRE_REGISTERED_GATES = {
    "no_input_thread_reads": {
        "statement": (
            "During scrolling, the cockpit main/input thread performs zero "
            "read/pread syscalls on history database, WAL/SHM/sidecars, "
            "configured source files, collection config or other non-terminal "
            "files. Terminal input reads on stdin/tty are excluded."
        ),
        "measurement": (
            "strace -ff -ttt -yy over a scrolling window on an isolated archive; "
            "main-thread trace file identified by its execve line; timestamps "
            "bounded by roster-visible and post-key wall clock."
        ),
        "threshold_non_terminal_reads": 0,
    },
    "p95_key_to_paint_ms": {
        "statement": (
            "p95 key-to-paint (visible selected rostered row change after a "
            "Down/Up key) is under 100 ms while scrolling under active ingestion "
            "and while the separate collector process is paused."
        ),
        "threshold_ms": 100.0,
        "scenarios": ["scroll_ingest", "scroll_paused_collector"],
        "minimum_samples": 20,
    },
    "startup_rss_regression": {
        "statement": (
            "Candidate startup and RSS regress by no more than 10% versus a "
            "comparable baseline run; a larger regression must be explained and "
            "resolved."
        ),
        "relative_max": 0.10,
        "warm_metrics": {
            "startup_p95_ms": "start_warm timing p95",
            "rss_peak_p95_bytes": "start_warm per-launch VmHWM p95",
        },
        "cold_metrics": {
            "startup_median_ms": "start_cold timing median over evicted history",
            "rss_peak_median_bytes": "start_cold VmHWM median over evicted history",
        },
        "comparability": (
            "Same host/kernel/CPU, workload sizes/seed, terminal geometry, "
            "collector interval, cache class, scenario parameters and both "
            "non-smoke release builds."
        ),
    },
}

REPRODUCIBLE_COMMANDS = {
    "usage-only": (
        "UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B "
        "scripts/usability/decision_load.py --workload-definition usage-only "
        "--binary <agenturm-binary> --report /tmp/decision-load-usage-only.json "
        "--label usage-only-run"
    ),
    "decision-bearing": (
        "UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B "
        "scripts/usability/decision_load.py --workload-definition decision-bearing "
        "--binary <agenturm-binary> "
        "--report /tmp/decision-load-decision-bearing.json "
        "--label decision-bearing-run"
    ),
    "decision-bearing-gate": (
        "UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B "
        "scripts/usability/decision_load.py --workload-definition decision-bearing "
        "--binary <agenturm-binary> "
        "--baseline /tmp/decision-load-decision-bearing-baseline.json "
        "--report /tmp/decision-load-decision-bearing-candidate.json "
        "--label decision-bearing-candidate"
    ),
}


def workload_definitions_metadata():
    """Report/help metadata for both workload definitions and sample sizes."""
    sample_sizes = {
        "default": {
            name: {
                "observations": int(spec["observations"]),
                "sessions": int(spec["sessions"]),
                "sources": int(spec["sources"]),
            }
            for name, spec in DEFAULT_WORKLOADS.items()
        },
        "smoke": {
            name: {
                "observations": int(spec["observations"]),
                "sessions": int(spec["sessions"]),
                "sources": int(spec["sources"]),
            }
            for name, spec in SMOKE_WORKLOADS.items()
        },
    }
    return {
        "default": DEFAULT_WORKLOAD_DEFINITION,
        "sample_sizes": sample_sizes,
        "seed": DEFAULT_SEED,
        "seed_timeout_s": DEFAULT_SEED_TIMEOUT_S,
        "definitions": {
            "usage-only": {
                "title": "usage-only (default, stock B8 fixture)",
                "adapter_events": (
                    "every synthetic event is one usage observation (kind=usage); "
                    "no lifecycle or decision-bearing events are injected"
                ),
                "honesty_note": (
                    "on a usage-only history the decision-first Home can render only "
                    "a capture-attention banner with no selectable row; the harness "
                    "reports status=no_selectable_rows with banner evidence instead "
                    "of timing out or fabricating a row or timing"
                ),
                "baseline_candidate_match": (
                    "identical adapter, seed, counts and fixture digest for baseline "
                    "and candidate when both run --workload-definition usage-only"
                ),
                "sample_sizes": sample_sizes,
            },
            "decision-bearing": {
                "title": "decision-bearing (matched baseline+candidate workload)",
                "adapter_events": (
                    "the last `sessions` events of each source (one lifecycle "
                    "state=running event per synthetic session, placed at the end "
                    "of the source stream inside the candidate 500-observation "
                    "per-session page window) are emitted as lifecycle observations; "
                    "all remaining events stay usage observations"
                ),
                "honesty_note": (
                    "synthetic lifecycle evidence is added identically to baseline "
                    "and candidate fixtures; no pre-existing decision branch or "
                    "fixture outside this harness is modified"
                ),
                "baseline_candidate_match": (
                    "identical adapter, seed, counts and fixture digest for baseline "
                    "and candidate when both run --workload-definition decision-bearing"
                ),
                "sample_sizes": sample_sizes,
            },
        },
    }


ADAPTER_SOURCE = '''#!/usr/bin/env python3
"""Generated deterministic synthetic source adapter for decision_load.py."""
import json
import os
from pathlib import Path
import struct
import sys

PLUGIN_ID = "fixture.decision-load-source"
BASE_TIME_NS = 1_800_000_000_000_000_000


def read_integer(path, default):
    try:
        return max(0, int(Path(path).read_text(encoding="utf-8").strip()))
    except (OSError, ValueError):
        return default


def read_exact(stream, size):
    data = stream.read(size)
    return data if len(data) == size else None


def read_request(stream):
    prefix = read_exact(stream, 4)
    if prefix is None:
        return None
    length = struct.unpack(">I", prefix)[0]
    body = read_exact(stream, length)
    if body is None:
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
                    "plugin_id": PLUGIN_ID,
                    "features": ["source-adapter/1", "configured-root/1"],
                },
            )
        elif kind == "poll":
            source_id = request["source_id"]
            try:
                cursor = max(0, int(request.get("cursor") or 0))
            except ValueError:
                cursor = 0
            count = read_integer(root / "count", 0)
            sessions = max(1, read_integer(root / "sessions", 1))
            session_base = read_integer(root / "session_base", 0)
            source_index = read_integer(root / "source_index", 0)
            if count < cursor:
                count = cursor
            max_records = min(max(1, int(request.get("max_records", 256))), 256)
            end = min(count, cursor + max_records)
            records = []
            for n in range(cursor + 1, end + 1):
                session = session_base + ((n - 1) % sessions)
                records.append(
                    {
                        "event_id": f"dl-s{source_index:03d}-{n}",
                        "revision": 0,
                        "time_ns": str(
                            BASE_TIME_NS + n * 1_000_000_000 + source_index * 1_000_000
                        ),
                        "identity": {"session_id": f"bench-{session:04d}"},
                        "kind": "usage",
                        "payload": {
                            "input_tokens": (n * 7) % 1000,
                            "output_tokens": n % 17,
                        },
                    }
                )
            send(
                stdout,
                {
                    "type": "batch",
                    "protocol": 1,
                    "source_id": source_id,
                    "cursor": str(end),
                    "records": records,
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

# Matched decision-bearing adapter: identical to ADAPTER_SOURCE except the last
# `sessions` events of each source become one lifecycle state=running event per
# synthetic session. The stock usage-only ADAPTER_SOURCE is left byte-identical.
_DECISION_BEARING_EVENT_TEMPLATE = """            records = []
            lifecycle_start = max(cursor + 1, count - sessions + 1)
            for n in range(cursor + 1, end + 1):
                session = session_base + ((n - 1) % sessions)
                is_lifecycle = n >= lifecycle_start
                records.append(
                    {
                        "event_id": f"dl-s{source_index:03d}-{n}",
                        "revision": 0,
                        "time_ns": str(
                            BASE_TIME_NS + n * 1_000_000_000 + source_index * 1_000_000
                        ),
                        "identity": {"session_id": f"bench-{session:04d}"},
                        "kind": "lifecycle" if is_lifecycle else "usage",
                        "payload": (
                            {"state": "running"}
                            if is_lifecycle
                            else {
                                "input_tokens": (n * 7) % 1000,
                                "output_tokens": n % 17,
                            }
                        ),
                    }
                )
"""

_USAGE_ONLY_EVENT_TEMPLATE = """            records = []
            for n in range(cursor + 1, end + 1):
                session = session_base + ((n - 1) % sessions)
                records.append(
                    {
                        "event_id": f"dl-s{source_index:03d}-{n}",
                        "revision": 0,
                        "time_ns": str(
                            BASE_TIME_NS + n * 1_000_000_000 + source_index * 1_000_000
                        ),
                        "identity": {"session_id": f"bench-{session:04d}"},
                        "kind": "usage",
                        "payload": {
                            "input_tokens": (n * 7) % 1000,
                            "output_tokens": n % 17,
                        },
                    }
                )
"""

assert ADAPTER_SOURCE.count(_USAGE_ONLY_EVENT_TEMPLATE) == 1
DECISION_BEARING_ADAPTER_SOURCE = ADAPTER_SOURCE.replace(
    _USAGE_ONLY_EVENT_TEMPLATE, _DECISION_BEARING_EVENT_TEMPLATE, 1
)
assert DECISION_BEARING_ADAPTER_SOURCE != ADAPTER_SOURCE


def adapter_source_for(workload_definition):
    if workload_definition == "usage-only":
        return ADAPTER_SOURCE
    if workload_definition == "decision-bearing":
        return DECISION_BEARING_ADAPTER_SOURCE
    raise ValueError(f"unknown workload definition: {workload_definition}")


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def utc_now():
    return datetime.now(UTC).isoformat(timespec="seconds")


def loadavg():
    try:
        one, five, fifteen = os.getloadavg()
        return {"1m": round(one, 3), "5m": round(five, 3), "15m": round(fifteen, 3)}
    except OSError:
        return {"1m": None, "5m": None, "15m": None}


def percentile(sorted_values, fraction):
    if not sorted_values:
        return None
    index = max(0, math.ceil(fraction * len(sorted_values)) - 1)
    return sorted_values[min(index, len(sorted_values) - 1)]


def bootstrap_p95_ci90(values, *, rounds=400, seed=DEFAULT_SEED):
    """Deterministic percentile bootstrap CI for p95 (sampling noise only)."""
    if not values:
        return None
    if len(values) == 1:
        return [round(values[0], 6), round(values[0], 6)]
    rng = random.Random(seed)
    draws = []
    n = len(values)
    for _ in range(rounds):
        sample = sorted(rng.choice(values) for _ in range(n))
        draws.append(percentile(sample, 0.95))
    draws.sort()
    return [round(percentile(draws, 0.025), 6), round(percentile(draws, 0.975), 6)]


def summarize_timing(values, *, metric, unit="ms", noise_seed=DEFAULT_SEED):
    cleaned = [float(value) for value in values]
    ordered = sorted(cleaned)
    if not ordered:
        return {
            "metric": metric,
            "unit": unit,
            "n": 0,
            "p50": None,
            "p95": None,
            "min": None,
            "max": None,
            "mean": None,
            "mad": None,
            "noise": {"p95_bootstrap_ci90": None},
        }
    p50 = statistics.median(ordered)
    mad = statistics.median(abs(value - p50) for value in ordered)
    return {
        "metric": metric,
        "unit": unit,
        "n": len(ordered),
        "p50": round(p50, 6),
        "p95": round(percentile(ordered, 0.95), 6),
        "min": round(ordered[0], 6),
        "max": round(ordered[-1], 6),
        "mean": round(statistics.fmean(ordered), 6),
        "mad": round(mad, 6),
        "noise": {
            "p95_bootstrap_ci90": bootstrap_p95_ci90(cleaned, seed=noise_seed),
            "rule": "90% percentile-bootstrap CI of p95; deterministic seed",
        },
    }


def summarize_values(values, *, metric, digits=3):
    cleaned = [float(value) for value in values if value is not None]
    ordered = sorted(cleaned)
    if not ordered:
        return {"metric": metric, "n": 0, "p50": None, "p95": None, "max": None}
    return {
        "metric": metric,
        "n": len(ordered),
        "p50": round(statistics.median(ordered), digits),
        "p95": round(percentile(ordered, 0.95), digits),
        "max": round(ordered[-1], digits),
    }


def atomic_write(path, text):
    path = Path(path)
    temporary = path.with_name(f".{path.name}.tmp-{os.getpid()}-{time.monotonic_ns()}")
    temporary.write_text(text, encoding="utf-8")
    os.replace(temporary, path)


def isolated_environment(work_root, fixture_root):
    work_root = Path(work_root).resolve()
    fixture_root = Path(fixture_root).resolve()
    home = fixture_root / "home"
    runtime = fixture_root / "runtime"
    tmp = fixture_root / "tmp"
    sandbox_bin = fixture_root / "sandbox" / "bin"
    for directory in (
        home,
        runtime,
        tmp,
        sandbox_bin,
        home / ".config",
        home / ".local" / "state",
        home / ".local" / "share",
        home / ".cache",
    ):
        directory.mkdir(parents=True, exist_ok=True)
    systemctl = sandbox_bin / "systemctl"
    if not systemctl.exists():
        systemctl.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
        systemctl.chmod(0o700)
    python_dir = str(Path(sys.executable).resolve().parent)
    return {
        "HOME": str(home),
        "TMPDIR": str(tmp),
        "LANG": "C.UTF-8",
        "TERM": "xterm-256color",
        "PATH": f"{sandbox_bin}:{python_dir}:/usr/bin:/bin:/usr/sbin:/sbin",
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_STATE_HOME": str(home / ".local" / "state"),
        "XDG_DATA_HOME": str(home / ".local" / "share"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_RUNTIME_DIR": str(runtime),
        "AGENTURM_DECISION_HOME": "1",
    }


def checkpoint_and_clean_db(db):
    db = Path(db)
    try:
        with closing(sqlite3.connect(str(db), timeout=5.0)) as connection:
            connection.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    except sqlite3.Error:
        pass
    for suffix in ("-wal", "-shm"):
        sidecar = db.with_name(db.name + suffix)
        try:
            if sidecar.exists() and sidecar.stat().st_size == 0:
                sidecar.unlink()
        except OSError:
            pass


def evict_history_cache(db):
    """Evict only synthetic history files with posix_fadvise(DONTNEED)."""
    db = Path(db)
    candidates = [db, db.with_name(db.name + "-wal"), db.with_name(db.name + "-shm")]
    files = []
    for path in candidates:
        if not path.exists():
            continue
        try:
            size = path.stat().st_size
            fd = os.open(str(path), os.O_RDONLY)
            try:
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
            finally:
                os.close(fd)
            files.append({"name": path.name, "bytes": size, "evicted": "advised"})
        except (OSError, AttributeError) as error:
            files.append({"name": path.name, "bytes": None, "evicted": "unavailable", "error": str(error)})
    return {
        "class": "cold_history",
        "method": "posix_fadvise(POSIX_FADV_DONTNEED)",
        "files": files,
        "note": (
            "History DB/WAL/SHM evicted from OS page cache; executable, shared "
            "libraries and filesystem metadata remain warm; root drop_caches is not used."
        ),
    }


def write_workload_source_files(fixture_root, spec, binary_dir):
    fixture_root = Path(fixture_root)
    workload_definition = spec.get("workload_definition", DEFAULT_WORKLOAD_DEFINITION)
    if workload_definition not in WORKLOAD_DEFINITIONS:
        raise ValueError(f"unknown workload definition: {workload_definition}")
    if workload_definition == "decision-bearing" and int(spec["observations"]) < int(spec["sessions"]):
        raise ValueError("decision-bearing workload requires observations >= sessions")
    adapter = fixture_root / "plugin" / FIXTURE_ADAPTER_NAME
    adapter.parent.mkdir(parents=True, exist_ok=True)
    adapter.write_text(adapter_source_for(workload_definition), encoding="utf-8")
    adapter.chmod(0o755)
    descriptor = {
        "plugin_id": PLUGIN_ID,
        "adapter": str(adapter.resolve()),
        "sha256": sha256_file(adapter),
        "protocol": 1,
        "features": ["source-adapter/1", "configured-root/1"],
        "observation_format": "agenturm-observations/1",
    }
    catalog = fixture_root / "plugin-catalog.json"
    catalog.write_text(json.dumps({"version": 1, "plugins": [descriptor]}, indent=2) + "\n", encoding="utf-8")

    total_sessions = int(spec["sessions"])
    total_observations = int(spec["observations"])
    source_count = int(spec["sources"])
    base_sessions, rem_sessions = divmod(total_sessions, source_count)
    base_obs, rem_obs = divmod(total_observations, source_count)
    sources = []
    targets = {}
    session_cursor = 0
    for index in range(source_count):
        observations = base_obs + (1 if index < rem_obs else 0)
        sessions = base_sessions + (1 if index < rem_sessions else 0)
        if sessions < 1 or observations < 1:
            raise ValueError("each synthetic source needs at least one session and observation")
        source_dir = fixture_root / "sources" / f"s{index:02d}"
        source_dir.mkdir(parents=True, exist_ok=True)
        (source_dir / "count").write_text(f"{observations}\n", encoding="utf-8")
        (source_dir / "sessions").write_text(f"{sessions}\n", encoding="utf-8")
        (source_dir / "session_base").write_text(f"{session_cursor}\n", encoding="utf-8")
        (source_dir / "source_index").write_text(f"{index}\n", encoding="utf-8")
        session_cursor += sessions
        source_id = f"harness.decision-load.s{index:02d}"
        targets[source_id] = observations
        sources.append(
            {
                "plugin_id": PLUGIN_ID,
                "source_root": str(source_dir.resolve()),
                "source_id": source_id,
            }
        )
    if session_cursor != total_sessions:
        raise AssertionError("session split mismatch")

    config = fixture_root / "sources.json"
    config.write_text(
        json.dumps(
            {
                "version": 2,
                "plugin_host": str((Path(binary_dir) / "agenturm-plugin-host").resolve()),
                "plugin_catalog": str(catalog.resolve()),
                "sources": sources,
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    return {
        "adapter": adapter,
        "adapter_sha256": sha256_file(adapter),
        "catalog": catalog,
        "config": config,
        "sources": sources,
        "targets": targets,
        "source_count": source_count,
        "total_sessions": total_sessions,
        "total_observations": total_observations,
        "workload_definition": workload_definition,
    }


def read_source_cursors(db, timeout=2.0):
    try:
        with closing(
            sqlite3.connect(f"file:{Path(db)}?mode=ro", uri=True, timeout=timeout)
        ) as connection:
            rows = connection.execute(
                "SELECT source_id, cursor FROM agenturm_source_state"
            ).fetchall()
            return {str(source_id): str(cursor) for source_id, cursor in rows}
    except sqlite3.Error:
        return {}


def read_fixture_counts(db, timeout=3.0):
    try:
        with closing(
            sqlite3.connect(f"file:{Path(db)}?mode=ro", uri=True, timeout=timeout)
        ) as connection:
            observations, distinct_events, sources = connection.execute(
                "SELECT COUNT(*), COUNT(DISTINCT source_id || '\\x1f' || event_id), "
                "COUNT(DISTINCT source_id) FROM agenturm_observations"
            ).fetchone()
            sessions = connection.execute(
                "SELECT COUNT(*) FROM (SELECT DISTINCT source_id, session_id "
                "FROM agenturm_observations WHERE scope='session')"
            ).fetchone()[0]
            counts = {
                "observations_retained": int(observations),
                "distinct_events": int(distinct_events),
                "sources_retained": int(sources),
                "sessions_retained": int(sessions),
            }
            try:
                kind_rows = connection.execute(
                    "SELECT CASE WHEN json_valid(kind_json) THEN "
                    "json_extract(kind_json, '$.kind') ELSE NULL END AS kind, "
                    "COUNT(*) FROM agenturm_observations GROUP BY kind ORDER BY kind"
                ).fetchall()
                counts["observation_kind_counts"] = {
                    str(kind if kind is not None else "unknown"): int(count)
                    for kind, count in kind_rows
                }
            except sqlite3.Error:
                pass
            return counts
    except sqlite3.Error as error:
        return {"error": str(error)}


def table_ready(connection, table):
    exists = connection.execute(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?", (table,)
    ).fetchone()
    if not exists:
        return True
    columns = [row[1] for row in connection.execute(f"PRAGMA table_info({table})")]
    if "ready" not in columns:
        return True
    row = connection.execute(f"SELECT ready FROM {table} LIMIT 1").fetchone()
    return row is None or int(row[0]) == 1


def fixture_is_ready(db, expected_observations):
    cursors = read_source_cursors(db)
    if not cursors:
        return False
    if sum(int(value) if str(value).isdigit() else 0 for value in cursors.values()) < expected_observations:
        return False
    try:
        with closing(
            sqlite3.connect(f"file:{Path(db)}?mode=ro", uri=True, timeout=2.0)
        ) as connection:
            observations = connection.execute(
                "SELECT COUNT(*) FROM agenturm_observations"
            ).fetchone()[0]
            if int(observations) < expected_observations:
                return False
            return table_ready(connection, "agenturm_session_catalog_state") and table_ready(
                connection, "agenturm_request_index_state"
            )
    except sqlite3.Error:
        return False


def collector_summary_lines(log_path):
    """Count collection refresh summaries written by `collect --watch`."""
    pattern = re.compile(r"^\d+ sources? checked; \d+ source failures?; \d+ global failures?$")
    try:
        text = Path(log_path).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return 0
    return sum(1 for line in text.splitlines() if pattern.match(line.strip()))


def seed_fixture(binary, fixture_root, env, spec, args):
    fixture_root = Path(fixture_root)
    state = fixture_root / "state"
    state.mkdir(parents=True, exist_ok=True)
    db = state / "history.sqlite"
    log_path = fixture_root / "seed-collector.log"
    cycles = max(1, math.ceil(max(spec["targets"].values()) / 256.0))
    computed_timeout = max(60.0, cycles * (args.collector_interval_ms / 1000.0) * 3.0 + 90.0)
    timeout = max(computed_timeout, float(getattr(args, "seed_timeout_s", DEFAULT_SEED_TIMEOUT_S)))
    started = time.monotonic()
    with log_path.open("wb") as log:
        process = subprocess.Popen(
            [
                str(binary),
                "collect",
                "--config",
                str(spec["config"]),
                "--db",
                str(db),
                "--watch",
                "--interval-ms",
                str(args.collector_interval_ms),
            ],
            cwd=str(fixture_root),
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        deadline = time.monotonic() + timeout
        last_log_check = time.monotonic()
        try:
            while True:
                if process.poll() is not None:
                    tail = log_path.read_text(encoding="utf-8", errors="replace")[-1200:]
                    raise RuntimeError(
                        f"synthetic fixture seeding exited {process.returncode}: {tail}"
                    )
                if fixture_is_ready(db, spec["total_observations"]):
                    break
                if time.monotonic() - last_log_check > 1.0:
                    last_log_check = time.monotonic()
                    try:
                        text = log_path.read_text(encoding="utf-8", errors="replace")
                    except OSError:
                        text = ""
                    if re.search(r"\b[1-9]\d* source failures?\b", text):
                        tail = text[-1200:]
                        raise RuntimeError(f"synthetic fixture seeding reported source failure: {tail}")
                if time.monotonic() >= deadline:
                    tail = log_path.read_text(encoding="utf-8", errors="replace")[-1200:]
                    raise TimeoutError(
                        f"timed out seeding {spec['total_observations']} observations after "
                        f"{time.monotonic() - started:.1f}s: {tail}"
                    )
                time.sleep(0.1)
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=10.0)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(process.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    process.wait(timeout=5.0)
    seed_seconds = time.monotonic() - started
    exit_code = process.returncode
    cycles_observed = collector_summary_lines(log_path)
    checkpoint_and_clean_db(db)
    counts = read_fixture_counts(db)
    if counts.get("observations_retained") != spec["total_observations"]:
        raise RuntimeError(f"synthetic fixture count mismatch: {counts}")
    workload_definition = spec.get("workload_definition", DEFAULT_WORKLOAD_DEFINITION)
    expected_kinds = counts.get("observation_kind_counts", {})
    if workload_definition == "usage-only" and set(expected_kinds) - {"usage"}:
        raise RuntimeError(f"usage-only fixture has unexpected observation kinds: {counts}")
    if workload_definition == "decision-bearing":
        if expected_kinds.get("lifecycle") != spec["total_sessions"]:
            raise RuntimeError(
                "decision-bearing fixture lifecycle count mismatch: "
                f"expected {spec['total_sessions']}, got {counts}"
            )
    db_bytes = db.stat().st_size if db.exists() else None
    manifest = {
        "seed": args.seed,
        "workload_definition": workload_definition,
        "observations_requested": spec["total_observations"],
        "sessions_requested": spec["total_sessions"],
        "sources_configured": spec["source_count"],
        "adapter_sha256": spec["adapter_sha256"],
        "fixture_digest": sha256_bytes(
            json.dumps(
                {
                    "seed": args.seed,
                    "workload_definition": workload_definition,
                    "observations": spec["total_observations"],
                    "sessions": spec["total_sessions"],
                    "sources": spec["source_count"],
                    "adapter_sha256": spec["adapter_sha256"],
                    "base_time_ns": BASE_TIME_NS,
                },
                sort_keys=True,
            ).encode("utf-8")
        ),
        "db_bytes": db_bytes,
        "seed_seconds": round(seed_seconds, 3),
        "seed_timeout_s": round(timeout, 3),
        "seed_collector_exit_code": exit_code,
        "seed_collector_refresh_cycles": cycles_observed,
        **counts,
    }
    return {
        "root": fixture_root,
        "home": fixture_root / "home",
        "env": env,
        "db": db,
        "config": spec["config"],
        "catalog": spec["catalog"],
        "adapter": spec["adapter"],
        "sources": spec["sources"],
        "targets": spec["targets"],
        "manifest": manifest,
    }


def host_metadata():
    cpu_model = platform.processor() or platform.machine()
    try:
        for line in Path("/proc/cpuinfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("model name"):
                cpu_model = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    memory_total = None
    try:
        for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("MemTotal:"):
                memory_total = int(line.split()[1]) * 1024
                break
    except (OSError, ValueError):
        pass
    try:
        kernel = platform.release()
        system = platform.system()
        machine = platform.machine()
    except OSError:
        kernel = system = machine = None
    return {
        "system": system,
        "kernel": kernel,
        "machine": machine,
        "cpu_model": cpu_model,
        "cpu_count": os.cpu_count(),
        "memory_total_bytes": memory_total,
        "loadavg_start": loadavg(),
    }


def git_metadata(repo_root):
    def run(args):
        try:
            return subprocess.check_output(
                ["git", *args], cwd=str(repo_root), text=True, timeout=3, stderr=subprocess.DEVNULL
            ).strip()
        except (OSError, subprocess.SubprocessError):
            return None

    return {
        "repo_git_sha": run(["rev-parse", "HEAD"]),
        "repo_git_branch": run(["rev-parse", "--abbrev-ref", "HEAD"]),
        "repo_git_dirty": bool(run(["status", "--porcelain"])),
    }


def binary_metadata(binary):
    path = Path(binary).resolve()
    try:
        version = subprocess.check_output(
            [str(path), "--version"], text=True, timeout=5, stderr=subprocess.STDOUT
        ).strip().splitlines()[0]
    except (OSError, subprocess.SubprocessError, IndexError):
        version = None
    parts = set(path.parts)
    if "release" in parts:
        profile = "release"
    elif "debug" in parts:
        profile = "debug"
    else:
        profile = "custom"
    return {
        "binary": str(path),
        "binary_sha256": sha256_file(path),
        "binary_size_bytes": path.stat().st_size,
        "version": version,
        "profile": profile,
    }


class ResourceSampler:
    """Small Linux /proc sampler for CPU, RSS, IO, context switches and FDs."""

    def __init__(self, pid):
        self.pid = int(pid)
        self.clock_ticks = os.sysconf("SC_CLK_TCK")

    def snapshot(self):
        result = {
            "cpu_s": None,
            "rss_bytes": None,
            "vmhwm_bytes": None,
            "threads": None,
            "wakeups": None,
            "io_logical_read_bytes": None,
            "io_logical_write_bytes": None,
            "io_physical_read_bytes": None,
            "io_physical_write_bytes": None,
            "syscr": None,
            "syscw": None,
            "open_fds": None,
            "process_state": None,
            "unavailable": [],
        }
        proc = Path(f"/proc/{self.pid}")
        try:
            stat = (proc / "stat").read_text(encoding="utf-8")
            tail = stat.rsplit(")", 1)[1].split()
            result["process_state"] = tail[0]
            result["cpu_s"] = (int(tail[11]) + int(tail[12])) / self.clock_ticks
        except (OSError, IndexError, ValueError):
            result["unavailable"].append("proc stat")
        try:
            status = (proc / "status").read_text(encoding="utf-8")
            for line in status.splitlines():
                if line.startswith("VmRSS:"):
                    result["rss_bytes"] = int(line.split()[1]) * 1024
                elif line.startswith("VmHWM:"):
                    result["vmhwm_bytes"] = int(line.split()[1]) * 1024
                elif line.startswith("Threads:"):
                    result["threads"] = int(line.split()[1])
                elif line.startswith(("voluntary_ctxt_switches:", "nonvoluntary_ctxt_switches:")):
                    result["wakeups"] = (result["wakeups"] or 0) + int(line.split()[1])
        except (OSError, ValueError):
            result["unavailable"].append("proc status")
        try:
            io_text = (proc / "io").read_text(encoding="utf-8")
            keymap = {
                "rchar:": "io_logical_read_bytes",
                "wchar:": "io_logical_write_bytes",
                "syscr:": "syscr",
                "syscw:": "syscw",
                "read_bytes:": "io_physical_read_bytes",
                "write_bytes:": "io_physical_write_bytes",
            }
            for line in io_text.splitlines():
                for prefix, key in keymap.items():
                    if line.startswith(prefix):
                        result[key] = int(line.split()[1])
        except (OSError, ValueError):
            result["unavailable"].append("proc io")
        try:
            result["open_fds"] = len(list((proc / "fd").iterdir()))
        except OSError:
            result["unavailable"].append("proc fd")
        return result


class ResourceRecorder:
    """Background sampler for one or more processes during a timed window."""

    def __init__(self, processes, interval_s):
        self.interval_s = max(0.02, float(interval_s))
        self.entries = {}
        for role, pid in processes.items():
            self.entries[role] = {
                "pid": int(pid),
                "sampler": ResourceSampler(pid),
                "samples": [],
            }
        self.lock = threading.Lock()
        self.stop_event = threading.Event()
        self.thread = None
        self.started_mono = None
        self.ended_mono = None

    def _snapshot_all(self):
        now_mono = time.monotonic()
        elapsed = now_mono - self.started_mono
        with self.lock:
            for entry in self.entries.values():
                snapshot = entry["sampler"].snapshot()
                snapshot["elapsed_s"] = round(elapsed, 6)
                entry["samples"].append(snapshot)
        return now_mono

    def _run(self):
        while not self.stop_event.wait(self.interval_s):
            self._snapshot_all()

    def start(self):
        self.started_mono = time.monotonic()
        self._snapshot_all()
        self.thread = threading.Thread(target=self._run, name="decision-load-sampler", daemon=True)
        self.thread.start()
        return self.started_mono

    def stop(self):
        self.stop_event.set()
        if self.thread is not None:
            self.thread.join(timeout=5.0)
        self.ended_mono = time.monotonic()
        self._snapshot_all()
        return self.ended_mono - self.started_mono

    def raw_samples(self):
        with self.lock:
            return {
                role: [dict(sample) for sample in entry["samples"]]
                for role, entry in self.entries.items()
            }


def summarize_resources(samples, duration_s, role):
    duration_s = max(float(duration_s), 1e-6)
    if not samples:
        return {"role": role, "samples": 0, "unavailable": ["no samples"]}

    def values(key):
        return [sample.get(key) for sample in samples if sample.get(key) is not None]

    cpu_values = values("cpu_s")
    cpu_percent = None
    if len(cpu_values) >= 2 and cpu_values[-1] >= cpu_values[0]:
        cpu_percent = (cpu_values[-1] - cpu_values[0]) / duration_s * 100.0
    rss_values = values("rss_bytes")
    peak_values = values("vmhwm_bytes") or rss_values
    deltas = {}
    for key, source in (
        ("io_logical_read_bytes", "io_logical_read_bytes"),
        ("io_logical_write_bytes", "io_logical_write_bytes"),
        ("io_physical_read_bytes", "io_physical_read_bytes"),
        ("io_physical_write_bytes", "io_physical_write_bytes"),
    ):
        series = values(source)
        deltas[key] = series[-1] - series[0] if len(series) >= 2 and series[-1] >= series[0] else None
    wake_values = values("wakeups")
    wake_delta = wake_values[-1] - wake_values[0] if len(wake_values) >= 2 and wake_values[-1] >= wake_values[0] else None
    fd_values = values("open_fds")
    thread_values = values("threads")
    summary = {
        "role": role,
        "samples": len(samples),
        "duration_s": round(duration_s, 6),
        "cpu_percent": round(cpu_percent, 3) if cpu_percent is not None else None,
        "rss_peak_bytes": max(peak_values) if peak_values else None,
        "rss_median_bytes": int(statistics.median(rss_values)) if rss_values else None,
        "io_logical_read_bytes": deltas["io_logical_read_bytes"],
        "io_logical_write_bytes": deltas["io_logical_write_bytes"],
        "io_physical_read_bytes": deltas["io_physical_read_bytes"],
        "io_physical_write_bytes": deltas["io_physical_write_bytes"],
        "io_logical_read_bytes_per_s": round(deltas["io_logical_read_bytes"] / duration_s, 3) if deltas["io_logical_read_bytes"] is not None else None,
        "io_logical_write_bytes_per_s": round(deltas["io_logical_write_bytes"] / duration_s, 3) if deltas["io_logical_write_bytes"] is not None else None,
        "wakeups": wake_delta,
        "wakeups_per_s": round(wake_delta / duration_s, 3) if wake_delta is not None else None,
        "threads_peak": max(thread_values) if thread_values else None,
        "open_fds_first": fd_values[0] if fd_values else None,
        "open_fds_last": fd_values[-1] if fd_values else None,
        "open_fds_max": max(fd_values) if fd_values else None,
        "open_fds_delta": (fd_values[-1] - fd_values[0]) if len(fd_values) >= 2 else None,
        "leak_ok": (
            fd_values[-1] <= fd_values[0] + 2 if len(fd_values) >= 2 else None
        ),
        "unavailable": sorted({item for sample in samples for item in sample.get("unavailable", [])}),
    }
    return summary


class Cockpit:
    """Minimal PTY + pyte capture with terminal-level paint counters."""

    def __init__(self, command, *, env, cwd, width, height, timeout):
        if pyte is None:
            raise RuntimeError(
                f"install pyte==0.8.2 for PTY measurement (uv run --with pyte==0.8.2): {PYTE_ERROR}"
            )
        self.timeout = timeout
        self.master, slave = pty.openpty()
        fcntl.ioctl(
            slave, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0)
        )
        self.screen = pyte.Screen(width, height)
        self.stream = pyte.ByteStream(self.screen)
        self.started = time.monotonic_ns()
        self.paint_chunks = 0
        self.screen_changes = 0
        self.output_bytes = 0
        self.output_chunks = 0
        self._last_screen = tuple(self.screen.display)
        self._closed = False
        try:
            self.process = subprocess.Popen(
                command,
                stdin=slave,
                stdout=slave,
                stderr=slave,
                env=env,
                cwd=str(cwd),
            )
        except BaseException:
            os.close(self.master)
            raise
        finally:
            os.close(slave)

    @property
    def pid(self):
        return self.process.pid

    def _screen_digest(self):
        return tuple(self.screen.display)

    def _feed(self, chunk):
        before = self._last_screen
        self.output_chunks += 1
        self.output_bytes += len(chunk)
        self.stream.feed(chunk)
        after = self._screen_digest()
        if after != before:
            self.screen_changes += 1
            self.paint_chunks += 1
            self._last_screen = after

    def read(self, timeout):
        if not select.select([self.master], [], [], max(0.0, timeout))[0]:
            return None
        try:
            chunk = os.read(self.master, 65536)
        except OSError as error:
            if error.errno == errno.EIO:
                return b""
            raise
        if chunk:
            self._feed(chunk)
        return chunk

    def drain(self, rounds=8, wait=0.003):
        for _ in range(rounds):
            chunk = self.read(wait)
            if not chunk:
                return

    def expect(self, name, token, started_ns=None, *, present=True, timeout=None):
        started_ns = self.started if started_ns is None else started_ns
        timeout = self.timeout if timeout is None else timeout
        deadline = started_ns + int(timeout * 1_000_000_000)
        last_chunk_ns = None
        while True:
            matched = token() if callable(token) else any(token in row for row in self.screen.display)
            if matched == present:
                now = time.monotonic_ns()
                return (now - started_ns) / 1_000_000, last_chunk_ns
            left = (deadline - time.monotonic_ns()) / 1_000_000_000
            if left <= 0:
                raise TimeoutError(f"timed out waiting for {name}")
            chunk = self.read(min(left, 0.05))
            if chunk == b"":
                raise RuntimeError(f"cockpit exited while waiting for {name}")
            if chunk:
                last_chunk_ns = time.monotonic_ns()

    def selected_row_index(self):
        for index, row in enumerate(self.screen.display):
            if row.lstrip(" │").startswith("› "):
                return index
        return None

    def selected_row_text(self):
        index = self.selected_row_index()
        if index is None:
            return None
        return self.screen.display[index].strip()

    def send(self, key):
        started = time.monotonic_ns()
        os.write(self.master, key)
        return started

    def close(self):
        if self._closed:
            return
        self._closed = True
        try:
            if self.process.poll() is None:
                self.process.terminate()
                try:
                    self.process.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(self.process.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    self.process.wait(timeout=2.0)
        finally:
            try:
                os.close(self.master)
            except OSError:
                pass


def open_cockpit(binary, db, fixture, args, *, wrapper_prefix=None):
    command = list(wrapper_prefix or []) + [str(binary), "cockpit", "--db", str(db)]
    return Cockpit(
        command,
        env=fixture["env"],
        cwd=fixture["home"],
        width=args.width,
        height=args.height,
        timeout=args.timeout,
    )


NO_SELECTABLE_BANNER_RE = re.compile(
    r"Capture attention\s*·\s*\d+\s+items",
)


class NoSelectableRowsState(RuntimeError):
    """Raised by wait_roster when the cockpit honestly has no selectable row."""

    def __init__(self, state):
        self.state = state
        super().__init__(
            "cockpit rendered no selectable roster rows: "
            + str(state.get("banner") or state.get("reason"))
        )


def public_roster_state(state):
    if not state:
        return None
    return {
        key: value
        for key, value in state.items()
        if key not in ("last_chunk_ns",)
    }


def no_selectable_row_state(cockpit):
    """Classify an explicit legitimate no-selectable-row Home state.

    Only recognized, explicit UI copy counts (currently the decision-first
    capture-attention banner with no selected row). A blank screen or an
    unrecognized render is not silently treated as an empty roster.
    """
    if cockpit.selected_row_index() is not None:
        return None
    for row in cockpit.screen.display:
        if NO_SELECTABLE_BANNER_RE.search(row):
            banner = row.strip()
            return {
                "state": NO_SELECTABLE_STATUS,
                "selectable_row": False,
                "classification": "capture_attention_banner_only",
                "banner": banner,
                "reason": (
                    "capture-attention banner rendered with no selectable roster row; "
                    "legitimate no-selectable-row state for this history"
                ),
            }
    return None


def wait_roster_state(cockpit, timeout, *, settle_s=NO_SELECTABLE_SETTLE_S):
    """Wait for either a selectable roster row or an explicit empty state.

    Selectable rows keep the original timing boundary: wall time from cockpit
    spawn to the first decoded selectable row. The capture-attention banner
    must remain present with no selectable row for settle_s before it is
    reported as no_selectable_rows; this avoids treating a transient frame or
    an unrecognized/hung screen as an empty roster.
    """
    started_ns = cockpit.started
    deadline = started_ns + int(timeout * 1_000_000_000)
    last_chunk_ns = None
    pending_empty = None
    while True:
        index = cockpit.selected_row_index()
        if index is not None:
            now = time.monotonic_ns()
            return {
                "state": "selectable_row",
                "selectable_row": True,
                "classification": "selectable_row",
                "selected_row_index": index,
                "selected_row": cockpit.screen.display[index].strip(),
                "latency_ms": (now - started_ns) / 1_000_000,
                "last_chunk_ns": last_chunk_ns,
            }
        empty = no_selectable_row_state(cockpit)
        now_ns = time.monotonic_ns()
        if empty is not None:
            if pending_empty is None or pending_empty[1].get("banner") != empty.get("banner"):
                pending_empty = (now_ns, empty)
            elif now_ns - pending_empty[0] >= int(settle_s * 1_000_000_000):
                return {
                    **empty,
                    "latency_ms": (now_ns - started_ns) / 1_000_000,
                    "settle_ms": round(settle_s * 1000.0, 3),
                    "last_chunk_ns": last_chunk_ns,
                }
        else:
            pending_empty = None
        left = (deadline - time.monotonic_ns()) / 1_000_000_000
        if left <= 0:
            raise TimeoutError("timed out waiting for first selectable roster")
        chunk = cockpit.read(min(left, 0.05))
        if chunk == b"":
            raise RuntimeError("cockpit exited while waiting for first selectable roster")
        if chunk:
            last_chunk_ns = time.monotonic_ns()


def wait_roster(cockpit, timeout):
    state = wait_roster_state(cockpit, timeout)
    if state["state"] != "selectable_row":
        raise NoSelectableRowsState(public_roster_state(state))
    return state["latency_ms"], state["last_chunk_ns"]


def quit_cockpit(cockpit, timeout):
    if cockpit.process.poll() is None:
        started = cockpit.send(b"q")
        try:
            code = cockpit.process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            cockpit.close()
            raise TimeoutError("cockpit did not exit after q")
        if code != 0:
            raise RuntimeError(f"cockpit exited with status {code}")
        latency = (time.monotonic_ns() - started) / 1_000_000
    else:
        code = cockpit.process.returncode
        latency = None
    cockpit.close()
    return {"exit_code": code, "quit_ms": round(latency, 3) if latency is not None else None}


def wait_selection_change(cockpit, started_ns, timeout, name, before):
    deadline = started_ns + int(timeout * 1_000_000_000)
    first_output_ms = None
    while True:
        after = cockpit.selected_row_text()
        if after is not None and after != before:
            elapsed_ms = (time.monotonic_ns() - started_ns) / 1_000_000
            return elapsed_ms, first_output_ms
        left = (deadline - time.monotonic_ns()) / 1_000_000_000
        if left <= 0:
            raise TimeoutError(f"timed out waiting for {name}")
        chunk = cockpit.read(min(left, 0.05))
        if chunk == b"":
            raise RuntimeError(f"cockpit exited while waiting for {name}")
        if chunk and first_output_ms is None:
            first_output_ms = (time.monotonic_ns() - started_ns) / 1_000_000
        if chunk is None:
            continue


class Collector:
    """Separate `agenturm collect --watch` process with refresh-log counting."""

    def __init__(self, binary, config, db, fixture, args, log_path):
        self.log_path = Path(log_path)
        self.log_path.parent.mkdir(parents=True, exist_ok=True)
        self.log_handle = self.log_path.open("wb")
        self.process = subprocess.Popen(
            [
                str(binary),
                "collect",
                "--config",
                str(config),
                "--db",
                str(db),
                "--watch",
                "--interval-ms",
                str(args.collector_interval_ms),
            ],
            cwd=str(fixture["home"]),
            env=fixture["env"],
            stdin=subprocess.DEVNULL,
            stdout=self.log_handle,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        self.paused = False

    @property
    def pid(self):
        return self.process.pid

    def alive(self):
        return self.process.poll() is None

    def refresh_count(self):
        return collector_summary_lines(self.log_path)

    def wait_healthy(self, timeout=20.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if not self.alive():
                raise RuntimeError(
                    f"collector exited {self.process.returncode}: "
                    f"{self.log_path.read_text(encoding='utf-8', errors='replace')[-800:]}"
                )
            text = self.log_path.read_text(encoding="utf-8", errors="replace")
            lines = [line for line in text.splitlines() if line.strip()]
            if any(
                re.match(r"^\d+ sources? checked; 0 source failures?; 0 global failures?$", line)
                for line in lines
            ):
                if any("source failures" in line and not re.match(
                    r"^\d+ sources? checked; 0 source failures?; 0 global failures?$", line
                ) for line in lines[-8:]):
                    pass
                return
            if any("startup failed" in line for line in lines):
                raise RuntimeError(f"collector source startup failed: {lines[-5:]}")
            time.sleep(0.05)
        raise TimeoutError(
            f"collector did not report healthy cycles: "
            f"{self.log_path.read_text(encoding='utf-8', errors='replace')[-500:]}"
        )

    def pause(self):
        if not self.alive():
            raise RuntimeError("cannot pause exited collector")
        os.kill(self.pid, signal.SIGSTOP)
        self.paused = True

    def resume(self):
        if self.paused and self.alive():
            os.kill(self.pid, signal.SIGCONT)
        self.paused = False

    def terminate(self, timeout=10.0):
        self.resume()
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(self.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                self.process.wait(timeout=5.0)
        self.log_handle.close()
        return self.process.returncode


class SourceAdvancer:
    """Deterministically increments one synthetic source count while scrolling."""

    def __init__(self, count_path, rate_per_s):
        self.path = Path(count_path)
        self.rate_per_s = max(1.0, float(rate_per_s))
        self.start_count = int(self.path.read_text(encoding="utf-8").strip())
        self.count = self.start_count
        self.appended = 0
        self.stop_event = threading.Event()
        self.thread = None
        self.started = None
        self.ended = None

    def _run(self):
        interval = 0.05
        increment = max(1, int(round(self.rate_per_s * interval)))
        while not self.stop_event.is_set():
            self.count += increment
            self.appended += increment
            atomic_write(self.path, f"{self.count}\n")
            if self.stop_event.wait(interval):
                break

    def start(self):
        self.started = time.monotonic()
        self.thread = threading.Thread(target=self._run, name="decision-load-ingest", daemon=True)
        self.thread.start()

    def stop(self):
        self.stop_event.set()
        if self.thread is not None:
            self.thread.join(timeout=5.0)
        self.ended = time.monotonic()
        duration = max(self.ended - self.started, 1e-6) if self.started else None
        return {
            "start_count": self.start_count,
            "end_count": self.count,
            "events_appended": self.appended,
            "target_rate_per_s": self.rate_per_s,
            "duration_s": round(duration, 6) if duration else None,
            "achieved_rate_per_s": round(self.appended / duration, 3) if duration else None,
        }


def make_live_copy(fixture, destination):
    destination = Path(destination)
    state = destination / "state"
    sources = destination / "sources"
    state.mkdir(parents=True, exist_ok=True)
    if sources.exists():
        shutil.rmtree(sources)
    shutil.copytree(fixture["root"] / "sources", sources)
    db = state / "history.sqlite"
    copy_started = time.monotonic()
    shutil.copyfile(fixture["db"], db)
    copy_seconds = time.monotonic() - copy_started
    entries = []
    for source in fixture["sources"]:
        source_id = source["source_id"]
        index = source_id.rsplit("s", 1)[-1]
        root = sources / f"s{index}"
        entries.append(
            {
                "plugin_id": PLUGIN_ID,
                "source_root": str(root.resolve()),
                "source_id": source_id,
            }
        )
    config = destination / "sources.json"
    config.write_text(
        json.dumps(
            {
                "version": 2,
                "plugin_host": str((Path(fixture["binary_dir"]) / "agenturm-plugin-host").resolve()),
                "plugin_catalog": str(Path(fixture["catalog"]).resolve()),
                "sources": entries,
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    return {
        "root": destination,
        "db": db,
        "config": config,
        "sources": sources,
        "copy_seconds": round(copy_seconds, 3),
        "db_bytes": db.stat().st_size,
    }


def start_cache_descriptor(mode):
    return {
        "class": f"{mode}_history",
        "method": (
            "posix_fadvise(POSIX_FADV_DONTNEED) before each launch"
            if mode == "cold"
            else "warm page-cached history after unmeasured warmup"
        ),
        "note": (
            "Executable/shared libraries remain warm; root drop_caches not used."
            if mode == "cold"
            else "No cache purge; measured after unmeasured warm-up launch(es)."
        ),
    }


def no_selectable_start_result(
    fixture, args, mode, runs, state, *, samples=None, timings=None, eviction=None, quit=None, warmup=False
):
    samples = list(samples or [])
    evidence_sample = {
        "index": len(samples),
        "state": NO_SELECTABLE_STATUS,
        "roster_state": public_roster_state(state),
        "observed_no_selectable_ms": round(state.get("latency_ms", 0.0), 6),
        "cache": eviction,
        "quit": quit,
    }
    return {
        "scenario": f"start_{mode}",
        "history": fixture["workload_name"],
        "status": NO_SELECTABLE_STATUS,
        "reason": state.get("reason"),
        "roster_state": public_roster_state(state),
        "warmup": warmup,
        "cache": start_cache_descriptor(mode),
        "parameters": {
            "runs": runs,
            "warmup_runs": args.warmup_runs if mode == "warm" else 0,
            "width": args.width,
            "height": args.height,
            "mode": "archive --db",
        },
        "timing": summarize_timing(timings or [], metric="first_selectable_roster_ms"),
        "resources": {},
        "samples": samples + [evidence_sample],
    }


def run_start_scenario(binary, fixture, args, mode):
    db = fixture["db"]
    cache_mode = mode  # "cold" or "warm"
    runs = args.cold_runs if mode == "cold" else args.warm_runs
    samples = []
    timings = []
    if mode == "warm" and args.warmup_runs:
        for _ in range(args.warmup_runs):
            cockpit = open_cockpit(binary, db, fixture, args)
            try:
                state = wait_roster_state(cockpit, args.timeout)
                if state["state"] != "selectable_row":
                    quit = quit_cockpit(cockpit, args.timeout)
                    return no_selectable_start_result(
                        fixture, args, mode, runs, state, warmup=True, quit=quit
                    )
                quit_cockpit(cockpit, args.timeout)
            finally:
                cockpit.close()
    for index in range(runs):
        eviction = evict_history_cache(db) if mode == "cold" else {
            "class": "warm_history",
            "method": "history files page-cached after prior launch(es)",
            "note": "Executable and synthetic archive are warm; no cache purge.",
        }
        cockpit = open_cockpit(binary, db, fixture, args)
        try:
            state = wait_roster_state(cockpit, args.timeout)
            if state["state"] != "selectable_row":
                quit = quit_cockpit(cockpit, args.timeout)
                return no_selectable_start_result(
                    fixture,
                    args,
                    mode,
                    runs,
                    state,
                    samples=samples,
                    timings=timings,
                    eviction=eviction,
                    quit=quit,
                )
            latency_ms = state["latency_ms"]
            snapshot = ResourceSampler(cockpit.pid).snapshot()
            snapshot["elapsed_s"] = round(latency_ms / 1000.0, 6)
            paint_events = cockpit.paint_chunks
            screen_changes = cockpit.screen_changes
            output_bytes = cockpit.output_bytes
            quit = quit_cockpit(cockpit, args.timeout)
        except BaseException:
            try:
                cockpit.close()
            except OSError:
                pass
            raise
        timings.append(latency_ms)
        samples.append(
            {
                "index": index,
                "latency_ms": round(latency_ms, 6),
                "resources_at_roster": snapshot,
                "ui_paint_events": paint_events,
                "ui_screen_changes": screen_changes,
                "pty_bytes": output_bytes,
                "cache": eviction,
                "quit": quit,
            }
        )
    resource_summary = {
        key: summarize_values(
            [sample["resources_at_roster"].get(key) for sample in samples],
            metric=key,
            digits=3 if key == "cpu_s" else 0,
        )
        for key in (
            "cpu_s",
            "rss_bytes",
            "vmhwm_bytes",
            "threads",
            "wakeups",
            "io_logical_read_bytes",
            "io_logical_write_bytes",
            "io_physical_read_bytes",
            "io_physical_write_bytes",
            "open_fds",
        )
    }
    peak_series = [
        sample["resources_at_roster"].get("vmhwm_bytes")
        if sample["resources_at_roster"].get("vmhwm_bytes") is not None
        else sample["resources_at_roster"].get("rss_bytes")
        for sample in samples
    ]
    resource_summary["rss_peak_bytes"] = summarize_values(
        peak_series, metric="rss_peak_bytes", digits=0
    )
    return {
        "scenario": f"start_{mode}",
        "history": fixture["workload_name"],
        "status": "ok",
        "cache": {
            "class": f"{mode}_history",
            "method": (
                "posix_fadvise(POSIX_FADV_DONTNEED) before each launch"
                if mode == "cold"
                else "warm page-cached history after unmeasured warmup"
            ),
            "note": (
                "Executable/shared libraries remain warm; root drop_caches not used."
                if mode == "cold"
                else "No cache purge; measured after unmeasured warm-up launch(es)."
            ),
        },
        "parameters": {
            "runs": runs,
            "warmup_runs": args.warmup_runs if mode == "warm" else 0,
            "width": args.width,
            "height": args.height,
            "mode": "archive --db",
        },
        "timing": summarize_timing(timings, metric="first_selectable_roster_ms"),
        "resources": resource_summary,
        "samples": samples,
    }


def run_idle_scenario(binary, fixture, args, scenario_root):
    cockpit = open_cockpit(binary, fixture["db"], fixture, args)
    try:
        state = wait_roster_state(cockpit, args.timeout)
        cockpit.drain()
        wait_window_and_drain(cockpit, 0.15)
        sampler = ResourceSampler(cockpit.pid)
        samples = []
        started = time.monotonic()
        next_sample = started
        paint_before = cockpit.paint_chunks
        screen_before = cockpit.screen_changes
        bytes_before = cockpit.output_bytes
        while True:
            now = time.monotonic()
            remaining = args.idle_duration_s - (now - started)
            if remaining <= 0:
                break
            if now >= next_sample:
                snapshot = sampler.snapshot()
                snapshot["elapsed_s"] = round(now - started, 6)
                samples.append(snapshot)
                next_sample += args.sample_interval_s
            chunk = cockpit.read(min(0.05, remaining))
            if chunk == b"":
                raise RuntimeError("cockpit exited during idle archive observation")
        ended = time.monotonic()
        final = sampler.snapshot()
        final["elapsed_s"] = round(ended - started, 6)
        samples.append(final)
        duration = ended - started
        paint_delta = cockpit.paint_chunks - paint_before
        screen_delta = cockpit.screen_changes - screen_before
        bytes_delta = cockpit.output_bytes - bytes_before
        quit = quit_cockpit(cockpit, args.timeout)
    except BaseException:
        try:
            cockpit.close()
        except OSError:
            pass
        raise
    resource_summary = summarize_resources(samples, duration, "cockpit")
    return {
        "scenario": "idle_archive",
        "history": fixture["workload_name"],
        "status": "ok",
        "roster_state": public_roster_state(state),
        "cache": {
            "class": "warm_history",
            "method": "static archive open after roster ready",
        },
        "parameters": {
            "duration_s": args.idle_duration_s,
            "sample_interval_s": args.sample_interval_s,
            "width": args.width,
            "height": args.height,
            "mode": "archive --db",
        },
        "resources": {"cockpit": resource_summary},
        "refresh_count": {
            "collector_cycles": None,
            "ui_paint_events": paint_delta,
            "ui_screen_changes": screen_delta,
            "pty_bytes": bytes_delta,
            "note": "Archive mode has no separate collector; PTY paint counters are decoded terminal changes.",
        },
        "samples": {"cockpit": samples},
        "quit": quit,
    }


def run_idle_collector_scenario(binary, fixture, args, scenario_root):
    live = make_live_copy(fixture, scenario_root)
    collector = Collector(
        binary,
        live["config"],
        live["db"],
        fixture,
        args,
        scenario_root / "collector.log",
    )
    try:
        collector.wait_healthy(timeout=max(15.0, args.timeout))
        time.sleep(0.15)
        recorder = ResourceRecorder({"collector": collector.pid}, args.sample_interval_s)
        cycles_start = collector.refresh_count()
        started = recorder.start()
        deadline = started + args.idle_duration_s
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            time.sleep(min(0.05, remaining))
        duration = recorder.stop()
        raw_resources = recorder.raw_samples()
        cycles_end = collector.refresh_count()
        if not collector.alive():
            raise RuntimeError(f"idle collector exited {collector.process.returncode}")
        exit_code = collector.terminate()
    except BaseException:
        collector.terminate()
        raise
    cycles = cycles_end - cycles_start
    return {
        "scenario": "idle_collector",
        "history": fixture["workload_name"],
        "status": "ok",
        "cache": {
            "class": "warm_live_copy",
            "method": "fresh seeded DB copy; separate static collect --watch process",
        },
        "parameters": {
            "duration_s": args.idle_duration_s,
            "sample_interval_s": args.sample_interval_s,
            "collector_interval_ms": args.collector_interval_ms,
        },
        "resources": {
            "collector": summarize_resources(
                raw_resources.get("collector", []), duration, "collector"
            )
        },
        "refresh_count": {
            "collector_cycles": cycles,
            "collector_cycles_per_s": round(cycles / max(duration, 1e-6), 3),
            "ui_paint_events": None,
            "ui_screen_changes": None,
            "note": "No source advance; cycles are collect --watch refresh reports in the window.",
        },
        "samples": {"collector": raw_resources.get("collector", [])},
        "collector_exit_code": exit_code,
        "live_copy": {"db_bytes": live["db_bytes"], "copy_seconds": live["copy_seconds"]},
    }


def scroll_key_sequence(total_keys):
    down = math.ceil(total_keys / 2)
    up = total_keys - down
    return [("down", b"\x1b[B")] * down + [("up", b"\x1b[A")] * up


def scroll_record(cockpit, keys, timeout):
    samples = []
    for index, (direction, key) in enumerate(keys):
        cockpit.drain()
        before = cockpit.selected_row_text()
        if before is None:
            raise RuntimeError("roster selection disappeared before scroll key")
        started = cockpit.send(key)
        elapsed_ms, first_output_ms = wait_selection_change(
            cockpit, started, timeout, f"scroll {direction} #{index}", before
        )
        samples.append(
            {
                "index": index,
                "direction": direction,
                "key_to_paint_ms": round(elapsed_ms, 6),
                "first_output_ms": round(first_output_ms, 6) if first_output_ms is not None else None,
            }
        )
    return samples


def wait_window_and_drain(cockpit, duration_s):
    deadline = time.monotonic() + max(0.0, duration_s)
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return
        chunk = cockpit.read(min(0.05, remaining))
        if chunk == b"":
            raise RuntimeError("cockpit exited during observation window")


def no_selectable_scroll_result(fixture, args, mode, roster_state, live, quit):
    return {
        "scenario": "scroll_ingest" if mode == "ingest" else "scroll_paused_collector",
        "history": fixture["workload_name"],
        "status": NO_SELECTABLE_STATUS,
        "reason": roster_state.get("reason"),
        "roster_state": public_roster_state(roster_state),
        "cache": {
            "class": "warm_live_copy",
            "method": "fresh seeded DB copy; separate collect --watch process",
        },
        "parameters": {
            "keys": args.scroll_keys,
            "scroll_window_s": args.scroll_window_s,
            "sample_interval_s": args.sample_interval_s,
            "collector_interval_ms": args.collector_interval_ms,
            "ingest_rate_per_s": args.ingest_rate if mode == "ingest" else 0.0,
            "width": args.width,
            "height": args.height,
            "mode": "cockpit --db (read-only view) plus separate collector",
        },
        "timing": summarize_timing([], metric="key_to_paint_ms"),
        "samples": [],
        "resources": {
            "cockpit": summarize_resources([], 0.0, "cockpit"),
            "collector": summarize_resources([], 0.0, "collector"),
        },
        "resource_samples": {"cockpit": [], "collector": []},
        "refresh_count": {
            "collector_cycles": None,
            "collector_cycles_total_before": None,
            "ui_paint_events": None,
            "ui_screen_changes": None,
            "pty_bytes": None,
            "note": (
                "No selectable roster row to scroll; scroll window was not started "
                "and no timing or paint counters were fabricated."
            ),
        },
        "ingestion": None,
        "observations_before": None,
        "observations_after": None,
        "observations_delta": None,
        "collector_duration_s": 0.0,
        "collector_cycles_before_pause": None,
        "paused_check": None,
        "quit": quit,
        "live_copy": {
            "db_bytes": live["db_bytes"],
            "copy_seconds": live["copy_seconds"],
        },
    }


def run_scroll_scenario(binary, fixture, args, mode, scenario_root):
    live = make_live_copy(fixture, scenario_root)
    collector = Collector(
        binary,
        live["config"],
        live["db"],
        fixture,
        args,
        scenario_root / "collector.log",
    )
    cockpit = None
    advancer = None
    try:
        collector.wait_healthy(timeout=max(15.0, args.timeout))
        collector_cycles_before_pause = collector.refresh_count()
        if mode == "paused":
            collector.pause()
            time.sleep(0.05)
            state_check = ResourceSampler(collector.pid).snapshot().get("process_state")
            if state_check != "T":
                raise RuntimeError(f"collector did not enter stopped state: {state_check}")
        cockpit = open_cockpit(binary, live["db"], fixture, args)
        state = wait_roster_state(cockpit, args.timeout)
        if state["state"] != "selectable_row":
            quit = quit_cockpit(cockpit, args.timeout)
            cockpit = None
            return no_selectable_scroll_result(
                fixture, args, mode, state, live, quit
            )
        cockpit.drain()
        wait_window_and_drain(cockpit, 0.15)

        live_active_root = live["sources"] / "s00"
        count_path = live_active_root / "count"
        # preserve original fixture index when copying
        if not count_path.exists():
            candidate_sources = sorted(live["sources"].glob("s*"))
            if not candidate_sources:
                raise RuntimeError("live fixture has no synthetic source directory")
            count_path = candidate_sources[0] / "count"

        observations_before = read_fixture_counts(live["db"]).get("observations_retained")
        cycles_start = collector.refresh_count()
        paint_before = cockpit.paint_chunks
        screen_before = cockpit.screen_changes
        bytes_before = cockpit.output_bytes
        recorder = ResourceRecorder(
            {"cockpit": cockpit.pid, "collector": collector.pid},
            args.sample_interval_s,
        )
        window_started = recorder.start()
        if mode == "ingest":
            advancer = SourceAdvancer(count_path, args.ingest_rate)
            advancer.start()

        keys = scroll_key_sequence(args.scroll_keys)
        key_samples = scroll_record(cockpit, keys, args.timeout)
        elapsed_keys = time.monotonic() - window_started
        wait_window_and_drain(cockpit, max(0.0, args.scroll_window_s - elapsed_keys))
        ingestion = None
        if advancer is not None:
            ingestion = advancer.stop()
            advancer = None
            # allow the collector one last poll/commit inside the window
            wait_window_and_drain(cockpit, 0.15)
        duration = recorder.stop()
        raw_resources = recorder.raw_samples()

        cycles_end = collector.refresh_count()
        observations_after = read_fixture_counts(live["db"]).get("observations_retained")
        paint_delta = cockpit.paint_chunks - paint_before
        screen_delta = cockpit.screen_changes - screen_before
        bytes_delta = cockpit.output_bytes - bytes_before
        collector_cpu_delta = None
        collector_samples = raw_resources.get("collector", [])
        if len(collector_samples) >= 2:
            first_cpu = collector_samples[0].get("cpu_s")
            last_cpu = collector_samples[-1].get("cpu_s")
            if first_cpu is not None and last_cpu is not None:
                collector_cpu_delta = round(last_cpu - first_cpu, 6)
        if mode == "paused":
            state_check = ResourceSampler(collector.pid).snapshot().get("process_state")
            paused_check = {
                "collector_process_state": state_check,
                "collector_refresh_cycles_delta": cycles_end - cycles_start,
                "collector_cpu_delta_s": collector_cpu_delta,
                "passed": (
                    state_check == "T"
                    and cycles_end - cycles_start == 0
                    and (collector_cpu_delta is None or collector_cpu_delta <= 0.001)
                ),
            }
        else:
            paused_check = None
        quit = quit_cockpit(cockpit, args.timeout)
        cockpit = None
    finally:
        if advancer is not None:
            try:
                advancer.stop()
            except Exception:
                pass
        if cockpit is not None:
            try:
                cockpit.close()
            except OSError:
                pass
        collector.terminate()

    key_values = [item["key_to_paint_ms"] for item in key_samples]
    status = "ok"
    if mode == "paused" and not paused_check.get("passed"):
        status = "failed"
    result = {
        "scenario": "scroll_ingest" if mode == "ingest" else "scroll_paused_collector",
        "history": fixture["workload_name"],
        "status": status,
        "cache": {
            "class": "warm_live_copy",
            "method": "fresh seeded DB copy; separate collect --watch process",
        },
        "parameters": {
            "keys": len(keys),
            "scroll_window_s": args.scroll_window_s,
            "sample_interval_s": args.sample_interval_s,
            "collector_interval_ms": args.collector_interval_ms,
            "ingest_rate_per_s": args.ingest_rate if mode == "ingest" else 0.0,
            "width": args.width,
            "height": args.height,
            "mode": "cockpit --db (read-only view) plus separate collector",
        },
        "timing": summarize_timing(key_values, metric="key_to_paint_ms"),
        "samples": key_samples,
        "resources": {
            "cockpit": summarize_resources(raw_resources.get("cockpit", []), duration, "cockpit"),
            "collector": summarize_resources(raw_resources.get("collector", []), duration, "collector"),
        },
        "resource_samples": raw_resources,
        "refresh_count": {
            "collector_cycles": cycles_end - cycles_start,
            "collector_cycles_total_before": cycles_start,
            "ui_paint_events": paint_delta,
            "ui_screen_changes": screen_delta,
            "pty_bytes": bytes_delta,
            "note": (
                "collector_cycles counts `sources checked` refresh reports written by "
                "collect watch during the window; UI paint counters are decoded PTY changes."
            ),
        },
        "ingestion": ingestion,
        "observations_before": observations_before,
        "observations_after": observations_after,
        "observations_delta": (
            observations_after - observations_before
            if observations_before is not None and observations_after is not None
            else None
        ),
        "collector_duration_s": round(duration, 6),
        "collector_cycles_before_pause": collector_cycles_before_pause if mode == "paused" else None,
        "paused_check": paused_check,
        "quit": quit,
        "live_copy": {
            "db_bytes": live["db_bytes"],
            "copy_seconds": live["copy_seconds"],
        },
    }
    return result


def read_strace_lines(prefix):
    paths = sorted(Path(prefix).parent.glob(Path(prefix).name + ".*"))
    return paths


def parse_strace_time(line):
    match = re.match(r"^(\d+\.\d+)\s+(.*)$", line.strip())
    if not match:
        return None, None
    return float(match.group(1)), match.group(2)


def run_input_thread_probe(binary, fixture, args, scenario_root):
    strace = shutil.which("strace")
    if not strace:
        return {
            "scenario": "input_thread_probe",
            "history": fixture["workload_name"],
            "status": "unavailable",
            "available": False,
            "reason": "strace is not installed",
        }
    prefix = scenario_root / "trace"
    scenario_root.mkdir(parents=True, exist_ok=True)
    wrapper_prefix = [
        strace,
        "-ff",
        "-ttt",
        "-yy",
        "-e",
        "trace=execve,openat,read,pread64,preadv,preadv2",
        "-o",
        str(prefix),
        "--",
    ]
    cockpit = None
    try:
        cockpit = open_cockpit(
            binary, fixture["db"], fixture, args, wrapper_prefix=wrapper_prefix
        )
        state = wait_roster_state(cockpit, args.timeout)
        if state["state"] != "selectable_row":
            quit = quit_cockpit(cockpit, args.timeout)
            cockpit = None
            time.sleep(0.05)
            return {
                "scenario": "input_thread_probe",
                "history": fixture["workload_name"],
                "status": NO_SELECTABLE_STATUS,
                "available": False,
                "reason": (
                    "no selectable roster row to scroll; input-thread probe not run"
                ),
                "roster_state": public_roster_state(state),
                "quit": quit,
            }
        cockpit.drain()
        # Let startup tail reads finish outside the input-handling window.
        wait_window_and_drain(cockpit, 0.25)
        time.sleep(0.05)
        window_start = time.time()
        keys = scroll_key_sequence(min(args.scroll_keys, 12))
        for index, (direction, key) in enumerate(keys):
            cockpit.drain()
            before = cockpit.selected_row_text()
            started = cockpit.send(key)
            wait_selection_change(cockpit, started, args.timeout, f"probe {direction} #{index}", before)
        # short settle to catch periodic main-thread reads without keys
        wait_window_and_drain(cockpit, 0.25)
        window_end = time.time()
        quit_cockpit(cockpit, args.timeout)
        cockpit = None
        # Allow strace to flush child traces.
        time.sleep(0.05)
    except BaseException:
        if cockpit is not None:
            try:
                cockpit.close()
            except OSError:
                pass
        raise

    files = read_strace_lines(prefix)
    if not files:
        return {
            "scenario": "input_thread_probe",
            "history": fixture["workload_name"],
            "status": "unavailable",
            "available": False,
            "reason": "strace produced no trace files (ptrace may be restricted)",
        }
    binary_resolved = str(Path(binary).resolve())
    main_trace = None
    main_text = None
    for trace_file in files:
        try:
            text = trace_file.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        first = text.splitlines()[0] if text else ""
        if "execve(" in first and (binary_resolved in first or Path(binary).name in first):
            main_trace = trace_file
            main_text = text
            break
    if main_trace is None:
        return {
            "scenario": "input_thread_probe",
            "history": fixture["workload_name"],
            "status": "unavailable",
            "available": False,
            "reason": "could not identify main-thread strace trace file",
        }

    root_prefix = str(Path(fixture["root"]).resolve())
    counts = {
        "fixture_history_reads": 0,
        "fixture_source_reads": 0,
        "fixture_other_reads": 0,
        "other_file_reads": 0,
        "terminal_or_ipc_reads": 0,
    }
    examples = []
    read_call = re.compile(r"^(?:read|pread64|preadv|preadv2)\(")
    for line in main_text.splitlines():
        timestamp, call = parse_strace_time(line)
        if timestamp is None or not (window_start <= timestamp <= window_end):
            continue
        if not read_call.match(call):
            continue
        path_match = re.search(r"<([^>]+)>", call)
        target = path_match.group(1) if path_match else None
        if target is None:
            if re.match(r"^read\(0,", call):
                category = "terminal_or_ipc_reads"
            else:
                category = "other_file_reads"
        elif target.startswith(("/dev/pts", "/dev/tty", "/dev/null")):
            category = "terminal_or_ipc_reads"
        elif target.startswith(("socket:", "pipe:", "anon_inode:")):
            category = "terminal_or_ipc_reads"
        elif "history.sqlite" in target:
            category = "fixture_history_reads"
        elif root_prefix in target and "/sources/" in target:
            category = "fixture_source_reads"
        elif root_prefix in target:
            category = "fixture_other_reads"
        else:
            category = "other_file_reads"
        counts[category] += 1
        if category != "terminal_or_ipc_reads" and len(examples) < 12:
            label = Path(target).name if target and "/" in target else (target or "fd")
            examples.append(
                {
                    "timestamp": round(timestamp, 6),
                    "call": call.split("(", 1)[0],
                    "category": category,
                    "target": label,
                }
            )
    non_terminal = (
        counts["fixture_history_reads"]
        + counts["fixture_source_reads"]
        + counts["fixture_other_reads"]
        + counts["other_file_reads"]
    )
    return {
        "scenario": "input_thread_probe",
        "history": fixture["workload_name"],
        "status": "ok",
        "available": True,
        "method": "strace -ff -ttt -yy main-thread read/pread window",
        "probe_window_s": round(window_end - window_start, 6),
        "keys_sent": len(keys),
        "main_trace_file": main_trace.name,
        "counts": {**counts, "non_terminal_reads": non_terminal},
        "examples": examples,
        "threshold_non_terminal_reads": 0,
    }


def workload_manifest(spec, fixture):
    return {
        "name": spec["name"],
        "workload_definition": spec.get("workload_definition", DEFAULT_WORKLOAD_DEFINITION),
        "observations_requested": spec["observations"],
        "sessions_requested": spec["sessions"],
        "sources": spec["sources"],
        **fixture["manifest"],
    }


def comparable_baseline(current, baseline):
    checks = []
    current_meta = current.get("metadata", {})
    baseline_meta = baseline.get("metadata", {})

    def check(name, lhs, rhs):
        checks.append({"name": name, "current": lhs, "baseline": rhs, "ok": lhs == rhs})

    check(
        "host_cpu",
        current_meta.get("host", {}).get("cpu_model"),
        baseline_meta.get("host", {}).get("cpu_model"),
    )
    check(
        "host_kernel",
        current_meta.get("host", {}).get("kernel"),
        baseline_meta.get("host", {}).get("kernel"),
    )
    check(
        "host_machine",
        current_meta.get("host", {}).get("machine"),
        baseline_meta.get("host", {}).get("machine"),
    )
    check(
        "host_cpu_count",
        current_meta.get("host", {}).get("cpu_count"),
        baseline_meta.get("host", {}).get("cpu_count"),
    )
    check(
        "binary_profile",
        current_meta.get("binary", {}).get("profile"),
        baseline_meta.get("binary", {}).get("profile"),
    )
    for field in ("width", "height", "collector_interval_ms", "seed", "workload_definition"):
        check(
            f"parameter_{field}",
            current_meta.get("parameters", {}).get(field),
            baseline_meta.get("parameters", {}).get(field),
        )
    current_workloads = {
        item["name"]: {
            key: item.get(key)
            for key in (
                "workload_definition",
                "observations_requested",
                "sessions_requested",
                "sources",
                "fixture_digest",
            )
        }
        for item in current.get("workloads", [])
    }
    baseline_workloads = {
        item["name"]: {
            key: item.get(key)
            for key in (
                "workload_definition",
                "observations_requested",
                "sessions_requested",
                "sources",
                "fixture_digest",
            )
        }
        for item in baseline.get("workloads", [])
    }
    check("workloads", current_workloads, baseline_workloads)
    return {"comparable": all(item["ok"] for item in checks), "checks": checks}


def evaluate_gates(report, baseline):
    metadata = report.get("metadata", {})
    smoke = bool(metadata.get("smoke"))
    profile = metadata.get("binary", {}).get("profile")
    eligible = profile == "release" and not smoke
    ineligible_reason = (
        "smoke run uses miniature workloads and reduced samples"
        if smoke
        else (f"binary profile is {profile}, not release" if profile != "release" else None)
    )
    evaluations = []

    def base_entry(gate, decision, reason=None, **extra):
        entry = {"gate": gate, "decision": decision, **extra}
        if reason:
            entry["reason"] = reason
        if not eligible:
            entry["observation_only"] = True
            if ineligible_reason:
                entry["ineligible_reason"] = ineligible_reason
        return entry

    scenarios = report.get("scenarios", [])
    gate = PRE_REGISTERED_GATES["p95_key_to_paint_ms"]
    for scenario in scenarios:
        if scenario.get("scenario") not in gate["scenarios"]:
            continue
        timing = scenario.get("timing", {})
        n = timing.get("n", 0)
        p95 = timing.get("p95")
        extra = {}
        if scenario.get("status") == NO_SELECTABLE_STATUS:
            decision = "unmeasured"
            reason = scenario.get("reason") or (
                "no selectable roster rows for scrolling measurement"
            )
            if scenario.get("roster_state"):
                extra["roster_state"] = scenario["roster_state"]
        elif scenario.get("status") != "ok":
            decision = "scenario_failed"
            reason = scenario.get("status")
        elif n < gate["minimum_samples"]:
            decision = "insufficient_samples"
            reason = f"n={n} < pre-registered minimum {gate['minimum_samples']}"
        elif p95 is None:
            decision = "insufficient_samples"
            reason = "no timing samples"
        elif not eligible:
            decision = "ineligible"
            reason = ineligible_reason
        else:
            decision = "pass" if p95 <= gate["threshold_ms"] else "fail"
            reason = None
        evaluations.append(
            base_entry(
                "p95_key_to_paint_ms",
                decision,
                reason,
                history=scenario.get("history"),
                scenario=scenario.get("scenario"),
                n=n,
                p95_ms=p95,
                threshold_ms=gate["threshold_ms"],
                noise=timing.get("noise"),
                **extra,
            )
        )
    if not any(item.get("gate") == "p95_key_to_paint_ms" for item in evaluations):
        evaluations.append(
            base_entry("p95_key_to_paint_ms", "insufficient_samples", "no scroll scenarios ran")
        )

    probe = next((item for item in scenarios if item.get("scenario") == "input_thread_probe"), None)
    input_gate = PRE_REGISTERED_GATES["no_input_thread_reads"]
    if probe is None or not probe.get("available"):
        extra = {}
        if probe and probe.get("status") == NO_SELECTABLE_STATUS:
            if probe.get("roster_state"):
                extra["roster_state"] = probe["roster_state"]
        evaluations.append(
            base_entry(
                "no_input_thread_reads",
                "unmeasured",
                (probe or {}).get("reason", "input-thread probe was not run"),
                **extra,
            )
        )
    else:
        counts = probe.get("counts", {})
        non_terminal = counts.get("non_terminal_reads")
        if non_terminal is None:
            decision = "unmeasured"
            reason = "probe counts missing"
        elif not eligible:
            decision = "ineligible"
            reason = ineligible_reason
        else:
            decision = "pass" if non_terminal == 0 else "fail"
            reason = None
        evaluations.append(
            base_entry(
                "no_input_thread_reads",
                decision,
                reason,
                history=probe.get("history"),
                counts=counts,
                threshold_non_terminal_reads=input_gate["threshold_non_terminal_reads"],
            )
        )

    # Startup / RSS comparison
    start_gate = PRE_REGISTERED_GATES["startup_rss_regression"]
    current_start = {
        (item["scenario"], item["history"]): item
        for item in scenarios
        if item.get("scenario") in ("start_cold", "start_warm")
    }
    if baseline is None:
        for scenario in current_start.values():
            if scenario.get("status") == NO_SELECTABLE_STATUS:
                extra = {}
                if scenario.get("roster_state"):
                    extra["roster_state"] = scenario["roster_state"]
                evaluations.append(
                    base_entry(
                        "startup_rss_regression",
                        "unmeasured",
                        scenario.get("reason")
                        or "no selectable roster rows for startup/RSS measurement",
                        history=scenario.get("history"),
                        scenario=scenario.get("scenario"),
                        n=scenario.get("timing", {}).get("n"),
                        **extra,
                    )
                )
                continue
            evaluations.append(
                base_entry(
                    "startup_rss_regression",
                    "pending_baseline",
                    "no --baseline report supplied",
                    history=scenario.get("history"),
                    scenario=scenario.get("scenario"),
                    n=scenario.get("timing", {}).get("n"),
                )
            )
    else:
        comparison = comparable_baseline(report, baseline)
        baseline_start = {
            (item["scenario"], item["history"]): item
            for item in baseline.get("scenarios", [])
            if item.get("scenario") in ("start_cold", "start_warm")
        }
        for key, scenario in sorted(current_start.items()):
            prior = baseline_start.get(key)
            if prior is None:
                evaluations.append(
                    base_entry(
                        "startup_rss_regression",
                        "not_comparable",
                        "baseline has no matching scenario/history",
                        history=scenario.get("history"),
                        scenario=scenario.get("scenario"),
                    )
                )
                continue
            if not comparison["comparable"]:
                evaluations.append(
                    base_entry(
                        "startup_rss_regression",
                        "not_comparable",
                        "baseline comparability checks failed",
                        history=scenario.get("history"),
                        scenario=scenario.get("scenario"),
                        comparability=comparison,
                    )
                )
                continue
            if not eligible:
                evaluations.append(
                    base_entry(
                        "startup_rss_regression",
                        "ineligible",
                        ineligible_reason,
                        history=scenario.get("history"),
                        scenario=scenario.get("scenario"),
                    )
                )
                continue
            mode = "warm" if scenario["scenario"] == "start_warm" else "cold"
            metric_key = "p95" if mode == "warm" else "p50"
            if scenario.get("status") == NO_SELECTABLE_STATUS or prior.get("status") == NO_SELECTABLE_STATUS:
                no_selectable_side = (
                    scenario if scenario.get("status") == NO_SELECTABLE_STATUS else prior
                )
                reason = no_selectable_side.get("reason") or (
                    "no selectable roster rows for startup/RSS measurement"
                )
                extra = {}
                if no_selectable_side.get("roster_state"):
                    extra["roster_state"] = no_selectable_side["roster_state"]
                for metric_name in (
                    f"startup_{mode}_{metric_key}_ms",
                    f"rss_peak_{mode}_{metric_key}_bytes",
                ):
                    evaluations.append(
                        base_entry(
                            "startup_rss_regression",
                            "unmeasured",
                            reason,
                            history=scenario.get("history"),
                            scenario=scenario.get("scenario"),
                            metric=metric_name,
                            **extra,
                        )
                    )
                continue
            current_timing = scenario.get("timing", {}).get(metric_key)
            baseline_timing = prior.get("timing", {}).get(metric_key)
            current_rss = scenario.get("resources", {}).get("vmhwm_bytes", {}).get(metric_key)
            baseline_rss = prior.get("resources", {}).get("vmhwm_bytes", {}).get(metric_key)
            for metric_name, current_value, baseline_value in (
                (f"startup_{mode}_{metric_key}_ms", current_timing, baseline_timing),
                (f"rss_peak_{mode}_{metric_key}_bytes", current_rss, baseline_rss),
            ):
                if current_value is None or baseline_value in (None, 0):
                    evaluations.append(
                        base_entry(
                            "startup_rss_regression",
                            "insufficient_samples",
                            "missing candidate or baseline value",
                            history=scenario.get("history"),
                            scenario=scenario.get("scenario"),
                            metric=metric_name,
                        )
                    )
                    continue
                delta = (current_value - baseline_value) / baseline_value
                decision = "pass" if delta <= start_gate["relative_max"] + 1e-9 else "fail_explain_or_resolve"
                evaluations.append(
                    base_entry(
                        "startup_rss_regression",
                        decision,
                        None if decision == "pass" else "regression exceeds 10% and requires explanation/resolution",
                        history=scenario.get("history"),
                        scenario=scenario.get("scenario"),
                        metric=metric_name,
                        candidate=current_value,
                        baseline=baseline_value,
                        delta_percent=round(delta * 100.0, 3),
                        threshold_percent=start_gate["relative_max"] * 100.0,
                        candidate_noise=scenario.get("timing", {}).get("noise")
                        if metric_name.startswith("startup")
                        else None,
                    )
                )

    decisions = {item["decision"] for item in evaluations}
    if decisions & {"fail", "fail_explain_or_resolve", "scenario_failed"}:
        overall = "failures_present"
    elif not eligible:
        overall = "ineligible_for_candidate_claims"
    elif decisions & {"insufficient_samples", "unmeasured", "pending_baseline", "not_comparable"}:
        overall = "incomplete"
    else:
        overall = "pass"
    return {
        "pre_registered": PRE_REGISTERED_GATES,
        "run_eligible_for_candidate_claims": eligible,
        "ineligible_reason": ineligible_reason,
        "evaluations": evaluations,
        "overall": overall,
    }


def build_parser():
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--binary", type=Path, help="agenturm executable to measure")
    parser.add_argument("--bin-dir", type=Path, help="directory with agenturm-plugin-host (default: binary parent)")
    parser.add_argument("--report", type=Path, help="write full raw-sample JSON report here")
    parser.add_argument("--baseline", type=Path, help="baseline decision_load JSON report for gates")
    parser.add_argument("--label", default="unlabeled", help="run label (baseline/candidate/etc.)")
    parser.add_argument("--sizes", default="small,large", help="comma-separated workload names")
    parser.add_argument("--scenarios", default=",".join(SCENARIOS), help="comma-separated scenarios")
    parser.add_argument("--smoke", action="store_true", help="miniature wiring smoke only; not gate-eligible")
    parser.add_argument(
        "--workload-definition",
        choices=WORKLOAD_DEFINITIONS,
        default=DEFAULT_WORKLOAD_DEFINITION,
        help=(
            "synthetic fixture workload definition: usage-only (default stock "
            "usage-only observations; honest no_selectable_rows state when Home "
            "shows only the capture-attention banner) or decision-bearing "
            "(usage observations plus one lifecycle state=running per session at "
            "each source's end, identical for baseline and candidate)"
        ),
    )
    parser.add_argument(
        "--seed-timeout-s",
        type=float,
        default=DEFAULT_SEED_TIMEOUT_S,
        help=(
            "maximum fixture seeding timeout in seconds before any timed interval "
            f"(default {DEFAULT_SEED_TIMEOUT_S:.0f})"
        ),
    )
    parser.add_argument("--seed", type=int, default=DEFAULT_SEED)
    parser.add_argument("--small-observations", type=int)
    parser.add_argument("--small-sessions", type=int)
    parser.add_argument("--small-sources", type=int)
    parser.add_argument("--large-observations", type=int)
    parser.add_argument("--large-sessions", type=int)
    parser.add_argument("--large-sources", type=int)
    parser.add_argument("--cold-runs", type=int)
    parser.add_argument("--warm-runs", type=int)
    parser.add_argument("--warmup-runs", type=int)
    parser.add_argument("--scroll-keys", type=int)
    parser.add_argument("--scroll-window-s", type=float)
    parser.add_argument("--idle-duration-s", type=float)
    parser.add_argument("--sample-interval-s", type=float)
    parser.add_argument("--collector-interval-ms", type=int)
    parser.add_argument("--ingest-rate", type=float)
    parser.add_argument("--width", type=int, default=80)
    parser.add_argument("--height", type=int, default=24)
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument("--work-dir", type=Path)
    parser.add_argument("--keep-work-dir", action="store_true")
    parser.add_argument("--skip-input-probe", action="store_true")
    return parser


def validate_args(args, parser):
    if args.binary is None:
        parser.error("--binary is required")
    binary = args.binary.resolve()
    if not binary.is_file() or not os.access(binary, os.X_OK):
        parser.error(f"--binary is not an executable file: {args.binary}")
    args.binary = binary
    bin_dir = (args.bin_dir or binary.parent).resolve()
    plugin_host = bin_dir / "agenturm-plugin-host"
    if not plugin_host.is_file() or not os.access(plugin_host, os.X_OK):
        parser.error(f"missing executable agenturm-plugin-host in {bin_dir}")
    args.bin_dir = bin_dir
    if pyte is None:
        parser.error(
            f"install pyte==0.8.2 for PTY measurement: uv run --no-project --with pyte==0.8.2 ... ({PYTE_ERROR})"
        )
    sizes = [item.strip() for item in args.sizes.split(",") if item.strip()]
    if not sizes or any(item not in ("small", "large") for item in sizes):
        parser.error("--sizes must contain only small and/or large")
    scenarios = [item.strip() for item in args.scenarios.split(",") if item.strip()]
    if not scenarios or any(item not in SCENARIOS for item in scenarios):
        parser.error("--scenarios must be a comma-separated subset of " + ", ".join(SCENARIOS))
    args.size_list = sizes
    args.scenario_list = scenarios
    if args.skip_input_probe and "input_thread_probe" in scenarios:
        scenarios.remove("input_thread_probe")
        args.scenario_list = scenarios

    if args.smoke:
        args.cold_runs = 1 if args.cold_runs is None else args.cold_runs
        args.warm_runs = 2 if args.warm_runs is None else args.warm_runs
        args.warmup_runs = 1 if args.warmup_runs is None else args.warmup_runs
        args.scroll_keys = 8 if args.scroll_keys is None else args.scroll_keys
        args.scroll_window_s = 0.4 if args.scroll_window_s is None else args.scroll_window_s
        args.idle_duration_s = 0.6 if args.idle_duration_s is None else args.idle_duration_s
        args.sample_interval_s = 0.1 if args.sample_interval_s is None else args.sample_interval_s
        args.ingest_rate = 20.0 if args.ingest_rate is None else args.ingest_rate
    else:
        args.cold_runs = 5 if args.cold_runs is None else args.cold_runs
        args.warm_runs = 20 if args.warm_runs is None else args.warm_runs
        args.warmup_runs = 1 if args.warmup_runs is None else args.warmup_runs
        args.scroll_keys = DEFAULT_KEYS if args.scroll_keys is None else args.scroll_keys
        args.scroll_window_s = 2.0 if args.scroll_window_s is None else args.scroll_window_s
        args.idle_duration_s = 5.0 if args.idle_duration_s is None else args.idle_duration_s
        args.sample_interval_s = 0.25 if args.sample_interval_s is None else args.sample_interval_s
        args.ingest_rate = 80.0 if args.ingest_rate is None else args.ingest_rate

    args.collector_interval_ms = 100 if args.collector_interval_ms is None else args.collector_interval_ms
    if not (100 <= args.collector_interval_ms <= 60000):
        parser.error("--collector-interval-ms must be between 100 and 60000")
    if args.timeout <= 0 or args.idle_duration_s < 0 or args.scroll_window_s < 0:
        parser.error("timeouts and windows must be non-negative/positive")
    if args.seed_timeout_s <= 0:
        parser.error("--seed-timeout-s must be positive")
    if args.width < 60 or args.height < 18:
        parser.error("terminal must be at least 60x18")
    if args.cold_runs < 1 or args.warm_runs < 1 or args.warmup_runs < 0:
        parser.error("run counts must be positive/non-negative")
    if args.scroll_keys < 2:
        parser.error("--scroll-keys must be at least 2")
    if args.sample_interval_s <= 0:
        parser.error("--sample-interval-s must be positive")
    if args.ingest_rate <= 0:
        parser.error("--ingest-rate must be positive")
    if args.baseline is not None:
        baseline_path = args.baseline.resolve(strict=True)
        args.baseline_path = baseline_path
    else:
        args.baseline_path = None
    if args.report is not None:
        args.report = args.report.resolve()
    return args


def build_workloads(args):
    base = SMOKE_WORKLOADS if args.smoke else DEFAULT_WORKLOADS
    workloads = []
    for name in args.size_list:
        observations = getattr(args, f"{name}_observations")
        sessions = getattr(args, f"{name}_sessions")
        sources = getattr(args, f"{name}_sources")
        if observations is None:
            observations = base[name]["observations"]
        if sessions is None:
            sessions = base[name]["sessions"]
        if sources is None:
            sources = base[name]["sources"]
        if observations < 1 or sessions < 1 or sources < 1:
            raise ValueError("workload counts must be positive")
        if sources > MAX_CONFIGURED_SOURCES:
            raise ValueError(f"workload sources exceed MAX_CONFIGURED_SOURCES={MAX_CONFIGURED_SOURCES}")
        if sessions < sources:
            raise ValueError("workload sessions must be >= sources")
        workload_definition = getattr(args, "workload_definition", DEFAULT_WORKLOAD_DEFINITION)
        if workload_definition not in WORKLOAD_DEFINITIONS:
            raise ValueError(f"unknown workload definition: {workload_definition}")
        if workload_definition == "decision-bearing" and observations < sessions:
            raise ValueError(
                "decision-bearing workload requires observations >= sessions "
                "so each session has a lifecycle event"
            )
        workloads.append(
            {
                "name": name,
                "workload_definition": workload_definition,
                "observations": int(observations),
                "sessions": int(sessions),
                "sources": int(sources),
            }
        )
    return workloads


def print_summary(report):
    summary = {
        "schema": report["schema"],
        "label": report["metadata"]["label"],
        "smoke": report["metadata"]["smoke"],
        "binary": {
            "profile": report["metadata"]["binary"]["profile"],
            "sha256": report["metadata"]["binary"]["binary_sha256"],
            "version": report["metadata"]["binary"]["version"],
        },
        "repo_git_sha": report["metadata"]["git"]["repo_git_sha"],
        "workload_definition": report["metadata"].get("parameters", {}).get("workload_definition"),
        "workloads": [
            {
                "name": item["name"],
                "workload_definition": item.get("workload_definition"),
                "observations": item["observations_retained"],
                "sessions": item["sessions_retained"],
                "sources": item["sources"],
                "fixture_digest": item["fixture_digest"],
            }
            for item in report["workloads"]
        ],
        "workload_definitions": report["metadata"].get("workload_definitions"),
        "reproducible_commands": report["metadata"].get("reproducible_commands"),
        "scenarios": [],
        "gates": {
            "overall": report["gates"]["overall"],
            "eligible": report["gates"]["run_eligible_for_candidate_claims"],
            "evaluations": report["gates"]["evaluations"],
        },
        "noise_bounds": report["noise_bounds"],
    }
    for scenario in report["scenarios"]:
        entry = {
            "scenario": scenario["scenario"],
            "history": scenario.get("history"),
            "status": scenario.get("status"),
        }
        if "timing" in scenario:
            entry["timing"] = scenario["timing"]
        if "refresh_count" in scenario:
            entry["refresh_count"] = scenario["refresh_count"]
        if "resources" in scenario:
            entry["resources"] = scenario["resources"]
        if "roster_state" in scenario:
            entry["roster_state"] = scenario["roster_state"]
        if "reason" in scenario:
            entry["reason"] = scenario["reason"]
        if scenario.get("scenario") == "input_thread_probe":
            entry.update(
                {
                    key: scenario.get(key)
                    for key in ("available", "counts", "reason", "examples")
                    if key in scenario
                }
            )
        summary["scenarios"].append(entry)
    return summary


def main():
    parser = build_parser()
    args = validate_args(parser.parse_args(), parser)
    workloads = build_workloads(args)
    repo_root = Path(__file__).resolve().parents[2]
    host = host_metadata()
    git_info = git_metadata(repo_root)
    binary_info = binary_metadata(args.binary)
    pyte_version = getattr(pyte, "__version__", "unknown")
    work_root = None
    temporary = True
    if args.work_dir is not None:
        work_root = args.work_dir.resolve()
        if work_root.exists() and any(work_root.iterdir()):
            parser.error(f"--work-dir must be new or empty: {work_root}")
        work_root.mkdir(parents=True, exist_ok=True)
        temporary = False
    else:
        work_root = Path(tempfile.mkdtemp(prefix="agenturm-decision-load-"))

    report = None
    try:
        fixtures = {}
        for workload in workloads:
            name = workload["name"]
            fixture_root = work_root / "fixtures" / name
            fixture_root.mkdir(parents=True, exist_ok=True)
            env = isolated_environment(work_root, fixture_root)
            spec = write_workload_source_files(fixture_root, workload, args.bin_dir)
            spec["name"] = name
            seeded = seed_fixture(args.binary, fixture_root, env, spec, args)
            seeded["workload_name"] = name
            seeded["binary_dir"] = str(args.bin_dir)
            # keep source metadata linked to fixture env after seeding
            fixtures[name] = seeded

        scenarios = []
        for workload in workloads:
            name = workload["name"]
            fixture = fixtures[name]
            if "start_cold" in args.scenario_list:
                scenarios.append(run_start_scenario(args.binary, fixture, args, "cold"))
            if "start_warm" in args.scenario_list:
                scenarios.append(run_start_scenario(args.binary, fixture, args, "warm"))
            if "idle_archive" in args.scenario_list:
                scenarios.append(
                    run_idle_scenario(
                        args.binary, fixture, args, work_root / "scenarios" / name / "idle"
                    )
                )
            if "idle_collector" in args.scenario_list:
                scenarios.append(
                    run_idle_collector_scenario(
                        args.binary,
                        fixture,
                        args,
                        work_root / "scenarios" / name / "idle_collector",
                    )
                )
            if "scroll_ingest" in args.scenario_list:
                scenarios.append(
                    run_scroll_scenario(
                        args.binary,
                        fixture,
                        args,
                        "ingest",
                        work_root / "scenarios" / name / "scroll_ingest",
                    )
                )
            if "scroll_paused_collector" in args.scenario_list:
                scenarios.append(
                    run_scroll_scenario(
                        args.binary,
                        fixture,
                        args,
                        "paused",
                        work_root / "scenarios" / name / "scroll_paused",
                    )
                )
        if "input_thread_probe" in args.scenario_list:
            probe_fixture = fixtures[workloads[0]["name"]]
            try:
                scenarios.append(
                    run_input_thread_probe(
                        args.binary,
                        probe_fixture,
                        args,
                        work_root / "scenarios" / probe_fixture["workload_name"] / "input_probe",
                    )
                )
            except Exception as error:
                scenarios.append(
                    {
                        "scenario": "input_thread_probe",
                        "history": probe_fixture["workload_name"],
                        "status": "unavailable",
                        "available": False,
                        "reason": f"probe failed: {error}",
                    }
                )

        baseline = None
        if args.baseline_path is not None:
            baseline = json.loads(args.baseline_path.read_text(encoding="utf-8"))
        workloads_report = []
        for workload in workloads:
            fixture = fixtures[workload["name"]]
            workloads_report.append(workload_manifest(workload, fixture))
        report = {
            "schema": SCHEMA,
            "metadata": {
                "generated_at": utc_now(),
                "label": args.label,
                "smoke": args.smoke,
                "binary": binary_info,
                "git": git_info,
                "host": {**host, "loadavg_end": loadavg()},
                "runtime": {"python": platform.python_version(), "pyte": pyte_version},
                "parameters": {
                    "seed": args.seed,
                    "workload_definition": args.workload_definition,
                    "seed_timeout_s": args.seed_timeout_s,
                    "sizes": args.size_list,
                    "scenarios": args.scenario_list,
                    "width": args.width,
                    "height": args.height,
                    "collector_interval_ms": args.collector_interval_ms,
                    "cold_runs": args.cold_runs,
                    "warm_runs": args.warm_runs,
                    "warmup_runs": args.warmup_runs,
                    "scroll_keys": args.scroll_keys,
                    "scroll_window_s": args.scroll_window_s,
                    "idle_duration_s": args.idle_duration_s,
                    "sample_interval_s": args.sample_interval_s,
                    "ingest_rate": args.ingest_rate,
                    "timeout": args.timeout,
                },
                "definitions": {
                    "startup_ms": "wall time from before PTY spawn to first decoded selectable roster row",
                    "key_to_paint_ms": "wall time from PTY key write to decoded selected row changing",
                    "collector_cycles": "count of `N sources checked; ...` refresh reports written by collect --watch during window",
                    "ui_paint_events": "number of nonempty PTY reads that changed decoded screen cells",
                    "rss_peak": "max VmHWM (peak RSS) observed for the process in the interval",
                    "io": "/proc/<pid>/io rchar/wchar (logical) and read_bytes/write_bytes (physical) deltas",
                    "workload_definition": (
                        "usage-only (default stock fixture: every event is kind=usage) "
                        "or decision-bearing (last `sessions` events per source become "
                        "one lifecycle state=running event per synthetic session, "
                        "placed at the end of each source stream; identical for "
                        "baseline and candidate)"
                    ),
                    "no_selectable_rows": (
                        "legitimate reported Home state when only a capture-attention "
                        "banner is rendered and no selectable roster row exists; "
                        "captured with banner evidence and no fabricated row or timing"
                    ),
                },
                "workload_definitions": workload_definitions_metadata(),
                "reproducible_commands": REPRODUCIBLE_COMMANDS,
                "noise_bounds": {
                    "p95_method": "nearest-rank over sorted samples",
                    "bootstrap": "90% percentile bootstrap CI of p95, 400 resamples, seed 35035",
                    "minimum_samples": 20,
                    "warm_start_minimum_samples": 20,
                    "cold_runs_default": 5,
                    "comparison_relative_max_percent": 10.0,
                    "load_average_1m_per_cpu_warn": 0.75,
                    "environment_loadavg_start": host.get("loadavg_start"),
                    "environment_loadavg_end": loadavg(),
                    "rule": (
                        "Gate claims require non-smoke release binary and pre-registered minimum "
                        "samples. Baseline and candidate must pass comparability checks; >10% "
                        "startup/RSS difference requires explanation/resolution. Raw samples are "
                        "always retained; PTY timings exclude terminal-emulator presentation."
                    ),
                },
                "limitations": [
                    "Synthetic usage-only and decision-bearing histories only; no private prompt, transcript, operator archive or live service is read.",
                    "The usage-only history is kept honest: a decision-first Home may legitimately render only a capture-attention banner with no selectable row; scenarios report no_selectable_rows rather than timing out, inventing rows or fabricating timings.",
                    "The decision-bearing workload replaces the last `sessions` events of each source with one lifecycle state=running observation per synthetic session (placed at the stream end inside the 500-observation page window); total observations, sessions, sources, seed and fixture digest are recorded and identical for baseline and candidate.",
                    "Cold start evicts history DB/WAL/SHM with posix_fadvise; executable/shared libraries remain warm and root drop_caches is not used.",
                    "PTY key-to-paint measures decoded terminal cell change, not terminal-emulator presentation latency.",
                    "UI paint/refresh counters are PTY decoded changes; internal UI refresh counters are not instrumented by this script.",
                    "Collector refresh cycles are counted from collect --watch report lines, one per refresh.",
                    "Linux /proc IO counters may show zero physical reads on page-cache hits; logical rchar/wchar are included.",
                    "Noise is reported with raw samples, MAD and deterministic bootstrap CI; shared-host load can widen tails and is recorded.",
                    "Smoke or non-release runs are wiring checks only and cannot satisfy candidate gates.",
                ],
            },
            "workloads": workloads_report,
            "noise_bounds": {
                "run_loadavg_start": host.get("loadavg_start"),
                "run_loadavg_end": loadavg(),
                "load_per_cpu_start": (
                    round((host.get("loadavg_start", {}).get("1m") or 0.0) / os.cpu_count(), 3)
                    if os.cpu_count()
                    else None
                ),
                "minimum_samples_for_gate": 20,
                "warm_start_minimum_samples": 20,
                "cold_runs": args.cold_runs,
                "comparison_relative_max": 0.10,
                "bootstrap_p95_ci": "per-timing summary noise.p95_bootstrap_ci90",
                "rule": (
                    "Raw samples are retained; p95 is nearest-rank; >10% comparable startup/RSS "
                    "regression requires explanation and resolution."
                ),
            },
            "scenarios": scenarios,
        }
        report["gates"] = evaluate_gates(report, baseline)
        text = json.dumps(report, indent=2, sort_keys=False) + "\n"
        if args.report is not None:
            args.report.parent.mkdir(parents=True, exist_ok=True)
            args.report.write_text(text, encoding="utf-8")
            summary = print_summary(report)
            print(json.dumps(summary, indent=2, sort_keys=False))
        else:
            sys.stdout.write(text)
    finally:
        if args.keep_work_dir or not temporary:
            if work_root is not None:
                print(f"work directory retained: {work_root}", file=sys.stderr)
        elif work_root is not None and work_root.exists():
            shutil.rmtree(work_root, ignore_errors=True)


if __name__ == "__main__":
    main()
