#!/usr/bin/env python3
"""Build a disposable Agenturm archive using deterministic synthetic inputs.

The archive is work-dir/history.sqlite. Stdout describes verified logical
contents, excluding storage IDs, admission timestamps, and filesystem paths.
"""

import argparse
from collections import Counter
from contextlib import closing, contextmanager
from dataclasses import dataclass
import hashlib
import http.client
from itertools import zip_longest
import json
import os
from pathlib import Path
import pwd
import re
import select
import shlex
import signal
import sqlite3
import stat
import subprocess
import sys
import time

if __name__ == "__main__":
    sys.dont_write_bytecode = True

from storage_v2 import source

SOURCE_IDS = ("fixture.storage-a", "fixture.storage-b")
OTLP_IDS = ("otlp.storage-a", "otlp.storage-b")
SEED = 35035
PAYLOAD_FIELD_BYTES = 2048  # Store limit for each input/output field.


@dataclass(frozen=True)
class Fixture:
    mode: str
    sessions: int  # Scoped (source, session) owners, across both sources.
    observations: int  # Producer records across both sources, before projection.

    @property
    def per_source(self):
        return self.observations // 2


FIXTURES = {
    "tiny": Fixture("usage", 10, 1_000),
    "standard": Fixture("usage", 200, 20_000),
    "large": Fixture("usage", 2_000, 1_000_000),
    "tool-heavy": Fixture("tool-heavy", 200, 20_000),
    "telemetry-heavy": Fixture("telemetry-heavy", 200, 100_000),
    "payload-heavy": Fixture("payload-heavy", 200, 4_000),
    "long-id": Fixture("long-id", 200, 20_000),
    "tiny-smoke": Fixture("usage", 4, 20),
    "standard-smoke": Fixture("usage", 4, 520),
    "large-smoke": Fixture("usage", 8, 1_032),
    "tool-heavy-smoke": Fixture("tool-heavy", 4, 532),
    "telemetry-heavy-smoke": Fixture("telemetry-heavy", 4, 40),
    "payload-heavy-smoke": Fixture("payload-heavy", 4, 40),
    "long-id-smoke": Fixture("long-id", 4, 518),
}


def source_config(profile, seed):
    return {"mode": profile.mode, "seed": seed, "sessions": profile.sessions // 2,
            "records": profile.per_source}


def write_json(path, value):
    with path.open("xb") as stream:
        stream.write(source.canonical(value) + b"\n")


def disposable_root(path):
    path = path.absolute()
    if ".." in path.parts or path != path.resolve():
        raise ValueError("--work-dir must use a canonical path without symlinks or '..'")
    # A dangling symlink has a different resolved path in the normal case;
    # explicitly check every component as well.
    if any(part.is_symlink() for part in (path, *path.parents)):
        raise ValueError("--work-dir must not contain a symlink")
    homes = {Path.home().resolve(), Path(pwd.getpwuid(os.getuid()).pw_dir).resolve()}
    if any(path == home or path in home.parents or home in path.parents for home in homes):
        raise ValueError("--work-dir must be outside the operator HOME")
    exists = path.exists()
    if exists:
        info = path.stat()
        if not stat.S_ISDIR(info.st_mode):
            raise ValueError("--work-dir must be an empty directory")
        with os.scandir(path) as entries:
            if next(entries, None) is not None:
                raise ValueError("--work-dir must be empty")
        if info.st_uid != os.getuid() or info.st_mode & 0o022:
            raise ValueError("--work-dir must be owned by this user and not writable by others")
    elif not path.parent.is_dir():
        raise ValueError("--work-dir's parent directory must exist")
    return path, exists


def isolated_environment(root):
    # Claim the empty root with an exclusive mkdir before any other writes.
    home = root / "home"
    home.mkdir(mode=0o700)
    for subdir in ("tmp", "config", "cache", "data", "state", "runtime", "empty-path"):
        (root / subdir).mkdir(mode=0o700)
    return {
        "HOME": str(home), "PATH": str(root / "empty-path"), "TMPDIR": str(root / "tmp"),
        "XDG_CONFIG_HOME": str(root / "config"), "XDG_STATE_HOME": str(root / "state"),
        "XDG_CACHE_HOME": str(root / "cache"), "XDG_DATA_HOME": str(root / "data"),
        "XDG_RUNTIME_DIR": str(root / "runtime"), "LANG": "C", "TZ": "UTC",
    }


@contextmanager
def managed(command, *, root, env, log, pipe=False):
    with log.open("xb") as stderr:
        process = subprocess.Popen(
            command, cwd=root / "home", env=env, stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE if pipe else stderr, stderr=stderr, start_new_session=True,
        )
        try:
            yield process
        finally:
            try:
                if process.poll() is None:
                    process.terminate()
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait(timeout=5)
            finally:
                if process.stdout is not None:
                    process.stdout.close()
    if process.returncode:
        raise ValueError(f"{command[1]} exited {process.returncode}; see {log.name}")


