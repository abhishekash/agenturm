#!/usr/bin/env python3
"""Compare Agenturm storage layouts on deterministic synthetic fixtures (A05).

This is a benchmark and parity-first study, not a production store. Every
layout reads the exact same fixture manifest, verifies the same logical digest,
and counts every file in its layout once (main database, WAL/SHM/journal,
sidecars, replay/receipt tables, locators, indexes, and compressed blocks).
Protocol operations run in fresh child processes. Missing or unsupported
engines report null measurements, never zero.
"""

import argparse
import contextlib
import ctypes
import ctypes.util
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import random
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import threading
import time

sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import storage_v2_fixtures as fixtures  # noqa: E402
from storage_v2 import expected, source  # noqa: E402

SCHEMA = "agenturm-storage-v2-comparison/1"
ENGINE_SCHEMA = "agenturm-storage-v2-engine-report/1"
FIXTURE_SCHEMA = "agenturm-storage-v2-compare-fixture/1"
BATCH_ROWS = 64
ZSTD_BLOCK_ROWS = BATCH_ROWS
REQUIRED_MEASUREMENTS = (
    "ingest", "random_lookup", "page_order", "concurrent_reader", "backup",
    "maintenance",
)
REQUIRED_PARITY_CHECKS = (
    "random_lookup", "page_order", "replay", "concurrent_reader",
    "backup_restore", "maintenance_preserved",
)
ENGINE_NAMES = (
    "sqlite-current", "sqlite-compact", "sqlite-zstd-blocks", "redb",
    "duckdb-parquet",
)
_DEFAULT = object()


class FixtureDigestMismatch(ValueError):
    """The fixture manifest, expected digest, or logical content disagree."""


class LayoutError(RuntimeError):
    """A layout cannot be safely inventoried or operated on."""


class EngineOpError(RuntimeError):
    """A benchmark child operation failed."""


# ---------------------------------------------------------------------------
# Deterministic synthetic fixture and digesting


def row_line(row):
    return "\t".join([
        row["source_id"], row["event_id"], str(row["revision"]),
        row["request_id"], row["event_digest"], row["scope"],
        row.get("session_id") or "", row.get("worker_id") or "",
        row.get("turn_id") or "", row.get("operation_id") or "",
        str(row["observed_at_unix_ns"]), row["kind_json"],
    ])


def logical_digest(rows):
    ordered = sorted(
        rows, key=lambda row: (row["source_id"], row["event_id"], row["revision"])
    )
    digest = hashlib.sha256()
    for row in ordered:
        digest.update(row_line(row).encode("utf-8") + b"\n")
    return digest.hexdigest()


def page_order_rows(rows):
    return sorted(
        rows,
        key=lambda row: (
            row["observed_at_unix_ns"], row["source_id"], row["event_id"],
            row["revision"],
        ),
        reverse=True,
    )


def page_digest(rows):
    digest = hashlib.sha256()
    for row in page_order_rows(rows):
        digest.update(row_line(row).encode("utf-8") + b"\n")
    return digest.hexdigest()


def _fixture_digest(fixture):
    payload = {
        "schema": FIXTURE_SCHEMA,
        "fixture": fixture["name"],
        "seed": fixture["seed"],
        "rows": fixture["rows"],
        "batches": fixture["batches"],
    }
    return hashlib.sha256(source.canonical(payload)).hexdigest()


def build_fixture(fixture_name="tiny-smoke", seed=35035):
    if fixture_name not in fixtures.FIXTURES:
        raise ValueError("unknown fixture")
    profile = fixtures.FIXTURES[fixture_name]
    if profile.mode not in ("usage", "tool-heavy", "long-id"):
        raise ValueError("fixture mode has no adapter facts")
    config = fixtures.source_config(profile, seed)
    facts = list(expected.adapter_facts(config))
    rows = []
    batches = []
    sequence = 0
    for source_index, source_id in enumerate(fixtures.SOURCE_IDS):
        source_rows = []
        for (event_id, revision, time_ns, scope, session_id, worker_id,
             turn_id, operation_id, kind, _payload) in facts:
            kind_json = source.canonical(kind).decode("ascii")
            source_rows.append({
                "source_id": source_id,
                "event_id": event_id,
                "revision": revision,
                "request_id": "",
                "event_digest": "",
                "scope": scope,
                "session_id": session_id,
                "worker_id": worker_id,
                "turn_id": turn_id,
                "operation_id": operation_id,
                "observed_at_unix_ns": int(time_ns),
                "kind_json": kind_json,
            })
        for start in range(0, len(source_rows), BATCH_ROWS):
            chunk = source_rows[start:start + BATCH_ROWS]
            sequence += 1
            request_id = f"fixture-request-{source_index}-{sequence:06d}"
            for row in chunk:
                row["request_id"] = request_id
                row["event_digest"] = hashlib.sha256(
                    ("\0".join([
                        row["source_id"], row["event_id"], str(row["revision"]),
                        kind_json_for_digest(row),
                    ])).encode("utf-8")
                ).hexdigest()
            batch_digest = hashlib.sha256(b"".join(
                (row_line(row) + "\n").encode("utf-8") for row in chunk
            )).hexdigest()
            batch = {
                "sequence": sequence,
                "request_id": request_id,
                "source_id": source_id,
                "batch_digest": batch_digest,
                "event_count": len(chunk),
                "admitted_at_unix_ns": 1_700_000_500_000_000_000 + sequence * 1000,
                "next_cursor": f"v2:{sequence}:{source_id}:{start + len(chunk)}",
            }
            batches.append(batch)
            rows.extend(chunk)
    sessions = {(row["source_id"], row["session_id"]) for row in rows}
    fixture = {
        "schema": FIXTURE_SCHEMA,
        "name": fixture_name,
        "seed": seed,
        "rows": rows,
        "batches": batches,
        "row_count": len(rows),
        "batch_count": len(batches),
        "sources": list(fixtures.SOURCE_IDS),
        "sessions": len(sessions),
        "logical_digest": logical_digest(rows),
        "page_digest": page_digest(rows),
    }
    fixture["fixture_digest"] = _fixture_digest(fixture)
    return fixture


def kind_json_for_digest(row):
    return row["kind_json"]


def build_delta(base_fixture):
    source_id = base_fixture["rows"][0]["source_id"]
    session_id = base_fixture["rows"][0].get("session_id")
    observed = max(row["observed_at_unix_ns"] for row in base_fixture["rows"]) + 1
    row = {
        "source_id": source_id,
        "event_id": "fixture-concurrent-delta-000000000",
        "revision": 0,
        "request_id": "fixture-delta-request",
        "event_digest": hashlib.sha256(b"fixture-concurrent-delta").hexdigest(),
        "scope": "session" if session_id is not None else "source",
        "session_id": session_id,
        "worker_id": None,
        "turn_id": None,
        "operation_id": None,
        "observed_at_unix_ns": observed,
        "kind_json": source.canonical({"kind": "activity", "category": "work"}).decode("ascii"),
    }
    batch = {
        "sequence": base_fixture["batch_count"] + 1,
        "request_id": row["request_id"],
        "source_id": source_id,
        "batch_digest": hashlib.sha256((row_line(row) + "\n").encode("utf-8")).hexdigest(),
        "event_count": 1,
        "admitted_at_unix_ns": 1_700_000_500_000_000_000
        + (base_fixture["batch_count"] + 1) * 1000,
        "next_cursor": f"v2:{base_fixture['batch_count'] + 1}:{source_id}:delta",
    }
    delta = {
        "schema": FIXTURE_SCHEMA,
        "name": "concurrent-delta",
        "seed": base_fixture["seed"],
        "rows": [row],
        "batches": [batch],
        "row_count": 1,
        "batch_count": 1,
        "sources": [source_id],
        "sessions": 1,
        "logical_digest": logical_digest([row]),
        "page_digest": page_digest([row]),
    }
    delta["fixture_digest"] = _fixture_digest(delta)
    return delta


def write_fixture(fixture, path):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(fixture, sort_keys=True, separators=(",", ":"), allow_nan=False)
        + "\n",
        encoding="utf-8",
    )
    return path


def write_fixture_tsv(fixture, path):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    lines = [
        "\t".join([
            "META", fixture["fixture_digest"], fixture["logical_digest"],
            fixture["page_digest"], str(fixture["seed"]), fixture["name"],
            str(fixture["row_count"]), str(fixture["batch_count"]),
        ])
    ]
    for batch in fixture["batches"]:
        lines.append("\t".join([
            "BATCH", str(batch["sequence"]), batch["request_id"],
            batch["source_id"], batch["batch_digest"], str(batch["event_count"]),
            str(batch["admitted_at_unix_ns"]), batch["next_cursor"],
        ]))
    for row in fixture["rows"]:
        lines.append("\t".join([
            "ROW", row["source_id"], row["event_id"], str(row["revision"]),
            row["request_id"], row["event_digest"], row["scope"],
            row.get("session_id") or "", row.get("worker_id") or "",
            row.get("turn_id") or "", row.get("operation_id") or "",
            str(row["observed_at_unix_ns"]), row["kind_json"],
        ]))
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return path


def _validate_fixture_fields(fixture):
    if not isinstance(fixture, dict):
        raise FixtureDigestMismatch("fixture manifest is not an object")
    for key in ("name", "seed", "rows", "batches", "fixture_digest",
                "logical_digest", "page_digest"):
        if key not in fixture:
            raise FixtureDigestMismatch(f"fixture manifest is missing {key}")
    if not isinstance(fixture["name"], str) or not fixture["name"]:
        raise FixtureDigestMismatch("fixture name is invalid")
    seed = fixture["seed"]
    if isinstance(seed, bool) or not isinstance(seed, int) or not 0 <= seed < 2**32:
        raise FixtureDigestMismatch("fixture seed is invalid")
    rows = fixture["rows"]
    batches = fixture["batches"]
    if not isinstance(rows, list) or not isinstance(batches, list):
        raise FixtureDigestMismatch("fixture rows or batches are not lists")
    row_fields = (
        "source_id", "event_id", "revision", "request_id", "event_digest",
        "scope", "session_id", "worker_id", "turn_id", "operation_id",
        "observed_at_unix_ns", "kind_json",
    )
    for index, row in enumerate(rows):
        if not isinstance(row, dict) or any(key not in row for key in row_fields):
            raise FixtureDigestMismatch(f"fixture row {index} is malformed")
        if any(not isinstance(row[key], str) for key in (
            "source_id", "event_id", "request_id", "event_digest",
            "scope", "kind_json",
        )):
            raise FixtureDigestMismatch(f"fixture row {index} has invalid text")
        if row["scope"] not in ("source", "session"):
            raise FixtureDigestMismatch(f"fixture row {index} has invalid scope")
        for optional in ("session_id", "worker_id", "turn_id", "operation_id"):
            if row[optional] is not None and not isinstance(row[optional], str):
                raise FixtureDigestMismatch(f"fixture row {index} has invalid identity")
        for numeric in ("revision", "observed_at_unix_ns"):
            value = row[numeric]
            if isinstance(value, bool) or not isinstance(value, int) or value < 0:
                raise FixtureDigestMismatch(f"fixture row {index} has invalid {numeric}")
    batch_fields = (
        "sequence", "request_id", "source_id", "batch_digest",
        "event_count", "admitted_at_unix_ns", "next_cursor",
    )
    for index, batch in enumerate(batches):
        if not isinstance(batch, dict) or any(key not in batch for key in batch_fields):
            raise FixtureDigestMismatch(f"fixture batch {index} is malformed")
        for key in ("request_id", "source_id", "batch_digest", "next_cursor"):
            if not isinstance(batch[key], str):
                raise FixtureDigestMismatch(f"fixture batch {index} has invalid text")
        for numeric in ("sequence", "event_count", "admitted_at_unix_ns"):
            value = batch[numeric]
            if isinstance(value, bool) or not isinstance(value, int) or value < 0:
                raise FixtureDigestMismatch(f"fixture batch {index} has invalid {numeric}")
    try:
        expected_fixture_digest = _fixture_digest(fixture)
        expected_logical = logical_digest(rows)
        expected_page = page_digest(rows)
    except (KeyError, TypeError, ValueError, UnicodeError) as error:
        raise FixtureDigestMismatch("fixture fields cannot be hashed") from error
    if fixture["fixture_digest"] != expected_fixture_digest:
        raise FixtureDigestMismatch("fixture digest does not match manifest rows")
    if fixture["logical_digest"] != expected_logical:
        raise FixtureDigestMismatch("logical digest does not match fixture rows")
    if fixture["page_digest"] != expected_page:
        raise FixtureDigestMismatch("page digest does not match fixture rows")
    if "row_count" in fixture:
        count = fixture["row_count"]
        if isinstance(count, bool) or not isinstance(count, int) or count != len(rows):
            raise FixtureDigestMismatch("fixture row count does not match rows")
    if "batch_count" in fixture:
        count = fixture["batch_count"]
        if isinstance(count, bool) or not isinstance(count, int) or count != len(batches):
            raise FixtureDigestMismatch("fixture batch count does not match batches")
    for key in ("fixture_digest", "logical_digest", "page_digest"):
        value = fixture[key]
        if (not isinstance(value, str) or len(value) != 64
                or any(character not in "0123456789abcdef" for character in value)):
            raise FixtureDigestMismatch(f"fixture {key} is not a sha256 digest")


def load_fixture_file(path):
    try:
        info = os.lstat(path)
        if not stat.S_ISREG(info.st_mode):
            raise FixtureDigestMismatch("fixture manifest is not a regular file")
        if info.st_size > 64 * 1024 * 1024:
            raise FixtureDigestMismatch("fixture manifest exceeds the size limit")
        with open(path, "rb") as stream:
            raw = stream.read(64 * 1024 * 1024 + 1)
        if len(raw) > 64 * 1024 * 1024:
            raise FixtureDigestMismatch("fixture manifest exceeds the size limit")
        value = json.loads(raw.decode("utf-8"))
    except FixtureDigestMismatch:
        raise
    except (OSError, ValueError, RecursionError, OverflowError) as error:
        raise FixtureDigestMismatch("fixture manifest is not valid JSON") from error
    _validate_fixture_fields(value)
    return value


def require_fixture_digest(fixture, expected_digest):
    _validate_fixture_fields(fixture)
    if expected_digest is not None and fixture.get("fixture_digest") != expected_digest:
        raise FixtureDigestMismatch(
            f"fixture digest mismatch: expected {expected_digest} got "
            f"{fixture.get('fixture_digest')}"
        )


