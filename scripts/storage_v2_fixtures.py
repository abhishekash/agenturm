#!/usr/bin/env python3
"""Build a disposable Agenturm archive using deterministic synthetic inputs.

The archive is work-dir/history.sqlite. Stdout describes verified logical
contents, excluding storage IDs, admission timestamps, and filesystem paths.
"""

import argparse
from collections import Counter
from contextlib import closing
from dataclasses import dataclass
import hashlib
import http.client
from itertools import zip_longest
import json
import os
from pathlib import Path
import re
import shlex
import sqlite3
import subprocess
import sys
import tempfile
import time

if __name__ == "__main__":
    sys.dont_write_bytecode = True

from storage_v2 import expected, source, workspace

SOURCE_IDS = ("fixture.storage-a", "fixture.storage-b")
OTLP_IDS = ("otlp.storage-a", "otlp.storage-b")
SEED = 35035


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


def write_json(area, name, value):
    with area.create_file(name) as stream:
        stream.write(source.canonical(value) + b"\n")


def read_db(db):
    return sqlite3.connect(f"{db.as_uri()}?mode=ro", uri=True, timeout=1)


def collect(area, binary_dir, env, profile, seed):
    root = area.path
    adapter = root / "fixture-source"
    # The host runs with an empty PATH. Pass its Python interpreter by absolute
    # path via a POSIX wrapper (also handles an interpreter path with spaces).
    adapter_code = root / "fixture-source.py"
    with open(source.__file__, "rb") as stream:
        code = stream.read(64 * 1024 + 1)
    if len(code) > 64 * 1024:
        raise ValueError("fixture adapter exceeds size limit")
    with area.create_file(adapter_code.name) as script:
        script.write(code)
    wrapper = f"#!/bin/sh\nexec {shlex.quote(sys.executable)} -IB {shlex.quote(str(adapter_code))}\n"
    with area.create_file(adapter.name) as executable:
        executable.write(wrapper.encode("utf-8"))
        os.fchmod(executable.fileno(), 0o700)
    catalog = root / "plugins.json"
    write_json(area, catalog.name, {"version": 1, "plugins": [{
        "plugin_id": source.PLUGIN_ID, "adapter": str(adapter),
        "sha256": hashlib.sha256(wrapper.encode("utf-8")).hexdigest(), "protocol": 1,
        "features": source.FEATURES, "observation_format": "agenturm-observations/1",
    }]})
    sources = []
    for owner in SOURCE_IDS:
        fixture_root = root / owner
        os.mkdir(owner, mode=0o700, dir_fd=area.fd)
        write_json(area, f"{owner}/source.json", source_config(profile, seed))
        sources.append({"source_id": owner, "plugin_id": source.PLUGIN_ID,
                        "source_root": str(fixture_root)})
    config = root / "sources.json"
    write_json(area, config.name, {"version": 2,
                                  "plugin_host": str(binary_dir / "agenturm-plugin-host"),
                                  "plugin_catalog": str(catalog), "sources": sources})
    command = [binary_dir / "agenturm", "collect", "--config", config, "--db", area.db,
               "--watch", "--interval-ms", "100"]
    with area.create_file("collector.log") as stream, workspace.managed(
        command, area=area, env=env, log=workspace.BoundedLog(stream),
    ) as (process, _):
        wait_for_sources(area, process, profile.per_source)


def wait_for_sources(area, process, target):
    # Admission gets slower as the archive grows. Require durable progress,
    # rather than making a throughput assumption or using time in the fixture.
    deadline = time.monotonic() + 90
    progress = dict.fromkeys(SOURCE_IDS, 0)
    while process.poll() is None and time.monotonic() < deadline:
        area.check()
        with closing(read_db(area.db)) as conn:
            try:
                cursors = dict(conn.execute(
                    "SELECT source_id, cursor FROM agenturm_source_state LIMIT 3"
                ))
            except sqlite3.OperationalError as error:
                if "no such table" not in str(error) and "locked" not in str(error):
                    raise
            else:
                current = {owner: int(cursors.get(owner, 0)) for owner in SOURCE_IDS}
                if any(owner not in progress for owner in cursors) or any(
                    not progress[owner] <= count <= target for owner, count in current.items()
                ):
                    raise ValueError("unexpected durable fixture cursor")
                if all(count == target for count in current.values()):
                    return
                if current != progress:
                    progress = current
                    deadline = time.monotonic() + 90
        time.sleep(0.1)
    raise ValueError(f"configured sources did not drain (last cursors: {progress}); see collector.log")


def chunks(count, size):
    for start in range(0, count, size):
        yield range(start, min(start + size, count))


def post(port, endpoint, value):
    with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=15)) as conn:
        conn.request("POST", endpoint, source.canonical(value), {"Content-Type": "application/json"})
        response = conn.getresponse()
        if response.status != 200:
            raise ValueError(f"OTLP fixture {endpoint} returned HTTP {response.status}")
        if len(response.read(4097)) > 4096:
            raise ValueError("oversized OTLP response")


