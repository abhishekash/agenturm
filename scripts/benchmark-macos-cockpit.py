#!/usr/bin/env python3
"""D-035 release-mode benchmark for macOS (and a matching Linux baseline).

Creates an isolated synthetic HOME/archive and a deterministic fixture source
adapter, then measures UI interactions, idle and busy resource costs, drain
correctness, missing-source recovery and process-suspend recovery. Only counts,
durations and hashes are reported; synthetic prompt text and fixture paths are
never written to the report. A Linux run is useful as a matching baseline, but
it is not native Apple Silicon or FSEvents evidence.
"""

import argparse
from contextlib import closing
from pathlib import Path
import ctypes
import ctypes.util
from datetime import datetime, timedelta
import hashlib
import importlib.util
import json
import math
import os
import platform
import shutil
import signal
import sqlite3
import statistics
import struct
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parents[1]
BENCH_PATH = Path(__file__).with_name("benchmark-cockpit.py")
ADAPTER_SOURCE = Path(__file__).with_name("benchmark_macos_source.py")
FIXTURE_ADAPTER_PLUGIN = "fixture.benchmark-source"
PI_PLUGIN = "example.rust-pi-harness"
FIXTURE_SOURCE_ID = "harness.benchmark.fixture"
PI_SOURCE_ID = "harness.pi.benchmark"
PI_SESSION_ID = "benchmark-prompt-session"
DEFAULT_SEED = 35035
DEFAULT_OBSERVATIONS = 20_000
FIXTURE_SESSIONS = 199
FIXED_PI_TIME = "2026-11-20T12:00:00Z"
MILLION_EVENT_PI_TIME = "2022-01-01T00:00:00Z"
MIN_WARM_LAUNCHES = 12
MIN_POST_WARMUP_INTERACTIONS = 200
MIN_IDLE_DURATION_S = 60.0
MIN_RECOVERY_SAMPLES = 5
MIN_MAINTENANCE_STALL_SAMPLES = 5
MILLION_EVENT_SCENARIO = "million-event"
MILLION_EVENT_OBSERVATIONS = 1_000_000
MILLION_EVENT_MIN_SESSIONS = 201
MILLION_EVENT_METRIC = "million_event_roster_refresh_ms"
SIMULATED_DAYS = (1, 7, 30, 90)
REQUIRED_COMPONENTS = ("main", "wal", "shm", "sidecars")
ACCOUNTING_SCHEMA = "agenturm-storage-v2-whole-store-accounting/1"
ALL_SCENARIOS = (
    "idle",
    "large-history",
    "prompt-rename",
    "high-rate",
    "missing-source",
    "sleep-resume",
    "watch-modes",
    MILLION_EVENT_SCENARIO,
)

# Existing repository targets from docs/cockpit-performance-plan.md.
HARD_BUDGETS_MS = {
    "first_roster_warm_ms": (500.0, "cockpit-performance-plan.md launch target"),
    "roster_selection_ms": (16.0, "cockpit-performance-plan.md selection/back target"),
    "prompt_reader_ms": (50.0, "cockpit-performance-plan.md Enter/P target"),
    "prompt_reveal_ms": (150.0, "cockpit-performance-plan.md local prompt text target"),
    "prompt_page_ms": (150.0, "cockpit-performance-plan.md local prompt text target"),
    "prompt_back_ms": (16.0, "cockpit-performance-plan.md back target"),
    MILLION_EVENT_METRIC: (1000.0, "cockpit-performance-plan.md million-event refresh target"),
}

# Metrics without an existing repository target use an explicit reproducible
# baseline and a relative + absolute regression tolerance.
MEASUREMENT_TOLERANCES = {
    "first_roster_cold_ms": (0.25, 50.0),
    "rename_refresh_ms": (0.25, 50.0),
    "prompt_missing_source_ms": (0.25, 50.0),
    "drain_ms": (0.25, 50.0),
}

RESOURCE_TOLERANCES = {
    "cpu_percent": (0.25, 1.0),
    "rss_peak_bytes": (0.15, 16 * 1024 * 1024),
    "disk_read_bytes_per_s": (0.50, 4096.0),
    "wakeups_per_s": (0.25, 1.0),
    "open_fds_max": (0.0, 2.0),
}