def _sample_indices(count, samples):
    samples = max(0, int(samples))
    if count <= 0 or samples == 0:
        return []
    step = max(1, count // samples)
    return list(range(0, count, step))[:samples]


def sample_rows(fixture, samples):
    indices = _sample_indices(len(fixture["rows"]), samples)
    return [fixture["rows"][index] for index in indices]


# ---------------------------------------------------------------------------
# Layout byte accounting


def _sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _file_role(relative_name):
    name = relative_name.lower()
    base = name.rsplit("/", 1)[-1]
    if base.endswith("-wal") or base.endswith(".wal"):
        return "wal"
    if base.endswith("-shm") or base.endswith(".shm"):
        return "shm"
    if base.endswith("-journal"):
        return "journal"
    if base.endswith((".workspace.sqlite", ".reviews.sqlite",
                      ".desktop-attention.sqlite")):
        return "sidecar"
    if "replay" in base or "receipt" in base:
        return "replay"
    if base in ("history.sqlite", "history.parquet", "history.redb"):
        return "main"
    if "locator" in base:
        return "locator"
    if "block" in base:
        return "blocks"
    if "index" in base:
        return "index"
    if base.endswith((".sqlite", ".parquet", ".redb")):
        return "main"
    return "other"


def inventory_layout(directory):
    path = Path(directory)
    if not os.path.lexists(path):
        return {
            "status": "missing",
            "reason": "layout directory does not exist",
            "files": [],
            "raw_bytes": None,
            "allocated_bytes": None,
            "roles": {},
            "included_once": False,
            "double_counted": False,
        }
    if path.is_symlink() or not path.is_dir():
        raise LayoutError("layout path is not a regular directory")
    files = []
    roles = {}
    raw_bytes = 0
    allocated_total = 0
    allocated_known = True
    seen_inodes = set()
    for current, dirnames, filenames in os.walk(path, followlinks=False):
        dirnames.sort()
        filenames.sort()
        for dirname in dirnames:
            if (Path(current) / dirname).is_symlink():
                raise LayoutError("layout contains a symlink directory")
        for filename in filenames:
            full = Path(current) / filename
            info = os.lstat(full)
            if stat.S_ISLNK(info.st_mode):
                raise LayoutError("layout contains a symlink file")
            if not stat.S_ISREG(info.st_mode):
                raise LayoutError("layout contains a non-regular file")
            inode = (info.st_dev, info.st_ino)
            if inode in seen_inodes:
                raise LayoutError("layout contains a hard-linked file alias")
            seen_inodes.add(inode)
            relative = full.relative_to(path).as_posix()
            role = _file_role(relative)
            size = int(info.st_size)
            blocks = getattr(info, "st_blocks", None)
            allocated = int(blocks) * 512 if blocks is not None else None
            if allocated is None:
                allocated_known = False
            else:
                allocated_total += allocated
            raw_bytes += size
            files.append({
                "path": relative,
                "role": role,
                "bytes": size,
                "allocated_bytes": allocated,
                "sha256": _sha256_file(full),
            })
            bucket = roles.setdefault(role, {
                "files": 0, "bytes": 0, "allocated_bytes": 0,
                "_allocated_known": True,
            })
            bucket["files"] += 1
            bucket["bytes"] += size
            if allocated is None:
                bucket["_allocated_known"] = False
            elif bucket["_allocated_known"]:
                bucket["allocated_bytes"] += allocated
    for bucket in roles.values():
        if not bucket.pop("_allocated_known"):
            bucket["allocated_bytes"] = None
    return {
        "status": "ok",
        "reason": None,
        "files": files,
        "raw_bytes": raw_bytes,
        "allocated_bytes": allocated_total if allocated_known else None,
        "roles": roles,
        "included_once": True,
        "double_counted": False,
    }


def build_storage_accounting(inventory, dbstat_breakdown=None):
    if inventory.get("status") != "ok":
        return {
            "raw_allocation_bytes": None,
            "raw_allocation_reason": inventory.get("reason")
            or "layout could not be inventoried",
            "disk_allocated_bytes": None,
            "disk_allocated_reason": inventory.get("reason")
            or "layout could not be inventoried",
            "raw_allocation_includes": [],
            "role_bytes": None,
            "files_count": None,
            "dbstat_breakdown": dbstat_breakdown,
            "dbstat_subset_of_main": None,
            "double_counted": False,
            "included_once": False,
        }
    raw = inventory["raw_bytes"]
    allocated = inventory.get("allocated_bytes")
    subset = None
    if dbstat_breakdown is not None:
        subset = False
        if isinstance(dbstat_breakdown, dict):
            total = 0
            valid = True
            for value in dbstat_breakdown.values():
                if (isinstance(value, bool)
                        or not isinstance(value, (int, float))
                        or not math.isfinite(value)
                        or value < 0):
                    valid = False
                    break
                total += value
            if valid:
                subset = total <= raw
    return {
        "raw_allocation_bytes": raw,
        "raw_allocation_reason": None,
        "disk_allocated_bytes": allocated,
        "disk_allocated_reason": None if allocated is not None
        else "disk allocation is unavailable on this platform",
        "raw_allocation_includes": sorted(inventory["roles"]),
        "role_bytes": {
            role: values["bytes"]
            for role, values in sorted(inventory["roles"].items())
        },
        "files_count": len(inventory["files"]),
        "dbstat_breakdown": dbstat_breakdown,
        "dbstat_subset_of_main": subset,
        "double_counted": False,
        "included_once": True,
    }


# ---------------------------------------------------------------------------
# Zstd via the system libzstd (no Python module required)


class ZstdCodec:
    def __init__(self):
        library = ctypes.util.find_library("zstd") if hasattr(ctypes, "util") else None
        if not library:
            for candidate in ("libzstd.so.1", "libzstd.so", "libzstd.dylib"):
                try:
                    self.lib = ctypes.CDLL(candidate)
                    break
                except OSError:
                    continue
            else:
                raise LayoutError("libzstd is not available")
        else:
            self.lib = ctypes.CDLL(library)
        self.lib.ZSTD_versionNumber.restype = ctypes.c_uint
        self.lib.ZSTD_compressBound.argtypes = [ctypes.c_size_t]
        self.lib.ZSTD_compressBound.restype = ctypes.c_size_t
        self.lib.ZSTD_compress.argtypes = [
            ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p,
            ctypes.c_size_t, ctypes.c_int,
        ]
        self.lib.ZSTD_compress.restype = ctypes.c_size_t
        self.lib.ZSTD_decompress.argtypes = [
            ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p,
            ctypes.c_size_t,
        ]
        self.lib.ZSTD_decompress.restype = ctypes.c_size_t
        self.lib.ZSTD_getFrameContentSize.argtypes = [
            ctypes.c_void_p, ctypes.c_size_t,
        ]
        self.lib.ZSTD_getFrameContentSize.restype = ctypes.c_ulonglong
        self.lib.ZSTD_isError.argtypes = [ctypes.c_size_t]
        self.lib.ZSTD_isError.restype = ctypes.c_uint

    def version(self):
        return f"{self.lib.ZSTD_versionNumber() // 10000}." \
               f"{(self.lib.ZSTD_versionNumber() // 100) % 100}." \
               f"{self.lib.ZSTD_versionNumber() % 100}"

    def compress(self, data, level=3):
        bound = self.lib.ZSTD_compressBound(len(data))
        output = ctypes.create_string_buffer(bound)
        size = self.lib.ZSTD_compress(output, bound, data, len(data), int(level))
        if self.lib.ZSTD_isError(size):
            raise LayoutError("zstd compression failed")
        return output.raw[:size]

    def decompress(self, blob):
        size = self.lib.ZSTD_getFrameContentSize(blob, len(blob))
        if size in (0xFFFFFFFFFFFFFFFF, 0xFFFFFFFFFFFFFFFE) or size > 256 * 1024 * 1024:
            raise LayoutError("zstd frame content size is unavailable or oversized")
        output = ctypes.create_string_buffer(int(size))
        result = self.lib.ZSTD_decompress(output, int(size), blob, len(blob))
        if self.lib.ZSTD_isError(result):
            raise LayoutError("zstd decompression failed")
        return output.raw[:result]


# ---------------------------------------------------------------------------
# SQLite layouts


CURRENT_SCHEMA_SQL = """
CREATE TABLE agenturm_store_meta (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);
CREATE TABLE agenturm_ingest_receipts (
    request_id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL,
    batch_digest TEXT NOT NULL,
    event_count INTEGER NOT NULL CHECK (event_count >= 0)
);
CREATE TABLE agenturm_source_state (
    source_id TEXT PRIMARY KEY NOT NULL,
    cursor TEXT NOT NULL
);
CREATE TABLE agenturm_history_batches (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id TEXT NOT NULL UNIQUE,
    admitted_at_unix_ns INTEGER NOT NULL DEFAULT 0 CHECK (admitted_at_unix_ns >= 0),
    FOREIGN KEY (request_id) REFERENCES agenturm_ingest_receipts(request_id)
);
CREATE TABLE agenturm_observations (
    source_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    request_id TEXT NOT NULL,
    event_digest TEXT NOT NULL,
    scope TEXT NOT NULL CHECK(scope IN ('source', 'session')),
    session_id TEXT,
    worker_id TEXT,
    turn_id TEXT,
    operation_id TEXT,
    observed_at_unix_ns INTEGER NOT NULL CHECK (observed_at_unix_ns >= 0),
    kind_json TEXT NOT NULL,
    CHECK ((scope='source' AND session_id IS NULL AND worker_id IS NULL
            AND turn_id IS NULL AND operation_id IS NULL)
        OR (scope='session' AND session_id IS NOT NULL)),
    PRIMARY KEY (source_id, event_id, revision),
    FOREIGN KEY (request_id) REFERENCES agenturm_ingest_receipts(request_id)
        DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX agenturm_observations_by_session
    ON agenturm_observations (session_id, observed_at_unix_ns, event_id, revision);
CREATE INDEX agenturm_observations_by_time ON agenturm_observations(
    observed_at_unix_ns DESC, source_id DESC, event_id DESC, revision DESC);
CREATE INDEX agenturm_observations_by_source_time ON agenturm_observations(
    source_id, observed_at_unix_ns DESC, event_id DESC, revision DESC);
CREATE INDEX agenturm_session_facts_by_kind ON agenturm_observations(
    source_id, session_id, json_extract(kind_json, '$.kind'),
    observed_at_unix_ns DESC, event_id DESC, revision DESC)
    WHERE json_extract(kind_json, '$.kind') IN ('lifecycle', 'relationship');
CREATE INDEX agenturm_trace_observations_by_time ON agenturm_observations(
    observed_at_unix_ns DESC, source_id DESC, event_id DESC, revision DESC)
    WHERE json_extract(kind_json, '$.kind') IN ('trace_span', 'span_token_usage', 'trace_progress');
CREATE INDEX agenturm_mcp_observations_by_time ON agenturm_observations(
    observed_at_unix_ns DESC, source_id DESC, event_id DESC, revision DESC)
    WHERE json_extract(kind_json, '$.kind') = 'mcp_call';
CREATE INDEX agenturm_worker_lifecycles_by_session ON agenturm_observations(
    source_id, session_id, worker_id, turn_id, observed_at_unix_ns DESC,
    event_id DESC, revision DESC)
    WHERE worker_id IS NOT NULL AND json_extract(kind_json, '$.kind') = 'lifecycle';
CREATE INDEX agenturm_source_gaps ON agenturm_observations(source_id, request_id)
    WHERE scope='source' AND json_extract(kind_json,'$.kind')='diagnostic'
      AND json_extract(kind_json,'$.code')='possible_source_gap';
CREATE TABLE agenturm_retention_state (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    cutoff_unix_ns INTEGER NOT NULL CHECK (cutoff_unix_ns >= 0),
    snapshot_offset INTEGER NOT NULL CHECK (snapshot_offset >= 0),
    minimum_snapshot_id INTEGER NOT NULL CHECK (minimum_snapshot_id >= snapshot_offset)
);
INSERT INTO agenturm_retention_state VALUES (1, 0, 0, 0);
CREATE TABLE agenturm_retired_observations (
    source_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    event_digest TEXT NOT NULL,
    PRIMARY KEY (source_id, event_id, revision)
);
CREATE TABLE agenturm_content_grants (
    source_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (length(kind) > 0),
    source_fingerprint BLOB NOT NULL CHECK (length(source_fingerprint) = 32),
    epoch INTEGER NOT NULL CHECK (typeof(epoch) = 'integer' AND epoch > 0),
    nonce BLOB NOT NULL CHECK (length(nonce) = 16),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    PRIMARY KEY (source_id, kind)
);
CREATE TABLE agenturm_content_cursor_proofs (
    request_id TEXT PRIMARY KEY NOT NULL
        REFERENCES agenturm_ingest_receipts(request_id),
    cursor TEXT NOT NULL
);
CREATE TABLE agenturm_telemetry_payloads (
    source_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision = 0),
    request_id TEXT NOT NULL REFERENCES agenturm_ingest_receipts(request_id)
        DEFERRABLE INITIALLY DEFERRED,
    payload_digest BLOB NOT NULL CHECK (length(payload_digest) = 32),
    payload_json TEXT CHECK (length(CAST(payload_json AS BLOB)) <= 24576),
    PRIMARY KEY (source_id, event_id, revision)
) WITHOUT ROWID;
"""

COMPACT_SCHEMA_SQL = """
CREATE TABLE agenturm_store_meta (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE agenturm_sources (
    id INTEGER PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL UNIQUE
);
CREATE TABLE agenturm_labels (
    id INTEGER PRIMARY KEY NOT NULL,
    value TEXT NOT NULL UNIQUE
);
CREATE TABLE agenturm_request_ids (
    id INTEGER PRIMARY KEY NOT NULL,
    request_id TEXT NOT NULL UNIQUE
);
CREATE TABLE agenturm_ingest_receipts (
    request_id TEXT PRIMARY KEY NOT NULL,
    source_ref INTEGER NOT NULL,
    batch_digest BLOB NOT NULL CHECK (length(batch_digest) = 32),
    event_count INTEGER NOT NULL CHECK (event_count >= 0)
) WITHOUT ROWID;
CREATE TABLE agenturm_source_state (
    source_ref INTEGER PRIMARY KEY NOT NULL,
    cursor TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE agenturm_history_batches (
    sequence INTEGER PRIMARY KEY NOT NULL,
    request_id TEXT NOT NULL UNIQUE,
    admitted_at_unix_ns INTEGER NOT NULL DEFAULT 0 CHECK (admitted_at_unix_ns >= 0)
);
CREATE TABLE agenturm_observations (
    source_ref INTEGER NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    request_ref INTEGER NOT NULL,
    event_digest BLOB NOT NULL CHECK (length(event_digest) = 32),
    scope INTEGER NOT NULL CHECK (scope IN (0, 1)),
    session_ref INTEGER,
    worker_ref INTEGER,
    turn_ref INTEGER,
    operation_ref INTEGER,
    observed_at_unix_ns INTEGER NOT NULL CHECK (observed_at_unix_ns >= 0),
    kind_json TEXT NOT NULL,
    PRIMARY KEY (source_ref, event_id, revision)
) WITHOUT ROWID;
CREATE INDEX agenturm_observations_by_session
    ON agenturm_observations (session_ref, observed_at_unix_ns, event_id, revision);
CREATE INDEX agenturm_observations_by_time ON agenturm_observations(
    observed_at_unix_ns DESC, source_ref DESC, event_id DESC, revision DESC);
CREATE INDEX agenturm_observations_by_source_time ON agenturm_observations(
    source_ref, observed_at_unix_ns DESC, event_id DESC, revision DESC);
CREATE INDEX agenturm_session_facts_by_kind ON agenturm_observations(
    source_ref, session_ref, json_extract(kind_json, '$.kind'),
    observed_at_unix_ns DESC, event_id DESC, revision DESC)
    WHERE json_extract(kind_json, '$.kind') IN ('lifecycle', 'relationship');
CREATE INDEX agenturm_trace_observations_by_time ON agenturm_observations(
    observed_at_unix_ns DESC, source_ref DESC, event_id DESC, revision DESC)
    WHERE json_extract(kind_json, '$.kind') IN ('trace_span', 'span_token_usage', 'trace_progress');
CREATE INDEX agenturm_mcp_observations_by_time ON agenturm_observations(
    observed_at_unix_ns DESC, source_ref DESC, event_id DESC, revision DESC)
    WHERE json_extract(kind_json, '$.kind') = 'mcp_call';
CREATE INDEX agenturm_worker_lifecycles_by_session ON agenturm_observations(
    source_ref, session_ref, worker_ref, turn_ref, observed_at_unix_ns DESC,
    event_id DESC, revision DESC)
    WHERE worker_ref IS NOT NULL AND json_extract(kind_json, '$.kind') = 'lifecycle';
CREATE INDEX agenturm_source_gaps ON agenturm_observations(source_ref, request_ref)
    WHERE scope=0 AND json_extract(kind_json,'$.kind')='diagnostic'
      AND json_extract(kind_json,'$.code')='possible_source_gap';
CREATE TABLE agenturm_retention_state (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    cutoff_unix_ns INTEGER NOT NULL CHECK (cutoff_unix_ns >= 0),
    snapshot_offset INTEGER NOT NULL CHECK (snapshot_offset >= 0),
    minimum_snapshot_id INTEGER NOT NULL CHECK (minimum_snapshot_id >= snapshot_offset)
) WITHOUT ROWID;
INSERT INTO agenturm_retention_state VALUES (1, 0, 0, 0);
CREATE TABLE agenturm_retired_observations (
    source_ref INTEGER NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    event_digest BLOB NOT NULL CHECK (length(event_digest) = 32),
    PRIMARY KEY (source_ref, event_id, revision)
) WITHOUT ROWID;
CREATE TABLE agenturm_content_grants (
    source_ref INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (length(kind) > 0),
    source_fingerprint BLOB NOT NULL CHECK (length(source_fingerprint) = 32),
    epoch INTEGER NOT NULL CHECK (epoch > 0),
    nonce BLOB NOT NULL CHECK (length(nonce) = 16),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    PRIMARY KEY (source_ref, kind)
) WITHOUT ROWID;
CREATE TABLE agenturm_content_cursor_proofs (
    request_id TEXT PRIMARY KEY NOT NULL,
    cursor TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE agenturm_telemetry_payloads (
    source_ref INTEGER NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision = 0),
    request_ref INTEGER NOT NULL,
    payload_digest BLOB NOT NULL CHECK (length(payload_digest) = 32),
    payload_json TEXT CHECK (length(CAST(payload_json AS BLOB)) <= 24576),
    PRIMARY KEY (source_ref, event_id, revision)
) WITHOUT ROWID;
"""

ZSTD_SCHEMA_SQL = """
CREATE TABLE agenturm_store_meta (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);
CREATE TABLE agenturm_ingest_receipts (
    request_id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL,
    batch_digest TEXT NOT NULL,
    event_count INTEGER NOT NULL CHECK (event_count >= 0)
);
CREATE TABLE agenturm_source_state (
    source_id TEXT PRIMARY KEY NOT NULL,
    cursor TEXT NOT NULL
);
CREATE TABLE agenturm_history_batches (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id TEXT NOT NULL UNIQUE,
    admitted_at_unix_ns INTEGER NOT NULL DEFAULT 0 CHECK (admitted_at_unix_ns >= 0),
    FOREIGN KEY (request_id) REFERENCES agenturm_ingest_receipts(request_id)
);
CREATE TABLE agenturm_observation_blocks (
    block_id INTEGER PRIMARY KEY NOT NULL,
    first_time INTEGER NOT NULL,
    last_time INTEGER NOT NULL,
    row_count INTEGER NOT NULL CHECK (row_count > 0),
    codec TEXT NOT NULL,
    raw_bytes INTEGER NOT NULL CHECK (raw_bytes > 0),
    compressed BLOB NOT NULL CHECK (length(compressed) > 0)
);
CREATE TABLE agenturm_observation_locators_by_key (
    source_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    block_id INTEGER NOT NULL,
    slot INTEGER NOT NULL,
    PRIMARY KEY (source_id, event_id, revision)
) WITHOUT ROWID;
CREATE TABLE agenturm_observation_locators_by_time (
    observed_at_unix_ns INTEGER NOT NULL,
    source_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    block_id INTEGER NOT NULL,
    slot INTEGER NOT NULL,
    PRIMARY KEY (observed_at_unix_ns, source_id, event_id, revision)
) WITHOUT ROWID;
CREATE TABLE agenturm_retention_state (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    cutoff_unix_ns INTEGER NOT NULL CHECK (cutoff_unix_ns >= 0),
    snapshot_offset INTEGER NOT NULL CHECK (snapshot_offset >= 0),
    minimum_snapshot_id INTEGER NOT NULL CHECK (minimum_snapshot_id >= snapshot_offset)
);
INSERT INTO agenturm_retention_state VALUES (1, 0, 0, 0);
CREATE TABLE agenturm_retired_observations (
    source_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    event_digest TEXT NOT NULL,
    PRIMARY KEY (source_id, event_id, revision)
);
CREATE TABLE agenturm_content_grants (
    source_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (length(kind) > 0),
    source_fingerprint BLOB NOT NULL CHECK (length(source_fingerprint) = 32),
    epoch INTEGER NOT NULL CHECK (typeof(epoch) = 'integer' AND epoch > 0),
    nonce BLOB NOT NULL CHECK (length(nonce) = 16),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    PRIMARY KEY (source_id, kind),
    CHECK (epoch > 0)
);
CREATE TABLE agenturm_content_cursor_proofs (
    request_id TEXT PRIMARY KEY NOT NULL,
    cursor TEXT NOT NULL
);
CREATE TABLE agenturm_telemetry_payloads (
    source_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision = 0),
    request_id TEXT NOT NULL REFERENCES agenturm_ingest_receipts(request_id)
        DEFERRABLE INITIALLY DEFERRED,
    payload_digest BLOB NOT NULL CHECK (length(payload_digest) = 32),
    payload_json TEXT CHECK (length(CAST(payload_json AS BLOB)) <= 24576),
    PRIMARY KEY (source_id, event_id, revision)
) WITHOUT ROWID;
"""

SQLITE_LAYOUTS = ("sqlite-current", "sqlite-compact", "sqlite-zstd-blocks")

DEFAULT_SAMPLES = 32
WORKER_TIMEOUT_SECONDS = 120
DUCKDB_PARQUET = "history.parquet"
DUCKDB_RECEIPTS = "replay-receipts.json"
ROW_COLUMNS = (
    "source_id", "event_id", "revision", "request_id", "event_digest",
    "scope", "session_id", "worker_id", "turn_id", "operation_id",
    "observed_at_unix_ns", "kind_json",
)
CURRENT_SELECT = (
    "SELECT source_id, event_id, revision, request_id, event_digest, scope, "
    "session_id, worker_id, turn_id, operation_id, observed_at_unix_ns, "
    "kind_json FROM agenturm_observations"
)
COMPACT_SELECT = (
    "SELECT s.source_id, o.event_id, o.revision, rq.request_id, "
    "o.event_digest, o.scope, ls.value, lw.value, lt.value, lo.value, "
    "o.observed_at_unix_ns, o.kind_json FROM agenturm_observations o "
    "JOIN agenturm_sources s ON s.id = o.source_ref "
    "JOIN agenturm_request_ids rq ON rq.id = o.request_ref "
    "LEFT JOIN agenturm_labels ls ON ls.id = o.session_ref "
    "LEFT JOIN agenturm_labels lw ON lw.id = o.worker_ref "
    "LEFT JOIN agenturm_labels lt ON lt.id = o.turn_ref "
    "LEFT JOIN agenturm_labels lo ON lo.id = o.operation_ref"
)
ZSTD_PAGE_SQL = (
    "SELECT source_id, event_id, revision, observed_at_unix_ns, block_id, slot "
    "FROM agenturm_observation_locators_by_time "
    "ORDER BY observed_at_unix_ns DESC, source_id DESC, event_id DESC, "
    "revision DESC"
)
ZSTD_KEY_SQL = (
    "SELECT source_id, event_id, revision, block_id, slot "
    "FROM agenturm_observation_locators_by_key "
    "ORDER BY source_id, event_id, revision"
)


def _canonical_bytes(value):
    return json.dumps(
        value, sort_keys=True, separators=(",", ":"), allow_nan=False
    ).encode("utf-8")


def sample_rows_with_indices(fixture, samples):
    indices = _sample_indices(len(fixture["rows"]), samples)
    return indices, [fixture["rows"][index] for index in indices]


def expected_lookup_digest(fixture, samples):
    _, rows = sample_rows_with_indices(fixture, samples)
    digest = hashlib.sha256()
    for row in rows:
        digest.update(row_line(row).encode("utf-8") + b"\n")
    return digest.hexdigest()


def _rows_batch_digest(rows):
    digest = hashlib.sha256()
    for row in rows:
        digest.update(row_line(row).encode("utf-8") + b"\n")
    return digest.hexdigest()


def _finite_nonnegative(value):
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and math.isfinite(value)
        and value >= 0
    )