def read_db(db):
    return sqlite3.connect(f"{db.as_uri()}?mode=ro", uri=True, timeout=1)


def collect(root, binary_dir, db, env, profile, seed):
    adapter = root / "fixture-source"
    # The host runs with an empty PATH. Pass its Python interpreter by absolute
    # path via a POSIX wrapper (also handles an interpreter path with spaces).
    adapter_code = root / "fixture-source.py"
    with open(source.__file__, "rb") as stream:
        code = stream.read(64 * 1024 + 1)
    if len(code) > 64 * 1024:
        raise ValueError("fixture adapter exceeds size limit")
    adapter_code.write_bytes(code)
    wrapper = f"#!/bin/sh\nexec {shlex.quote(sys.executable)} -IB {shlex.quote(str(adapter_code))}\n"
    adapter.write_text(wrapper, encoding="utf-8")
    adapter.chmod(0o700)
    catalog = root / "plugins.json"
    write_json(catalog, {"version": 1, "plugins": [{
        "plugin_id": source.PLUGIN_ID, "adapter": str(adapter),
        "sha256": hashlib.sha256(wrapper.encode("utf-8")).hexdigest(), "protocol": 1,
        "features": source.FEATURES, "observation_format": "agenturm-observations/1",
    }]})
    sources = []
    for owner in SOURCE_IDS:
        fixture_root = root / owner
        fixture_root.mkdir()
        write_json(fixture_root / "source.json", source_config(profile, seed))
        sources.append({"source_id": owner, "plugin_id": source.PLUGIN_ID,
                        "source_root": str(fixture_root)})
    config = root / "sources.json"
    write_json(config, {"version": 2, "plugin_host": str(binary_dir / "agenturm-plugin-host"),
                        "plugin_catalog": str(catalog), "sources": sources})
    command = [binary_dir / "agenturm", "collect", "--config", config, "--db", db,
               "--watch", "--interval-ms", "100"]
    # This deadline detects stalled test processes; record times never use it.
    deadline = time.monotonic() + 90 + profile.per_source / 500
    with managed(command, root=root, env=env, log=root / "collector.log") as process:
        wanted = {owner: str(profile.per_source) for owner in SOURCE_IDS}
        while process.poll() is None and time.monotonic() < deadline:
            if db.is_file():
                with closing(read_db(db)) as conn:
                    try:
                        cursors = dict(conn.execute(
                            "SELECT source_id, cursor FROM agenturm_source_state LIMIT 3"
                        ))
                    except sqlite3.OperationalError as error:
                        if "no such table" not in str(error) and "locked" not in str(error):
                            raise
                    else:
                        if cursors == wanted:
                            return
            time.sleep(0.1)
        raise ValueError("configured sources did not drain; see collector.log")


def trace_id(seed):
    return f"5702a01f0000000000000000{seed:08x}"


def span_fields(profile, seed, index):
    end = source.BASE_TIME_NS + index // 4
    session_index = index // 2 if profile.mode == "payload-heavy" else index
    session = source.session_id(session_index % (profile.sessions // 2))
    return trace_id(seed), f"{index + 1:016x}", end, session


def chunks(count, size):
    for start in range(0, count, size):
        yield range(start, min(start + size, count))


def metric_time(index):
    return source.BASE_TIME_NS + index


def post(port, endpoint, value):
    with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=15)) as conn:
        conn.request("POST", endpoint, source.canonical(value), {"Content-Type": "application/json"})
        response = conn.getresponse()
        if response.status != 200:
            raise ValueError(f"OTLP fixture {endpoint} returned HTTP {response.status}")
        if len(response.read(4097)) > 4096:
            raise ValueError("oversized OTLP response")