def load_bench():
    spec = importlib.util.spec_from_file_location("cockpit_bench", BENCH_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


BENCH = load_bench()


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def utc_now():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def summarize(values):
    values = list(values)
    if not values:
        raise ValueError("cannot summarize an empty sample")
    ordered = sorted(values)
    count = len(ordered)
    median = statistics.median(ordered)
    p95 = None
    p99 = None
    if count >= 5:
        p95 = ordered[math.ceil(count * 0.95) - 1]
        p99 = ordered[math.ceil(count * 0.99) - 1]
    return {
        "samples": count,
        "min": round(ordered[0], 3),
        "median": round(median, 3),
        "p50": round(median, 3),
        "p95": round(p95, 3) if p95 is not None else None,
        "p99": round(p99, 3) if p99 is not None else None,
        "max": round(ordered[-1], 3),
        "values": [round(value, 3) for value in values],
    }


def add_measurement(measurements, scenario, role, arm, metric, unit, values):
    if not values:
        return
    record = {
        "scenario": scenario,
        "role": role,
        "arm": arm,
        "metric": metric,
        "unit": unit,
        **summarize(values),
    }
    measurements.append(record)


def validate_work_dir(path):
    path = Path(path)
    if path == Path.home().resolve():
        raise ValueError("work directory must not be the operator HOME")
    if path.exists():
        if path.is_symlink() or not path.is_dir():
            raise ValueError("work directory must be a real directory")
        if any(path.iterdir()):
            raise ValueError("work directory must be empty")
    else:
        path.mkdir(parents=True)
    return path.resolve()


def ensure_empty_child(parent, name):
    path = Path(parent) / name
    if path.exists():
        raise ValueError(f"fixture child already exists: {name}")
    path.mkdir(parents=True)
    return path


def atomic_write(path, text):
    path = Path(path)
    temporary = path.with_name(f".{path.name}.tmp-{os.getpid()}-{time.monotonic_ns()}")
    temporary.write_text(text, encoding="utf-8")
    os.replace(temporary, path)


def append_line(path, value):
    payload = json.dumps(value, separators=(",", ":")) + "\n"
    with Path(path).open("a", encoding="utf-8") as handle:
        handle.write(payload)
        handle.flush()
        os.fsync(handle.fileno())


def write_pi_fixture(path, seed, timestamp=FIXED_PI_TIME):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    base = datetime.strptime(timestamp, "%Y-%m-%dT%H:%M:%SZ")

    def stamp(seconds):
        return (base + timedelta(seconds=seconds)).strftime("%Y-%m-%dT%H:%M:%SZ")

    rows = [
        {
            "type": "session",
            "id": PI_SESSION_ID,
            "timestamp": timestamp,
            "cwd": "/work/synthetic-benchmark",
        },
        {
            "type": "session_info",
            "sessionId": PI_SESSION_ID,
            "timestamp": timestamp,
            "name": f"Bench task {seed % 10000}",
        },
        {
            "type": "message",
            "id": "benchmark-prompt-1",
            "timestamp": stamp(1),
            "message": {"role": "user", "content": f"Prompt alpha {seed % 10000}"},
        },
        {
            "type": "message",
            "id": "benchmark-prompt-2",
            "timestamp": stamp(2),
            "message": {"role": "user", "content": f"Prompt beta {seed % 10000}"},
        },
    ]
    path.write_text(
        "".join(json.dumps(row, separators=(",", ":")) + "\n" for row in rows),
        encoding="utf-8",
    )
    return path


def write_source_state(root, count, sessions):
    root = Path(root)
    root.mkdir(parents=True, exist_ok=True)
    atomic_write(root / "sessions", f"{sessions}\n")
    atomic_write(root / "count", f"{count}\n")


def plugin_descriptor(
    plugin_id, adapter, features=("source-adapter/1", "configured-root/1"), roster_format=None
):
    adapter = Path(adapter)
    descriptor = {
        "plugin_id": plugin_id,
        "adapter": str(adapter),
        "sha256": sha256_file(adapter),
        "protocol": 1,
        "features": list(features),
        "observation_format": "agenturm-observations/1",
    }
    if roster_format:
        descriptor["roster_format"] = roster_format
    return descriptor


def write_collection_config(
    state_dir,
    binary_dir,
    adapter_path,
    *,
    pi_path=None,
    source_root=None,
    source_id=FIXTURE_SOURCE_ID,
):
    state_dir = Path(state_dir)
    state_dir.mkdir(parents=True, exist_ok=True)
    plugins = [
        plugin_descriptor(FIXTURE_ADAPTER_PLUGIN, adapter_path),
    ]
    sources = []
    if source_root is not None:
        sources.append(
            {
                "plugin_id": FIXTURE_ADAPTER_PLUGIN,
                "source_root": str(Path(source_root).resolve()),
                "source_id": source_id,
            }
        )
    if pi_path is not None:
        plugins.append(
            plugin_descriptor(
                PI_PLUGIN,
                Path(binary_dir) / "agenturm-pi-harness",
                roster_format="pi-session-info/1",
            )
        )
        sources.append(
            {
                "plugin_id": PI_PLUGIN,
                "source_root": str(Path(pi_path).resolve()),
                "source_id": PI_SOURCE_ID,
            }
        )
    catalog = state_dir / "plugins.json"
    catalog.write_text(
        json.dumps({"version": 1, "plugins": plugins}, indent=2) + "\n",
        encoding="utf-8",
    )
    config = state_dir / "sources.json"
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
    return config


def isolated_environment(work_root, home):
    work_root = Path(work_root).resolve()
    tmp = work_root / "tmp"
    tmp.mkdir(parents=True, exist_ok=True)
    empty_path = work_root / "empty-path"
    empty_path.mkdir(parents=True, exist_ok=True)
    python_dir = str(Path(sys.executable).resolve().parent)
    return {
        "HOME": str(Path(home).resolve()),
        "TMPDIR": str(tmp),
        "LANG": "C.UTF-8",
        "TERM": "xterm-256color",
        "PATH": f"{python_dir}:/usr/bin:/bin:/usr/sbin:/sbin",
        "XDG_CONFIG_HOME": str(Path(home).resolve() / ".config"),
        "XDG_STATE_HOME": str(Path(home).resolve() / ".local" / "state"),
        "XDG_CACHE_HOME": str(Path(home).resolve() / ".cache"),
        "XDG_RUNTIME_DIR": str(Path(work_root) / "runtime"),
    }


class ManagedProcess:
    def __init__(self, process, log_path, name):
        self.process = process
        self.log_path = Path(log_path)
        self.name = name

    @property
    def pid(self):
        return self.process.pid

    def alive(self):
        return self.process.poll() is None

    def log_text(self):
        try:
            return self.log_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""

    def signal(self, number):
        os.kill(self.process.pid, number)

    def terminate(self, timeout=5.0):
        started = time.monotonic_ns()
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(self.process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                self.process.wait(timeout=timeout)
        elapsed = (time.monotonic_ns() - started) / 1_000_000
        return elapsed, self.process.returncode


def start_collector(args, state, fixture, interval_ms, *, watch_mode=None):
    env = isolated_environment(fixture["work"], fixture["home"])
    if watch_mode == "fallback":
        env["AGENTURM_COLLECTOR_WATCH"] = "fallback"
    elif watch_mode == "event":
        env.pop("AGENTURM_COLLECTOR_WATCH", None)
        env.pop("AGENTURM_COLLECTOR_WATCH_FALLBACK", None)
    log_path = state["root"] / f"collector-{time.monotonic_ns()}.log"
    with log_path.open("wb") as log:
        process = subprocess.Popen(
            [
                str(args.agenturm),
                "collect",
                "--config",
                str(state["config"]),
                "--db",
                str(state["db"]),
                "--watch",
                "--interval-ms",
                str(interval_ms),
            ],
            cwd=fixture["home"],
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
    managed = ManagedProcess(process, log_path, f"collector-{state['name']}")
    wait_collector_ready(managed, timeout=15.0)
    return managed


def wait_until(condition, timeout, description, process=None, interval=0.02):
    deadline = time.monotonic() + timeout
    while True:
        result = condition()
        if result:
            return result
        if process is not None and not process.alive():
            raise RuntimeError(
                f"{description}: process exited ({process.process.returncode}): "
                f"{process.log_text()[-800:]}"
            )
        if time.monotonic() >= deadline:
            detail = process.log_text()[-800:] if process is not None else ""
            raise TimeoutError(f"timed out waiting for {description}: {detail}")
        time.sleep(interval)


def wait_collector_ready(process, timeout):
    def ready():
        if not process.alive():
            raise RuntimeError(
                f"collector exited before first report: {process.log_text()[-800:]}"
            )
        try:
            return process.log_path.stat().st_size > 0
        except OSError:
            return False

    wait_until(ready, timeout, "collector first report", process=process)


def ro_db(path):
    path = Path(path).resolve()
    return sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=2.0)


def source_state(db, source_id):
    try:
        with closing(ro_db(db)) as connection:
            rows, distinct = connection.execute(
                "SELECT COUNT(*), COUNT(DISTINCT event_id) FROM agenturm_observations WHERE source_id=?",
                (source_id,),
            ).fetchone()
            row = connection.execute(
                "SELECT cursor FROM agenturm_source_state WHERE source_id=?",
                (source_id,),
            ).fetchone()
            return {"rows": int(rows), "distinct": int(distinct), "cursor": row[0] if row else None}
    except sqlite3.Error:
        return {"rows": 0, "distinct": 0, "cursor": None}


def history_counts(db):
    try:
        with closing(ro_db(db)) as connection:
            observations, sessions = connection.execute(
                "SELECT COUNT(*), COUNT(DISTINCT session_id) FROM agenturm_observations "
                "WHERE scope='session'"
            ).fetchone()
            return {"observations": int(observations), "sessions": int(sessions)}
    except sqlite3.Error:
        return {"observations": 0, "sessions": 0}


def wait_source_drain(db, source_id, expected, timeout, process=None):
    started = time.monotonic_ns()
    last = {}

    def drained():
        nonlocal last
        last = source_state(db, source_id)
        return last["rows"] >= expected and last["distinct"] == expected and last["cursor"] == str(expected)

    try:
        wait_until(drained, timeout, f"source drain to {expected}", process=process)
    except TimeoutError:
        pass
    elapsed = (time.monotonic_ns() - started) / 1_000_000
    final = source_state(db, source_id)
    passed = (
        final["rows"] == expected
        and final["distinct"] == expected
        and final["cursor"] == str(expected)
    )
    return {
        "source_id": source_id,
        "expected_events": expected,
        "observed_events": final["rows"],
        "distinct_events": final["distinct"],
        "final_cursor": final["cursor"],
        "duplicates": max(0, final["rows"] - final["distinct"]),
        "missed_events": max(0, expected - final["distinct"]),
        "drain_ms": round(elapsed, 3),
        "passed": passed,
    }


def checkpoint_db(db):
    try:
        with closing(sqlite3.connect(str(db), timeout=2.0)) as connection:
            connection.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    except sqlite3.Error:
        pass


def directory_metrics(*paths):
    files = 0
    total = 0
    for path in paths:
        path = Path(path)
        if path.is_dir():
            for entry in path.rglob("*"):
                if entry.is_file() and not entry.is_symlink():
                    files += 1
                    total += entry.stat().st_size
        elif path.is_file():
            files += 1
            total += path.stat().st_size
    return {"files": files, "bytes": total}


ADAPTER_IO_PROXY_SOURCE = """#!/usr/bin/env python3
# Deterministic benchmark adapter wrapper; implementation sha256: __IMPL_SHA256__
import json
import os
from pathlib import Path
import runpy
import sys
from types import SimpleNamespace


class CountingReader:
    def __init__(self, raw):
        self.raw = raw
        self.total = 0

    def read(self, size=-1):
        data = self.raw.read(size)
        self.total += len(data)
        return data


def persist_counts(root, reader, writer):
    if not root:
        return
    try:
        path = Path(root) / ".protocol_io.json"
        temporary = path.with_name(f".{path.name}.tmp-{os.getpid()}")
        temporary.write_text(
            json.dumps(
                {
                    "logical_read_bytes": writer.total,
                    "logical_write_bytes": reader.total,
                },
                sort_keys=True,
            )
            + "\n",
            encoding="utf-8",
        )
        os.replace(temporary, path)
    except OSError:
        pass


class CountingWriter:
    def __init__(self, raw, on_flush):
        self.raw = raw
        self.total = 0
        self.on_flush = on_flush

    def write(self, data):
        self.total += len(data)
        return self.raw.write(data)

    def flush(self):
        result = self.raw.flush()
        self.on_flush()
        return result


def main():
    impl = Path(__file__).with_name("benchmark_macos_source_impl.py")
    root = os.environ.get("AGENTURM_PLUGIN_SOURCE_ROOT")
    reader = CountingReader(sys.stdin.buffer)
    writer = CountingWriter(
        sys.stdout.buffer, lambda: persist_counts(root, reader, writer)
    )
    sys.stdin = SimpleNamespace(buffer=reader)
    sys.stdout = SimpleNamespace(buffer=writer)
    status = 0
    try:
        runpy.run_path(str(impl), run_name="__main__")
    except SystemExit as error:
        status = error.code if isinstance(error.code, int) else 1
    finally:
        persist_counts(root, reader, writer)
    return status

if __name__ == "__main__":
    sys.exit(main())
"""


def write_instrumented_adapter(fixture_root, adapter):
    implementation = fixture_root / "bin" / "benchmark_macos_source_impl.py"
    shutil.copyfile(ADAPTER_SOURCE, implementation)
    implementation.chmod(0o700)
    source = ADAPTER_IO_PROXY_SOURCE.replace("__IMPL_SHA256__", sha256_file(implementation))
    adapter.write_text(source, encoding="utf-8")
    adapter.chmod(0o700)
    return implementation


def read_protocol_io(source_root):
    path = Path(source_root) / ".protocol_io.json"
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    result = {}
    for key in ("logical_read_bytes", "logical_write_bytes"):
        value = payload.get(key)
        result[key] = int(value) if isinstance(value, int) and value >= 0 else None
    return result


def create_fixture(
    args,
    work,
    *,
    name="fixture",
    observations=None,
    source_sessions=None,
    pi_timestamp=FIXED_PI_TIME,
):
    observations = args.observations if observations is None else int(observations)
    source_sessions = (
        min(FIXTURE_SESSIONS, max(1, observations))
        if source_sessions is None
        else int(source_sessions)
    )
    if observations < 1 or source_sessions < 1:
        raise ValueError("fixture observations and sessions must be positive")
    fixture_root = ensure_empty_child(work, name)
    for child in ("home", "empty-path", "tmp", "runtime", "bin", "state", "bin-empty"):
        (fixture_root / child).mkdir(parents=True)
    adapter = fixture_root / "bin" / "benchmark_macos_source.py"
    implementation = write_instrumented_adapter(fixture_root, adapter)
    home = fixture_root / "home"
    pi_path = write_pi_fixture(
        home / ".pi/agent/sessions/benchmark/benchmark-prompt.jsonl",
        args.seed,
        timestamp=pi_timestamp,
    )
    source_root = fixture_root / "collector-source"
    write_source_state(source_root, observations, source_sessions)
    state = fixture_root / "state"
    state.mkdir(parents=True, exist_ok=True)
    db = state / "history.sqlite"
    config = write_collection_config(
        state,
        args.binary_dir,
        adapter,
        pi_path=pi_path,
        source_root=source_root,
        source_id=FIXTURE_SOURCE_ID,
    )
    fixture = {
        "name": "ui",
        "work": work,
        "root": fixture_root,
        "home": home,
        "adapter": adapter,
        "pi_path": pi_path,
        "source_root": source_root,
        "state": state,
        "db": db,
        "config": config,
        "expected_fixture_observations": observations,
        "expected_sessions": source_sessions + 1,
    }
    seed_collector = start_collector(args, fixture, fixture, 100)
    seed_sampler = ResourceSampler(seed_collector.pid)
    seed_io_start = seed_sampler.sample()
    expected_rows = observations
    seed_timeout = max(20.0, (expected_rows / 256.0) * 0.25 + 15.0)
    drain = wait_source_drain(db, FIXTURE_SOURCE_ID, expected_rows, seed_timeout, seed_collector)
    # The Pi source is polled in the same refresh; wait for its first fact.
    wait_until(
        lambda: source_state(db, PI_SOURCE_ID)["rows"] > 0 and source_state(db, PI_SOURCE_ID)["cursor"] is not None,
        10.0,
        "Pi fixture source commit",
        process=seed_collector,
    )
    seed_io_end = seed_sampler.sample()
    _, seed_exit = seed_collector.terminate()
    if not drain["passed"]:
        raise RuntimeError(f"synthetic fixture seeding did not drain: {drain}")
    fixture["seed_io"] = {"start": seed_io_start, "end": seed_io_end}
    fixture["protocol_io"] = read_protocol_io(source_root)
    checkpoint_db(db)
    counts = history_counts(db)
    state_metrics = directory_metrics(state)
    pi_metrics = directory_metrics(pi_path)
    digest_source = json.dumps(
        {
            "seed": args.seed,
            "observations": observations,
            "sessions": fixture["expected_sessions"],
            "pi_sha256": sha256_file(pi_path),
            "adapter_sha256": sha256_file(adapter),
            "pi_bytes": pi_metrics["bytes"],
            "observations_sha": hashlib.sha256(
                f"seed={args.seed};observations={observations};sessions={fixture['expected_sessions']}".encode()
            ).hexdigest(),
        },
        sort_keys=True,
    )
    fixture["manifest"] = {
        "seed": args.seed,
        "observations_requested": observations,
        "observations_retained": counts["observations"],
        "sessions_retained": counts["sessions"],
        "expected_roster_sessions": fixture["expected_sessions"],
        "pi_source_bytes": pi_metrics["bytes"],
        "adapter_source_bytes": adapter.stat().st_size + implementation.stat().st_size,
        "history_db_bytes": db.stat().st_size if db.exists() else 0,
        "state_artifacts_bytes": state_metrics["bytes"],
        "state_artifacts_files": state_metrics["files"],
        "fixture_digest": sha256_bytes(digest_source.encode()),
        "seed_exit_code": seed_exit,
    }
    return fixture


def new_collector_fixture(args, work, fixture, name, *, initial_count=0, sessions=1, missing_root=False):
    scenario_root = work / "scenarios" / name
    if scenario_root.exists():
        shutil.rmtree(scenario_root)
    scenario_root.mkdir(parents=True)
    state_dir = scenario_root / "state"
    state_dir.mkdir()
    source_root = scenario_root / "source"
    if not missing_root:
        write_source_state(source_root, initial_count, sessions)
    db = state_dir / "history.sqlite"
    config = write_collection_config(
        state_dir,
        args.binary_dir,
        fixture["adapter"],
        source_root=source_root,
        source_id=FIXTURE_SOURCE_ID,
    )
    return {
        "name": name,
        "root": scenario_root,
        "work": fixture["work"],
        "home": fixture["home"],
        "source_root": source_root,
        "db": db,
        "config": config,
    }


class ResourceSampler:
    def __init__(self, pid):
        self.pid = int(pid)
        self.system = platform.system()

    def snapshot(self):
        if self.system == "Linux":
            return self._linux_snapshot()
        if self.system == "Darwin":
            return self._darwin_snapshot()
        return {
            "cpu_s": None,
            "rss_bytes": None,
            "disk_read_bytes": None,
            "disk_write_bytes": None,
            "io_logical_read_bytes": None,
            "io_logical_write_bytes": None,
            "io_physical_read_bytes": None,
            "io_physical_write_bytes": None,
            "wakeups": None,
            "open_fds": None,
            "threads": None,
            "unavailable": ["unsupported platform"],
        }

    def _linux_snapshot(self):
        result = {
            "cpu_s": None,
            "rss_bytes": None,
            "disk_read_bytes": None,
            "disk_write_bytes": None,
            "io_logical_read_bytes": None,
            "io_logical_write_bytes": None,
            "io_physical_read_bytes": None,
            "io_physical_write_bytes": None,
            "wakeups": None,
            "open_fds": None,
            "threads": None,
            "wakeups_source": "proc status context_switches proxy",
            "disk_source": "proc pid io read_bytes/write_bytes",
            "unavailable": [],
        }
        proc = Path(f"/proc/{self.pid}")
        try:
            stat = (proc / "stat").read_text(encoding="utf-8")
            tail = stat.rsplit(")", 1)[1].split()
            result["cpu_s"] = (int(tail[11]) + int(tail[12])) / os.sysconf("SC_CLK_TCK")
        except (OSError, IndexError, ValueError):
            result["unavailable"].append("proc stat")
        try:
            status = (proc / "status").read_text(encoding="utf-8")
            for line in status.splitlines():
                if line.startswith("VmRSS:"):
                    result["rss_bytes"] = int(line.split()[1]) * 1024
                elif line.startswith("Threads:"):
                    result["threads"] = int(line.split()[1])
                elif line.startswith(("voluntary_ctxt_switches:", "nonvoluntary_ctxt_switches:")):
                    result["wakeups"] = (result["wakeups"] or 0) + int(line.split()[1])
        except (OSError, ValueError):
            result["unavailable"].append("proc status")
        try:
            io_text = (proc / "io").read_text(encoding="utf-8")
            io_keys = {
                "rchar:": "io_logical_read_bytes",
                "wchar:": "io_logical_write_bytes",
                "read_bytes:": "io_physical_read_bytes",
                "write_bytes:": "io_physical_write_bytes",
            }
            for line in io_text.splitlines():
                for prefix, key in io_keys.items():
                    if line.startswith(prefix):
                        result[key] = int(line.split()[1])
            result["disk_read_bytes"] = result["io_physical_read_bytes"]
            result["disk_write_bytes"] = result["io_physical_write_bytes"]
        except (OSError, ValueError):
            result["unavailable"].append("proc io")
        try:
            result["open_fds"] = len(list((proc / "fd").iterdir()))
        except OSError:
            result["unavailable"].append("proc fd")
        return result

    def _macos_rusage(self):
        library = None
        candidates = ["/usr/lib/libproc.dylib", "/usr/lib/libSystem.B.dylib"]
        found = ctypes.util.find_library("proc")
        if found:
            candidates.append(found)
        candidates.append(None)
        for candidate in candidates:
            try:
                library = ctypes.CDLL(candidate)
                library.proc_pid_rusage.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_void_p]
                library.proc_pid_rusage.restype = ctypes.c_int
                break
            except (OSError, AttributeError):
                library = None
        if library is None:
            return None
        # Allocate extra room for newer rusage_info versions; parse the stable v2 prefix.
        buffer = ctypes.create_string_buffer(1024)
        try:
            if library.proc_pid_rusage(
                self.pid, 2, ctypes.cast(buffer, ctypes.c_void_p)
            ) != 0:
                return None
        except OSError:
            return None
        return parse_macos_rusage_v2(buffer.raw)

    def _macos_open_fds(self):
        lsof = shutil.which("lsof") or "/usr/sbin/lsof"
        try:
            output = subprocess.check_output(
                [lsof, "-nP", "-p", str(self.pid), "-F", "f"],
                stderr=subprocess.DEVNULL,
                timeout=3,
            )
            return sum(1 for line in output.splitlines() if line.startswith(b"f"))
        except (OSError, subprocess.SubprocessError):
            return None

    def _darwin_snapshot(self):
        result = {
            "cpu_s": None,
            "rss_bytes": None,
            "disk_read_bytes": None,
            "disk_write_bytes": None,
            "io_logical_read_bytes": None,
            "io_logical_write_bytes": None,
            "io_physical_read_bytes": None,
            "io_physical_write_bytes": None,
            "wakeups": None,
            "open_fds": self._macos_open_fds(),
            "threads": None,
            "wakeups_source": "proc_pid_rusage packet+interrupt wakeups",
            "disk_source": "proc_pid_rusage diskio_bytesread/written",
            "unavailable": [],
        }
        usage = self._macos_rusage()
        if usage is None:
            result["unavailable"].append("proc_pid_rusage")
        else:
            result.update(usage)
            result["io_physical_read_bytes"] = usage.get("disk_read_bytes")
            result["io_physical_write_bytes"] = usage.get("disk_write_bytes")
        try:
            ps = shutil.which("ps") or "/bin/ps"
            threads = subprocess.check_output(
                [ps, "-o", "thcount=", "-p", str(self.pid)],
                text=True,
                stderr=subprocess.DEVNULL,
                timeout=3,
            ).strip()
            if threads:
                result["threads"] = int(threads)
        except (OSError, ValueError, subprocess.SubprocessError):
            result["unavailable"].append("ps threads")
        return result

    def sample(self):
        return self.snapshot()


def parse_macos_rusage_v2(data):
    """Parse the stable rusage_info_v2 prefix returned by proc_pid_rusage."""
    if len(data) < 160:
        return None
    try:
        user_ns, system_ns, pkg_wakeups, interrupt_wakeups = struct.unpack_from(
            "<QQQQ", data, 16
        )
        resident, _phys_footprint = struct.unpack_from("<QQ", data, 64)
        disk_read, disk_written = struct.unpack_from("<QQ", data, 144)
    except struct.error:
        return None
    return {
        "cpu_s": (user_ns + system_ns) / 1_000_000_000,
        "rss_bytes": resident,
        "disk_read_bytes": disk_read,
        "disk_write_bytes": disk_written,
        "wakeups": pkg_wakeups + interrupt_wakeups,
    }


def parse_pmset_state(power_text, battery_text):
    """Parse pmset -g / -g batt output without assuming single-space fields."""
    low = None
    for line in power_text.splitlines():
        fields = line.strip().split()
        if len(fields) >= 2 and fields[0].lower() == "lowpowermode":
            low = fields[1]
            break
    mode = "low-power" if low == "1" else ("normal" if low == "0" else "unknown")
    battery_lower = battery_text.lower()
    if "battery power" in battery_lower:
        source = "battery"
    elif "ac power" in battery_lower:
        source = "ac"
    else:
        source = "unknown"
    return {
        "mode": mode,
        "source": source,
        "lowpowermode": low,
        "source_command": "pmset -g / pmset -g batt",
    }


def summarize_resources(samples, duration_s, scenario, role, arm):
    duration_s = max(duration_s, 1e-6)
    samples = list(samples)
    if not samples:
        raise ValueError("resource summary requires samples")

    def values(key):
        return [sample.get(key) for sample in samples if sample.get(key) is not None]

    cpu_values = values("cpu_s")
    cpu_percent = None
    cpu_first = None
    cpu_second = None
    if len(cpu_values) >= 2 and cpu_values[-1] >= cpu_values[0]:
        cpu_percent = (cpu_values[-1] - cpu_values[0]) / duration_s * 100.0
        halfway = len(samples) // 2
        first = samples[: max(1, halfway)]
        second = samples[max(1, halfway) :]
        if len(first) >= 2 and len(second) >= 2:
            first_cpu = [s.get("cpu_s") for s in first if s.get("cpu_s") is not None]
            second_cpu = [s.get("cpu_s") for s in second if s.get("cpu_s") is not None]
            if len(first_cpu) >= 2 and len(second_cpu) >= 2:
                half_duration = duration_s / 2.0
                cpu_first = (first_cpu[-1] - first_cpu[0]) / max(half_duration, 1e-6) * 100.0
                cpu_second = (second_cpu[-1] - second_cpu[0]) / max(half_duration, 1e-6) * 100.0
    rss_values = values("rss_bytes")
    disk_values = values("disk_read_bytes")
    wake_values = values("wakeups")
    fd_values = values("open_fds")
    thread_values = values("threads")
    disk_delta = None
    wake_delta = None
    if len(disk_values) >= 2 and disk_values[-1] >= disk_values[0]:
        disk_delta = disk_values[-1] - disk_values[0]
    if len(wake_values) >= 2 and wake_values[-1] >= wake_values[0]:
        wake_delta = wake_values[-1] - wake_values[0]
    fd_first = fd_values[0] if fd_values else None
    fd_last = fd_values[-1] if fd_values else None
    fd_max = max(fd_values) if fd_values else None
    leak_ok = None
    if fd_first is not None and fd_last is not None:
        leak_ok = fd_last <= fd_first + 2
    unavailable = sorted({item for sample in samples for item in sample.get("unavailable", [])})
    return {
        "scenario": scenario,
        "role": role,
        "arm": arm,
        "samples": len(samples),
        "duration_s": round(duration_s, 3),
        "cpu_percent": round(cpu_percent, 3) if cpu_percent is not None else None,
        "cpu_percent_first_half": round(cpu_first, 3) if cpu_first is not None else None,
        "cpu_percent_second_half": round(cpu_second, 3) if cpu_second is not None else None,
        "rss_peak_bytes": max(rss_values) if rss_values else None,
        "rss_median_bytes": int(statistics.median(rss_values)) if rss_values else None,
        "disk_read_bytes": disk_delta,
        "disk_read_bytes_per_s": round(disk_delta / duration_s, 3) if disk_delta is not None else None,
        "wakeups": wake_delta,
        "wakeups_per_s": round(wake_delta / duration_s, 3) if wake_delta is not None else None,
        "wakeups_source": samples[0].get("wakeups_source"),
        "disk_source": samples[0].get("disk_source"),
        "open_fds_first": fd_first,
        "open_fds_last": fd_last,
        "open_fds_max": fd_max,
        "open_fds_delta": (fd_last - fd_first) if fd_first is not None and fd_last is not None else None,
        "leak_ok": leak_ok,
        "threads_peak": max(thread_values) if thread_values else None,
        "unavailable": unavailable,
    }


def sample_process(pid, duration_s, interval_s, minimum_samples=2):
    sampler = ResourceSampler(pid)
    samples = []
    started = time.monotonic()
    deadline = started + duration_s
    while True:
        samples.append(sampler.sample())
        now = time.monotonic()
        if now >= deadline:
            break
        time.sleep(min(interval_s, max(0.0, deadline - now)))
    if len(samples) < minimum_samples:
        samples.append(sampler.sample())
        duration_s = max(duration_s, 1e-3)
    return samples, duration_s


def require_pyte():
    if getattr(BENCH, "pyte", None) is None:
        error = getattr(BENCH, "PYTE_ERROR", "pyte is unavailable")
        raise RuntimeError(f"install pyte==0.8.2 for PTY measurement: {error}")


def make_pty_sandbox(work, fixture):
    sandbox = Path(work) / "pty-sandbox"
    if not sandbox.exists():
        (sandbox / "bin").mkdir(parents=True)
        systemctl = sandbox / "bin" / "systemctl"
        systemctl.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
        systemctl.chmod(0o700)
    return sandbox


def cockpit_args(args, db):
    return SimpleNamespace(
        binary=args.agenturm,
        archive=Path(db),
        width=args.width,
        height=args.height,
        timeout=args.timeout,
    )


def open_cockpit(args, fixture, db):
    sandbox = make_pty_sandbox(fixture["work"], fixture)
    cockpit = BENCH.Cockpit(cockpit_args(args, db), Path(fixture["home"]), sandbox)
    return cockpit


def expect_roster(cockpit, token):
    return cockpit.expect(
        "populated selectable roster",
        lambda: cockpit.selected_roster_row() is not None
        and any(token in row for row in cockpit.screen.display),
        cockpit.started,
    )


def wait_for_screen(cockpit, condition, started, timeout, name):
    deadline = started + int(timeout * 1_000_000_000)
    while True:
        if condition():
            return (time.monotonic_ns() - started) / 1_000_000
        left = (deadline - time.monotonic_ns()) / 1_000_000_000
        if left <= 0:
            raise TimeoutError(f"timed out waiting for {name}")
        chunk = cockpit.read(min(left, 0.05))
        if chunk == b"":
            raise RuntimeError(f"cockpit exited while waiting for {name}")
        if chunk:
            cockpit.stream.feed(chunk)


def safe_close(cockpit):
    if getattr(cockpit, "_d035_closed", False):
        return
    cockpit._d035_closed = True
    try:
        cockpit.close()
    except OSError:
        pass


def quit_cockpit(cockpit, timeout):
    started = cockpit.send(b"q")
    if cockpit.process.wait(timeout=timeout) != 0:
        raise RuntimeError("cockpit quit returned nonzero")
    elapsed = (time.monotonic_ns() - started) / 1_000_000
    safe_close(cockpit)
    return elapsed


def quit_or_close(cockpit, timeout):
    if getattr(cockpit, "_d035_closed", False):
        return
    try:
        if cockpit.process.poll() is None:
            try:
                cockpit.send(b"q")
                cockpit.process.wait(timeout=timeout)
            except Exception:
                pass
    finally:
        safe_close(cockpit)


def measure_prompt(cockpit, args, latest_token, older_token):
    cockpit.drain()
    started = cockpit.send(b"P")
    reader_ms, _ = cockpit.expect("prompt reader", args.reader_token, started)
    reveal_ms, last_chunk = cockpit.expect("latest synthetic prompt", latest_token, started)
    cockpit.drain()
    started = cockpit.send(b"[")
    older_ms, _ = cockpit.expect("previous synthetic prompt", older_token, started)
    cockpit.drain()
    started = cockpit.send(b"]")
    return_ms, _ = cockpit.expect("latest synthetic prompt after ]", latest_token, started)
    cockpit.drain()
    started = cockpit.send(b"\x1b")
    back_ms, _ = cockpit.expect("return from prompt reader", args.roster_token, started)
    cockpit.drain()
    return {
        "prompt_reader_ms": [reader_ms],
        "prompt_reveal_ms": [reveal_ms],
        "prompt_page_ms": [older_ms, return_ms],
        "prompt_back_ms": [back_ms],
    }

def seed_prompt_tokens(args):
    suffix = args.seed % 10000
    return (
        f"Bench task {suffix}",
        f"Prompt alpha {suffix}",
        f"Prompt beta {suffix}",
    )


def run_large_history(args, fixture, results):
    require_pyte()
    title, _, _ = seed_prompt_tokens(args)
    cold = None
    warm = []
    # Cold is the first release launch against the freshly seeded fixture; no OS
    # page-cache purge is attempted.
    cockpit = open_cockpit(args, fixture, fixture["db"])
    try:
        cold, _ = expect_roster(cockpit, args.roster_token)
        if not any(title in row for row in cockpit.screen.display):
            cockpit.expect("selected synthetic title", title, cockpit.started)
        quit_cockpit(cockpit, args.timeout)
    finally:
        quit_or_close(cockpit, args.timeout)
    add_measurement(
        results["measurements"],
        "large-history",
        "ui",
        "cold",
        "first_roster_cold_ms",
        "ms",
        [cold],
    )
    # One unmeasured warm-up launch, then repeated warm launches.
    cockpit = open_cockpit(args, fixture, fixture["db"])
    try:
        expect_roster(cockpit, args.roster_token)
        quit_cockpit(cockpit, args.timeout)
    finally:
        quit_or_close(cockpit, args.timeout)
    for _ in range(args.runs):
        cockpit = open_cockpit(args, fixture, fixture["db"])
        try:
            elapsed, _ = expect_roster(cockpit, args.roster_token)
            warm.append(elapsed)
            quit_cockpit(cockpit, args.timeout)
        finally:
            quit_or_close(cockpit, args.timeout)
    add_measurement(
        results["measurements"],
        "large-history",
        "ui",
        "warm",
        "first_roster_warm_ms",
        "ms",
        warm,
    )


def visible_roster_rows(cockpit):
    selected = cockpit.selected_roster_row()
    if selected is None:
        return None
    rows = []
    for line in cockpit.screen.display[selected:]:
        text = line.strip(" │")
        if not text:
            continue
        if "shown" in text and "recorded states" in text:
            break
        rows.append(text)
    return tuple(rows)


def run_million_event(args, fixture, million_fixture, results):
    require_pyte()
    collector = start_collector(
        args,
        million_fixture,
        million_fixture,
        args.collector_interval_ms,
        watch_mode="event",
    )
    count_path = million_fixture["source_root"] / "count"
    next_count = int(count_path.read_text(encoding="utf-8").strip())

    def launch_and_refresh():
        nonlocal next_count
        cockpit = open_cockpit(args, million_fixture, million_fixture["db"])
        try:
            expect_roster(cockpit, args.roster_token)
            cockpit.drain()
            previous = visible_roster_rows(cockpit)
            if previous is None:
                raise RuntimeError("million-event roster has no selectable rows")
            # Advancing the synthetic source cursor appends one admissible event
            # through the watcher/collector path. The next event address maps to
            # the oldest synthetic session, which is below the first 200-session
            # page, and its new timestamp moves it to the top of that page.
            next_count += 1
            started = time.monotonic_ns()
            atomic_write(count_path, f"{next_count}\n")
            elapsed = wait_for_screen(
                cockpit,
                lambda: (current := visible_roster_rows(cockpit)) is not None
                and current != previous,
                started,
                args.timeout,
                "million-event roster refresh",
            )
            quit_cockpit(cockpit, args.timeout)
            return elapsed
        finally:
            quit_or_close(cockpit, args.timeout)

    try:
        # One unmeasured warm-up launch and append, then repeated measured
        # refreshes on the same seeded million-observation fixture.
        launch_and_refresh()
        samples = [launch_and_refresh() for _ in range(args.runs)]
    finally:
        collector.terminate()
    add_measurement(
        results["measurements"],
        MILLION_EVENT_SCENARIO,
        "ui",
        "warm",
        MILLION_EVENT_METRIC,
        "ms",
        samples,
    )


def run_prompt_rename(args, fixture, results):
    require_pyte()
    title, alpha, beta = seed_prompt_tokens(args)
    collector = start_collector(
        args, fixture, fixture, args.collector_interval_ms, watch_mode="event"
    )
    samples = {
        "roster_selection_ms": [],
        "prompt_reader_ms": [],
        "prompt_reveal_ms": [],
        "prompt_page_ms": [],
        "prompt_back_ms": [],
        "rename_refresh_ms": [],
    }
    iterations = max(
        1,
        math.ceil(
            getattr(
                args, "post_warmup_interactions", MIN_POST_WARMUP_INTERACTIONS
            )
            / max(1, args.runs)
        ),
    )
    selection_roundtrips = max(3, math.ceil(iterations / 2))
    current_title = title
    try:
        for run_index in range(args.runs):
            cockpit = open_cockpit(args, fixture, fixture["db"])
            try:
                expect_roster(cockpit, args.roster_token)
                wait_for_screen(
                    cockpit,
                    lambda: any(current_title in row for row in cockpit.screen.display),
                    cockpit.started,
                    args.timeout,
                    "enriched synthetic title",
                )
                cockpit.drain()
                for _ in range(selection_roundtrips):
                    original = cockpit.selected_roster_row()
                    if original is None:
                        raise RuntimeError("no visible roster selection")
                    for name, key in (
                        ("selection movement down", b"\x1b[B"),
                        ("selection movement up", b"\x1b[A"),
                    ):
                        previous = cockpit.selected_roster_row()
                        sample, _ = cockpit.expect(
                            name,
                            lambda: (current := cockpit.selected_roster_row()) is not None
                            and current != previous,
                            cockpit.send(key),
                        )
                        samples["roster_selection_ms"].append(sample)
                        cockpit.drain()
                    if cockpit.selected_roster_row() != original:
                        raise RuntimeError("selection did not return to the same row")
                for _ in range(iterations):
                    prompt_samples = measure_prompt(cockpit, args, beta, alpha)
                    for key, values in prompt_samples.items():
                        samples[key].extend(values)
                renamed = f"Rename {args.seed % 10000}-{run_index}"
                started = time.monotonic_ns()
                append_line(
                    fixture["pi_path"],
                    {
                        "type": "session_info",
                        "sessionId": PI_SESSION_ID,
                        "timestamp": f"2026-11-20T12:00:{3 + (run_index % 50):02d}Z",
                        "name": renamed,
                    },
                )
                elapsed = wait_for_screen(
                    cockpit,
                    lambda: any(renamed in row for row in cockpit.screen.display),
                    started,
                    args.timeout,
                    "renamed roster title",
                )
                samples["rename_refresh_ms"].append(elapsed)
                current_title = renamed
                cockpit.drain()
                quit_cockpit(cockpit, args.timeout)
            finally:
                quit_or_close(cockpit, args.timeout)
    finally:
        collector.terminate()
    for metric, values in samples.items():
        add_measurement(
            results["measurements"],
            "prompt-rename",
            "ui",
            "warm",
            metric,
            "ms",
            values,
        )

def run_idle(args, fixture, results):
    require_pyte()
    title, _, _ = seed_prompt_tokens(args)
    cockpit = open_cockpit(args, fixture, fixture["db"])
    try:
        expect_roster(cockpit, args.roster_token)
        cockpit.drain()
        started = time.monotonic()
        samples = []
        sampler = ResourceSampler(cockpit.process.pid)
        while time.monotonic() - started < args.duration:
            samples.append(sampler.sample())
            time.sleep(min(args.sample_interval, max(0.0, args.duration - (time.monotonic() - started))))
        elapsed = time.monotonic() - started
        if len(samples) < 2:
            samples.append(sampler.sample())
        summary = summarize_resources(samples, elapsed, "idle", "ui", "idle")
        results["resources"].append(summary)
        # Prove the idle UI still responds after the measurement interval.
        previous = cockpit.selected_roster_row()
        response = wait_for_screen(
            cockpit,
            lambda: (current := cockpit.selected_roster_row()) is not None and current != previous,
            cockpit.send(b"\x1b[B"),
            args.timeout,
            "idle UI response",
        )
        add_measurement(
            results["measurements"],
            "idle",
            "ui",
            "idle",
            "idle_post_wake_selection_ms",
            "ms",
            [response],
        )
        cockpit.drain()
        quit_cockpit(cockpit, args.timeout)
    finally:
        quit_or_close(cockpit, args.timeout)
    # Separate collector process idle measurement on a fresh fixture.
    state = new_collector_fixture(args, fixture["work"], fixture, "idle-collector")
    collector = start_collector(args, state, fixture, args.collector_interval_ms)
    try:
        started = time.monotonic()
        samples = []
        sampler = ResourceSampler(collector.pid)
        while time.monotonic() - started < args.duration:
            samples.append(sampler.sample())
            time.sleep(min(args.sample_interval, max(0.0, args.duration - (time.monotonic() - started))))
        elapsed = time.monotonic() - started
        if len(samples) < 2:
            samples.append(sampler.sample())
        results["resources"].append(summarize_resources(samples, elapsed, "idle", "collector", "idle"))
        stop_ms, exit_code = collector.terminate()
        results["process_lifecycle"].append(
            {
                "scenario": "idle",
                "role": "collector",
                "arm": "idle",
                "stop_ms": round(stop_ms, 3),
                "exit_code": exit_code,
            }
        )
    finally:
        if collector.alive():
            collector.terminate()


def run_high_rate(args, fixture, results):
    state = new_collector_fixture(args, fixture["work"], fixture, "high-rate")
    collector = start_collector(args, state, fixture, args.collector_interval_ms)
    try:
        started = time.monotonic()
        samples = []
        sampler = ResourceSampler(collector.pid)
        burst_seconds = min(max(0.5, args.burst_seconds), args.duration * 0.6)
        end = int(round(args.burst_rate * burst_seconds))
        written = 0
        tick = 0.02
        write_started = time.monotonic()
        while True:
            elapsed = time.monotonic() - write_started
            if elapsed >= burst_seconds:
                break
            target = min(end, int(args.burst_rate * elapsed))
            if target > written:
                written = target
                atomic_write(state["source_root"] / "count", f"{written}\n")
            samples.append(sampler.sample())
            time.sleep(tick)
        if written != end:
            atomic_write(state["source_root"] / "count", f"{end}\n")
            written = end
        samples.append(sampler.sample())
        drain = wait_source_drain(
            state["db"], FIXTURE_SOURCE_ID, end, max(10.0, args.duration), collector
        )
        results["drains"].append({"scenario": "high-rate", "role": "collector", "arm": "event", **drain})
        add_measurement(
            results["measurements"],
            "high-rate",
            "collector",
            "event",
            "drain_ms",
            "ms",
            [drain["drain_ms"]],
        )
        remaining = args.duration - (time.monotonic() - started)
        while remaining > 0:
            samples.append(sampler.sample())
            sleep_for = min(args.sample_interval, remaining)
            time.sleep(max(0.0, sleep_for))
            remaining = args.duration - (time.monotonic() - started)
        elapsed = max(time.monotonic() - started, args.duration)
        if len(samples) < 2:
            samples.append(sampler.sample())
        summary = summarize_resources(samples, elapsed, "high-rate", "collector", "event")
        summary["writes_per_s"] = round(end / max(burst_seconds, 1e-6), 3)
        summary["events_written"] = end
        results["resources"].append(summary)
        stop_ms, exit_code = collector.terminate()
        results["process_lifecycle"].append(
            {
                "scenario": "high-rate",
                "role": "collector",
                "arm": "event",
                "stop_ms": round(stop_ms, 3),
                "exit_code": exit_code,
            }
        )
    finally:
        if collector.alive():
            collector.terminate()


def run_missing_source(args, fixture, results):
    state = new_collector_fixture(
        args, fixture["work"], fixture, "missing-source", missing_root=True
    )
    collector = start_collector(args, state, fixture, args.collector_interval_ms)
    try:
        started = time.monotonic()
        samples = []
        sampler = ResourceSampler(collector.pid)
        missing_for = min(max(0.5, args.duration / 3.0), args.duration)
        while time.monotonic() - started < missing_for:
            samples.append(sampler.sample())
            time.sleep(min(args.sample_interval, max(0.0, missing_for - (time.monotonic() - started))))
        absent = source_state(state["db"], FIXTURE_SOURCE_ID)
        write_source_state(state["source_root"], 100, 1)
        drain = wait_source_drain(
            state["db"], FIXTURE_SOURCE_ID, 100, max(10.0, args.duration), collector
        )
        results["drains"].append(
            {
                "scenario": "missing-source",
                "role": "collector",
                "arm": "event",
                "missing_root_initial_rows": absent["rows"],
                **drain,
            }
        )
        add_measurement(
            results["measurements"],
            "missing-source",
            "collector",
            "event",
            "drain_ms",
            "ms",
            [drain["drain_ms"]],
        )
        while time.monotonic() - started < args.duration:
            samples.append(sampler.sample())
            time.sleep(min(args.sample_interval, max(0.0, args.duration - (time.monotonic() - started))))
        elapsed = max(time.monotonic() - started, args.duration)
        if len(samples) < 2:
            samples.append(sampler.sample())
        results["resources"].append(
            summarize_resources(samples, elapsed, "missing-source", "collector", "event")
        )
        stop_ms, exit_code = collector.terminate()
        results["process_lifecycle"].append(
            {
                "scenario": "missing-source",
                "role": "collector",
                "arm": "event",
                "stop_ms": round(stop_ms, 3),
                "exit_code": exit_code,
            }
        )
    finally:
        if collector.alive():
            collector.terminate()
    # UI missing-source prompt refusal on the main synthetic archive.
    require_pyte()
    cockpit = open_cockpit(args, fixture, fixture["db"])
    try:
        expect_roster(cockpit, args.roster_token)
        original = fixture["pi_path"].read_bytes()
        try:
            fixture["pi_path"].unlink()
            cockpit.drain()
            started = cockpit.send(b"P")
            elapsed, _ = cockpit.expect(
                "missing prompt source refusal",
                "Could not read prompt source",
                started,
            )
            add_measurement(
                results["measurements"],
                "missing-source",
                "ui",
                "warm",
                "prompt_missing_source_ms",
                "ms",
                [elapsed],
            )
            cockpit.drain()
        finally:
            fixture["pi_path"].write_bytes(original)
        quit_cockpit(cockpit, args.timeout)
    finally:
        quit_or_close(cockpit, args.timeout)


def run_sleep_resume(args, fixture, results):
    initial = 10
    added = 20
    state = new_collector_fixture(
        args, fixture["work"], fixture, "sleep-resume", initial_count=initial, sessions=1
    )
    collector = start_collector(args, state, fixture, args.collector_interval_ms)
    try:
        first_drain = wait_source_drain(
            state["db"], FIXTURE_SOURCE_ID, initial, max(10.0, args.duration), collector
        )
        results["drains"].append(
            {"scenario": "sleep-resume", "role": "collector", "arm": "before-pause", **first_drain}
        )
        started = time.monotonic()
        samples = []
        sampler = ResourceSampler(collector.pid)
        samples.append(sampler.sample())
        paused_for = min(0.75, args.duration / 4.0)
        collector.signal(signal.SIGSTOP)
        try:
            time.sleep(0.05)
            atomic_write(state["source_root"] / "count", f"{initial + added}\n")
            time.sleep(max(0.0, paused_for - 0.05))
        finally:
            collector.signal(signal.SIGCONT)
        resumed_at = time.monotonic_ns()
        resumed = wait_source_drain(
            state["db"], FIXTURE_SOURCE_ID, initial + added, max(10.0, args.duration), collector
        )
        results["drains"].append(
            {
                "scenario": "sleep-resume",
                "role": "collector",
                "arm": "after-resume",
                "resume_mode": "SIGSTOP/SIGCONT process suspension proxy; not OS sleep",
                "events_during_pause": added,
                **resumed,
            }
        )
        add_measurement(
            results["measurements"],
            "sleep-resume",
            "collector",
            "after-resume",
            "drain_ms",
            "ms",
            [resumed["drain_ms"]],
        )
        remaining = args.duration - (time.monotonic() - started)
        while remaining > 0:
            samples.append(sampler.sample())
            sleep_for = min(args.sample_interval, remaining)
            time.sleep(max(0.0, sleep_for))
            remaining = args.duration - (time.monotonic() - started)
        elapsed = max(time.monotonic() - started, args.duration, (time.monotonic_ns() - resumed_at) / 1e9)
        if len(samples) < 2:
            samples.append(sampler.sample())
        summary = summarize_resources(samples, elapsed, "sleep-resume", "collector", "after-resume")
        summary["resume_mode"] = "SIGSTOP/SIGCONT process suspension proxy; not OS sleep"
        summary["suspended_s"] = round(paused_for, 3)
        results["resources"].append(summary)
        stop_ms, exit_code = collector.terminate()
        results["process_lifecycle"].append(
            {
                "scenario": "sleep-resume",
                "role": "collector",
                "arm": "after-resume",
                "stop_ms": round(stop_ms, 3),
                "exit_code": exit_code,
            }
        )
    finally:
        if collector.alive():
            collector.terminate()


def run_watch_modes(args, fixture, results):
    burst = 64
    for mode in ("event", "fallback"):
        for repetition in range(args.mode_repeats):
            arm = mode if args.mode_repeats == 1 else f"{mode}-{repetition}"
            state = new_collector_fixture(
                args, fixture["work"], fixture, f"watch-{mode}-{repetition}"
            )
            collector = start_collector(
                args,
                state,
                fixture,
                args.mode_interval_ms,
                watch_mode=mode,
            )
            try:
                started = time.monotonic()
                samples = []
                sampler = ResourceSampler(collector.pid)
                samples.append(sampler.sample())
                idle_first = min(0.5, args.duration * 0.2)
                time.sleep(idle_first)
                atomic_write(state["source_root"] / "count", f"{burst}\n")
                drain = wait_source_drain(
                    state["db"], FIXTURE_SOURCE_ID, burst, max(15.0, args.duration * 2), collector
                )
                effective = mode
                if mode == "event" and platform.system() != "Darwin":
                    effective = "fallback-no-native-backend"
                results["drains"].append(
                    {
                        "scenario": "watch-modes",
                        "role": "collector",
                        "arm": arm,
                        "requested_mode": mode,
                        "effective_backend": effective,
                        **drain,
                    }
                )
                add_measurement(
                    results["measurements"],
                    "watch-modes",
                    "collector",
                    arm,
                    "drain_ms",
                    "ms",
                    [drain["drain_ms"]],
                )
                while time.monotonic() - started < args.duration:
                    samples.append(sampler.sample())
                    time.sleep(
                        min(
                            args.sample_interval,
                            max(0.0, args.duration - (time.monotonic() - started)),
                        )
                    )
                elapsed = max(time.monotonic() - started, args.duration)
                if len(samples) < 2:
                    samples.append(sampler.sample())
                summary = summarize_resources(
                    samples, elapsed, "watch-modes", "collector", arm
                )
                summary["requested_mode"] = mode
                summary["effective_backend"] = effective
                results["resources"].append(summary)
                stop_ms, exit_code = collector.terminate()
                results["process_lifecycle"].append(
                    {
                        "scenario": "watch-modes",
                        "role": "collector",
                        "arm": arm,
                        "stop_ms": round(stop_ms, 3),
                        "exit_code": exit_code,
                    }
                )
            finally:
                if collector.alive():
                    collector.terminate()


def timing_summary_ms(values):
    rounded = [round(float(value), 3) for value in values]
    if not rounded:
        return {
            "samples": 0,
            "values_ms": [],
            "p50_ms": None,
            "p95_ms": None,
            "p99_ms": None,
            "max_ms": None,
        }
    summary = summarize(rounded)
    return {
        "samples": summary["samples"],
        "values_ms": rounded,
        "p50_ms": summary["p50"],
        "p95_ms": summary["p95"],
        "p99_ms": summary["p99"],
        "max_ms": summary["max"],
    }


def allocation_unit_bytes(path):
    try:
        unit = int(os.statvfs(str(path)).f_frsize)
    except (AttributeError, OSError):
        unit = 4096
    return unit if unit > 0 else 4096


def whole_store_summary(root):
    root = Path(root)
    components = {
        name: {"logical_bytes": 0, "physical_bytes": 0}
        for name in REQUIRED_COMPONENTS
    }
    if root.is_dir():
        for entry in sorted(root.rglob("*")):
            if not entry.is_file() or entry.is_symlink():
                continue
            info = entry.stat()
            logical = int(info.st_size)
            physical = int(getattr(info, "st_blocks", 0)) * 512
            if entry.name == "history.sqlite":
                component = "main"
            elif entry.name == "history.sqlite-wal":
                component = "wal"
            elif entry.name == "history.sqlite-shm":
                component = "shm"
            else:
                component = "sidecars"
            components[component]["logical_bytes"] += logical
            components[component]["physical_bytes"] += physical
    logical_total = sum(item["logical_bytes"] for item in components.values())
    physical_total = sum(item["physical_bytes"] for item in components.values())
    return {
        "whole_store_bytes": physical_total,
        "logical_bytes": logical_total,
        "physical_bytes": physical_total,
        "components": components,
    }


def journal_summary(db):
    db = Path(db)
    try:
        with closing(sqlite3.connect(str(db), timeout=2.0)) as connection:
            mode_row = connection.execute("PRAGMA journal_mode").fetchone()
            mode = str(mode_row[0]).lower() if mode_row else "unknown"
            checkpoint_row = connection.execute(
                "PRAGMA wal_checkpoint(TRUNCATE)"
            ).fetchone()
    except sqlite3.Error:
        return {
            "mode": "unavailable",
            "state": "unavailable",
            "checkpoint": "TRUNCATE",
            "busy": None,
            "wal_bytes": None,
            "uncheckpointed_frames": None,
        }
    busy = log_frames = checkpointed = None
    if checkpoint_row and len(checkpoint_row) >= 3:
        busy, log_frames, checkpointed = (int(value) for value in checkpoint_row[:3])
    wal_path = Path(f"{db}-wal")
    wal_bytes = wal_path.stat().st_size if wal_path.is_file() else 0
    uncheckpointed = None
    if log_frames is not None and checkpointed is not None:
        if log_frames >= 0 and checkpointed >= 0:
            uncheckpointed = max(0, log_frames - checkpointed)
    state = (
        "checkpointed"
        if busy == 0 and wal_bytes == 0 and uncheckpointed == 0
        else "active-wal"
    )
    return {
        "mode": mode,
        "state": state,
        "checkpoint": "TRUNCATE",
        "busy": busy,
        "wal_bytes": wal_bytes,
        "uncheckpointed_frames": uncheckpointed,
    }


def measure_checkpoint_stalls(db, repeats=MIN_MAINTENANCE_STALL_SAMPLES):
    values = []
    repeats = max(int(repeats), MIN_MAINTENANCE_STALL_SAMPLES)
    try:
        with closing(sqlite3.connect(str(db), timeout=2.0)) as connection:
            for _ in range(repeats):
                started = time.monotonic_ns()
                connection.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()
                values.append((time.monotonic_ns() - started) / 1_000_000)
    except sqlite3.Error:
        pass
    return timing_summary_ms(values)


def io_counter_delta(start, end, preferred, fallback):
    for key in (preferred, fallback):
        if start.get(key) is None or end.get(key) is None:
            continue
        if end[key] >= start[key]:
            return int(end[key] - start[key])
    return None


def storage_io(fixture):
    protocol = fixture.get("protocol_io")
    if protocol is None:
        protocol = read_protocol_io(fixture["source_root"]) or {}
    seed_io = fixture.get("seed_io") or {}
    start = seed_io.get("start") or {}
    end = seed_io.get("end") or {}
    return {
        "logical_read_bytes": protocol.get("logical_read_bytes"),
        "logical_write_bytes": protocol.get("logical_write_bytes"),
        "physical_read_bytes": io_counter_delta(
            start, end, "io_physical_read_bytes", "disk_read_bytes"
        ),
        "physical_write_bytes": io_counter_delta(
            start, end, "io_physical_write_bytes", "disk_write_bytes"
        ),
    }


def run_simulated_days(args, fixture, work):
    days = list(getattr(args, "simulated_days", SIMULATED_DAYS))
    if not days:
        days = list(SIMULATED_DAYS)
    per_day = max(1, args.observations // max(days))
    records = []
    for day in sorted(days):
        count = max(1, per_day * day)
        sessions = max(1, min(MILLION_EVENT_MIN_SESSIONS, count))
        state = new_collector_fixture(
            args,
            work,
            fixture,
            f"retention-{day}",
            initial_count=count,
            sessions=sessions,
        )
        collector = start_collector(args, state, fixture, args.collector_interval_ms)
        try:
            drain = wait_source_drain(
                state["db"],
                FIXTURE_SOURCE_ID,
                count,
                max(20.0, (count / 256.0) * 0.25 + 15.0),
                collector,
            )
            collector.terminate()
        finally:
            if collector.alive():
                collector.terminate()
        checkpoint_db(state["db"])
        journal = journal_summary(state["db"])
        whole = whole_store_summary(state["db"].parent)
        retained = history_counts(state["db"])["observations"]
        stalls = measure_checkpoint_stalls(state["db"])
        records.append(
            {
                "days": day,
                "whole_store_bytes": whole["whole_store_bytes"],
                "logical_bytes": whole["logical_bytes"],
                "physical_bytes": whole["physical_bytes"],
                "wal_bytes": journal["wal_bytes"],
                "retained_observations": retained,
                "maintenance_stall_count": stalls["samples"],
                "journal_state": journal["state"],
                "checkpoint_ok": journal["state"] == "checkpointed" and drain["passed"],
            }
        )
    return records


def build_storage_section(args, fixture, work):
    checkpoint_db(fixture["db"])
    journal = journal_summary(fixture["db"])
    whole = whole_store_summary(fixture["db"].parent)
    stalls = measure_checkpoint_stalls(fixture["db"])
    simulated_days = run_simulated_days(args, fixture, work)
    return {
        "fixture_digest": fixture["manifest"]["fixture_digest"],
        "accounting": {
            "schema": ACCOUNTING_SCHEMA,
            "method": "recursive-file-inventory",
            "includes_wal": True,
            "includes_shm": True,
            "includes_sidecars": True,
            "allocation_unit_bytes": allocation_unit_bytes(fixture["db"].parent),
            "journal_quiescent": journal["state"] == "checkpointed",
        },
        "journal": journal,
        "whole_store": whole,
        "io": storage_io(fixture),
        "maintenance_stalls": stalls,
        "simulated_days": simulated_days,
    }


def snapshot_db(db, destination):
    checkpoint_db(db)
    destination = Path(destination)
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(db, destination)
    return destination


def snapshot_cursor(path):
    state = source_state(path, FIXTURE_SOURCE_ID)
    return state["cursor"], state["rows"], state["distinct"]


def restore_and_verify(snapshot, target, expected_events):
    target = Path(target)
    target.parent.mkdir(parents=True, exist_ok=True)
    started = time.monotonic_ns()
    try:
        for suffix in ("-wal", "-shm"):
            sidecar = Path(f"{target}{suffix}")
            if sidecar.exists():
                sidecar.unlink()
        shutil.copyfile(snapshot, target)
    except OSError:
        return {
            "elapsed_ms": (time.monotonic_ns() - started) / 1_000_000,
            "recovered": False,
            "integrity_ok": False,
            "state_matches": False,
            "journal_state": "unavailable",
            "wal_bytes": None,
        }
    integrity_ok = False
    state_matches = False
    journal = {
        "state": "unavailable",
        "wal_bytes": None,
    }
    try:
        with closing(sqlite3.connect(str(target), timeout=2.0)) as connection:
            row = connection.execute("PRAGMA integrity_check").fetchone()
            integrity_ok = bool(row and str(row[0]).lower() == "ok")
        state = source_state(target, FIXTURE_SOURCE_ID)
        state_matches = (
            state["rows"] == expected_events
            and state["distinct"] == expected_events
            and state["cursor"] == str(expected_events)
        )
        journal = journal_summary(target)
    except sqlite3.Error:
        pass
    elapsed = (time.monotonic_ns() - started) / 1_000_000
    recovered = bool(
        integrity_ok
        and state_matches
        and journal["state"] == "checkpointed"
        and journal["wal_bytes"] == 0
    )
    return {
        "elapsed_ms": elapsed,
        "recovered": recovered,
        "integrity_ok": integrity_ok,
        "state_matches": state_matches,
        "journal_state": journal["state"],
        "wal_bytes": journal["wal_bytes"],
    }


def build_recovery_section(args, fixture, work):
    initial = 100
    during_pause = 20
    expected = initial + during_pause
    state = new_collector_fixture(
        args,
        work,
        fixture,
        "recovery",
        initial_count=initial,
        sessions=1,
    )
    collector = start_collector(args, state, fixture, args.collector_interval_ms)
    try:
        wait_source_drain(
            state["db"],
            FIXTURE_SOURCE_ID,
            initial,
            max(10.0, args.duration),
            collector,
        )
        collector.terminate()
    finally:
        if collector.alive():
            collector.terminate()
    checkpoints_root = state["root"] / "checkpoints"
    stale = snapshot_db(state["db"], checkpoints_root / "ckpt-stale.sqlite")
    write_source_state(state["source_root"], expected, 1)
    collector = start_collector(args, state, fixture, args.collector_interval_ms)
    try:
        wait_source_drain(
            state["db"],
            FIXTURE_SOURCE_ID,
            expected,
            max(10.0, args.duration),
            collector,
        )
        collector.terminate()
    finally:
        if collector.alive():
            collector.terminate()
    final = snapshot_db(state["db"], checkpoints_root / "ckpt-final.sqlite")
    checkpoints = []
    accepted_ids = []
    rejected_ids = []
    applied_ids = []
    accepted_snapshot = None
    for checkpoint_id, path in (("ckpt-stale", stale), ("ckpt-final", final)):
        cursor, rows, distinct = snapshot_cursor(path)
        accepted = (
            cursor == str(expected)
            and rows == expected
            and distinct == expected
        )
        checkpoints.append(
            {
                "checkpoint_id": checkpoint_id,
                "disposition": "accepted" if accepted else "rejected",
                "applied": bool(accepted),
            }
        )
        if accepted:
            accepted_ids.append(checkpoint_id)
            applied_ids.append(checkpoint_id)
            if accepted_snapshot is None:
                accepted_snapshot = path
        else:
            rejected_ids.append(checkpoint_id)
    restore_target = state["root"] / "restore" / "history.sqlite"
    restorations = []
    if accepted_snapshot is not None:
        for _ in range(max(MIN_RECOVERY_SAMPLES, 5)):
            restorations.append(
                restore_and_verify(accepted_snapshot, restore_target, expected)
            )
    timing = timing_summary_ms([item["elapsed_ms"] for item in restorations])
    final_cursor, final_rows, final_distinct = snapshot_cursor(final)
    duplicates = max(0, final_rows - final_distinct)
    missed = max(0, expected - final_distinct)
    events_passed = final_rows == expected and final_distinct == expected
    ingest_passed = events_passed and duplicates == 0 and missed == 0
    accepted_count = len(applied_ids)
    checkpoint_action_passed = accepted_count == 1 and not rejected_ids_in_applied(
        rejected_ids, applied_ids
    )
    last_restore = restorations[-1] if restorations else None
    final_journal = journal_summary(final)
    return {
        "checkpoint_mode": "wal-truncate",
        "checkpoints": checkpoints,
        "accepted_checkpoint_ids": accepted_ids,
        "rejected_checkpoint_ids": rejected_ids,
        "applied_checkpoint_ids": applied_ids,
        "actions": [
            {
                "action_id": "ingest-batch",
                "expected": expected,
                "applied": final_distinct,
                "duplicates": duplicates,
                "missed": missed,
                "passed": ingest_passed,
            },
            {
                "action_id": "checkpoint",
                "expected": 1,
                "applied": accepted_count,
                "duplicates": max(0, len(applied_ids) - len(set(applied_ids))),
                "missed": 0 if accepted_count == 1 else 1,
                "passed": checkpoint_action_passed,
            },
        ],
        "events": {
            "expected": expected,
            "observed": final_rows,
            "distinct": final_distinct,
            "duplicates": duplicates,
            "missed": missed,
            "passed": events_passed,
        },
        "recovered": bool(restorations) and all(item["recovered"] for item in restorations),
        "integrity_ok": bool(restorations) and all(item["integrity_ok"] for item in restorations),
        "state_matches": bool(restorations) and all(item["state_matches"] for item in restorations),
        "journal_state_after_recovery": (
            last_restore["journal_state"] if last_restore else final_journal["state"]
        ),
        "wal_after_recovery_bytes": (
            last_restore["wal_bytes"] if last_restore else final_journal["wal_bytes"]
        ),
        "recovery_timing": timing,
    }


def rejected_ids_in_applied(rejected_ids, applied_ids):
    return bool(set(rejected_ids) & set(applied_ids))


def environment_metadata(args, fixture):
    system = platform.system()
    chip = platform.processor() or platform.machine()
    memory = None
    power = {"mode": "unknown", "source": "unavailable"}
    if system == "Darwin":
        sysctl = shutil.which("sysctl") or "/usr/sbin/sysctl"
        try:
            chip = subprocess.check_output(
                [sysctl, "-n", "machdep.cpu.brand_string"], text=True, timeout=3
            ).strip() or chip
        except (OSError, subprocess.SubprocessError):
            pass
        try:
            memory = int(subprocess.check_output([sysctl, "-n", "hw.memsize"], text=True, timeout=3).strip())
        except (OSError, ValueError, subprocess.SubprocessError):
            pass
        pmset = shutil.which("pmset") or "/usr/bin/pmset"
        power_text = ""
        battery_text = ""
        try:
            power_text = subprocess.check_output([pmset, "-g"], text=True, timeout=3)
        except (OSError, subprocess.SubprocessError):
            pass
        try:
            battery_text = subprocess.check_output([pmset, "-g", "batt"], text=True, timeout=3)
        except (OSError, subprocess.SubprocessError):
            pass
        if power_text or battery_text:
            power = parse_pmset_state(power_text, battery_text)
    elif system == "Linux":
        try:
            for line in Path("/proc/cpuinfo").read_text(encoding="utf-8").splitlines():
                if line.startswith("model name"):
                    chip = line.split(":", 1)[1].strip()
                    break
        except OSError:
            pass
        try:
            for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
                if line.startswith("MemTotal:"):
                    memory = int(line.split()[1]) * 1024
                    break
        except (OSError, ValueError):
            pass
        try:
            supply_root = Path("/sys/class/power_supply")
            online = []
            for entry in sorted(supply_root.iterdir()):
                for name in ("online", "AC"):
                    candidate = entry / name
                    if candidate.is_file():
                        online.append(candidate.read_text(encoding="utf-8").strip())
            mode = "ac" if any(value == "1" for value in online) else ("battery" if online else "unknown")
            power = {"mode": "normal" if mode == "ac" else mode, "source": mode, "source_command": "sysfs power_supply"}
        except OSError:
            pass
    parts = args.binary_dir.resolve().parts
    if "release" in parts:
        binary_profile = "release"
    elif "debug" in parts:
        binary_profile = "debug"
    else:
        binary_profile = "custom-or-bundle"
    rustc_version = None
    try:
        rustc = shutil.which("rustc")
        if rustc:
            rustc_version = subprocess.check_output([rustc, "--version"], text=True, timeout=3).strip()
    except (OSError, subprocess.SubprocessError):
        pass
    build = {
        "binary_version": fixture.get("binary_version"),
        "binary_profile": binary_profile,
        "binary_size_bytes": args.agenturm.stat().st_size,
        "rustc_version": rustc_version,
        "binary_sha256": sha256_file(args.agenturm),
        "plugin_host_sha256": sha256_file(Path(args.binary_dir) / "agenturm-plugin-host"),
        "pi_adapter_sha256": sha256_file(Path(args.binary_dir) / "agenturm-pi-harness"),
        "git_sha": None,
        "git_dirty": None,
        "rustflags": os.environ.get("RUSTFLAGS"),
        "cargo_profile_release": {
            key: os.environ.get(key)
            for key in (
                "CARGO_PROFILE_RELEASE_OPT_LEVEL",
                "CARGO_PROFILE_RELEASE_DEBUG",
                "CARGO_PROFILE_RELEASE_LTO",
                "CARGO_PROFILE_RELEASE_CODEGEN_UNITS",
                "CARGO_PROFILE_RELEASE_STRIP",
            )
            if os.environ.get(key) is not None
        },
        "build_flags_note": "Caller supplies the release binary directory; record RUSTFLAGS/profile env vars and binary hashes.",
    }
    try:
        git_sha = subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=REPO_ROOT, text=True, timeout=3
        ).strip()
        build["git_sha"] = git_sha
        status = subprocess.check_output(
            ["git", "status", "--porcelain"], cwd=REPO_ROOT, text=True, timeout=3
        )
        build["git_dirty"] = bool(status.strip())
    except (OSError, subprocess.SubprocessError):
        pass
    return {
        "os": {
            "system": system,
            "release": platform.release(),
            "version": platform.version(),
            "mac_ver": platform.mac_ver()[0] or None,
            "platform": platform.platform(),
        },
        "architecture": platform.machine(),
        "chip": chip,
        "memory_bytes": memory,
        "power": power,
        "build": build,
        "fixture": fixture["manifest"],
    }


def assert_report_stripped(report, work_root):
    text = json.dumps(report, sort_keys=True)
    forbidden = ("Prompt alpha", "Prompt beta", "Bench task", "Rename ")
    leaked = [token for token in forbidden if token in text]
    root = str(Path(work_root).resolve())
    if root in text:
        leaked.append("work-root-path")
    if leaked:
        raise RuntimeError(f"benchmark report leaked private fixture content: {', '.join(leaked)}")


def build_report(
    args,
    fixture,
    results,
    *,
    storage,
    recovery,
    environment=None,
    million_event=None,
    baseline=None,
    generated_at=None,
):
    report = {
        **results,
        "storage": storage,
        "recovery": recovery,
        "metadata": {
            "generated_at": generated_at or utc_now(),
            "environment": environment or environment_metadata(args, fixture),
            "parameters": {
                "scenario_list": list(getattr(args, "scenario_list", ALL_SCENARIOS)),
                "seed": args.seed,
                "observations": args.observations,
                "runs": args.runs,
                "duration_s": args.duration,
                "post_warmup_interactions": getattr(
                    args, "post_warmup_interactions", MIN_POST_WARMUP_INTERACTIONS
                ),
                "simulated_days": list(
                    getattr(args, "simulated_days", SIMULATED_DAYS)
                ),
                "burst_rate": args.burst_rate,
                "burst_seconds": args.burst_seconds,
                "collector_interval_ms": args.collector_interval_ms,
                "mode_interval_ms": args.mode_interval_ms,
                "mode_repeats": args.mode_repeats,
                "sample_interval_s": args.sample_interval,
                "width": args.width,
                "height": args.height,
            },
            "million_event": million_event,
            "limitations": [
                "Cold first roster is the first release launch after fixture seeding; no OS page-cache purge is attempted.",
                "sleep-resume uses SIGSTOP/SIGCONT process suspension as a proxy; actual macOS sleep/wake requires a dedicated native runner and is not run by this script.",
                "Linux has no native filesystem event backend; the event arm is recorded as fallback-no-native-backend and is not macOS evidence.",
                "Energy is represented by CPU time and wakeup/context-switch counters, not a power meter or battery energy measurement.",
                "PTY timings measure decoded cell changes, not terminal-emulator presentation latency.",
                "UI runs use an explicit --db cockpit so embedded collection does not mix collector cost into UI cost.",
                "The fixture adapter is synthetic and deterministic; no operator history or private prompt content is read or reported.",
            ],
        },
    }
    return evaluate_report(report, baseline)


def evaluate_report(report, baseline):
    decisions = []
    regressions = []
    baseline_measurements = {}
    baseline_resources = {}
    if baseline:
        for item in baseline.get("measurements", []):
            baseline_measurements[(item["scenario"], item["role"], item["arm"], item["metric"])] = item
        for item in baseline.get("resources", []):
            baseline_resources[(item["scenario"], item["role"], item["arm"])] = item
    for item in report["measurements"]:
        metric = item["metric"]
        key = (item["scenario"], item["role"], item["arm"], metric)
        value = item["p95"] if item["p95"] is not None else item["median"]
        if metric in HARD_BUDGETS_MS:
            budget, reference = HARD_BUDGETS_MS[metric]
            if item["p95"] is None:
                decision = "insufficient_samples"
            else:
                decision = "pass" if item["p95"] <= budget else "fail"
            entry = {
                "scenario": item["scenario"],
                "role": item["role"],
                "arm": item["arm"],
                "metric": metric,
                "value": value,
                "budget_ms": budget,
                "reference": reference,
                "decision": decision,
            }
            decisions.append(entry)
            if decision == "fail":
                regressions.append({**entry, "reason": "p95 above repository budget"})
            continue
        if metric in MEASUREMENT_TOLERANCES:
            relative, absolute = MEASUREMENT_TOLERANCES[metric]
            if key in baseline_measurements:
                prior = baseline_measurements[key]
                prior_value = prior["p95"] if prior["p95"] is not None else prior["median"]
                allowed = max(absolute, prior_value * relative)
                decision = "pass" if value <= prior_value + allowed else "fail"
                entry = {
                    "scenario": item["scenario"],
                    "role": item["role"],
                    "arm": item["arm"],
                    "metric": metric,
                    "value": value,
                    "baseline": prior_value,
                    "tolerance_ms": round(allowed, 3),
                    "decision": decision,
                }
                decisions.append(entry)
                if decision == "fail":
                    regressions.append({**entry, "reason": "above baseline regression tolerance"})
            else:
                decisions.append(
                    {
                        "scenario": item["scenario"],
                        "role": item["role"],
                        "arm": item["arm"],
                        "metric": metric,
                        "value": value,
                        "tolerance": {"relative": relative, "absolute": absolute},
                        "decision": "baseline_recorded",
                    }
                )
    for resource in report["resources"]:
        key = (resource["scenario"], resource["role"], resource["arm"])
        prior = baseline_resources.get(key)
        if prior is None:
            decisions.append(
                {
                    "scenario": resource["scenario"],
                    "role": resource["role"],
                    "arm": resource["arm"],
                    "metric": "resource_summary",
                    "decision": "baseline_recorded",
                }
            )
        else:
            for metric, (relative, absolute) in RESOURCE_TOLERANCES.items():
                current_value = resource.get(metric)
                prior_value = prior.get(metric)
                if current_value is None or prior_value is None:
                    continue
                allowed = max(absolute, abs(prior_value) * relative)
                decision = "pass" if current_value <= prior_value + allowed else "fail"
                entry = {
                    "scenario": resource["scenario"],
                    "role": resource["role"],
                    "arm": resource["arm"],
                    "metric": metric,
                    "value": current_value,
                    "baseline": prior_value,
                    "tolerance": round(allowed, 3),
                    "decision": decision,
                }
                decisions.append(entry)
                if decision == "fail":
                    regressions.append({**entry, "reason": "resource above baseline regression tolerance"})
        if resource.get("leak_ok") is False:
            regressions.append(
                {
                    "scenario": resource["scenario"],
                    "role": resource["role"],
                    "arm": resource["arm"],
                    "metric": "open_fds_leak",
                    "value": resource.get("open_fds_delta"),
                    "decision": "fail",
                    "reason": "open descriptor count grew during measured interval",
                }
            )
    for drain in report["drains"]:
        if not drain.get("passed"):
            regressions.append(
                {
                    "scenario": drain["scenario"],
                    "role": drain["role"],
                    "arm": drain["arm"],
                    "metric": "drain",
                    "decision": "fail",
                    "reason": "missed, duplicate or unadvanced events after drain",
                }
            )
    for lifecycle in report.get("process_lifecycle", []):
        if lifecycle.get("exit_code") not in (0, None):
            regressions.append(
                {
                    "scenario": lifecycle["scenario"],
                    "role": lifecycle["role"],
                    "arm": lifecycle["arm"],
                    "metric": "process_exit",
                    "value": lifecycle.get("exit_code"),
                    "decision": "fail",
                    "reason": "collector did not exit cleanly",
                }
            )
    report["budget_decisions"] = decisions
    report["regressions"] = regressions
    report["blocker_target"] = "D-036" if regressions else None
    return report


def write_report(path, report):
    if path is None:
        return
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def print_summary(report):
    for item in report["measurements"]:
        print(
            json.dumps(
                {
                    "scenario": item["scenario"],
                    "role": item["role"],
                    "arm": item["arm"],
                    "metric": item["metric"],
                    "samples": item["samples"],
                    "p50": item.get("p50", item["median"]),
                    "median": item["median"],
                    "p95": item["p95"],
                    "p99": item.get("p99"),
                    "unit": item["unit"],
                },
                separators=(",", ":"),
            )
        )
    for resource in report["resources"]:
        print(
            json.dumps(
                {
                    "scenario": resource["scenario"],
                    "role": resource["role"],
                    "arm": resource["arm"],
                    "resource": {
                        "samples": resource["samples"],
                        "duration_s": resource["duration_s"],
                        "cpu_percent": resource["cpu_percent"],
                        "rss_peak_bytes": resource["rss_peak_bytes"],
                        "disk_read_bytes": resource["disk_read_bytes"],
                        "wakeups": resource["wakeups"],
                        "open_fds_max": resource["open_fds_max"],
                        "leak_ok": resource["leak_ok"],
                    },
                },
                separators=(",", ":"),
            )
        )
    for drain in report["drains"]:
        print(
            json.dumps(
                {
                    "scenario": drain["scenario"],
                    "role": drain["role"],
                    "arm": drain["arm"],
                    "drain": {
                        "expected": drain["expected_events"],
                        "observed": drain["observed_events"],
                        "distinct": drain["distinct_events"],
                        "cursor": drain["final_cursor"],
                        "drain_ms": drain["drain_ms"],
                        "passed": drain["passed"],
                    },
                },
                separators=(",", ":"),
            )
        )
    print(
        json.dumps(
            {
                "decisions": {
                    decision: sum(1 for item in report["budget_decisions"] if item["decision"] == decision)
                    for decision in sorted({item["decision"] for item in report["budget_decisions"]})
                },
                "regressions": report["regressions"],
                "blocker_target": report["blocker_target"],
            },
            separators=(",", ":"),
        )
    )


def parse_scenarios(raw):
    if raw == "all":
        return list(ALL_SCENARIOS)
    names = [item.strip() for item in raw.split(",") if item.strip()]
    unknown = [name for name in names if name not in ALL_SCENARIOS]
    if unknown:
        raise ValueError(f"unknown scenarios: {', '.join(unknown)}")
    if not names:
        raise ValueError("at least one scenario is required")
    return names


def parse_simulated_days(raw):
    items = raw if isinstance(raw, (list, tuple)) else str(raw).split(",")
    days = []
    for item in items:
        text = str(item).strip()
        if not text:
            continue
        try:
            day = int(text)
        except ValueError as error:
            raise ValueError(f"invalid simulated day: {text}") from error
        if day <= 0:
            raise ValueError("simulated days must be positive integers")
        if day in days:
            raise ValueError(f"duplicate simulated day: {day}")
        days.append(day)
    if not days:
        raise ValueError("at least one simulated day is required")
    return sorted(days)


def build_parser():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary-dir", type=Path, help="directory with release agenturm, agenturm-plugin-host and agenturm-pi-harness")
    parser.add_argument("--work-dir", type=Path, help="new/empty directory for synthetic fixtures; removed unless --keep-work-dir")
    parser.add_argument("--report", type=Path, help="write JSON report to this path outside the work directory")
    parser.add_argument("--baseline", type=Path, help="previous report JSON for regression comparisons")
    parser.add_argument("--seed", type=int, default=DEFAULT_SEED)
    parser.add_argument("--observations", type=int, default=DEFAULT_OBSERVATIONS)
    parser.add_argument("--runs", type=int, default=MIN_WARM_LAUNCHES)
    parser.add_argument("--duration", type=float, default=MIN_IDLE_DURATION_S)
    parser.add_argument("--post-warmup-interactions", type=int, default=MIN_POST_WARMUP_INTERACTIONS)
    parser.add_argument(
        "--simulated-days",
        default=",".join(str(day) for day in SIMULATED_DAYS),
        help="comma-separated simulated retention horizons in days",
    )
    parser.add_argument("--burst-rate", type=float, default=200.0)
    parser.add_argument("--burst-seconds", type=float, default=2.0)
    parser.add_argument("--collector-interval-ms", type=int, default=250)
    parser.add_argument("--mode-interval-ms", type=int, default=2000)
    parser.add_argument("--mode-repeats", type=int, default=1)
    parser.add_argument("--sample-interval", type=float, default=0.25)
    parser.add_argument("--width", type=int, default=120)
    parser.add_argument("--height", type=int, default=32)
    parser.add_argument("--timeout", type=float, default=30.0)
    parser.add_argument("--roster-token", default="200 shown")
    parser.add_argument("--reader-token", default="Requests")
    parser.add_argument("--scenarios", default="all", help="comma-separated subset of " + ", ".join(ALL_SCENARIOS))
    parser.add_argument("--keep-work-dir", action="store_true", help="preserve the generated synthetic fixture")
    return parser


def validate_args(args, parser):
    if args.binary_dir is None or args.work_dir is None:
        parser.error("--binary-dir and --work-dir are required unless only displaying --help")
    binary_dir = args.binary_dir.resolve(strict=True)
    required = ("agenturm", "agenturm-plugin-host", "agenturm-pi-harness")
    for name in required:
        candidate = binary_dir / name
        if not candidate.is_file() or not os.access(candidate, os.X_OK):
            parser.error(f"missing executable {name} in --binary-dir")
    args.binary_dir = binary_dir
    args.agenturm = binary_dir / "agenturm"
    if args.work_dir.resolve() == Path.home().resolve():
        parser.error("--work-dir must not be the operator HOME")
    if args.report is not None:
        report = args.report.resolve()
        work = args.work_dir.resolve()
        if report == work or work in report.parents:
            parser.error("--report must be outside --work-dir")
    if args.observations < 199:
        parser.error("--observations must be at least 199 synthetic records")
    if args.runs < MIN_WARM_LAUNCHES:
        parser.error(f"--runs must be at least {MIN_WARM_LAUNCHES} warm launches")
    if args.duration < MIN_IDLE_DURATION_S:
        parser.error(f"--duration must be at least {MIN_IDLE_DURATION_S:g} seconds for idle CPU sampling")
    if args.post_warmup_interactions < MIN_POST_WARMUP_INTERACTIONS:
        parser.error(
            f"--post-warmup-interactions must be at least {MIN_POST_WARMUP_INTERACTIONS}"
        )
    if args.burst_rate <= 0 or args.burst_seconds <= 0:
        parser.error("burst rate and duration must be positive")
    if args.collector_interval_ms < 100 or args.mode_interval_ms < 100:
        parser.error("collector/mode intervals must be at least 100 ms")
    if args.mode_repeats < 1:
        parser.error("--mode-repeats must be positive")
    if args.width < 60 or args.height < 18:
        parser.error("PTY must be at least 60x18")
    if args.sample_interval <= 0 or args.timeout <= 0:
        parser.error("sample interval and timeout must be positive")
    try:
        args.scenario_list = parse_scenarios(args.scenarios)
        args.simulated_days = parse_simulated_days(args.simulated_days)
    except ValueError as error:
        parser.error(str(error))
    if args.baseline is not None and not args.baseline.is_file():
        parser.error("--baseline report does not exist")


def main(argv=None):
    parser = build_parser()
    args = parser.parse_args(argv)
    validate_args(args, parser)
    baseline = None
    if args.baseline is not None:
        baseline = json.loads(args.baseline.read_text(encoding="utf-8"))
    results = {
        "schema": "agenturm-macos-benchmark/1",
        "measurements": [],
        "resources": [],
        "drains": [],
        "process_lifecycle": [],
    }
    if args.work_dir is None:
        temp = tempfile.TemporaryDirectory(prefix="agenturm-d035-")
        work = Path(temp.name).resolve()
        args.work_dir = work
    else:
        temp = None
        work = validate_work_dir(args.work_dir)
    try:
        fixture = create_fixture(args, work)
        try:
            fixture["binary_version"] = subprocess.check_output(
                [str(args.agenturm), "--version"],
                env=isolated_environment(work, fixture["home"]),
                text=True,
                timeout=10,
            ).strip()
        except (OSError, subprocess.SubprocessError):
            fixture["binary_version"] = None
        if "large-history" in args.scenario_list:
            run_large_history(args, fixture, results)
        if "prompt-rename" in args.scenario_list:
            run_prompt_rename(args, fixture, results)
        if "idle" in args.scenario_list:
            run_idle(args, fixture, results)
        if "high-rate" in args.scenario_list:
            run_high_rate(args, fixture, results)
        if "missing-source" in args.scenario_list:
            run_missing_source(args, fixture, results)
        if "sleep-resume" in args.scenario_list:
            run_sleep_resume(args, fixture, results)
        if "watch-modes" in args.scenario_list:
            run_watch_modes(args, fixture, results)
        million_fixture = None
        if MILLION_EVENT_SCENARIO in args.scenario_list:
            million_fixture = create_fixture(
                args,
                work,
                name="million-event-fixture",
                observations=MILLION_EVENT_OBSERVATIONS,
                source_sessions=MILLION_EVENT_MIN_SESSIONS,
                pi_timestamp=MILLION_EVENT_PI_TIME,
            )
            run_million_event(args, fixture, million_fixture, results)
        storage = build_storage_section(args, fixture, work)
        recovery = build_recovery_section(args, fixture, work)
        report = build_report(
            args,
            fixture,
            results,
            storage=storage,
            recovery=recovery,
            million_event=million_fixture["manifest"] if million_fixture is not None else None,
            baseline=baseline,
        )
        assert_report_stripped(report, work)
        write_report(args.report, report)
        print_summary(report)
        return 1 if report["regressions"] else 0
    finally:
        if temp is not None:
            temp.cleanup()
        elif not args.keep_work_dir and work.exists():
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