def _normalize_row(row):
    if not isinstance(row, dict):
        raise EngineOpError("stored row is not an object")
    revision = row.get("revision")
    observed = row.get("observed_at_unix_ns")
    if isinstance(revision, bool) or not isinstance(revision, int):
        raise EngineOpError("stored revision is invalid")
    if isinstance(observed, bool) or not isinstance(observed, int):
        raise EngineOpError("stored timestamp is invalid")
    scope = row.get("scope")
    if scope not in ("source", "session"):
        raise EngineOpError("stored scope is invalid")
    digest = row.get("event_digest")
    if isinstance(digest, (bytes, bytearray, memoryview)):
        digest = bytes(digest).hex()
    if not isinstance(digest, str):
        raise EngineOpError("stored event digest is invalid")
    result = {
        "source_id": str(row.get("source_id")),
        "event_id": str(row.get("event_id")),
        "revision": int(revision),
        "request_id": str(row.get("request_id")),
        "event_digest": digest,
        "scope": scope,
        "session_id": row.get("session_id"),
        "worker_id": row.get("worker_id"),
        "turn_id": row.get("turn_id"),
        "operation_id": row.get("operation_id"),
        "observed_at_unix_ns": int(observed),
        "kind_json": str(row.get("kind_json")),
    }
    for key in ("session_id", "worker_id", "turn_id", "operation_id"):
        if result[key] is not None and not isinstance(result[key], str):
            raise EngineOpError("stored identity is invalid")
    return result


def _row_from_columns(values):
    if len(values) != len(ROW_COLUMNS):
        raise EngineOpError("stored row has unexpected columns")
    row = dict(zip(ROW_COLUMNS, values))
    if isinstance(row["scope"], int) and not isinstance(row["scope"], bool):
        if row["scope"] == 1:
            row["scope"] = "session"
        elif row["scope"] == 0:
            row["scope"] = "source"
    if isinstance(row["event_digest"], (bytes, bytearray, memoryview)):
        row["event_digest"] = bytes(row["event_digest"]).hex()
    return _normalize_row(row)


# ---------------------------------------------------------------------------
# SQLite engine implementations (current, compact, Zstd blocks)


class SqliteConflict(RuntimeError):
    pass


def _sqlite_connect(path, *, readonly=False):
    path = Path(path)
    if readonly:
        uri = path.absolute().as_uri() + "?mode=ro"
        conn = sqlite3.connect(uri, uri=True, timeout=10.0, isolation_level=None)
        conn.execute("PRAGMA busy_timeout=10000")
        conn.execute("PRAGMA query_only=ON")
        return conn
    conn = sqlite3.connect(str(path), timeout=10.0, isolation_level=None)
    conn.execute("PRAGMA journal_mode=WAL")
    conn.execute("PRAGMA synchronous=FULL")
    conn.execute("PRAGMA foreign_keys=ON")
    conn.execute("PRAGMA secure_delete=ON")
    conn.execute("PRAGMA busy_timeout=10000")
    return conn


def _sqlite_schema_sql(layout):
    if layout == "sqlite-current":
        return CURRENT_SCHEMA_SQL
    if layout == "sqlite-compact":
        return COMPACT_SCHEMA_SQL
    if layout == "sqlite-zstd-blocks":
        return ZSTD_SCHEMA_SQL
    raise ValueError("unknown SQLite layout")


def _sqlite_has_schema(conn):
    row = conn.execute(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' "
        "AND name='agenturm_store_meta'"
    ).fetchone()
    return bool(row and row[0])


def _sqlite_set_meta(conn, fixture):
    for key, value in (
        ("fixture_digest", fixture["fixture_digest"]),
        ("logical_digest", fixture["logical_digest"]),
        ("page_digest", fixture["page_digest"]),
        ("fixture", fixture["name"]),
        ("seed", str(fixture["seed"])),
    ):
        conn.execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES (?, ?) "
            "ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            (key, value),
        )


def _sqlite_init_schema(conn, layout, fixture):
    conn.executescript(_sqlite_schema_sql(layout))
    conn.execute("PRAGMA user_version=35")
    conn.execute("BEGIN IMMEDIATE")
    try:
        conn.execute(
            "INSERT OR REPLACE INTO agenturm_store_meta(key, value) VALUES (?, ?)",
            ("format", "agenturm.observation-store.v35-compare"),
        )
        _sqlite_set_meta(conn, fixture)
        conn.execute("COMMIT")
    except Exception:
        _sqlite_rollback(conn)
        raise