def telemetry(root, binary_dir, db, env, profile, seed):
    for owner in OTLP_IDS:
        command = [binary_dir / "agenturm", "serve-traces", "--listen", "127.0.0.1:0",
                   "--db", db, "--source-id", owner]
        with managed(command, root=root, env=env, log=root / f"{owner}.log", pipe=True) as process:
            if not select.select([process.stdout], [], [], 15)[0]:
                raise ValueError("local OTLP fixture receiver did not start")
            ready = process.stdout.readline(256)
            match = re.fullmatch(rb"Listening for OTLP traces at http://127\.0\.0\.1:(\d+)/v1/traces\n",
                                 ready)
            if match is None:
                raise ValueError("local OTLP fixture receiver did not announce its address")
            port = int(match[1])
            # Do not supply a metric description; it would project extra rows.
            for batch in chunks(profile.per_source // 2, 256):
                spans, points = [], []
                for index in batch:
                    trace, span, end, session = span_fields(profile, seed, index)
                    spans.append({"traceId": trace, "spanId": span,
                                  "startTimeUnixNano": str(end - 10), "endTimeUnixNano": str(end),
                                  "attributes": [{"key": "session.id",
                                                  "value": {"stringValue": session}}]})
                    points.append({"timeUnixNano": str(metric_time(index)),
                                   "asInt": str((seed + index) % 4093)})
                post(port, "/v1/traces", {"resourceSpans": [{"scopeSpans": [{"spans": spans}]}]})
                post(port, "/v1/metrics", {"resourceMetrics": [{"scopeMetrics": [{"metrics": [
                    {"name": "fixture.gauge", "unit": "1", "gauge": {"dataPoints": points}},
                ]}]}]})


def payload_text(seed, index, field):
    # Deterministic printable text with varied bytes and no compressible padding.
    return hashlib.shake_256(f"storage-v2:{seed}:{index}:{field}".encode("ascii")).hexdigest(
        PAYLOAD_FIELD_BYTES // 2
    )


def import_payloads(root, binary_dir, db, env, profile, seed):
    for owner in OTLP_IDS:
        command = [binary_dir / "agenturm", "import-jsonl", "--file", "-", "--db", db,
                   "--source-id", owner, "--payload-scope", "standalone"]
        with (root / f"{owner}.log").open("xb") as log:
            # At most 64 KiB of text per import. Two spans, each with a
            # 2 KiB input and a 2 KiB output, form one 8 KiB logical item.
            for batch in chunks(profile.per_source, 16):
                lines = []
                for index in batch:
                    trace, span, end, session = span_fields(profile, seed, index)
                    parent = f"{index:016x}" if index % 2 else None
                    lines.append(source.canonical({
                        "trace_id": trace, "span_id": span, "parent_span_id": parent,
                        "start_unix_nano": str(end - 10),
                        "end_unix_nano": str(end), "attributes": {
                            "session.id": session,
                            "agenturm.payload.input": payload_text(seed, index, "input"),
                            "agenturm.payload.output": payload_text(seed, index, "output"),
                        },
                    }) + b"\n")
                subprocess.run(command, input=b"".join(lines), stdout=log, stderr=log,
                               cwd=root / "home", env=env, timeout=30, check=True)


def adapter_keys(profile):
    return (source.event_key(profile.mode, number) for number in range(profile.per_source))


def verify_keys(actual, expected):
    for index, (seen, wanted) in enumerate(zip_longest(actual, expected)):
        if seen != wanted:
            raise ValueError(f"event key mismatch at sorted position {index}")


def otlp_keys(profile, seed):
    count = profile.per_source
    if profile.mode == "telemetry-heavy":
        count //= 2
        for index in range(count):
            # The store derives the series ID; verify the unique expected
            # timestamp sequence separately from that implementation detail.
            yield f"otlp-metric:{metric_time(index)}", 0
    trace = trace_id(seed)
    for index in range(1, count + 1):
        event = f"otlp:{trace}:{index:016x}"
        yield event, 0
        yield f"{event}:summary", 0


def verify(db, profile, seed):
    otlp = profile.mode in ("telemetry-heavy", "payload-heavy")
    owners = OTLP_IDS if otlp else SOURCE_IDS
    kinds = Counter()
    sessions = set()
    workers = set()
    digest = hashlib.sha256()
    revisions = ties = payload_rows = payload_bytes = 0

    def keys(conn, owner):
        nonlocal revisions, ties, payload_rows, payload_bytes
        previous_time = None
        rows = conn.execute(
            """SELECT o.event_id, o.revision, o.observed_at_unix_ns, o.scope,
                      o.session_id, o.worker_id, o.turn_id, o.operation_id, o.kind_json,
                      p.payload_json
                 FROM agenturm_observations o LEFT JOIN agenturm_telemetry_payloads p
                   ON (o.source_id, o.event_id, o.revision) =
                      (p.source_id, p.event_id, p.revision)
                WHERE o.source_id = ? ORDER BY o.event_id, o.revision""", (owner,),
        )
        for event, revision, at, scope, session, worker, turn, operation, kind, payload in rows:
            kind = json.loads(kind)
            kinds[kind["kind"]] += 1
            revisions += bool(revision)
            ties += at == previous_time
            previous_time = at
            if session is not None:
                sessions.add((owner, session))
            if worker is not None:
                workers.add((owner, session, worker))
            if payload is not None:
                payload = json.loads(payload)
                lengths = [len(payload.get(field, "").encode("utf-8"))
                           for field in ("input", "output")]
                if lengths != [PAYLOAD_FIELD_BYTES] * 2:
                    raise ValueError("retained payload field size mismatch")
                payload_rows += 1
                payload_bytes += sum(lengths)
            logical = [owner, event, revision, at, scope, session, worker, turn, operation,
                       kind, payload]
            digest.update(source.canonical(logical) + b"\n")
            if kind["kind"] == "metric_point":
                if not event.startswith("otlp-metric:") or not event.endswith(f":{at}"):
                    raise ValueError("unexpected retained metric identity")
                event = f"otlp-metric:{at}"
            yield event, revision

    with closing(read_db(db)) as conn:
        for owner in owners:
            expected = otlp_keys(profile, seed) if otlp else adapter_keys(profile)
            verify_keys(keys(conn, owner), expected)
        rows = sum(kinds.values())
        if conn.execute("SELECT COUNT(*) FROM agenturm_observations").fetchone()[0] != rows:
            raise ValueError("unexpected retained source")
    expected_sessions = {(owner, source.session_id(index, profile.mode == "long-id"))
                         for owner in owners for index in range(profile.sessions // 2)}
    if sessions != expected_sessions:
        raise ValueError("retained session ownership mismatch")
    expected_payload_rows = profile.observations if profile.mode == "payload-heavy" else 0
    if payload_rows != expected_payload_rows:
        raise ValueError("retained payload count mismatch")
    if profile.mode == "telemetry-heavy":
        expected_kinds = dict.fromkeys(("metric_point", "trace_span", "trace_span_summary"),
                                       profile.observations // 2)
    elif profile.mode == "payload-heavy":
        expected_kinds = dict.fromkeys(("trace_span", "trace_span_summary"), profile.observations)
    else:
        expected_kinds = {"tool" if profile.mode == "tool-heavy" else "usage": profile.observations}
    if kinds != expected_kinds:
        raise ValueError("retained observation kinds or counts mismatch")
    return {
        "logical_sha256": digest.hexdigest(),
        "counts": {"producer_records": profile.observations, "observations": rows,
                   "sessions": len(sessions), "sources": len(owners), "by_kind": dict(kinds),
                   "tool_turns": profile.observations // 2 if profile.mode == "tool-heavy" else 0,
                   "payload_items": payload_rows // 2, "payload_rows": payload_rows,
                   "payload_bytes": payload_bytes},
        "coverage": {"shared_session_ids": len(sessions) // 2, "revised_records": revisions,
                     "scoped_workers": len(workers), "adjacent_timestamp_ties": ties,
                     "long_event_id_bytes": 255 if profile.mode == "long-id" else None,
                     "long_session_id_bytes": 511 if profile.mode == "long-id" else None},
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-dir", type=Path, required=True,
                        help="canonical, new or empty disposable directory outside HOME")
    parser.add_argument("--binary-dir", type=Path, required=True,
                        help="directory with agenturm and agenturm-plugin-host")
    parser.add_argument("--seed", type=int, default=SEED, help="unsigned 32-bit seed (default: 35035)")
    parser.add_argument("--fixture", choices=FIXTURES, required=True)
    args = parser.parse_args(argv)
    if not 0 <= args.seed < 2**32:
        parser.error("--seed must be an unsigned 32-bit integer")
    profile = FIXTURES[args.fixture]
    try:
        root, exists = disposable_root(args.work_dir)
        binary_dir = args.binary_dir.resolve(strict=True)
        for name in ("agenturm", "agenturm-plugin-host"):
            binary = binary_dir / name
            if not binary.is_file() or not os.access(binary, os.X_OK):
                raise ValueError(f"--binary-dir must contain executable {name}")
        os.umask(0o077)
        if not exists:
            root.mkdir(mode=0o700)
        env = isolated_environment(root)
        db = root / "history.sqlite"
        if profile.mode == "telemetry-heavy":
            telemetry(root, binary_dir, db, env, profile, args.seed)
        elif profile.mode == "payload-heavy":
            import_payloads(root, binary_dir, db, env, profile, args.seed)
        else:
            collect(root, binary_dir, db, env, profile, args.seed)
        report = verify(db, profile, args.seed)
        report.update(schema="agenturm-storage-v2-fixture/1", seed=args.seed, fixture=args.fixture,
                      history_db_bytes=db.stat().st_size)
        print(json.dumps(report, sort_keys=True))
    except (OSError, RuntimeError, ValueError, sqlite3.Error, subprocess.SubprocessError,
            http.client.HTTPException) as error:
        parser.exit(1, f"fixture failed: {error}\n")


if __name__ == "__main__":
    main()