def telemetry(area, binary_dir, env, profile, seed):
    for owner in OTLP_IDS:
        command = [binary_dir / "agenturm", "serve-traces", "--listen", "127.0.0.1:0",
                   "--db", area.db, "--source-id", owner]
        with area.create_file(f"{owner}.log") as stream, workspace.managed(
            command, area=area, env=env, log=workspace.BoundedLog(stream), ready_timeout=15,
        ) as (_, ready):
            match = re.fullmatch(rb"Listening for OTLP traces at http://127\.0\.0\.1:(\d+)/v1/traces\n",
                                 ready)
            if match is None:
                raise ValueError("local OTLP fixture receiver did not announce its address")
            port = int(match[1])
            # Do not supply a metric description; it would project extra rows.
            for batch in chunks(profile.per_source // 2, 256):
                spans, points = [], []
                for index in batch:
                    trace, span, end, session = expected.span_fields(profile, seed, index)
                    spans.append({"traceId": trace, "spanId": span,
                                  "startTimeUnixNano": str(end - 10), "endTimeUnixNano": str(end),
                                  "attributes": [{"key": "session.id",
                                                  "value": {"stringValue": session}}]})
                    points.append({"timeUnixNano": str(expected.metric_time(index)),
                                   "asInt": str((seed + index) % 4093)})
                post(port, "/v1/traces", {"resourceSpans": [{"scopeSpans": [{"spans": spans}]}]})
                post(port, "/v1/metrics", {"resourceMetrics": [{"scopeMetrics": [{"metrics": [
                    {"name": "fixture.gauge", "unit": "1", "gauge": {"dataPoints": points}},
                ]}]}]})


def import_payloads(area, binary_dir, env, profile, seed):
    for owner in OTLP_IDS:
        command = [binary_dir / "agenturm", "import-jsonl", "--file", "-", "--db", area.db,
                   "--source-id", owner, "--payload-scope", "standalone"]
        with area.create_file(f"{owner}.log") as stream:
            log = workspace.BoundedLog(stream)
            # At most 64 KiB of text per import. Two spans, each with a
            # 2 KiB input and a 2 KiB output, form one 8 KiB logical item.
            for batch in chunks(profile.per_source, 16):
                lines = []
                for index in batch:
                    trace, span, end, session = expected.span_fields(profile, seed, index)
                    parent = f"{index:016x}" if index % 2 else None
                    lines.append(source.canonical({
                        "trace_id": trace, "span_id": span, "parent_span_id": parent,
                        "start_unix_nano": str(end - 10),
                        "end_unix_nano": str(end), "attributes": {
                            "session.id": session,
                            "agenturm.payload.input": expected.payload_text(seed, index, "input"),
                            "agenturm.payload.output": expected.payload_text(seed, index, "output"),
                        },
                    }) + b"\n")
                area.check()
                with tempfile.TemporaryFile(dir=area.path / "tmp") as batch_input:
                    batch_input.writelines(lines)
                    batch_input.seek(0)
                    with workspace.managed(command, area=area, env=env, log=log,
                                           stdin=batch_input) as (process, _):
                        process.wait(timeout=30)


def retained_facts(conn, owner):
    rows = conn.execute(
        """SELECT o.event_id, o.revision, o.observed_at_unix_ns, o.scope,
                  o.session_id, o.worker_id, o.turn_id, o.operation_id, o.kind_json,
                  p.payload_json
             FROM agenturm_observations o LEFT JOIN agenturm_telemetry_payloads p
               ON (o.source_id, o.event_id, o.revision) =
                  (p.source_id, p.event_id, p.revision)
            WHERE o.source_id = ? ORDER BY o.event_id, o.revision""", (owner,),
    )
    for row in rows:
        yield (*row[:8], json.loads(row[8]), json.loads(row[9]) if row[9] is not None else None)


def verify_facts(actual, wanted):
    for index, (seen, fact) in enumerate(zip_longest(actual, wanted)):
        if seen is None or fact is None or seen[:2] != fact[:2]:
            raise ValueError(f"event key mismatch at sorted position {index}")
        encoded = source.canonical(seen)
        if encoded != source.canonical(fact):
            raise ValueError(f"retained fact mismatch at sorted position {index}")
        yield seen, encoded


def verify(db, profile, seed):
    otlp = profile.mode in ("telemetry-heavy", "payload-heavy")
    owners = OTLP_IDS if otlp else SOURCE_IDS
    kinds = Counter()
    sessions = set()
    workers = set()
    digest = hashlib.sha256()
    corrections = distinct = ties = payload_rows = payload_bytes = payload_items = tool_turns = 0

    with closing(read_db(db)) as conn:
        for owner in owners:
            wanted = (expected.otlp_facts(profile, seed) if otlp
                      else expected.adapter_facts(source_config(profile, seed)))
            previous = None
            previous_time = None
            active_tool = None
            prefix = b"[" + source.canonical(owner) + b","
            for row, encoded in verify_facts(retained_facts(conn, owner), wanted):
                event, revision, at, _, session, worker, _, _, kind, payload = row
                if revision and (previous is None or previous[0] != event or
                                 previous[3:8] != row[3:8] or previous[8] == kind):
                    raise ValueError("correction does not change the scoped base fact")
                previous = row
                kinds[kind["kind"]] += 1
                corrections += revision > 0
                distinct += revision == 0
                ties += at == previous_time
                previous_time = at
                if session is not None:
                    sessions.add((owner, session))
                if worker is not None:
                    workers.add((owner, session, worker))
                if kind["kind"] == "tool":
                    identity = row[3:8]
                    if kind["result"] == "started":
                        if active_tool is not None or any(part is None for part in identity[-2:]):
                            raise ValueError("tool start is missing its unique turn and operation")
                        active_tool = identity
                    else:
                        if active_tool != identity:
                            raise ValueError("tool result has no matching scoped start")
                        active_tool = None
                        tool_turns += 1
                if payload is not None:
                    payload_rows += 1
                    payload_bytes += sum(len(text.encode("utf-8")) for text in payload.values())
                    payload_items += "parent_span_id" in kind
                # Keep the existing canonical [owner, ...fact] digest format.
                digest.update(prefix + encoded[1:] + b"\n")
            if active_tool is not None:
                raise ValueError("tool start has no retained result")
        rows = sum(kinds.values())
        if conn.execute("SELECT COUNT(*) FROM agenturm_observations").fetchone()[0] != rows:
            raise ValueError("unexpected retained source")
        if conn.execute("SELECT COUNT(*) FROM agenturm_telemetry_payloads").fetchone()[0] != payload_rows:
            raise ValueError("unexpected retained payload row")
    if len(sessions) != profile.sessions:
        raise ValueError("retained session ownership mismatch")
    if profile.mode == "tool-heavy" and tool_turns != profile.observations // 2:
        raise ValueError("retained tool turn count mismatch")
    if profile.mode == "payload-heavy" and payload_bytes != (
        profile.observations * 2 * expected.PAYLOAD_FIELD_BYTES
    ):
        raise ValueError("retained payload byte count mismatch")
    return {
        "logical_sha256": digest.hexdigest(),
        "counts": {"producer_records": profile.observations, "observations": rows,
                   "distinct_scoped_events": distinct, "corrections": corrections,
                   "sessions": len(sessions), "sources": len(owners), "by_kind": dict(kinds),
                   "tool_turns": tool_turns, "payload_items": payload_items,
                   "payload_rows": payload_rows,
                   "payload_bytes": payload_bytes},
        "coverage": {"shared_session_ids": len(sessions) // 2, "revised_records": corrections,
                     "scoped_workers": len(workers), "adjacent_timestamp_ties": ties,
                     "long_event_id_bytes": 255 if profile.mode == "long-id" else None,
                     "long_session_id_bytes": 511 if profile.mode == "long-id" else None},
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-dir", type=Path, required=True,
                        help="new or empty disposable directory with trusted ancestors outside HOME")
    parser.add_argument("--binary-dir", type=Path, required=True,
                        help="directory with agenturm and agenturm-plugin-host")
    parser.add_argument("--seed", type=int, default=SEED, help="unsigned 32-bit seed (default: 35035)")
    parser.add_argument("--fixture", choices=FIXTURES, required=True)
    args = parser.parse_args(argv)
    if not 0 <= args.seed < 2**32:
        parser.error("--seed must be an unsigned 32-bit integer")
    profile = FIXTURES[args.fixture]
    termination = workspace.Termination()
    try:
        with termination.handle_signals():
            root, previous = workspace.directory_candidate(args.work_dir)
            # Refuse occupied or replaced output paths before invoking binaries.
            with workspace.reserve_root(root, previous, termination=termination) as area:
                report = generate(area, args.binary_dir, profile, args.seed)
                report.update(schema="agenturm-storage-v2-fixture/1", seed=args.seed,
                              fixture=args.fixture, history_db_bytes=area.db.stat().st_size)
        print(json.dumps(report, sort_keys=True))
    except workspace.TerminationRequested as error:
        parser.exit(128 + error.signum, f"fixture interrupted: {error}\n")
    except (OSError, RuntimeError, ValueError, sqlite3.Error, subprocess.SubprocessError,
            http.client.HTTPException) as error:
        parser.exit(1, f"fixture failed: {error}\n")


def generate(area, binary_dir, profile, seed):
    binary_dir = binary_dir.resolve(strict=True)
    for name in ("agenturm", "agenturm-plugin-host"):
        binary = binary_dir / name
        if not binary.is_file() or not os.access(binary, os.X_OK):
            raise ValueError(f"--binary-dir must contain executable {name}")
    env = area.environment()
    if profile.mode == "telemetry-heavy":
        telemetry(area, binary_dir, env, profile, seed)
    elif profile.mode == "payload-heavy":
        import_payloads(area, binary_dir, env, profile, seed)
    else:
        collect(area, binary_dir, env, profile, seed)
    area.check()
    return verify(area.db, profile, seed)


if __name__ == "__main__":
    main()