def _sqlite_rollback(conn):
    try:
        conn.execute("ROLLBACK")
    except sqlite3.Error:
        pass


def _sqlite_verify_meta(conn, fixture):
    meta = dict(conn.execute("SELECT key, value FROM agenturm_store_meta"))
    for key in ("fixture_digest", "logical_digest", "page_digest"):
        if meta.get(key) != fixture[key]:
            raise FixtureDigestMismatch(
                f"layout metadata {key} does not match fixture digest"
            )
    if meta.get("seed") != str(fixture["seed"]) or meta.get("fixture") != fixture["name"]:
        raise FixtureDigestMismatch("layout metadata does not match fixture identity")


def _compact_ensure_sources(conn, source_ids):
    for source_id in sorted(set(source_ids)):
        conn.execute(
            "INSERT OR IGNORE INTO agenturm_sources(source_id) VALUES (?)",
            (source_id,),
        )
    return {
        row[0]: int(row[1])
        for row in conn.execute("SELECT source_id, id FROM agenturm_sources")
    }


def _compact_source_ref(conn, cache, source_id):
    if source_id in cache:
        return cache[source_id]
    row = conn.execute(
        "SELECT id FROM agenturm_sources WHERE source_id=?", (source_id,)
    ).fetchone()
    if row is None:
        conn.execute(
            "INSERT INTO agenturm_sources(source_id) VALUES (?)", (source_id,)
        )
        row = conn.execute(
            "SELECT id FROM agenturm_sources WHERE source_id=?", (source_id,)
        ).fetchone()
    cache[source_id] = int(row[0])
    return cache[source_id]


def _compact_request_ref(conn, cache, request_id):
    if request_id in cache:
        return cache[request_id]
    row = conn.execute(
        "SELECT id FROM agenturm_request_ids WHERE request_id=?", (request_id,)
    ).fetchone()
    if row is None:
        conn.execute(
            "INSERT INTO agenturm_request_ids(request_id) VALUES (?)",
            (request_id,),
        )
        row = conn.execute(
            "SELECT id FROM agenturm_request_ids WHERE request_id=?", (request_id,)
        ).fetchone()
    cache[request_id] = int(row[0])
    return cache[request_id]


def _compact_label_ref(conn, cache, value):
    if value is None:
        return None
    if value in cache:
        return cache[value]
    row = conn.execute(
        "SELECT id FROM agenturm_labels WHERE value=?", (value,)
    ).fetchone()
    if row is None:
        conn.execute("INSERT INTO agenturm_labels(value) VALUES (?)", (value,))
        row = conn.execute(
            "SELECT id FROM agenturm_labels WHERE value=?", (value,)
        ).fetchone()
    cache[value] = int(row[0])
    return cache[value]


def _sqlite_insert_batch(conn, layout, batch, rows, zstd_codec=None, labels_cache=None):
    if _rows_batch_digest(rows) != batch["batch_digest"]:
        raise SqliteConflict("fixture batch digest does not match rows")
    if len(rows) != int(batch["event_count"]):
        raise SqliteConflict("fixture batch event count does not match rows")
    request_id = batch["request_id"]
    if layout == "sqlite-current":
        existing = conn.execute(
            "SELECT source_id, batch_digest, event_count "
            "FROM agenturm_ingest_receipts WHERE request_id=?",
            (request_id,),
        ).fetchone()
        if existing is not None:
            if (existing[0] != batch["source_id"]
                    or existing[1] != batch["batch_digest"]
                    or int(existing[2]) != int(batch["event_count"])):
                raise SqliteConflict("request exists with different content")
            return "replay"
        conn.execute(
            "INSERT INTO agenturm_ingest_receipts"
            "(request_id, source_id, batch_digest, event_count) VALUES (?, ?, ?, ?)",
            (request_id, batch["source_id"], batch["batch_digest"],
             int(batch["event_count"])),
        )
        conn.execute(
            "INSERT INTO agenturm_history_batches"
            "(sequence, request_id, admitted_at_unix_ns) VALUES (?, ?, ?)",
            (int(batch["sequence"]), request_id, int(batch["admitted_at_unix_ns"])),
        )
        conn.execute(
            "INSERT INTO agenturm_source_state(source_id, cursor) VALUES (?, ?) "
            "ON CONFLICT(source_id) DO UPDATE SET cursor=excluded.cursor",
            (batch["source_id"], batch["next_cursor"]),
        )
        conn.executemany(
            "INSERT INTO agenturm_observations("
            "source_id, event_id, revision, request_id, event_digest, scope, "
            "session_id, worker_id, turn_id, operation_id, observed_at_unix_ns, "
            "kind_json) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            [
                (
                    row["source_id"], row["event_id"], int(row["revision"]),
                    row["request_id"], row["event_digest"], row["scope"],
                    row.get("session_id"), row.get("worker_id"), row.get("turn_id"),
                    row.get("operation_id"), int(row["observed_at_unix_ns"]),
                    row["kind_json"],
                )
                for row in rows
            ],
        )
        return "ingested"
    if layout == "sqlite-compact":
        if labels_cache is None:
            labels_cache = {}
        label_cache = labels_cache.setdefault("labels", {})
        expected_digest = bytes.fromhex(batch["batch_digest"])
        existing = conn.execute(
            "SELECT r.batch_digest, r.event_count, s.source_id "
            "FROM agenturm_ingest_receipts r "
            "LEFT JOIN agenturm_sources s ON s.id = r.source_ref "
            "WHERE r.request_id=?",
            (request_id,),
        ).fetchone()
        if existing is not None:
            if (existing[0] != expected_digest
                    or int(existing[1]) != int(batch["event_count"])
                    or existing[2] != batch["source_id"]):
                raise SqliteConflict("request exists with different content")
            return "replay"
        source_cache = labels_cache.setdefault("sources", {})
        request_cache = labels_cache.setdefault("requests", {})
        source_ref = _compact_source_ref(conn, source_cache, batch["source_id"])
        request_ref = _compact_request_ref(conn, request_cache, request_id)
        conn.execute(
            "INSERT INTO agenturm_ingest_receipts"
            "(request_id, source_ref, batch_digest, event_count) VALUES (?, ?, ?, ?)",
            (request_id, source_ref, expected_digest, int(batch["event_count"])),
        )
        conn.execute(
            "INSERT INTO agenturm_history_batches"
            "(sequence, request_id, admitted_at_unix_ns) VALUES (?, ?, ?)",
            (int(batch["sequence"]), request_id, int(batch["admitted_at_unix_ns"])),
        )
        conn.execute(
            "INSERT INTO agenturm_source_state(source_ref, cursor) VALUES (?, ?) "
            "ON CONFLICT(source_ref) DO UPDATE SET cursor=excluded.cursor",
            (source_ref, batch["next_cursor"]),
        )
        tuples = []
        for row in rows:
            tuples.append((
                source_ref,
                row["event_id"],
                int(row["revision"]),
                request_ref,
                bytes.fromhex(row["event_digest"]),
                1 if row["scope"] == "session" else 0,
                _compact_label_ref(conn, label_cache, row.get("session_id")),
                _compact_label_ref(conn, label_cache, row.get("worker_id")),
                _compact_label_ref(conn, label_cache, row.get("turn_id")),
                _compact_label_ref(conn, label_cache, row.get("operation_id")),
                int(row["observed_at_unix_ns"]),
                row["kind_json"],
            ))
        conn.executemany(
            "INSERT INTO agenturm_observations("
            "source_ref, event_id, revision, request_ref, event_digest, scope, "
            "session_ref, worker_ref, turn_ref, operation_ref, observed_at_unix_ns, "
            "kind_json) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            tuples,
        )
        return "ingested"
    if layout == "sqlite-zstd-blocks":
        if zstd_codec is None:
            zstd_codec = ZstdCodec()
        existing = conn.execute(
            "SELECT source_id, batch_digest, event_count "
            "FROM agenturm_ingest_receipts WHERE request_id=?",
            (request_id,),
        ).fetchone()
        if existing is not None:
            if (existing[0] != batch["source_id"]
                    or existing[1] != batch["batch_digest"]
                    or int(existing[2]) != int(batch["event_count"])):
                raise SqliteConflict("request exists with different content")
            return "replay"
        block_id = int(batch["sequence"])
        exists_block = conn.execute(
            "SELECT 1 FROM agenturm_observation_blocks WHERE block_id=?",
            (block_id,),
        ).fetchone()
        if exists_block is not None:
            raise SqliteConflict("observation block id already exists")
        raw = _canonical_bytes(rows)
        compressed = zstd_codec.compress(raw, 3)
        if not compressed:
            raise EngineOpError("zstd produced an empty block")
        times = [int(row["observed_at_unix_ns"]) for row in rows]
        conn.execute(
            "INSERT INTO agenturm_observation_blocks"
            "(block_id, first_time, last_time, row_count, codec, raw_bytes, "
            "compressed) VALUES (?, ?, ?, ?, 'zstd', ?, ?)",
            (block_id, min(times), max(times), len(rows), len(raw), compressed),
        )
        key_rows = []
        time_rows = []
        for slot, row in enumerate(rows):
            key_rows.append((
                row["source_id"], row["event_id"], int(row["revision"]),
                block_id, slot,
            ))
            time_rows.append((
                int(row["observed_at_unix_ns"]), row["source_id"],
                row["event_id"], int(row["revision"]), block_id, slot,
            ))
        conn.executemany(
            "INSERT INTO agenturm_observation_locators_by_key"
            "(source_id, event_id, revision, block_id, slot) VALUES (?, ?, ?, ?, ?)",
            key_rows,
        )
        conn.executemany(
            "INSERT INTO agenturm_observation_locators_by_time"
            "(observed_at_unix_ns, source_id, event_id, revision, block_id, slot) "
            "VALUES (?, ?, ?, ?, ?, ?)",
            time_rows,
        )
        conn.execute(
            "INSERT INTO agenturm_ingest_receipts"
            "(request_id, source_id, batch_digest, event_count) VALUES (?, ?, ?, ?)",
            (request_id, batch["source_id"], batch["batch_digest"],
             int(batch["event_count"])),
        )
        conn.execute(
            "INSERT INTO agenturm_history_batches"
            "(sequence, request_id, admitted_at_unix_ns) VALUES (?, ?, ?)",
            (int(batch["sequence"]), request_id, int(batch["admitted_at_unix_ns"])),
        )
        conn.execute(
            "INSERT INTO agenturm_source_state(source_id, cursor) VALUES (?, ?) "
            "ON CONFLICT(source_id) DO UPDATE SET cursor=excluded.cursor",
            (batch["source_id"], batch["next_cursor"]),
        )
        return "ingested"
    raise ValueError("unknown SQLite layout")


def _zstd_block_rows(conn, codec, block_id, cache):
    block_id = int(block_id)
    if block_id in cache:
        return cache[block_id]
    row = conn.execute(
        "SELECT codec, compressed, row_count FROM agenturm_observation_blocks "
        "WHERE block_id=?",
        (block_id,),
    ).fetchone()
    if row is None:
        raise EngineOpError("observation block is missing")
    if row[0] != "zstd":
        raise EngineOpError("observation block codec is not zstd")
    raw = codec.decompress(row[1])
    rows = json.loads(raw.decode("utf-8"))
    if not isinstance(rows, list) or len(rows) != int(row[2]):
        raise EngineOpError("observation block row count mismatch")
    normalized = [_normalize_row(item) for item in rows]
    cache[block_id] = normalized
    return normalized


def _sqlite_summary(conn, layout, codec=None):
    if layout == "sqlite-current":
        values = conn.execute(
            CURRENT_SELECT + " ORDER BY source_id, event_id, revision"
        ).fetchall()
        rows = [_row_from_columns(value) for value in values]
    elif layout == "sqlite-compact":
        values = conn.execute(
            COMPACT_SELECT + " ORDER BY s.source_id, o.event_id, o.revision"
        ).fetchall()
        rows = [_row_from_columns(value) for value in values]
    elif layout == "sqlite-zstd-blocks":
        if codec is None:
            codec = ZstdCodec()
        values = conn.execute(ZSTD_KEY_SQL).fetchall()
        cache = {}
        rows = []
        for source_id, event_id, revision, block_id, slot in values:
            block = _zstd_block_rows(conn, codec, block_id, cache)
            if not 0 <= int(slot) < len(block):
                raise EngineOpError("locator slot is outside block")
            row = block[int(slot)]
            if (row["source_id"] != source_id or row["event_id"] != event_id
                    or row["revision"] != int(revision)):
                raise EngineOpError("locator key does not match block row")
            rows.append(row)
    else:
        raise ValueError("unknown SQLite layout")
    return {
        "row_count": len(rows),
        "logical_digest": logical_digest(rows),
        "page_digest": page_digest(rows),
    }


def _sqlite_lookup(conn, layout, wanted, codec=None):
    if layout == "sqlite-current":
        values = conn.execute(
            CURRENT_SELECT + " WHERE source_id=? AND event_id=? AND revision=?",
            (wanted["source_id"], wanted["event_id"], int(wanted["revision"])),
        ).fetchone()
        return None if values is None else _row_from_columns(values)
    if layout == "sqlite-compact":
        values = conn.execute(
            COMPACT_SELECT + " WHERE s.source_id=? AND o.event_id=? AND o.revision=?",
            (wanted["source_id"], wanted["event_id"], int(wanted["revision"])),
        ).fetchone()
        return None if values is None else _row_from_columns(values)
    if layout == "sqlite-zstd-blocks":
        if codec is None:
            codec = ZstdCodec()
        locator = conn.execute(
            "SELECT block_id, slot FROM agenturm_observation_locators_by_key "
            "WHERE source_id=? AND event_id=? AND revision=?",
            (wanted["source_id"], wanted["event_id"], int(wanted["revision"])),
        ).fetchone()
        if locator is None:
            return None
        block = _zstd_block_rows(conn, codec, locator[0], {})
        if not 0 <= int(locator[1]) < len(block):
            raise EngineOpError("locator slot is outside block")
        row = block[int(locator[1])]
        if (row["source_id"] != wanted["source_id"]
                or row["event_id"] != wanted["event_id"]
                or row["revision"] != int(wanted["revision"])):
            raise EngineOpError("locator key does not match looked-up row")
        return row
    raise ValueError("unknown SQLite layout")


def _sqlite_page_order(conn, layout, codec=None):
    digest = hashlib.sha256()
    count = 0
    if layout == "sqlite-current":
        cursor = conn.execute(
            CURRENT_SELECT + " ORDER BY observed_at_unix_ns DESC, source_id DESC, "
            "event_id DESC, revision DESC"
        )
        for values in cursor:
            row = _row_from_columns(values)
            digest.update(row_line(row).encode("utf-8") + b"\n")
            count += 1
    elif layout == "sqlite-compact":
        cursor = conn.execute(
            COMPACT_SELECT + " ORDER BY o.observed_at_unix_ns DESC, "
            "s.source_id DESC, o.event_id DESC, o.revision DESC"
        )
        for values in cursor:
            row = _row_from_columns(values)
            digest.update(row_line(row).encode("utf-8") + b"\n")
            count += 1
    elif layout == "sqlite-zstd-blocks":
        if codec is None:
            codec = ZstdCodec()
        cache = {}
        cursor = conn.execute(ZSTD_PAGE_SQL)
        for source_id, event_id, revision, observed, block_id, slot in cursor:
            block = _zstd_block_rows(conn, codec, block_id, cache)
            if not 0 <= int(slot) < len(block):
                raise EngineOpError("locator slot is outside block")
            row = block[int(slot)]
            if (row["source_id"] != source_id or row["event_id"] != event_id
                    or row["revision"] != int(revision)
                    or row["observed_at_unix_ns"] != int(observed)):
                raise EngineOpError("time locator does not match block row")
            digest.update(row_line(row).encode("utf-8") + b"\n")
            count += 1
    else:
        raise ValueError("unknown SQLite layout")
    return {"row_count": count, "page_digest": digest.hexdigest()}


def _sqlite_ingest(layout_dir, layout, fixture, codec=None):
    layout_dir = Path(layout_dir)
    layout_dir.mkdir(parents=True, exist_ok=True)
    db_path = layout_dir / "history.sqlite"
    conn = _sqlite_connect(db_path)
    try:
        if not _sqlite_has_schema(conn):
            _sqlite_init_schema(conn, layout, fixture)
        else:
            _sqlite_verify_meta(conn, fixture)
        rows_by_request = {}
        for row in fixture["rows"]:
            rows_by_request.setdefault(row["request_id"], []).append(row)
        if codec is None and layout == "sqlite-zstd-blocks":
            codec = ZstdCodec()
        labels_cache = {}
        for batch in fixture["batches"]:
            rows = rows_by_request.get(batch["request_id"], [])
            conn.execute("BEGIN IMMEDIATE")
            try:
                outcome = _sqlite_insert_batch(
                    conn, layout, batch, rows, zstd_codec=codec,
                    labels_cache=labels_cache,
                )
                if outcome == "replay":
                    conn.execute("ROLLBACK")
                else:
                    conn.execute("COMMIT")
            except Exception:
                _sqlite_rollback(conn)
                raise
        summary = _sqlite_summary(conn, layout, codec)
        return summary
    finally:
        conn.close()


def _sqlite_replay(layout_dir, layout, fixture, codec=None):
    db_path = Path(layout_dir) / "history.sqlite"
    batch = fixture["batches"][0]
    rows = [row for row in fixture["rows"] if row["request_id"] == batch["request_id"]]
    if codec is None and layout == "sqlite-zstd-blocks":
        codec = ZstdCodec()
    conn = _sqlite_connect(db_path, readonly=False)
    try:
        conn.execute("BEGIN IMMEDIATE")
        try:
            outcome = _sqlite_insert_batch(
                conn, layout, batch, rows, zstd_codec=codec, labels_cache={}
            )
        finally:
            _sqlite_rollback(conn)
        idempotent = outcome == "replay"
        bad = dict(batch)
        bad["batch_digest"] = "0" * 64
        if bad["batch_digest"] == batch["batch_digest"]:
            bad["batch_digest"] = "1" * 64
        conn.execute("BEGIN IMMEDIATE")
        try:
            try:
                _sqlite_insert_batch(
                    conn, layout, bad, rows, zstd_codec=codec, labels_cache={}
                )
            except SqliteConflict:
                conflict_rejected = True
            else:
                conflict_rejected = False
        finally:
            _sqlite_rollback(conn)
        return {
            "idempotent": idempotent,
            "conflict_rejected": conflict_rejected,
            "outcome": outcome,
        }
    finally:
        conn.close()


def _sqlite_dbstat_breakdown(db_path):
    conn = _sqlite_connect(db_path, readonly=True)
    try:
        objects = {
            name: (kind, table)
            for name, kind, table in conn.execute(
                "SELECT name, type, tbl_name FROM sqlite_schema"
            )
        }
        rows = conn.execute(
            "SELECT name, COALESCE(SUM(pgsize), 0) FROM dbstat GROUP BY name"
        ).fetchall()
    finally:
        conn.close()
    keys = (
        "compressed_blocks_bytes", "locator_bytes", "replay_bytes",
        "index_bytes", "auxiliary_bytes", "table_bytes", "other_bytes",
    )
    breakdown = {key: 0 for key in keys}
    for name, size in rows:
        size = int(size or 0)
        info = objects.get(name) if name is not None else None
        if name is None or info is None:
            if name is not None and str(name).startswith("sqlite_"):
                role = "auxiliary_bytes"
            else:
                role = "other_bytes"
        else:
            kind, table = info
            if kind == "index" or str(name).startswith("sqlite_autoindex"):
                role = "index_bytes"
            elif kind == "table":
                if name == "agenturm_observation_blocks":
                    role = "compressed_blocks_bytes"
                elif "locator" in str(name):
                    role = "locator_bytes"
                elif (name in (
                    "agenturm_ingest_receipts", "agenturm_history_batches",
                    "agenturm_source_state", "agenturm_content_cursor_proofs",
                ) or "receipt" in str(name) or "replay" in str(name)):
                    role = "replay_bytes"
                elif name in (
                    "agenturm_store_meta", "agenturm_retention_state",
                    "agenturm_content_grants", "agenturm_sources",
                    "agenturm_labels", "agenturm_request_ids",
                    "agenturm_session_catalog_state",
                ):
                    role = "auxiliary_bytes"
                else:
                    role = "table_bytes"
            else:
                role = "other_bytes"
        breakdown[role] += size
    return breakdown


# ---------------------------------------------------------------------------
# DuckDB/Parquet historical-analysis prototype


def _default_duckdb_loader():
    import duckdb  # type: ignore
    return duckdb


def _sql_path(path):
    return str(path).replace("'", "''")


def _duckdb_write_parquet(module, path, rows):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    conn = module.connect(":memory:")
    try:
        conn.execute(
            "CREATE TABLE observations ("
            "source_id VARCHAR, event_id VARCHAR, revision BIGINT, "
            "request_id VARCHAR, event_digest VARCHAR, scope VARCHAR, "
            "session_id VARCHAR, worker_id VARCHAR, turn_id VARCHAR, "
            "operation_id VARCHAR, observed_at_unix_ns BIGINT, kind_json VARCHAR)"
        )
        tuples = [
            (
                row["source_id"], row["event_id"], int(row["revision"]),
                row["request_id"], row["event_digest"], row["scope"],
                row.get("session_id"), row.get("worker_id"), row.get("turn_id"),
                row.get("operation_id"), int(row["observed_at_unix_ns"]),
                row["kind_json"],
            )
            for row in rows
        ]
        if tuples:
            conn.executemany(
                "INSERT INTO observations VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                tuples,
            )
        conn.execute(
            "COPY (SELECT * FROM observations ORDER BY source_id, event_id, revision) "
            f"TO '{_sql_path(path)}' (FORMAT PARQUET)"
        )
    finally:
        conn.close()
    return len(rows)


def _duckdb_receipts_payload(fixture):
    return {
        "fixture_digest": fixture["fixture_digest"],
        "logical_digest": fixture["logical_digest"],
        "page_digest": fixture["page_digest"],
        "requests": {
            batch["request_id"]: {
                "source_id": batch["source_id"],
                "batch_digest": batch["batch_digest"],
                "event_count": int(batch["event_count"]),
            }
            for batch in fixture["batches"]
        },
    }


def _duckdb_write_receipts(path, receipts):
    Path(path).write_bytes(_canonical_bytes(receipts) + b"\n")


def _duckdb_read_receipts(path):
    try:
        value = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise EngineOpError("DuckDB/Parquet replay receipts are unavailable") from error
    if not isinstance(value, dict) or not isinstance(value.get("requests"), dict):
        raise EngineOpError("DuckDB/Parquet replay receipts are malformed")
    return value


def _duckdb_select_on(conn, parquet_path, suffix="", params=None):
    columns = ", ".join(ROW_COLUMNS)
    sql = (
        f"SELECT {columns} FROM read_parquet('{_sql_path(parquet_path)}') {suffix}"
    )
    if params is None:
        return conn.execute(sql).fetchall()
    return conn.execute(sql, list(params)).fetchall()


def _duckdb_select(module, parquet_path, suffix="", params=None):
    conn = module.connect(":memory:")
    try:
        return _duckdb_select_on(conn, parquet_path, suffix, params)
    finally:
        conn.close()


def _duckdb_all_rows(module, layout_dir):
    values = _duckdb_select(module, Path(layout_dir) / DUCKDB_PARQUET)
    rows = [_normalize_row(dict(zip(ROW_COLUMNS, value))) for value in values]
    return rows


def _duckdb_summary(module, layout_dir):
    rows = _duckdb_all_rows(module, layout_dir)
    return {
        "row_count": len(rows),
        "logical_digest": logical_digest(rows),
        "page_digest": page_digest(rows),
    }


def _duckdb_ingest(module, layout_dir, fixture):
    layout_dir = Path(layout_dir)
    layout_dir.mkdir(parents=True, exist_ok=True)
    parquet_path = layout_dir / DUCKDB_PARQUET
    receipts_path = layout_dir / DUCKDB_RECEIPTS
    _duckdb_write_parquet(module, parquet_path, fixture["rows"])
    _duckdb_write_receipts(receipts_path, _duckdb_receipts_payload(fixture))
    return _duckdb_summary(module, layout_dir)


def _duckdb_lookup_connection(module, layout_dir, fixture, samples):
    parquet_path = Path(layout_dir) / DUCKDB_PARQUET
    _, wanted_rows = sample_rows_with_indices(fixture, samples)
    conn = module.connect(":memory:")
    try:
        digest = hashlib.sha256()
        checked = 0
        for wanted in wanted_rows:
            values = _duckdb_select_on(
                conn, parquet_path,
                "WHERE source_id = ? AND event_id = ? AND revision = ?",
                (wanted["source_id"], wanted["event_id"], int(wanted["revision"])),
            )
            if len(values) != 1:
                raise EngineOpError("sampled row was missing or duplicated")
            found = _normalize_row(dict(zip(ROW_COLUMNS, values[0])))
            if found != _normalize_row(wanted):
                raise EngineOpError("looked-up row does not match fixture row")
            digest.update(row_line(found).encode("utf-8") + b"\n")
            checked += 1
        return {"checked": checked, "lookup_digest": digest.hexdigest()}
    finally:
        conn.close()


def _duckdb_page_order(module, layout_dir):
    values = _duckdb_select(
        module, Path(layout_dir) / DUCKDB_PARQUET,
        "ORDER BY observed_at_unix_ns DESC, source_id DESC, event_id DESC, "
        "revision DESC",
    )
    digest = hashlib.sha256()
    for value in values:
        row = _normalize_row(dict(zip(ROW_COLUMNS, value)))
        digest.update(row_line(row).encode("utf-8") + b"\n")
    return {"row_count": len(values), "page_digest": digest.hexdigest()}


def _duckdb_replay(layout_dir, fixture):
    receipts_path = Path(layout_dir) / DUCKDB_RECEIPTS
    receipts = _duckdb_read_receipts(receipts_path)
    if receipts.get("fixture_digest") != fixture["fixture_digest"]:
        raise FixtureDigestMismatch("DuckDB replay receipts belong to another fixture")
    batch = fixture["batches"][0]
    existing = receipts["requests"].get(batch["request_id"])
    if not isinstance(existing, dict):
        return {"idempotent": False, "conflict_rejected": False, "outcome": "missing"}
    idempotent = (
        existing.get("source_id") == batch["source_id"]
        and existing.get("batch_digest") == batch["batch_digest"]
        and existing.get("event_count") == int(batch["event_count"])
    )
    bad_digest = "0" * 64
    if bad_digest == batch["batch_digest"]:
        bad_digest = "1" * 64
    conflict_rejected = (
        existing.get("batch_digest") != bad_digest
        or existing.get("event_count") != int(batch["event_count"]) + 1
    )
    return {
        "idempotent": idempotent,
        "conflict_rejected": bool(conflict_rejected),
        "outcome": "replay" if idempotent else "conflict",
    }


def _copy_layout_files(engine, layout_dir, target_dir):
    layout_dir = Path(layout_dir)
    target_dir = Path(target_dir)
    target_dir.mkdir(parents=True, exist_ok=True)
    names = [DUCKDB_PARQUET, DUCKDB_RECEIPTS]
    copied = []
    for name in names:
        source = layout_dir / name
        if source.is_file():
            shutil.copy2(source, target_dir / name)
            copied.append(name)
    return {"backup_files": copied}


def _duckdb_backup(layout_dir, target_dir):
    return _copy_layout_files("duckdb-parquet", layout_dir, target_dir)


def _duckdb_replay_delta_receipts(base_receipts, delta):
    receipts = json.loads(json.dumps(base_receipts))
    requests = receipts.setdefault("requests", {})
    for batch in delta["batches"]:
        requests[batch["request_id"]] = {
            "source_id": batch["source_id"],
            "batch_digest": batch["batch_digest"],
            "event_count": int(batch["event_count"]),
        }
    return receipts


def _duckdb_rewrite_parquet(module, source_path, target_path, order_sql):
    source_path = Path(source_path)
    target_path = Path(target_path)
    target_path.parent.mkdir(parents=True, exist_ok=True)
    if target_path.exists():
        target_path.unlink()
    conn = module.connect(":memory:")
    try:
        conn.execute(
            f"COPY (SELECT * FROM read_parquet('{_sql_path(source_path)}') "
            f"{order_sql}) TO '{_sql_path(target_path)}' (FORMAT PARQUET)"
        )
    finally:
        conn.close()
    return target_path


def _duckdb_maintenance(module, layout_dir, fixture):
    layout_dir = Path(layout_dir)
    source = layout_dir / DUCKDB_PARQUET
    temp = layout_dir / f".history.rewrite-{os.getpid()}.parquet.tmp"
    try:
        _duckdb_rewrite_parquet(
            module, source, temp,
            "ORDER BY observed_at_unix_ns DESC, source_id DESC, event_id DESC, "
            "revision DESC",
        )
        count_rows = _duckdb_select(
            module, temp, "ORDER BY source_id, event_id, revision"
        )
        normalized = [
            _normalize_row(dict(zip(ROW_COLUMNS, value))) for value in count_rows
        ]
        # Validate the rewritten file before atomically replacing the source.
        if logical_digest(normalized) != fixture["logical_digest"]:
            raise EngineOpError("DuckDB maintenance rewrite changed logical rows")
        os.replace(temp, source)
    finally:
        if temp.exists():
            temp.unlink()
    return {"integrity_ok": True, "rows": len(normalized)}


def _duckdb_concurrent_writer(module, layout_dir, work, ready, release):
    layout_dir = Path(layout_dir)
    work = Path(work)
    fixture = load_fixture_file(work / "fixture.json")
    delta = load_fixture_file(work / "delta.json")
    combined = fixture["rows"] + delta["rows"]
    parquet_temp = layout_dir / f".history.next-{os.getpid()}.parquet.tmp"
    receipts_temp = layout_dir / f".receipts.next-{os.getpid()}.json.tmp"
    base_receipts = _duckdb_read_receipts(layout_dir / DUCKDB_RECEIPTS)
    receipts = _duckdb_replay_delta_receipts(base_receipts, delta)
    _duckdb_write_parquet(module, parquet_temp, combined)
    _duckdb_write_receipts(receipts_temp, receipts)
    ready_path = Path(ready)
    ready_path.parent.mkdir(parents=True, exist_ok=True)
    ready_tmp = ready_path.with_name(ready_path.name + f".{os.getpid()}")
    ready_tmp.write_text("ready\n", encoding="utf-8")
    os.replace(ready_tmp, ready_path)
    deadline = time.monotonic() + 30
    release_path = Path(release)
    while not release_path.exists():
        if time.monotonic() > deadline:
            raise EngineOpError("concurrent writer timed out waiting for release")
        time.sleep(0.02)
    os.replace(parquet_temp, layout_dir / DUCKDB_PARQUET)
    os.replace(receipts_temp, layout_dir / DUCKDB_RECEIPTS)
    return {
        "committed": True,
        "transactional_commit": False,
        "rows": len(combined),
    }


# ---------------------------------------------------------------------------
# Fresh-process worker protocol


def _worker_load_fixture(work):
    return load_fixture_file(Path(work) / "fixture.json")


def _lookup_worker(engine, lookup_callable, layout_dir, fixture, samples):
    _, wanted_rows = sample_rows_with_indices(fixture, samples)
    digest = hashlib.sha256()
    checked = 0
    for wanted in wanted_rows:
        found = lookup_callable(wanted)
        if found is None:
            raise EngineOpError("sampled row was not found")
        expected = _normalize_row(wanted)
        if found != expected:
            raise EngineOpError("looked-up row does not match fixture row")
        digest.update(row_line(found).encode("utf-8") + b"\n")
        checked += 1
    return {
        "checked": checked,
        "lookup_digest": digest.hexdigest(),
    }


def _worker_run(engine, action, work, extras):
    work = Path(work)
    fixture = _worker_load_fixture(work)
    layout_dir = Path(extras.get("layout") or work / "layout")
    samples = int(extras.get("samples", DEFAULT_SAMPLES))
    if engine in SQLITE_LAYOUTS:
        codec = None
        if engine == "sqlite-zstd-blocks" and action != "dbstat":
            codec = ZstdCodec()
        if action == "ingest":
            return _sqlite_ingest(layout_dir, engine, fixture, codec)
        if action == "summary":
            conn = _sqlite_connect(layout_dir / "history.sqlite", readonly=True)
            try:
                return _sqlite_summary(conn, engine, codec)
            finally:
                conn.close()
        if action == "lookup":
            conn = _sqlite_connect(layout_dir / "history.sqlite", readonly=True)
            try:
                return _lookup_worker(
                    engine,
                    lambda row: _sqlite_lookup(conn, engine, row, codec),
                    layout_dir, fixture, samples,
                )
            finally:
                conn.close()
        if action == "page_order":
            conn = _sqlite_connect(layout_dir / "history.sqlite", readonly=True)
            try:
                return _sqlite_page_order(conn, engine, codec)
            finally:
                conn.close()
        if action == "replay":
            return _sqlite_replay(layout_dir, engine, fixture, codec)
        if action == "backup":
            target = Path(extras["target"])
            target.mkdir(parents=True, exist_ok=True)
            source_conn = _sqlite_connect(
                layout_dir / "history.sqlite", readonly=True
            )
            dest_path = target / "history.sqlite"
            if dest_path.exists():
                dest_path.unlink()
            dest_conn = sqlite3.connect(str(dest_path))
            try:
                source_conn.backup(dest_conn)
            finally:
                dest_conn.close()
                source_conn.close()
            return {
                "backup_files": ["history.sqlite"],
                "bytes": dest_path.stat().st_size,
            }
        if action == "maintenance":
            conn = _sqlite_connect(layout_dir / "history.sqlite", readonly=False)
            try:
                checkpoint = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()
                conn.execute("PRAGMA optimize")
                conn.execute("ANALYZE")
                conn.execute("VACUUM")
                integrity = conn.execute("PRAGMA integrity_check").fetchone()
                if integrity is None or integrity[0] != "ok":
                    raise EngineOpError("SQLite integrity_check failed")
                return {
                    "integrity_ok": True,
                    "checkpoint": list(checkpoint) if checkpoint else None,
                }
            finally:
                conn.close()
        if action == "concurrent_writer":
            delta = load_fixture_file(work / "delta.json")
            batch = delta["batches"][0]
            rows = delta["rows"]
            conn = _sqlite_connect(layout_dir / "history.sqlite", readonly=False)
            try:
                conn.execute("BEGIN IMMEDIATE")
                try:
                    outcome = _sqlite_insert_batch(
                        conn, engine, batch, rows, zstd_codec=codec,
                        labels_cache={},
                    )
                    ready_path = Path(extras["ready"])
                    ready_tmp = ready_path.with_name(
                        ready_path.name + f".{os.getpid()}"
                    )
                    ready_tmp.write_text("ready\n", encoding="utf-8")
                    os.replace(ready_tmp, ready_path)
                    release_path = Path(extras["release"])
                    deadline = time.monotonic() + 30
                    while not release_path.exists():
                        if time.monotonic() > deadline:
                            raise EngineOpError(
                                "concurrent writer timed out waiting for release"
                            )
                        time.sleep(0.02)
                    if outcome == "replay":
                        raise EngineOpError("concurrent delta was unexpectedly replayed")
                    conn.execute("COMMIT")
                except Exception:
                    _sqlite_rollback(conn)
                    raise
                return {
                    "committed": True,
                    "transactional_commit": True,
                    "rows": len(rows),
                }
            finally:
                conn.close()
        if action == "concurrent_reader":
            conn = _sqlite_connect(layout_dir / "history.sqlite", readonly=True)
            try:
                return _sqlite_summary(conn, engine, codec)
            finally:
                conn.close()
        if action == "dbstat":
            return {
                "breakdown": _sqlite_dbstat_breakdown(layout_dir / "history.sqlite")
            }
        raise ValueError(f"unknown SQLite worker action: {action}")
    if engine == "duckdb-parquet":
        try:
            module = _default_duckdb_loader()
        except Exception as error:
            raise EngineOpError(f"duckdb Python module is unavailable: {error}") from error
        if action == "ingest":
            return _duckdb_ingest(module, layout_dir, fixture)
        if action == "summary":
            return _duckdb_summary(module, layout_dir)
        if action == "lookup":
            return _duckdb_lookup_connection(
                module, layout_dir, fixture, samples
            )
        if action == "page_order":
            return _duckdb_page_order(module, layout_dir)
        if action == "replay":
            return _duckdb_replay(layout_dir, fixture)
        if action == "backup":
            return _duckdb_backup(layout_dir, Path(extras["target"]))
        if action == "maintenance":
            return _duckdb_maintenance(module, layout_dir, fixture)
        if action == "concurrent_writer":
            return _duckdb_concurrent_writer(
                module, layout_dir, work, extras["ready"], extras["release"]
            )
        if action == "concurrent_reader":
            return _duckdb_summary(module, layout_dir)
        raise ValueError(f"unknown DuckDB worker action: {action}")
    raise EngineOpError(f"engine {engine} has no worker implementation")


def _worker_main(argv):
    try:
        if len(argv) < 3:
            raise ValueError("worker requires engine, action and work directory")
        engine, action, work = argv[0], argv[1], argv[2]
        rest = argv[3:]
        if len(rest) % 2:
            raise ValueError("worker options must be key/value pairs")
        extras = {}
        for index in range(0, len(rest), 2):
            key = rest[index]
            if not key.startswith("--"):
                raise ValueError("worker option must start with --")
            extras[key[2:].replace("-", "_")] = rest[index + 1]
        started = time.perf_counter()
        result = _worker_run(engine, action, work, extras)
        payload = {
            "ok": True,
            "engine": engine,
            "action": action,
            "pid": os.getpid(),
            "worker_ms": round((time.perf_counter() - started) * 1000.0, 3),
        }
        payload.update(result)
        print(json.dumps(payload, sort_keys=True, separators=(",", ":"), allow_nan=False))
        return 0
    except Exception as error:
        print(
            json.dumps(
                {
                    "ok": False,
                    "error": f"{type(error).__name__}: {error}",
                },
                sort_keys=True,
                allow_nan=False,
            ),
            file=sys.stderr,
        )
        return 1


# ---------------------------------------------------------------------------
# Parent orchestration, fresh-process measurements and comparison policy


def _worker_env():
    env = os.environ.copy()
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["PYTHONHASHSEED"] = "0"
    return env


def _worker_command(engine, action, work, **extras):
    script = str(Path(__file__).resolve())
    command = [
        sys.executable, "-B", script, "--worker", engine, action, str(work),
    ]
    for key in sorted(extras):
        value = extras[key]
        if value is None:
            continue
        command.extend(["--" + key.replace("_", "-"), str(value)])
    return command


def _parse_worker_payload(stdout, stderr, returncode, engine, action):
    if returncode != 0:
        detail = ""
        if stderr:
            try:
                parsed = json.loads(stderr.strip().splitlines()[-1])
                if isinstance(parsed, dict) and parsed.get("error"):
                    detail = str(parsed["error"])
            except (ValueError, IndexError):
                detail = stderr.strip()
        if not detail:
            detail = (stdout or "").strip()
        raise EngineOpError(
            f"{engine} {action} worker failed: {detail[:500]}"
        )
    try:
        payload = json.loads(stdout)
    except ValueError as error:
        raise EngineOpError(
            f"{engine} {action} worker emitted invalid JSON"
        ) from error
    if not isinstance(payload, dict) or payload.get("ok") is not True:
        raise EngineOpError(f"{engine} {action} worker reported failure")
    return payload


def _worker_call(work, engine, action, timeout=WORKER_TIMEOUT_SECONDS, **extras):
    command = _worker_command(engine, action, work, **extras)
    started = time.perf_counter()
    try:
        completed = subprocess.run(
            command, cwd=str(work), env=_worker_env(), capture_output=True,
            text=True, timeout=timeout,
        )
    except subprocess.TimeoutExpired as error:
        raise EngineOpError(f"{engine} {action} worker timed out") from error
    elapsed_ms = (time.perf_counter() - started) * 1000.0
    payload = _parse_worker_payload(
        completed.stdout, completed.stderr, completed.returncode, engine, action
    )
    return payload, elapsed_ms


def _start_worker(work, engine, action, **extras):
    return subprocess.Popen(
        _worker_command(engine, action, work, **extras),
        cwd=str(work),
        env=_worker_env(),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )


def _finish_worker(process, engine, action, timeout=WORKER_TIMEOUT_SECONDS):
    try:
        stdout, stderr = process.communicate(timeout=timeout)
    except subprocess.TimeoutExpired as error:
        process.kill()
        process.communicate()
        raise EngineOpError(f"{engine} {action} worker timed out") from error
    return _parse_worker_payload(stdout, stderr, process.returncode, engine, action)


def _fixture_summary(fixture):
    return {
        "name": fixture["name"],
        "seed": fixture["seed"],
        "fixture_digest": fixture["fixture_digest"],
        "logical_digest": fixture["logical_digest"],
        "page_digest": fixture["page_digest"],
        "row_count": len(fixture["rows"]),
        "batch_count": len(fixture["batches"]),
        "sources": list(fixture.get("sources") or []),
        "sessions": fixture.get("sessions"),
    }


def _script_sha256():
    try:
        return _sha256_file(Path(__file__).resolve())
    except OSError:
        return None


def _engine_versions(engine, duckdb_version=None):
    versions = {
        "engine": engine,
        "python": platform.python_version(),
        "sqlite": sqlite3.sqlite_version,
        "zstd": None,
        "duckdb": duckdb_version,
        "redb": None,
        "script_sha256": _script_sha256(),
    }
    if engine == "sqlite-zstd-blocks":
        try:
            versions["zstd"] = ZstdCodec().version()
        except Exception:
            versions["zstd"] = None
    return versions


def _empty_storage(reason):
    return build_storage_accounting({
        "status": "missing",
        "reason": reason,
        "files": [],
        "raw_bytes": None,
        "allocated_bytes": None,
        "roles": {},
        "included_once": False,
        "double_counted": False,
    })


def apply_parity(report, fixture_digest, logical_digest):
    """Classify parity using the fixture digests and measured checks.

    A report that refers to another fixture digest is rejected. Operational
    checks, logical digest agreement, complete measurements and production
    readiness are classified separately so non-equivalent readers cannot be
    selected merely because they are small or fast.
    """
    if not isinstance(report, dict):
        raise ValueError("engine report is not an object")
    fixture = report.get("fixture")
    if not isinstance(fixture, dict):
        raise FixtureDigestMismatch("engine report is missing fixture metadata")
    if fixture.get("fixture_digest") != fixture_digest:
        raise FixtureDigestMismatch(
            f"engine report fixture digest {fixture.get('fixture_digest')} does not "
            f"match expected {fixture_digest}"
        )
    result = dict(report)
    result["fixture"] = dict(fixture)
    raw_checks = report.get("checks") if isinstance(report.get("checks"), dict) else {}
    checks = {name: raw_checks.get(name) for name in REQUIRED_PARITY_CHECKS}
    logical_match = fixture.get("logical_digest") == logical_digest
    checks["logical_digest_match"] = logical_match
    result["checks"] = checks
    failed_checks = [
        name for name in REQUIRED_PARITY_CHECKS if checks.get(name) is not True
    ]
    measurements = report.get("measurements_ms")
    if not isinstance(measurements, dict):
        measurements = {}
    missing_measurements = [
        name for name in REQUIRED_MEASUREMENTS
        if not _finite_nonnegative(measurements.get(name))
    ]
    status = report.get("status")
    production_ready = report.get("production_ready") is True
    if status != "ok":
        classification = "unsupported" if status in ("unsupported", "missing") else "incomplete"
        complete = False
        reason = report.get("reason") or f"engine status is {status}"
    elif not logical_match:
        classification = "exploratory"
        complete = False
        reason = "logical digest does not match fixture"
    elif failed_checks:
        classification = "non_equivalent"
        complete = False
        reason = "parity checks failed: " + ", ".join(failed_checks)
    elif missing_measurements:
        classification = "incomplete"
        complete = False
        reason = "required measurements unavailable: " + ", ".join(missing_measurements)
    elif not production_ready:
        classification = "exploratory"
        complete = True
        reason = report.get("production_reason") or "not marked production-ready"
    else:
        classification = "equivalent"
        complete = True
        reason = None
    result["parity"] = {
        "complete": complete,
        "classification": classification,
        "checks": checks,
        "failed_checks": failed_checks,
        "missing_measurements": missing_measurements,
        "logical_digest_match": logical_match,
        "fixture_digest_match": True,
        "production_ready": production_ready,
        "reason": reason,
    }
    return result


def compare_reports(reports, fixture_digest, logical_digest):
    """Return excluded engines and the smallest eligible production baseline."""
    if not isinstance(reports, (list, tuple)):
        raise ValueError("reports must be a sequence")
    eligible = []
    excluded = []
    summaries = []
    for report in reports:
        checked = apply_parity(report, fixture_digest, logical_digest)
        engine = checked.get("engine")
        if not isinstance(engine, str) or not engine:
            raise ValueError("engine report is missing an engine name")
        parity = checked["parity"]
        storage = checked.get("storage") if isinstance(checked.get("storage"), dict) else {}
        raw_bytes = storage.get("raw_allocation_bytes")
        reasons = []
        if checked.get("status") != "ok":
            reasons.append(checked.get("reason") or f"status is {checked.get('status')}")
        else:
            if not parity.get("complete"):
                reasons.append(parity.get("reason") or "parity is incomplete")
            elif parity.get("classification") != "equivalent":
                reasons.append(parity.get("reason") or parity.get("classification"))
            if checked.get("production_ready") is not True:
                reasons.append(
                    checked.get("production_reason") or "not marked production-ready"
                )
            if not _finite_nonnegative(raw_bytes) or isinstance(raw_bytes, bool):
                reasons.append("raw allocation bytes are unavailable")
            if (storage.get("included_once") is not True
                    or storage.get("double_counted") is not False):
                reasons.append("storage bytes are not counted exactly once")
        reason = "; ".join(dict.fromkeys(str(item) for item in reasons if item))
        summary = {
            "engine": engine,
            "status": checked.get("status"),
            "classification": parity.get("classification"),
            "parity_complete": parity.get("complete"),
            "production_ready": checked.get("production_ready") is True,
            "raw_allocation_bytes": raw_bytes,
            "measurements_ms": {
                key: (checked.get("measurements_ms") or {}).get(key)
                for key in REQUIRED_MEASUREMENTS
            },
            "eligible": not reasons,
            "reason": reason or None,
        }
        summaries.append(summary)
        if reasons:
            excluded.append({
                "engine": engine,
                "reason": reason,
                "status": checked.get("status"),
                "classification": parity.get("classification"),
            })
        else:
            eligible.append(checked)
    eligible.sort(key=lambda item: (
        item["storage"]["raw_allocation_bytes"],
        sum(float(item["measurements_ms"][key]) for key in REQUIRED_MEASUREMENTS),
        item["engine"],
    ))
    recommendation = None
    if eligible:
        winner = eligible[0]
        recommendation = {
            "engine": winner["engine"],
            "raw_allocation_bytes": winner["storage"]["raw_allocation_bytes"],
            "measurements_ms": {
                key: winner["measurements_ms"][key] for key in REQUIRED_MEASUREMENTS
            },
            "fixture_digest": winner["fixture"].get("fixture_digest"),
            "logical_digest": winner["fixture"].get("logical_digest"),
            "basis": (
                "production-ready engine with complete parity, full required "
                "measurements, exact-once storage accounting, and smallest "
                "counted raw bytes (measurement sum breaks ties)"
            ),
        }
    return {
        "schema": "agenturm-storage-v2-compared-result/1",
        "status": "ok" if recommendation else "no_recommendation",
        "fixture_digest": fixture_digest,
        "logical_digest": logical_digest,
        "engines": summaries,
        "eligible": [item["engine"] for item in eligible],
        "excluded": excluded,
        "recommendation": recommendation,
    }


DOLT_MEASUREMENT_KEYS = (
    "ingest_ms", "random_lookup_ms", "page_order_ms",
    "concurrent_reader_ms", "backup_ms", "maintenance_ms", "storage_bytes",
)


def assess_dolt(dolt_path, timeout=10.0):
    """Assess Dolt separately as versioned task memory; never fake metrics."""
    measurements = {key: None for key in DOLT_MEASUREMENT_KEYS}
    available = False
    version = None
    reason = None
    if dolt_path is None:
        reason = "Dolt executable path was not supplied"
    else:
        path = Path(os.fspath(dolt_path))
        try:
            info = os.lstat(path)
        except OSError:
            reason = "Dolt executable is unavailable at the supplied path"
        else:
            if not stat.S_ISREG(info.st_mode) or not os.access(path, os.X_OK):
                reason = "supplied Dolt path is not an executable regular file"
            else:
                available = True
                try:
                    completed = subprocess.run(
                        [str(path), "version"],
                        capture_output=True,
                        text=True,
                        timeout=timeout,
                        env=_worker_env(),
                    )
                    if completed.returncode == 0:
                        text = " ".join((completed.stdout or "").split())
                        version = text[:200] if text else None
                except (OSError, subprocess.SubprocessError):
                    pass
                reason = (
                    "Dolt availability was checked, but no versioned task-memory "
                    "benchmark adapter is implemented; measurements remain null"
                )
    status = "not_benchmarked" if available else "unsupported"
    return {
        "schema": "agenturm-storage-v2-dolt-assessment/1",
        "status": status,
        "benchmarked": False,
        "available": available,
        "version": version,
        "reason": reason,
        "measurements": measurements,
        "assessment": {
            "scope": (
                "Separate evaluation for versioned task memory such as branchable "
                "task notes and cell history; not an observation-history store "
                "drop-in for the A05 workload."
            ),
            "workload_fit": (
                "Potentially relevant for versioned task-memory workflows, not a "
                "replacement for append-heavy synthetic observation history."
            ),
            "retention": (
                "Commit and branch history require explicit retention and garbage "
                "collection policy; no retention measurements were collected."
            ),
            "deployment_cost": (
                "Adds a separate database process/binary and operational "
                "maintenance surface; deployment cost was not measured."
            ),
            "parity": (
                "No A05 parity checks or measurements were run; null values are "
                "unsupported, never zero, and Dolt cannot win this comparison."
            ),
            "not_measured": list(DOLT_MEASUREMENT_KEYS),
            "recommendation": (
                "Defer Dolt as a separate versioned task-memory evaluation; do not "
                "adopt it from this comparison without parity and cost evidence."
            ),
        },
    }


def _unsupported_report(engine, fixture, reason, *, versions=None,
                        unsupported_capabilities=None, scope=None):
    checks = {name: None for name in REQUIRED_PARITY_CHECKS}
    report = {
        "schema": ENGINE_SCHEMA,
        "engine": engine,
        "status": "unsupported",
        "reason": reason,
        "benchmarked": False,
        "fixture": _fixture_summary(fixture),
        "storage": _empty_storage(reason),
        "measurements_ms": {name: None for name in REQUIRED_MEASUREMENTS},
        "checks": checks,
        "check_details": {name: reason for name in REQUIRED_PARITY_CHECKS},
        "fresh_processes": [],
        "versions": versions or _engine_versions(engine),
        "layout_files": [],
        "production_ready": False,
        "production_reason": reason,
        "unsupported_capabilities": unsupported_capabilities or {
            "engine_unavailable": reason,
        },
        "scope": scope or "unavailable engine; null measurements are unsupported, never zero",
        "artifact_hashes": {
            "script_sha256": _script_sha256(),
            "fixture_digest": fixture["fixture_digest"],
            "logical_digest": fixture["logical_digest"],
            "page_digest": fixture["page_digest"],
        },
    }
    return apply_parity(report, fixture["fixture_digest"], fixture["logical_digest"])


def _error_report(engine, fixture, reason, *, measurements=None, checks=None,
                  check_details=None, processes=None, versions=None,
                  production_ready=False, production_reason=None,
                  scope=None, layout_files=None, storage=None):
    measurements_full = {name: None for name in REQUIRED_MEASUREMENTS}
    if measurements:
        measurements_full.update(measurements)
    checks_full = {name: False for name in REQUIRED_PARITY_CHECKS}
    if checks:
        checks_full.update(checks)
    report = {
        "schema": ENGINE_SCHEMA,
        "engine": engine,
        "status": "error",
        "reason": reason[:1200],
        "benchmarked": True,
        "fixture": _fixture_summary(fixture),
        "storage": storage or _empty_storage(reason[:300]),
        "measurements_ms": measurements_full,
        "checks": checks_full,
        "check_details": dict(check_details or {"error": reason[:1200]}),
        "fresh_processes": list(processes or []),
        "versions": versions or _engine_versions(engine),
        "layout_files": list(layout_files or []),
        "production_ready": False,
        "production_reason": production_reason or "engine run failed",
        "unsupported_capabilities": {"run_error": reason[:1200]},
        "scope": scope or "failed benchmark run; missing values are null, never zero",
        "artifact_hashes": {
            "script_sha256": _script_sha256(),
            "fixture_digest": fixture["fixture_digest"],
            "logical_digest": fixture["logical_digest"],
            "page_digest": fixture["page_digest"],
        },
    }
    return apply_parity(report, fixture["fixture_digest"], fixture["logical_digest"])


def _wait_ready(process, ready_path, engine, action, timeout=30.0):
    deadline = time.monotonic() + timeout
    while not Path(ready_path).exists():
        if process.poll() is not None:
            _finish_worker(process, engine, action)
            raise EngineOpError(f"{engine} {action} exited before signaling ready")
        if time.monotonic() > deadline:
            process.kill()
            process.communicate()
            raise EngineOpError(f"{engine} {action} did not signal ready")
        time.sleep(0.02)


def _duckdb_version_from_module(module):
    value = getattr(module, "__version__", None)
    return str(value) if value is not None else None


def run_engine(engine, fixture, work, *, expected_fixture_digest=None,
               duckdb_loader=None, redb_tool=None, samples=DEFAULT_SAMPLES,
               timeout=WORKER_TIMEOUT_SECONDS):
    """Run one storage engine layout on the synthetic fixture in fresh children."""
    if engine not in ENGINE_NAMES:
        raise ValueError(f"unknown engine: {engine}")
    require_fixture_digest(fixture, expected_fixture_digest)
    if not isinstance(samples, int) or isinstance(samples, bool) or samples < 0:
        raise ValueError("samples must be a nonnegative integer")
    work = Path(work)
    if os.path.lexists(work):
        if work.is_symlink() or not work.is_dir():
            raise LayoutError("work path is not a regular directory")
        if any(work.iterdir()):
            raise LayoutError("work directory must be new or empty")

    if engine == "redb":
        reason = (
            "redb benchmark adapter is unavailable: no Python binding or "
            "configured benchmark tool is present"
        )
        if redb_tool is not None:
            tool = Path(os.fspath(redb_tool))
            try:
                info = os.lstat(tool)
            except OSError:
                reason = "configured redb tool path does not exist"
            else:
                if not stat.S_ISREG(info.st_mode) or not os.access(tool, os.X_OK):
                    reason = "configured redb tool path is not an executable file"
                else:
                    reason = (
                        "redb executable was found, but this Python benchmark "
                        "harness has no redb worker protocol implementation; "
                        "measurements remain unsupported"
                    )
        return _unsupported_report(
            engine, fixture, reason,
            versions=_engine_versions(engine),
            unsupported_capabilities={
                "engine": reason,
                "transactional_kv_files": "not measured",
            },
            scope="redb unavailable; no measurements are reported as zero",
        )

    duckdb_version = None
    if engine == "duckdb-parquet":
        loader = duckdb_loader or _default_duckdb_loader
        try:
            module = loader()
        except Exception as error:
            reason = f"duckdb Python module is unavailable: {type(error).__name__}: {error}"
            return _unsupported_report(
                engine, fixture, reason[:500],
                versions=_engine_versions(engine),
                unsupported_capabilities={
                    "duckdb_python_module": reason[:500],
                    "parquet_analysis": "not measured without duckdb",
                },
                scope="DuckDB/Parquet analysis unavailable; null values are unsupported",
            )
        if module is None:
            return _unsupported_report(
                engine, fixture, "duckdb Python module loader returned no module",
                versions=_engine_versions(engine),
            )
        duckdb_version = _duckdb_version_from_module(module)

    if engine == "sqlite-zstd-blocks":
        try:
            ZstdCodec()
        except Exception as error:
            reason = f"libzstd is unavailable for SQLite Zstd blocks: {error}"
            return _unsupported_report(
                engine, fixture, reason[:500],
                versions=_engine_versions(engine),
                unsupported_capabilities={"zstd_codec": reason[:500]},
                scope="SQLite+Zstd blocks unavailable; null values are unsupported",
            )

    if not os.path.lexists(work):
        work.mkdir(parents=True, exist_ok=False)
    fixture_path = work / "fixture.json"
    delta_path = work / "delta.json"
    write_fixture(fixture, fixture_path)
    delta = build_delta(fixture)
    write_fixture(delta, delta_path)
    layout_dir = work / "layout"
    measurements = {name: None for name in REQUIRED_MEASUREMENTS}
    checks = {name: False for name in REQUIRED_PARITY_CHECKS}
    check_details = {}
    processes = []
    versions = _engine_versions(engine, duckdb_version=duckdb_version)
    production_ready = engine == "sqlite-current"
    if engine == "sqlite-current":
        production_reason = None
    elif engine == "sqlite-compact":
        production_reason = (
            "compact SQLite is a benchmark-only prototype; production wiring and "
            "A06 design approval are required"
        )
    elif engine == "sqlite-zstd-blocks":
        production_reason = (
            "SQLite+Zstd blocks is a benchmark-only prototype; production wiring "
            "and A06 design approval are required"
        )
    else:
        production_reason = (
            "DuckDB/Parquet historical analysis prototype is exploratory and "
            "lacks transactional concurrent-writer parity"
        )
    scope = (
        "benchmark-only synthetic layout" if engine != "sqlite-current"
        else "current SQLite schema baseline on synthetic fixture"
    )
    unsupported_capabilities = {}
    if engine == "duckdb-parquet":
        unsupported_capabilities = {
            "transactional_concurrent_writer": (
                "Parquet file replacement is not a transactional multi-file commit; "
                "concurrent_reader parity check is intentionally false"
            ),
            "row_level_retention_mutations": (
                "not comparable to SQLite row-level maintenance; rewrite-only "
                "maintenance is an exploratory analog"
            ),
            "production_host_wiring": "not implemented",
        }

    def step(label, action, **extras):
        payload, wall_ms = _worker_call(
            work, engine, action, timeout=timeout, **extras
        )
        processes.append({
            "step": label,
            "action": action,
            "pid": payload.get("pid"),
            "wall_ms": round(wall_ms, 3),
            "worker_ms": payload.get("worker_ms"),
            "fresh_process": True,
        })
        return payload, wall_ms

    try:
        ingest, wall_ms = step("ingest", "ingest", layout=str(layout_dir))
        measurements["ingest"] = round(wall_ms, 3)
        expected_count = len(fixture["rows"])
        ingest_ok = (
            ingest.get("row_count") == expected_count
            and ingest.get("logical_digest") == fixture["logical_digest"]
            and ingest.get("page_digest") == fixture["page_digest"]
        )
        if not ingest_ok:
            check_details["ingest"] = "ingest summary did not match fixture digest"
        summary_after_ingest, _ = step(
            "verify_ingest", "summary", layout=str(layout_dir)
        )
        if not (
            summary_after_ingest.get("row_count") == expected_count
            and summary_after_ingest.get("logical_digest") == fixture["logical_digest"]
            and summary_after_ingest.get("page_digest") == fixture["page_digest"]
        ):
            raise EngineOpError("fresh summary after ingest did not match fixture digest")

        replay_copy = work / "replay" / "layout"
        shutil.copytree(layout_dir, replay_copy)
        replay, _ = step("replay", "replay", layout=str(replay_copy))
        checks["replay"] = (
            replay.get("idempotent") is True
            and replay.get("conflict_rejected") is True
        )
        if not checks["replay"]:
            check_details["replay"] = "replay idempotency or conflict rejection failed"

        lookup, wall_ms = step(
            "random_lookup", "lookup", layout=str(layout_dir), samples=str(samples)
        )
        measurements["random_lookup"] = round(wall_ms, 3)
        _, sampled = sample_rows_with_indices(fixture, samples)
        checks["random_lookup"] = (
            lookup.get("checked") == len(sampled)
            and lookup.get("lookup_digest") == expected_lookup_digest(fixture, samples)
        )
        if not checks["random_lookup"]:
            check_details["random_lookup"] = "sampled point lookup mismatch"

        page, wall_ms = step("page_order", "page_order", layout=str(layout_dir))
        measurements["page_order"] = round(wall_ms, 3)
        checks["page_order"] = (
            page.get("row_count") == expected_count
            and page.get("page_digest") == fixture["page_digest"]
        )
        if not checks["page_order"]:
            check_details["page_order"] = "page order digest mismatch"

        concurrent_dir = work / "concurrent"
        concurrent_layout = concurrent_dir / "layout"
        shutil.copytree(layout_dir, concurrent_layout)
        ready_path = concurrent_dir / "ready"
        release_path = concurrent_dir / "release"
        writer_process = _start_worker(
            work, engine, "concurrent_writer",
            layout=str(concurrent_layout), ready=str(ready_path),
            release=str(release_path),
        )
        reader = None
        writer_payload = None
        try:
            _wait_ready(writer_process, ready_path, engine, "concurrent_writer")
            reader, wall_ms = step(
                "concurrent_reader", "concurrent_reader",
                layout=str(concurrent_layout),
            )
            measurements["concurrent_reader"] = round(wall_ms, 3)
            release_path.write_text("release\n", encoding="utf-8")
            writer_payload = _finish_worker(
                writer_process, engine, "concurrent_writer", timeout=timeout
            )
            processes.append({
                "step": "concurrent_writer",
                "action": "concurrent_writer",
                "pid": writer_payload.get("pid"),
                "wall_ms": None,
                "worker_ms": writer_payload.get("worker_ms"),
                "fresh_process": True,
            })
        except Exception:
            try:
                if not release_path.exists():
                    release_path.parent.mkdir(parents=True, exist_ok=True)
                    release_path.write_text("release\n", encoding="utf-8")
                if writer_process.poll() is None:
                    try:
                        writer_process.communicate(timeout=5)
                    except subprocess.TimeoutExpired:
                        writer_process.kill()
                        writer_process.communicate()
            except Exception:
                if writer_process.poll() is None:
                    writer_process.kill()
            raise
        combined_rows = list(fixture["rows"]) + list(delta["rows"])
        final_concurrent, _ = step(
            "verify_concurrent", "summary", layout=str(concurrent_layout)
        )
        reader_ok = (
            reader is not None
            and reader.get("row_count") == expected_count
            and reader.get("logical_digest") == fixture["logical_digest"]
            and reader.get("page_digest") == fixture["page_digest"]
        )
        final_ok = (
            final_concurrent.get("row_count") == len(combined_rows)
            and final_concurrent.get("logical_digest") == logical_digest(combined_rows)
            and final_concurrent.get("page_digest") == page_digest(combined_rows)
        )
        transactional = bool(writer_payload and writer_payload.get("transactional_commit"))
        checks["concurrent_reader"] = bool(
            reader_ok and final_ok
            and writer_payload and writer_payload.get("committed") is True
            and transactional
        )
        if engine == "duckdb-parquet":
            checks["concurrent_reader"] = False
            check_details["concurrent_reader"] = (
                "Parquet snapshot replacement is not a transactional commit; "
                "the concurrent reader saw a consistent snapshot but parity is "
                "intentionally withheld"
            )
        elif not checks["concurrent_reader"]:
            check_details["concurrent_reader"] = (
                "concurrent reader snapshot or committed delta verification failed"
            )

        backup_layout = work / "backup" / "layout"
        backup, wall_ms = step(
            "backup", "backup", layout=str(layout_dir), target=str(backup_layout)
        )
        measurements["backup"] = round(wall_ms, 3)
        backup_verified, _ = step(
            "verify_backup", "summary", layout=str(backup_layout)
        )
        checks["backup_restore"] = bool(
            backup.get("backup_files")
            and backup_verified.get("row_count") == expected_count
            and backup_verified.get("logical_digest") == fixture["logical_digest"]
            and backup_verified.get("page_digest") == fixture["page_digest"]
        )
        if not checks["backup_restore"]:
            check_details["backup_restore"] = "backup verification failed"

        maintenance, wall_ms = step(
            "maintenance", "maintenance", layout=str(layout_dir)
        )
        measurements["maintenance"] = round(wall_ms, 3)
        maintained, _ = step(
            "verify_maintenance", "summary", layout=str(layout_dir)
        )
        checks["maintenance_preserved"] = bool(
            maintenance.get("integrity_ok") is True
            and maintained.get("row_count") == expected_count
            and maintained.get("logical_digest") == fixture["logical_digest"]
            and maintained.get("page_digest") == fixture["page_digest"]
        )
        if not checks["maintenance_preserved"]:
            check_details["maintenance_preserved"] = (
                "maintenance integrity or preserved digest check failed"
            )

        breakdown = None
        if engine in SQLITE_LAYOUTS:
            dbstat, _ = step("dbstat", "dbstat", layout=str(layout_dir))
            breakdown = dbstat.get("breakdown")
        inventory = inventory_layout(layout_dir)
        storage = build_storage_accounting(inventory, breakdown)
        layout_files = [
            {
                "path": entry["path"],
                "role": entry["role"],
                "bytes": entry["bytes"],
                "sha256": entry["sha256"],
            }
            for entry in inventory["files"]
        ]
        if ingest_ok is False:
            raise EngineOpError("ingest did not produce the expected fixture summary")
        report = {
            "schema": ENGINE_SCHEMA,
            "engine": engine,
            "status": "ok",
            "reason": None,
            "benchmarked": True,
            "fixture": _fixture_summary(fixture),
            "storage": storage,
            "measurements_ms": measurements,
            "checks": checks,
            "check_details": check_details,
            "fresh_processes": processes,
            "versions": versions,
            "layout_files": layout_files,
            "production_ready": production_ready,
            "production_reason": production_reason,
            "unsupported_capabilities": unsupported_capabilities,
            "scope": scope,
            "artifact_hashes": {
                "script_sha256": _script_sha256(),
                "fixture_digest": fixture["fixture_digest"],
                "logical_digest": fixture["logical_digest"],
                "page_digest": fixture["page_digest"],
            },
            "_layout_dir": str(layout_dir),
        }
        return apply_parity(
            report, fixture["fixture_digest"], fixture["logical_digest"]
        )
    except Exception as error:
        storage = None
        layout_files = []
        if layout_dir.exists():
            try:
                inventory = inventory_layout(layout_dir)
                storage = build_storage_accounting(inventory)
                layout_files = [
                    {
                        "path": entry["path"],
                        "role": entry["role"],
                        "bytes": entry["bytes"],
                        "sha256": entry["sha256"],
                    }
                    for entry in inventory["files"]
                ]
            except Exception:
                storage = None
        return _error_report(
            engine, fixture, f"{type(error).__name__}: {error}",
            measurements=measurements, checks=checks,
            check_details=check_details, processes=processes,
            versions=versions, production_ready=False,
            production_reason=production_reason, scope=scope,
            layout_files=layout_files, storage=storage,
        )


def _strip_private(value):
    if isinstance(value, dict):
        return {
            key: _strip_private(item)
            for key, item in value.items()
            if not str(key).startswith("_")
        }
    if isinstance(value, list):
        return [_strip_private(item) for item in value]
    return value


def _platform_info():
    return {
        "system": platform.system(),
        "release": platform.release(),
        "machine": platform.machine(),
        "python": platform.python_version(),
        "sqlite": sqlite3.sqlite_version,
        "script_sha256": _script_sha256(),
    }


def _supported_fixtures():
    return sorted(
        name for name, profile in fixtures.FIXTURES.items()
        if profile.mode in ("usage", "tool-heavy", "long-id")
    )


def main(argv=None):
    if argv is None:
        argv = sys.argv[1:]
    if argv and argv[0] == "--worker":
        return _worker_main(list(argv[1:]))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--fixture", choices=_supported_fixtures(), default="standard-smoke",
        help="deterministic synthetic fixture profile",
    )
    parser.add_argument(
        "--seed", type=int, default=fixtures.SEED,
        help="unsigned 32-bit fixture seed (default: 35035)",
    )
    parser.add_argument(
        "--samples", type=int, default=DEFAULT_SAMPLES,
        help="deterministic sample rows for random lookup",
    )
    parser.add_argument(
        "--work-dir", type=Path, default=None,
        help="new or empty disposable work directory (default: temporary dir)",
    )
    parser.add_argument(
        "--output", type=Path, default=None,
        help="optional path for JSON report (synthetic results only)",
    )
    parser.add_argument(
        "--pretty", action="store_true", help="pretty-print JSON output",
    )
    parser.add_argument(
        "--dolt", default=None,
        help="optional explicit Dolt executable for separate assessment",
    )
    parser.add_argument(
        "--redb-tool", default=None,
        help="optional explicit redb benchmark tool path",
    )
    parser.add_argument(
        "--timeout", type=float, default=WORKER_TIMEOUT_SECONDS,
        help="per-fresh-process timeout in seconds",
    )
    args = parser.parse_args(argv)
    if not 0 <= args.seed < 2**32:
        parser.error("--seed must be an unsigned 32-bit integer")
    if args.samples < 1 or args.samples > 10000:
        parser.error("--samples must be between 1 and 10000")
    if not (math.isfinite(args.timeout) and args.timeout > 0):
        parser.error("--timeout must be a positive finite number")
    work_root = None
    temporary = None
    if args.work_dir is not None:
        work_root = args.work_dir
        if os.path.lexists(work_root):
            if work_root.is_symlink() or not work_root.is_dir():
                parser.error("--work-dir is not a regular directory")
            if any(work_root.iterdir()):
                parser.error("--work-dir must be new or empty")
        else:
            try:
                work_root.mkdir(parents=True)
            except OSError as error:
                parser.error(f"--work-dir could not be created: {error}")
    else:
        root = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
        temporary = tempfile.TemporaryDirectory(
            prefix="agenturm-storage-v2-compare-", dir=root
        )
        work_root = Path(temporary.name)
    try:
        fixture = build_fixture(args.fixture, args.seed)
        reports = []
        for engine in ENGINE_NAMES:
            report = run_engine(
                engine, fixture, work_root / engine,
                expected_fixture_digest=fixture["fixture_digest"],
                redb_tool=args.redb_tool,
                samples=args.samples,
                timeout=args.timeout,
            )
            reports.append(_strip_private(report))
        comparison = compare_reports(
            reports, fixture["fixture_digest"], fixture["logical_digest"]
        )
        result = {
            "schema": SCHEMA,
            "scope": {
                "kind": "deterministic synthetic storage comparison (A05)",
                "private_content": False,
                "network_required": False,
                "workload": (
                    "configured adapter-protocol observation fixture "
                    f"{fixture['name']} seed {fixture['seed']}"
                ),
                "operations": list(REQUIRED_MEASUREMENTS),
                "parity_checks": list(REQUIRED_PARITY_CHECKS),
                "measurement_method": (
                    "each operation runs in a fresh child Python process; parent "
                    "wall-clock milliseconds include interpreter startup; one run "
                    "per operation, not a statistical distribution"
                ),
                "limitations": [
                    "synthetic fixture only; no operator database or provider files",
                    "fresh-process wall time includes interpreter startup overhead",
                    "single measurement per operation; repeat externally for distributions",
                    "compact SQLite, SQLite+Zstd blocks and DuckDB/Parquet are benchmark-only prototypes",
                    "redb and Dolt are unsupported when no executable/module is available; null is never zero",
                    "DuckDB/Parquet concurrent writer is not transactional and fails that parity check intentionally",
                ],
            },
            "platform": _platform_info(),
            "fixture": _fixture_summary(fixture),
            "engines": reports,
            "comparison": comparison,
            "recommendation": comparison["recommendation"],
            "dolt": assess_dolt(args.dolt),
        }
        text = json.dumps(
            result, sort_keys=True, allow_nan=False,
            indent=2 if args.pretty else None,
            separators=None if args.pretty else (",", ":"),
        )
        if args.output is not None:
            args.output.parent.mkdir(parents=True, exist_ok=True)
            args.output.write_text(text + "\n", encoding="utf-8")
        print(text)
        return 1 if any(report.get("status") == "error" for report in reports) else 0
    finally:
        if temporary is not None:
            temporary.cleanup()


if __name__ == "__main__":
    sys.exit(main())
