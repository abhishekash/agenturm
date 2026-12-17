#!/usr/bin/env python3
"""Qualify the frozen Storage V2 baseline and proposed storage design (A06).

The script produces metadata-only JSON. It validates a frozen source SHA/tree,
platform provenance (including a distinct native Apple Silicon proof), exercises
all seven A01 fixture families through the deterministic expected projection or
emits a bounded CI smoke proxy report, records A05 comparison evidence with its
limitations, and evaluates the qualification gate. It never reads operator or
provider files, never uses the network, and never writes Beads.
"""

import argparse
import copy
import datetime as dt
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import sqlite3
import stat
import subprocess
import sys

sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import storage_v2_fixtures as a01_fixtures  # noqa: E402
from storage_v2 import expected as a01_expected, source as a01_source  # noqa: E402

SCHEMA = "agenturm-storage-v2-baseline/1"
SCHEMA_VERSION = 1
PROVENANCE_SCHEMA = "agenturm-storage-v2-baseline-provenance/1"
FIXTURE_REPORT_SCHEMA = "agenturm-storage-v2-fixture-report/1"
GATE_SCHEMA = "agenturm-storage-v2-qualification-gate/1"
DEFAULT_SEED = 35035
FROZEN_BASE_SHA = "4898aa107708ccbde590e810ddee3940c84861fa"
FROZEN_BASE_TREE = "3922e8a788232672cc55d3c328178d76c39d4863"
FAMILY_ORDER = (
    "tiny",
    "standard",
    "large",
    "tool-heavy",
    "telemetry-heavy",
    "payload-heavy",
    "long-id",
)
SMOKE_FAMILY_ORDER = tuple(f"{family}-smoke" for family in FAMILY_ORDER)
DESIGN_ID = "sqlite-compact-in-store-zstd-blocks"
DESIGN_NAME = "compact SQLite with in-store Zstd blocks"
REQUIRED_BINARIES = ("agenturm", "agenturm-plugin-host")
MAX_EVIDENCE_FILE_BYTES = 4 * 1024 * 1024
MAX_PROVENANCE_FILE_BYTES = 1024 * 1024
MAX_TEXT_LENGTH = 1024

HEX40 = re.compile(r"^[0-9a-f]{40}$")
HEX64 = re.compile(r"^[0-9a-f]{64}$")


def _expectation(
    family,
    mode,
    digest,
    *,
    producer_records,
    observations,
    distinct_scoped_events,
    corrections,
    sessions,
    by_kind,
    tool_turns=0,
    payload_items=0,
    payload_rows=0,
    payload_bytes=0,
    scoped_workers=0,
    adjacent_timestamp_ties,
    long_event_id_bytes=None,
    long_session_id_bytes=None,
):
    return {
        "family": family,
        "fixture": family,
        "mode": mode,
        "seed": DEFAULT_SEED,
        "logical_sha256": digest,
        "counts": {
            "producer_records": producer_records,
            "observations": observations,
            "distinct_scoped_events": distinct_scoped_events,
            "corrections": corrections,
            "sessions": sessions,
            "sources": 2,
            "by_kind": dict(by_kind),
            "tool_turns": tool_turns,
            "payload_items": payload_items,
            "payload_rows": payload_rows,
            "payload_bytes": payload_bytes,
        },
        "coverage": {
            "shared_session_ids": sessions // 2,
            "revised_records": corrections,
            "scoped_workers": scoped_workers,
            "adjacent_timestamp_ties": adjacent_timestamp_ties,
            "long_event_id_bytes": long_event_id_bytes,
            "long_session_id_bytes": long_session_id_bytes,
        },
    }


FULL_FIXTURES = {
    item["family"]: item
    for item in (
        _expectation(
            "tiny", "usage",
            "6e4e00c08e2ec32788b8a605dc8f1cb2f804389ec399f8bd636c9a351f874ea2",
            producer_records=1000, observations=1000, distinct_scoped_events=998,
            corrections=2, sessions=10, by_kind={"usage": 1000},
            scoped_workers=30, adjacent_timestamp_ties=750,
        ),
        _expectation(
            "standard", "usage",
            "6dff434cc11573f83ac8b471ac42819eb0ce3b147f250eba45a96b6703be29e5",
            producer_records=20000, observations=20000, distinct_scoped_events=19924,
            corrections=76, sessions=200, by_kind={"usage": 20000},
            scoped_workers=150, adjacent_timestamp_ties=15000,
        ),
        _expectation(
            "large", "usage",
            "0efa9ed8eae8981395fd1b69ac00cb0817614c679667a9a817940a46da4d29a2",
            producer_records=1000000, observations=1000000,
            distinct_scoped_events=996110, corrections=3890, sessions=2000,
            by_kind={"usage": 1000000}, scoped_workers=1500,
            adjacent_timestamp_ties=750000,
        ),
        _expectation(
            "tool-heavy", "tool-heavy",
            "dcc4c3f5c2007dc2bcb97f2fcc932023d751c0092ddbf691a64cc09df58c1f37",
            producer_records=20000, observations=20000, distinct_scoped_events=20000,
            corrections=0, sessions=200, by_kind={"tool": 20000}, tool_turns=10000,
            scoped_workers=150, adjacent_timestamp_ties=17500,
        ),
        _expectation(
            "telemetry-heavy", "telemetry-heavy",
            "84227835e1f6ac5db3ab0053f0b406da82816abe45e458b1ebb96cba0bce9b7c",
            producer_records=100000, observations=150000,
            distinct_scoped_events=150000, corrections=0, sessions=200,
            by_kind={"metric_point": 50000, "trace_span": 50000,
                     "trace_span_summary": 50000},
            scoped_workers=0, adjacent_timestamp_ties=87500,
        ),
        _expectation(
            "payload-heavy", "payload-heavy",
            "fa30a2e16b36c8df635115907da2e693de503fe5354dfb3c5e30fc3121dc45ae",
            producer_records=4000, observations=8000, distinct_scoped_events=8000,
            corrections=0, sessions=200,
            by_kind={"trace_span": 4000, "trace_span_summary": 4000},
            payload_items=2000, payload_rows=4000, payload_bytes=16384000,
            scoped_workers=0, adjacent_timestamp_ties=7000,
        ),
        _expectation(
            "long-id", "long-id",
            "98612220c8564644da558516ed0f2ed7ae3fed9d60622d7c673133311d20e19e",
            producer_records=20000, observations=20000, distinct_scoped_events=20000,
            corrections=0, sessions=200, by_kind={"usage": 20000},
            scoped_workers=150, adjacent_timestamp_ties=15000,
            long_event_id_bytes=255, long_session_id_bytes=511,
        ),
    )
}

SMOKE_FIXTURES = {
    item["family"]: item
    for item in (
        _expectation(
            "tiny-smoke", "usage",
            "4fba373a93ce8bdb43f57395079fede2fdd07e4e6301d53b0877c02b2ad9bc40",
            producer_records=20, observations=20, distinct_scoped_events=20,
            corrections=0, sessions=4, by_kind={"usage": 20},
            scoped_workers=6, adjacent_timestamp_ties=14,
        ),
        _expectation(
            "standard-smoke", "usage",
            "91d0879a870f9b329cc73e180bfbedbf181e976fc7177d4fe06de9980e173e33",
            producer_records=520, observations=520, distinct_scoped_events=518,
            corrections=2, sessions=4, by_kind={"usage": 520},
            scoped_workers=6, adjacent_timestamp_ties=390,
        ),
        _expectation(
            "large-smoke", "usage",
            "485083d3480505869f655d7331e249bb6cecaa3eef1e290ee29a421c8acbbb62",
            producer_records=1032, observations=1032, distinct_scoped_events=1028,
            corrections=4, sessions=8, by_kind={"usage": 1032},
            scoped_workers=6, adjacent_timestamp_ties=774,
        ),
        _expectation(
            "tool-heavy-smoke", "tool-heavy",
            "f6404dab475cae722076b523db27124dfc496a9d0d8f4f56db1dd31a2f8d9858",
            producer_records=532, observations=532, distinct_scoped_events=532,
            corrections=0, sessions=4, by_kind={"tool": 532}, tool_turns=266,
            scoped_workers=6, adjacent_timestamp_ties=464,
        ),
        _expectation(
            "telemetry-heavy-smoke", "telemetry-heavy",
            "624b17c44a31af842c0ab478588bfd924b56fefff447380dbbb9a31ec51fc387",
            producer_records=40, observations=60, distinct_scoped_events=60,
            corrections=0, sessions=4,
            by_kind={"metric_point": 20, "trace_span": 20, "trace_span_summary": 20},
            scoped_workers=0, adjacent_timestamp_ties=34,
        ),
        _expectation(
            "payload-heavy-smoke", "payload-heavy",
            "8aba3528a167537c6909e61995c839d6a2620e465030b1118d1bce4f14d00173",
            producer_records=40, observations=80, distinct_scoped_events=80,
            corrections=0, sessions=4,
            by_kind={"trace_span": 40, "trace_span_summary": 40},
            payload_items=20, payload_rows=40, payload_bytes=163840,
            scoped_workers=0, adjacent_timestamp_ties=70,
        ),
        _expectation(
            "long-id-smoke", "long-id",
            "d6debfda884f9bfc15d4ad06f8a61c604f75851658683b8e1814f9250464c568",
            producer_records=518, observations=518, distinct_scoped_events=518,
            corrections=0, sessions=4, by_kind={"usage": 518},
            scoped_workers=6, adjacent_timestamp_ties=388,
            long_event_id_bytes=255, long_session_id_bytes=511,
        ),
    )
}

FIXTURE_SETS = {
    "full": (FAMILY_ORDER, FULL_FIXTURES),
    "smoke": (SMOKE_FAMILY_ORDER, SMOKE_FIXTURES),
}

A01_EVIDENCE = {
    "ticket": "agenturm-acy.1.1",
    "commit": "ded7f71c47e08e75f7f53c6e517435bd3702c8b9",
    "paths": (
        "scripts/storage_v2_fixtures.py",
        "scripts/storage_v2/expected.py",
        "scripts/storage_v2/source.py",
        "scripts/storage_v2/workspace.py",
    ),
    "tests": (
        "v2_a01_repeat",
        "v2_a01_scope",
        "v2_a01_safety",
        "v2_a01_counts",
    ),
    "file_sha256": {
        "scripts/storage_v2_fixtures.py":
            "c446ae12b5ad9101a9b89ffb400a89171d36a7b49764f8db65914ce18ed6d68f",
        "scripts/storage_v2/expected.py":
            "91dda8f0beda01ffb564258168e473996edc694d2de2336184d3a621b39c85de",
        "scripts/storage_v2/source.py":
            "35c025270cfda69c404ff633fdd4862d149a35995cb88fd88d01930ad3f40fca",
        "scripts/storage_v2/workspace.py":
            "80fe0657b47f7505e9e907f74d5a1ca45e69cf970e61bc83d7c9af207e0f5f7d",
    },
}

A03_EVIDENCE = {
    "ticket": "agenturm-acy.1.3",
    "commit": "5ed31bbd0335bfbc0b01a4f6cceb1af3051e815f",
    "paths": (
        "crates/storage/agenturm-store/tests/v2_equivalence.rs",
        "crates/storage/agenturm-store/tests/v2_equivalence/fixture.rs",
        "crates/storage/agenturm-store/tests/v2_equivalence/oracle.rs",
    ),
    "tests": (
        "v2_a03_identical_equivalent_stores_match_with_different_batch_boundaries",
        "v2_a03_negative_missing_duplicate_and_swapped_rows_are_rejected",
        "v2_a03_scope_unauthorized_sources_and_workerless_results_never_leak",
        "v2_a03_revision_old_snapshot_sees_pre_correction_and_current_sees_correction",
        "v2_a03_unknown_incomplete_usage_cannot_equal_zero",
    ),
    "file_sha256": {
        "crates/storage/agenturm-store/tests/v2_equivalence.rs":
            "957621aaf42f3b68747f9a5b43b200e2cbef6383a39ebed529bafd216abc9361",
        "crates/storage/agenturm-store/tests/v2_equivalence/fixture.rs":
            "0e7d0e85d6303c98375e936f878145944937b0c12630c21573a15b487c718d95",
        "crates/storage/agenturm-store/tests/v2_equivalence/oracle.rs":
            "52b4677a8afacf345499b00156c252f54fa9270752396f97c0e1e9df44798ed2",
    },
}

A04_EVIDENCE = {
    "ticket": "agenturm-acy.1.4",
    "commit": "d37a25a55f95f6a690753a808600736767118858",
    "paths": (
        "crates/storage/agenturm-store/src/v2_fault_tests.rs",
        "crates/storage/agenturm-store/src/lib.rs",
    ),
    "tests": (
        "v2_a04_precommit_kill_preserves_checkpoint_without_partial_rows",
        "v2_a04_postcommit_kill_replays_exactly_once",
        "v2_a04_failed_commit_rolls_back_cursor_receipt_and_rows",
        "v2_a04_full_failed_write_advances_neither_cursor_nor_receipt",
        "v2_a04_reader_sees_consistent_old_or_new_snapshot",
        "v2_a04_lease_refuses_competing_writer_and_restart_succeeds",
        "v2_a04_maintenance_cancellation_preserves_committed_state",
    ),
    "file_sha256": {
        "crates/storage/agenturm-store/src/v2_fault_tests.rs":
            "448a4678b4910208d0c97b075af9928e73c4b96621ee58b695907ab4110677b4",
    },
}

A05_EVIDENCE = {
    "ticket": "agenturm-acy.1.5",
    "commit": "e9104354ddc5c126b137efe87885271733107515",
    "study_base_sha": "5ed31bbd0335bfbc0b01a4f6cceb1af3051e815f",
    "paths": (
        "docs/reviews/v2-engine-comparison.md",
        "docs/reviews/v2-engine-comparison.html",
        "scripts/storage_v2_compare.py",
    ),
    "file_sha256": {
        "docs/reviews/v2-engine-comparison.md":
            "783bd746540a7c6df44b836830d910e9a09ecde3e023c1db1143599a2833f6e0",
        "docs/reviews/v2-engine-comparison.html":
            "e946c60d4b28df4d0d4f0cebe6f233dd826cbd82dd41c2cd83677649831dceb1",
        "scripts/storage_v2_compare.py":
            "514d2a9191c9d998286e6b47a3bdfd25fa0908fb56ea1b587fd6176eb71cb5d1",
    },
}

A05_REFERENCE = {
    "fixture": {
        "name": "standard-smoke",
        "seed": DEFAULT_SEED,
        "fixture_digest":
            "c0d986708fce4d76e1c597d6a8576899c03ad4665cdf6a75207e6d6c57c3b3cf",
        "logical_digest":
            "50957a9d109fcb83f4669b021267dc02437fc18d815611caf735b7c3ebfe8f33",
        "page_digest":
            "2ccefd5cd26b620d20576e4e7ebf4ad6ae2adc6005b20cced5403a884acd32d3",
        "row_count": 520,
        "batch_count": 10,
    },
    "engines": {
        "sqlite-current": {
            "status": "ok",
            "classification": "equivalent",
            "production_ready": True,
            "counted_bytes": 446464,
            "main_bytes": 413696,
            "wal_bytes": 0,
            "shm_bytes": 32768,
            "dbstat": {
                "tables": 184320,
                "indexes": 188416,
                "compressed_blocks": 0,
                "locators": 0,
                "replay": 16384,
                "auxiliary": 24576,
                "other": 0,
            },
            "parity_checks_all_true": True,
            "measurements_ms": {
                "ingest": 416.682, "random_lookup": 229.345,
                "page_order": 237.273, "concurrent_reader": 264.057,
                "backup": 279.232, "maintenance": 289.944,
            },
        },
        "sqlite-compact": {
            "status": "ok",
            "classification": "exploratory",
            "production_ready": False,
            "counted_bytes": 344064,
            "main_bytes": 311296,
            "wal_bytes": 0,
            "shm_bytes": 32768,
            "dbstat": {
                "tables": 135168,
                "indexes": 122880,
                "compressed_blocks": 0,
                "locators": 0,
                "replay": 16384,
                "auxiliary": 36864,
                "other": 0,
            },
            "parity_checks_all_true": True,
            "measurements_ms": {
                "ingest": 496.131, "random_lookup": 254.782,
                "page_order": 240.508, "concurrent_reader": 269.529,
                "backup": 408.121, "maintenance": 286.893,
            },
        },
        "sqlite-zstd-blocks": {
            "status": "ok",
            "classification": "exploratory",
            "production_ready": False,
            "counted_bytes": 225280,
            "main_bytes": 192512,
            "wal_bytes": 0,
            "shm_bytes": 32768,
            "dbstat": {
                "tables": 16384,
                "indexes": 28672,
                "compressed_blocks": 36864,
                "locators": 69632,
                "replay": 16384,
                "auxiliary": 24576,
                "other": 0,
            },
            "parity_checks_all_true": True,
            "measurements_ms": {
                "ingest": 1393.707, "random_lookup": 238.703,
                "page_order": 236.245, "concurrent_reader": 240.187,
                "backup": 265.207, "maintenance": 290.538,
            },
        },
        "duckdb-parquet": {
            "status": "unsupported-default-environment",
            "default_counted_bytes": None,
            "optional_measured_bytes": 45033,
            "optional_classification": "non_equivalent",
            "optional_parity_concurrent_reader": False,
            "optional_measurements_ms": {
                "ingest": 1435.398, "random_lookup": 508.353,
                "page_order": 435.256, "concurrent_reader": 399.224,
                "backup": 359.859, "maintenance": 481.179,
            },
        },
        "redb": {
            "status": "unsupported",
            "counted_bytes": None,
        },
        "dolt": {
            "status": "not_benchmarked",
            "benchmarked": False,
        },
    },
    "limitations": (
        "standard-smoke synthetic fixture only (520 retained observations, seed 35035)",
        "one bounded fresh-process sample per operation on one Linux x86_64 host; includes Python startup and is not a statistical distribution",
        "A05 reported materially different ingest timings on a repeat run, so timings are not used to rank engines",
        "compact SQLite and SQLite+Zstd blocks are benchmark-only prototypes; no production schema, migration, crash recovery, retention, or cross-platform qualification",
        "A05 measured compact and Zstd-block prototypes separately; the combined compact+in-store-Zstd design is not directly measured",
        "redb and Dolt are unsupported/unmeasured and reported null, never zero; optional DuckDB/Parquet lacks transactional concurrent-reader parity",
    ),
}


# ---------------------------------------------------------------------------
# Provenance qualification


def _valid_text(value, limit=MAX_TEXT_LENGTH):
    return isinstance(value, str) and 0 < len(value) <= limit and value.strip() != ""


def _valid_timestamp(value):
    if not _valid_text(value, 64) or "T" not in value:
        return False
    try:
        parsed = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return False
    return parsed.tzinfo is not None


def _utc_now():
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def platform_role_for(os_system, arch):
    """Derive the platform role strictly from OS and architecture."""
    if os_system == "Linux" and arch == "x86_64":
        return "linux-reference"
    if os_system == "Darwin" and arch == "arm64":
        return "native-apple-silicon"
    return None


def _read_bounded_text(path, limit):
    try:
        with open(path, "rb") as stream:
            raw = stream.read(limit + 1)
    except OSError:
        return None
    if len(raw) > limit:
        raw = raw[:limit]
    try:
        return raw.decode("utf-8", errors="replace")
    except Exception:
        return None


def _local_cpu_model(system):
    if system == "Linux":
        text = _read_bounded_text("/proc/cpuinfo", 64 * 1024) or ""
        for line in text.splitlines():
            if line.lower().startswith("model name") and ":" in line:
                value = line.split(":", 1)[1].strip()
                if value:
                    return value[:MAX_TEXT_LENGTH]
    elif system == "Darwin":
        executable = shutil.which("sysctl")
        if executable:
            try:
                result = subprocess.run(
                    [executable, "-n", "machdep.cpu.brand_string"],
                    capture_output=True, text=True, timeout=5, check=False,
                )
                value = (result.stdout or "").strip()
                if result.returncode == 0 and value:
                    return value[:MAX_TEXT_LENGTH]
            except (OSError, subprocess.SubprocessError):
                pass
    value = platform.processor() or ""
    return value[:MAX_TEXT_LENGTH] or None


def _local_ram_bytes(system):
    try:
        page_size = os.sysconf("SC_PAGE_SIZE")
        pages = os.sysconf("SC_PHYS_PAGES")
        if (
            isinstance(page_size, int)
            and isinstance(pages, int)
            and page_size > 0
            and pages > 0
        ):
            total = page_size * pages
            if 0 < total <= (1 << 63) - 1:
                return int(total)
    except (AttributeError, OSError, ValueError):
        pass
    if system == "Linux":
        text = _read_bounded_text("/proc/meminfo", 16 * 1024) or ""
        for line in text.splitlines():
            if line.startswith("MemTotal:") and ":" in line:
                parts = line.split(":", 1)[1].strip().split()
                if parts and parts[0].isdigit() and len(parts) > 1 and parts[1].lower() == "kb":
                    total = int(parts[0]) * 1024
                    if 0 < total <= (1 << 63) - 1:
                        return total
    return None


def _tool_version(name):
    executable = shutil.which(name)
    if not executable:
        return None
    try:
        result = subprocess.run(
            [executable, "--version"],
            capture_output=True, text=True, timeout=5, check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if result.returncode != 0:
        return None
    first_line = (result.stdout or "").splitlines()
    if not first_line:
        return None
    return first_line[0].strip()[:MAX_TEXT_LENGTH] or None


def _sha256_file(path):
    digest = hashlib.sha256()
    total = 0
    with open(path, "rb") as stream:
        while True:
            chunk = stream.read(1024 * 1024)
            if not chunk:
                break
            total += len(chunk)
            digest.update(chunk)
    return digest.hexdigest(), total


def hash_required_binaries(binary_dir):
    """Hash the two release binaries needed by A01 without hashing arbitrary trees."""
    directory = Path(binary_dir)
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError("--binary-dir must be a regular directory")
    binaries = []
    for name in REQUIRED_BINARIES:
        path = directory / name
        try:
            info = os.lstat(path)
        except OSError as error:
            raise ValueError(f"--binary-dir is missing {name}") from error
        if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
            raise ValueError(f"--binary-dir entry {name} must be a regular file")
        if not os.access(path, os.X_OK):
            raise ValueError(f"--binary-dir entry {name} must be executable")
        digest, size = _sha256_file(path)
        binaries.append({
            "name": name,
            "sha256": digest,
            "bytes": size,
        })
    return binaries


def collect_local_platform(
    *,
    binary_dir=None,
    source_sha=None,
    generated_at=None,
    build_command=None,
):
    system = platform.system()
    release = platform.release()
    arch = platform.machine()
    role = platform_role_for(system, arch)
    timestamp = generated_at or _utc_now()
    target_triples = {
        ("Linux", "x86_64"): "x86_64-unknown-linux-gnu",
        ("Darwin", "arm64"): "aarch64-apple-darwin",
    }
    flags = {
        "profile": "release",
        "cargo_flags": ["--locked"],
        "rustflags": os.environ.get("RUSTFLAGS", ""),
        "target_triple": target_triples.get((system, arch)),
        "build_command": build_command if _valid_text(build_command, 512) else None,
    }
    return {
        "role": role or "unsupported-platform",
        "os": {"system": system, "release": release},
        "arch": arch,
        "cpu": _local_cpu_model(system),
        "ram_bytes": _local_ram_bytes(system),
        "compiler": {
            "rustc": _tool_version("rustc"),
            "cargo": _tool_version("cargo"),
        },
        "flags": flags,
        "binaries": hash_required_binaries(binary_dir) if binary_dir is not None else [],
        "python": platform.python_version(),
        "sqlite": sqlite3.sqlite_version,
        "generated_at": timestamp,
    }


def build_local_provenance(
    *,
    source_sha,
    tree_sha,
    seed=DEFAULT_SEED,
    binary_dir=None,
    generated_at=None,
    build_command=None,
    command=None,
):
    timestamp = generated_at or _utc_now()
    platform_record = collect_local_platform(
        binary_dir=binary_dir,
        source_sha=source_sha,
        generated_at=timestamp,
        build_command=build_command,
    )
    provenance = {
        "schema": PROVENANCE_SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "generated_at": timestamp,
        "seed": seed,
        "source": {"sha": source_sha, "tree": tree_sha},
        "platforms": [platform_record],
    }
    if platform_record["os"]["system"] == "Darwin" and platform_record["arch"] == "arm64":
        provenance["native_apple_silicon_proof"] = {
            "source_sha": source_sha,
            "os_system": "Darwin",
            "os_release": platform_record["os"]["release"],
            "arch": "arm64",
            "chip": platform_record["cpu"],
            "collected_at": timestamp,
            "command": command or (
                "python3 scripts/storage_v2_baseline.py --emit-provenance "
                f"--source-sha {source_sha}"
            ),
        }
    return provenance


def merge_provenance_records(records):
    if not records:
        raise ValueError("at least one provenance record is required")
    first = records[0]
    if not isinstance(first, dict):
        raise ValueError("provenance record is not a JSON object")
    for record in records[1:]:
        if not isinstance(record, dict):
            raise ValueError("provenance record is not a JSON object")
        for key in ("schema", "schema_version", "seed", "source"):
            if record.get(key) != first.get(key):
                raise ValueError(f"provenance records disagree on {key}")
    platforms = []
    seen_platforms = set()
    proof = None
    for record in records:
        for item in record.get("platforms") or []:
            key = json.dumps(item, sort_keys=True, separators=(",", ":"))
            if key not in seen_platforms:
                seen_platforms.add(key)
                platforms.append(copy.deepcopy(item))
        if proof is None and isinstance(record.get("native_apple_silicon_proof"), dict):
            proof = copy.deepcopy(record["native_apple_silicon_proof"])
    generated_values = [
        record.get("generated_at") for record in records
        if isinstance(record.get("generated_at"), str)
    ]
    merged = {
        "schema": first.get("schema"),
        "schema_version": first.get("schema_version"),
        "generated_at": max(generated_values) if generated_values else None,
        "seed": first.get("seed"),
        "source": copy.deepcopy(first.get("source")),
        "platforms": platforms,
    }
    if proof is not None:
        merged["native_apple_silicon_proof"] = proof
    return merged


def _load_provenance_file(path):
    try:
        info = os.lstat(path)
    except OSError as error:
        raise ValueError("provenance file could not be inspected") from error
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise ValueError("provenance file is not a regular file")
    if info.st_size > MAX_PROVENANCE_FILE_BYTES:
        raise ValueError("provenance file exceeds the size limit")
    try:
        raw = Path(path).read_bytes()
    except OSError as error:
        raise ValueError("provenance file could not be read") from error
    if len(raw) > MAX_PROVENANCE_FILE_BYTES:
        raise ValueError("provenance file exceeds the size limit")
    try:
        value = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError, RecursionError, OverflowError) as error:
        raise ValueError("provenance file is not valid JSON") from error
    if not isinstance(value, dict):
        raise ValueError("provenance file is not a JSON object")
    return value


def load_provenance_files(paths):
    return merge_provenance_records([_load_provenance_file(path) for path in paths])


def validate_provenance(
    provenance,
    *,
    expected_source_sha=None,
    expected_tree_sha=None,
):
    """Validate frozen-source and cross-platform provenance metadata.

    Missing required evidence is pending; contradictory or malformed evidence is
    invalid. A Linux platform can never satisfy the native Apple Silicon proof.
    """
    missing = []
    reasons = []

    def add_missing(message):
        if message not in missing:
            missing.append(message)

    def add_reason(message):
        if message not in reasons:
            reasons.append(message)

    def result(extra=None):
        if reasons:
            status = "invalid"
            qualified = False
        elif missing:
            status = "pending"
            qualified = False
        else:
            status = "qualified"
            qualified = True
        value = {
            "schema": PROVENANCE_SCHEMA,
            "schema_version": SCHEMA_VERSION,
            "qualified": qualified,
            "status": status,
            "missing": list(missing),
            "reasons": list(reasons),
            "expected_source_sha": expected_source_sha,
            "expected_tree_sha": expected_tree_sha,
        }
        if extra:
            value.update(extra)
        return value

    if not isinstance(provenance, dict):
        add_reason("provenance metadata is not a JSON object")
        return result()

    if provenance.get("schema") != PROVENANCE_SCHEMA:
        add_reason(f"provenance schema must be {PROVENANCE_SCHEMA}")
    version = provenance.get("schema_version")
    if isinstance(version, bool) or not isinstance(version, int):
        if version is None:
            add_missing("schema_version")
        else:
            add_reason("provenance schema_version must be integer 1")
    elif version != SCHEMA_VERSION:
        add_reason("provenance schema_version is not supported")

    generated_at = provenance.get("generated_at")
    if generated_at is None:
        add_missing("generated_at")
    elif not _valid_timestamp(generated_at):
        add_reason("generated_at is not an ISO-8601 timestamp with timezone")

    seed = provenance.get("seed")
    if seed is None:
        add_missing("seed")
    elif isinstance(seed, bool) or not isinstance(seed, int) or not 0 <= seed < 2**32:
        add_reason("seed must be an unsigned 32-bit integer")

    source_sha = None
    source_tree = None
    source = provenance.get("source")
    if not isinstance(source, dict):
        add_missing("source SHA and tree")
    else:
        sha = source.get("sha")
        if sha in (None, ""):
            add_missing("source SHA")
        elif not isinstance(sha, str) or not HEX40.fullmatch(sha):
            add_reason("source SHA must be a 40-character lowercase hex commit SHA")
        else:
            source_sha = sha
        tree = source.get("tree")
        if tree in (None, ""):
            add_missing("source tree SHA")
        elif not isinstance(tree, str) or not HEX40.fullmatch(tree):
            add_reason("source tree must be a 40-character lowercase hex tree SHA")
        else:
            source_tree = tree
    if expected_source_sha is not None:
        if not isinstance(expected_source_sha, str) or not HEX40.fullmatch(expected_source_sha):
            add_reason("expected frozen source SHA is malformed")
        elif source_sha is not None and source_sha != expected_source_sha:
            add_reason(
                "provenance source SHA does not match the frozen integrated source SHA"
            )
    if expected_tree_sha is not None:
        if not isinstance(expected_tree_sha, str) or not HEX40.fullmatch(expected_tree_sha):
            add_reason("expected frozen source tree SHA is malformed")
        elif source_tree is not None and source_tree != expected_tree_sha:
            add_reason(
                "provenance source tree does not match the frozen integrated tree"
            )

    roles_summary = {}
    roles_seen = set()
    platform_complete = {}
    native_platform_present = False
    platform_items = provenance.get("platforms")
    if not isinstance(platform_items, list) or not platform_items:
        add_missing("platforms provenance")
        platform_items = []

    for index, item in enumerate(platform_items):
        label = f"platform[{index}]"
        if not isinstance(item, dict):
            add_reason(f"{label} is not an object")
            continue
        role = item.get("role")
        if role is None or role == "":
            add_missing(f"platform role for {label}")
            role_label = label
        elif not _valid_text(role, 128):
            add_reason(f"{label} platform role is invalid")
            role_label = label
        else:
            role_label = role

        os_info = item.get("os")
        system = None
        release = None
        if not isinstance(os_info, dict):
            add_missing(f"OS metadata for {role_label}")
        else:
            system = os_info.get("system")
            release = os_info.get("release")
            if not _valid_text(system, 128):
                add_missing(f"OS system for {role_label}")
                system = None
            if not _valid_text(release, 256):
                add_missing(f"OS release for {role_label}")
                release = None
        arch = item.get("arch")
        if not _valid_text(arch, 64):
            add_missing(f"architecture for {role_label}")
            arch = None

        derived_role = platform_role_for(system, arch) if system and arch else None
        if system and arch:
            if (
                role == "native-apple-silicon"
                and (system != "Darwin" or arch != "arm64")
            ):
                add_reason(
                    f"{role!r} platform role requires Darwin/arm64; "
                    f"{system}/{arch} cannot be labeled native Apple Silicon"
                )
            elif derived_role is not None and isinstance(role, str) and role and role != derived_role:
                add_reason(
                    f"platform role {role!r} does not match {system}/{arch} "
                    f"(derived {derived_role!r})"
                )
            elif derived_role is None and role not in (None, ""):
                add_reason(
                    f"unsupported platform OS/arch {system}/{arch} for role {role!r}"
                )
            if derived_role is not None:
                roles_seen.add(derived_role)
                if derived_role == "native-apple-silicon":
                    native_platform_present = True

        cpu = item.get("cpu")
        if cpu is None or cpu == "":
            add_missing(f"CPU metadata for {role_label}")
        elif not _valid_text(cpu, MAX_TEXT_LENGTH):
            add_reason(f"CPU metadata for {role_label} is invalid")

        ram_bytes = item.get("ram_bytes")
        if ram_bytes is None:
            add_missing(f"RAM bytes for {role_label}")
        elif (
            isinstance(ram_bytes, bool)
            or not isinstance(ram_bytes, int)
            or not 0 < ram_bytes <= (1 << 63) - 1
        ):
            add_reason(f"RAM bytes for {role_label} is invalid")

        compiler = item.get("compiler")
        if not isinstance(compiler, dict):
            add_missing(f"compiler metadata for {role_label}")
        else:
            for tool in ("rustc", "cargo"):
                if not _valid_text(compiler.get(tool), MAX_TEXT_LENGTH):
                    add_missing(f"compiler {tool} version for {role_label}")

        flags = item.get("flags")
        if not isinstance(flags, dict):
            add_missing(f"build flags for {role_label}")
        else:
            if not _valid_text(flags.get("profile"), 64):
                add_missing(f"build profile flag for {role_label}")
            cargo_flags = flags.get("cargo_flags")
            if not isinstance(cargo_flags, list) or any(
                not isinstance(flag, str) or len(flag) > 256 for flag in cargo_flags
            ):
                add_missing(f"cargo flags for {role_label}")
            rustflags = flags.get("rustflags", "")
            if not isinstance(rustflags, str) or len(rustflags) > 2048:
                add_reason(f"rustflags for {role_label} is invalid")

        binaries = item.get("binaries")
        binary_hashes = {}
        binary_problem = False
        if not isinstance(binaries, list):
            add_missing(f"binary hashes for {role_label}")
        elif not binaries:
            add_missing(f"binary hashes for {role_label}")
        else:
            for binary_index, binary in enumerate(binaries):
                if not isinstance(binary, dict):
                    add_reason(
                        f"binary entry {binary_index} for {role_label} is not an object"
                    )
                    continue
                name = binary.get("name")
                if not _valid_text(name, 256):
                    add_reason(
                        f"binary name {binary_index} for {role_label} is invalid"
                    )
                    continue
                digest = binary.get("sha256")
                if digest in (None, ""):
                    add_missing(f"binary digest for {role_label}:{name}")
                    binary_problem = True
                elif (
                    not isinstance(digest, str)
                    or not HEX64.fullmatch(digest)
                ):
                    add_reason(
                        f"binary digest for {role_label}:{name} is not a SHA-256"
                    )
                    binary_problem = True
                else:
                    binary_hashes[name] = digest
                size = binary.get("bytes")
                if size is not None and (
                    isinstance(size, bool)
                    or not isinstance(size, int)
                    or size < 0
                ):
                    add_reason(f"binary byte size for {role_label}:{name} is invalid")
        for required_name in REQUIRED_BINARIES:
            if required_name not in binary_hashes:
                add_missing(f"binary digest for {role_label}:{required_name}")
                binary_problem = True

        complete = not (
            any(
                message.endswith(role_label) or f" {role_label}" in message
                for message in missing
            )
            or any(role_label in reason for reason in reasons)
        )
        platform_complete[role_label] = complete and not binary_problem
        roles_summary[role_label] = {
            "os_system": system,
            "os_release": release,
            "arch": arch,
            "cpu": cpu if isinstance(cpu, str) else None,
            "ram_bytes": ram_bytes if isinstance(ram_bytes, int) else None,
            "compiler": compiler if isinstance(compiler, dict) else None,
            "flags": flags if isinstance(flags, dict) else None,
            "binary_hashes": dict(sorted(binary_hashes.items())),
            "complete": platform_complete[role_label],
        }

    if "linux-reference" not in roles_seen:
        add_missing("linux-reference platform")
        platform_complete.setdefault("linux-reference", False)
    if "native-apple-silicon" not in roles_seen:
        add_missing("native Apple Silicon (Darwin/arm64) platform record")
        platform_complete.setdefault("native-apple-silicon", False)

    proof = provenance.get("native_apple_silicon_proof")
    native_proof_ok = True
    proof_summary = {
        "proven": False,
        "os_system": None,
        "arch": None,
        "chip": None,
        "source_sha_matches": False,
        "distinct_from_linux": False,
    }
    if not isinstance(proof, dict) or not proof:
        add_missing("native Apple Silicon (Darwin/arm64) proof")
        native_proof_ok = False
    else:
        p_os = proof.get("os_system")
        if p_os is None:
            add_missing("native_apple_silicon_proof.os_system")
            native_proof_ok = False
        elif p_os != "Darwin":
            add_reason(
                f"native Apple Silicon proof os_system must be Darwin, got {p_os!r}"
            )
            native_proof_ok = False
        p_arch = proof.get("arch")
        if p_arch is None:
            add_missing("native_apple_silicon_proof.arch")
            native_proof_ok = False
        elif p_arch != "arm64":
            add_reason(
                f"native Apple Silicon proof arch must be arm64, got {p_arch!r}"
            )
            native_proof_ok = False
        p_source = proof.get("source_sha")
        if p_source in (None, ""):
            add_missing("native_apple_silicon_proof.source_sha")
            native_proof_ok = False
        elif not isinstance(p_source, str) or not HEX40.fullmatch(p_source):
            add_reason("native Apple Silicon proof source_sha is malformed")
            native_proof_ok = False
        elif source_sha is not None and p_source != source_sha:
            add_reason(
                "native Apple Silicon proof source_sha does not match frozen source"
            )
            native_proof_ok = False
        chip = proof.get("chip")
        if chip in (None, ""):
            add_missing("native_apple_silicon_proof.chip")
            native_proof_ok = False
        elif not _valid_text(chip, MAX_TEXT_LENGTH):
            add_reason("native Apple Silicon proof chip is invalid")
            native_proof_ok = False
        collected_at = proof.get("collected_at")
        if collected_at is None:
            add_missing("native_apple_silicon_proof.collected_at")
            native_proof_ok = False
        elif not _valid_timestamp(collected_at):
            add_reason("native Apple Silicon proof collected_at is invalid")
            native_proof_ok = False
        command = proof.get("command")
        if command in (None, ""):
            add_missing("native_apple_silicon_proof.command")
            native_proof_ok = False
        elif not _valid_text(command, MAX_TEXT_LENGTH):
            add_reason("native Apple Silicon proof command is invalid")
            native_proof_ok = False
        proof_summary.update({
            "os_system": p_os if isinstance(p_os, str) else None,
            "arch": p_arch if isinstance(p_arch, str) else None,
            "chip": chip if isinstance(chip, str) else None,
            "source_sha_matches": (
                isinstance(p_source, str)
                and source_sha is not None
                and p_source == source_sha
            ),
        })

    native_proven = bool(
        native_proof_ok
        and proof_summary["source_sha_matches"]
        and platform_complete.get("native-apple-silicon") is True
        and "linux-reference" in roles_seen
    )
    proof_summary["proven"] = native_proven
    proof_summary["distinct_from_linux"] = bool(
        native_proven
        and platform_complete.get("linux-reference") is True
        and "native-apple-silicon" in roles_seen
    )

    source_summary = {
        "sha": source_sha,
        "tree": source_tree,
        "matches_expected_sha": (
            expected_source_sha is None
            or (source_sha is not None and source_sha == expected_source_sha)
        ),
        "matches_expected_tree": (
            expected_tree_sha is None
            or (source_tree is not None and source_tree == expected_tree_sha)
        ),
    }
    return result({
        "source": source_summary,
        "platform_roles": roles_summary,
        "native_apple_silicon": proof_summary,
    })


# ---------------------------------------------------------------------------
# A01 fixture exercise and qualification


def _canonical(value):
    return json.dumps(
        value, sort_keys=True, separators=(",", ":"), allow_nan=False
    ).encode("ascii")


def exercise_fixture(family, seed=DEFAULT_SEED):
    """Exercise one A01 fixture family via its deterministic expected projection.

    This streams metadata/counts and a logical SHA-256 over the exact retained
    facts A01 verifies, without reading operator data, using the network, or
    keeping rows in memory. It does not claim a binary archive was generated.
    """
    if isinstance(seed, bool) or not isinstance(seed, int) or not 0 <= seed < 2**32:
        raise ValueError("seed must be an unsigned 32-bit integer")
    if family not in a01_fixtures.FIXTURES:
        raise ValueError("unknown A01 fixture family")
    profile = a01_fixtures.FIXTURES[family]
    otlp_mode = profile.mode in ("telemetry-heavy", "payload-heavy")
    owners = a01_fixtures.OTLP_IDS if otlp_mode else a01_fixtures.SOURCE_IDS
    digest = hashlib.sha256()
    kinds = {}
    sessions = set()
    workers = set()
    corrections = 0
    distinct = 0
    ties = 0
    payload_rows = 0
    payload_bytes = 0
    payload_items = 0
    tool_turns = 0

    for owner in owners:
        prefix = b"[" + a01_source.canonical(owner) + b","
        if otlp_mode:
            facts = a01_expected.otlp_facts(profile, seed)
        else:
            facts = a01_expected.adapter_facts(
                a01_fixtures.source_config(profile, seed)
            )
        previous = None
        previous_time = None
        active_tool = None
        previous_key = None
        for fact in facts:
            (
                event, revision, at, scope, session, worker, turn,
                operation, kind, payload,
            ) = fact
            key = (event, revision)
            if previous_key is not None and key <= previous_key:
                raise ValueError("A01 expected facts are not in event-key order")
            previous_key = key
            encoded = a01_source.canonical(fact)
            digest.update(prefix + encoded[1:] + b"\n")
            if revision and (
                previous is None
                or previous[0] != event
                or previous[3:8] != fact[3:8]
                or previous[8] == kind
            ):
                raise ValueError("A01 expected correction does not change base fact")
            previous = fact
            kinds[kind["kind"]] = kinds.get(kind["kind"], 0) + 1
            corrections += int(revision > 0)
            distinct += int(revision == 0)
            if at == previous_time:
                ties += 1
            previous_time = at
            if session is not None:
                sessions.add((owner, session))
            if worker is not None:
                workers.add((owner, session, worker))
            if kind["kind"] == "tool":
                identity = fact[3:8]
                if kind["result"] == "started":
                    if active_tool is not None or any(
                        part is None for part in identity[-2:]
                    ):
                        raise ValueError("A01 tool start identity is invalid")
                    active_tool = identity
                else:
                    if active_tool != identity:
                        raise ValueError("A01 tool result has no matching start")
                    active_tool = None
                    tool_turns += 1
            if payload is not None:
                payload_rows += 1
                payload_bytes += sum(
                    len(text.encode("utf-8")) for text in payload.values()
                )
                if "parent_span_id" in kind:
                    payload_items += 1
        if active_tool is not None:
            raise ValueError("A01 tool start has no retained result")

    counts = {
        "producer_records": profile.observations,
        "observations": sum(kinds.values()),
        "distinct_scoped_events": distinct,
        "corrections": corrections,
        "sessions": len(sessions),
        "sources": len(owners),
        "by_kind": dict(sorted(kinds.items())),
        "tool_turns": tool_turns,
        "payload_items": payload_items,
        "payload_rows": payload_rows,
        "payload_bytes": payload_bytes,
    }
    coverage = {
        "shared_session_ids": len(sessions) // 2,
        "revised_records": corrections,
        "scoped_workers": len(workers),
        "adjacent_timestamp_ties": ties,
        "long_event_id_bytes": 255 if profile.mode == "long-id" else None,
        "long_session_id_bytes": 511 if profile.mode == "long-id" else None,
    }
    return {
        "schema": FIXTURE_REPORT_SCHEMA,
        "family": family,
        "fixture": family,
        "mode": profile.mode,
        "seed": seed,
        "logical_sha256": digest.hexdigest(),
        "counts": counts,
        "coverage": coverage,
        "exercise_method": "a01-expected-projection",
        "archive_generated": False,
        "private_content": False,
    }


def exercise_all_fixtures(fixture_set="full", seed=DEFAULT_SEED):
    if fixture_set not in FIXTURE_SETS:
        raise ValueError("unknown fixture set")
    order, _ = FIXTURE_SETS[fixture_set]
    return [exercise_fixture(family, seed=seed) for family in order]


def frozen_fixture_reports(fixture_set="full"):
    if fixture_set not in FIXTURE_SETS:
        raise ValueError("unknown fixture set")
    order, expectations = FIXTURE_SETS[fixture_set]
    reports = []
    for family in order:
        expected = expectations[family]
        reports.append({
            "schema": FIXTURE_REPORT_SCHEMA,
            "family": family,
            "fixture": family,
            "mode": expected["mode"],
            "seed": expected["seed"],
            "logical_sha256": expected["logical_sha256"],
            "counts": copy.deepcopy(expected["counts"]),
            "coverage": copy.deepcopy(expected["coverage"]),
            "exercise_method": "frozen-expectation-metadata",
            "archive_generated": False,
            "private_content": False,
        })
    return reports


def _same_metadata(actual, expected):
    if isinstance(expected, dict):
        if not isinstance(actual, dict):
            return False
        if set(actual) != set(expected):
            return False
        return all(_same_metadata(actual[key], expected[key]) for key in expected)
    if isinstance(expected, list):
        return (
            isinstance(actual, list)
            and len(actual) == len(expected)
            and all(_same_metadata(a, e) for a, e in zip(actual, expected))
        )
    if expected is None:
        return actual is None
    if isinstance(expected, bool):
        return isinstance(actual, bool) and actual == expected
    if isinstance(expected, int):
        return (
            isinstance(actual, int)
            and not isinstance(actual, bool)
            and actual == expected
        )
    return type(actual) is type(expected) and actual == expected


def qualify_fixtures(reports, *, fixture_set="full", seed=DEFAULT_SEED):
    """Require every frozen A01 family with matching digest and counts."""
    if fixture_set not in FIXTURE_SETS:
        raise ValueError("unknown fixture set")
    order, expectations = FIXTURE_SETS[fixture_set]
    missing = []
    reasons = []
    passed = []
    seen = {}
    summaries = []

    if not isinstance(reports, list):
        reasons.append("fixture reports must be a list")
        reports = []
    for index, report in enumerate(reports):
        if not isinstance(report, dict):
            reasons.append(f"fixture report {index} is not an object")
            continue
        family = report.get("family") or report.get("fixture")
        if not isinstance(family, str) or not family:
            reasons.append(f"fixture report {index} has no family name")
            continue
        if family not in expectations:
            reasons.append(f"unexpected fixture family {family!r} for set {fixture_set}")
            continue
        if family in seen:
            reasons.append(f"duplicate fixture family {family}")
            continue
        seen[family] = report

    for family in order:
        expected = expectations[family]
        report = seen.get(family)
        if report is None:
            missing.append(f"fixture family {family}")
            continue
        family_ok = True
        if report.get("schema") != FIXTURE_REPORT_SCHEMA:
            reasons.append(f"{family} fixture report schema is not supported")
            family_ok = False
        if not _same_metadata(report.get("seed"), expected["seed"]):
            reasons.append(f"{family} fixture seed does not match frozen seed")
            family_ok = False
        mode = report.get("mode")
        if mode is not None and mode != expected["mode"]:
            reasons.append(f"{family} fixture mode does not match A01 profile")
            family_ok = False
        digest = report.get("logical_sha256")
        if not isinstance(digest, str) or not HEX64.fullmatch(digest):
            reasons.append(f"{family} logical digest is missing or malformed")
            family_ok = False
        elif digest != expected["logical_sha256"]:
            reasons.append(f"{family} logical digest does not match frozen A01 digest")
            family_ok = False
        if not _same_metadata(report.get("counts"), expected["counts"]):
            reasons.append(f"{family} counts do not match frozen A01 counts")
            family_ok = False
        if report.get("coverage") is not None and not _same_metadata(
            report.get("coverage"), expected["coverage"]
        ):
            reasons.append(f"{family} coverage does not match frozen A01 coverage")
            family_ok = False
        if family_ok:
            passed.append(family)
        summaries.append({
            "family": family,
            "fixture": family,
            "mode": expected["mode"],
            "seed": expected["seed"],
            "logical_sha256": digest if isinstance(digest, str) else None,
            "counts": copy.deepcopy(report.get("counts"))
            if isinstance(report.get("counts"), dict) else None,
            "coverage": copy.deepcopy(report.get("coverage"))
            if isinstance(report.get("coverage"), dict) else None,
            "exercise_method": report.get("exercise_method"),
            "archive_generated": report.get("archive_generated"),
        })

    if reasons:
        status = "invalid"
        qualified = False
    elif missing:
        status = "pending"
        qualified = False
    else:
        status = "qualified"
        qualified = True
    return {
        "schema": FIXTURE_REPORT_SCHEMA,
        "qualified": qualified,
        "status": status,
        "fixture_set": fixture_set,
        "required_families": list(order),
        "all_seven_required": len(order) == 7,
        "passed_families": passed,
        "missing_families": missing,
        "missing": list(missing),
        "reasons": list(reasons),
        "reports": summaries,
    }


# ---------------------------------------------------------------------------
# A05 comparison reference, recommendation, and qualification gate


def _percent_reduction(baseline_bytes, target_bytes):
    if not (
        isinstance(baseline_bytes, int)
        and not isinstance(baseline_bytes, bool)
        and baseline_bytes > 0
        and isinstance(target_bytes, int)
        and not isinstance(target_bytes, bool)
        and target_bytes >= 0
    ):
        return None
    return round((baseline_bytes - target_bytes) / baseline_bytes * 100, 1)


def comparison_evidence_from_a05_reference():
    current = A05_REFERENCE["engines"]["sqlite-current"]
    compact = A05_REFERENCE["engines"]["sqlite-compact"]
    zstd = A05_REFERENCE["engines"]["sqlite-zstd-blocks"]
    baseline_bytes = current["counted_bytes"]

    def target_entry(engine, entry):
        return {
            "engine": engine,
            "measured": True,
            "counted_bytes": entry["counted_bytes"],
            "main_bytes": entry["main_bytes"],
            "wal_bytes": entry["wal_bytes"],
            "shm_bytes": entry["shm_bytes"],
            "dbstat": copy.deepcopy(entry["dbstat"]),
            "delta_bytes": entry["counted_bytes"] - baseline_bytes,
            "reduction_percent": _percent_reduction(
                baseline_bytes, entry["counted_bytes"]
            ),
            "parity_checks_all_true": entry["parity_checks_all_true"],
            "classification": entry["classification"],
            "production_ready": entry["production_ready"],
        }

    return {
        "result_present": True,
        "qualified": True,
        "evidence_kind": "A05-reference-study",
        "source": copy.deepcopy(A05_EVIDENCE),
        "fixture": copy.deepcopy(A05_REFERENCE["fixture"]),
        "same_fixture_for_all_engines": True,
        "includes_indexes_wal_auxiliary_replay": True,
        "measured_baseline_engine": "sqlite-current",
        "measured_baseline_bytes": baseline_bytes,
        "measured_baseline_components": {
            "main_bytes": current["main_bytes"],
            "wal_bytes": current["wal_bytes"],
            "shm_bytes": current["shm_bytes"],
            "dbstat": copy.deepcopy(current["dbstat"]),
        },
        "targets": {
            "compact": target_entry("sqlite-compact", compact),
            "archived_zstd_blocks": target_entry(
                "sqlite-zstd-blocks", zstd
            ),
            "combined_compact_zstd": {
                "engine": DESIGN_ID,
                "measured": False,
                "reason": (
                    "A05 measured compact and Zstd-block prototypes separately; "
                    "the combined compact SQLite with in-store Zstd layout was "
                    "not implemented or measured"
                ),
            },
        },
        "optional_engines": {
            "duckdb-parquet": copy.deepcopy(
                A05_REFERENCE["engines"]["duckdb-parquet"]
            ),
            "redb": copy.deepcopy(A05_REFERENCE["engines"]["redb"]),
            "dolt": copy.deepcopy(A05_REFERENCE["engines"]["dolt"]),
        },
        "limitations": list(A05_REFERENCE["limitations"]),
    }


def recommend_storage_design(comparison):
    """Recommend compact SQLite with in-store Zstd only when comparison supports it."""
    base = {
        "design_id": DESIGN_ID,
        "design_name": DESIGN_NAME,
        "schema": SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "approval": "pending-orchestrator-owned",
        "measured_combined_layout": False,
    }
    reasons = []
    if not isinstance(comparison, dict):
        reasons.append("comparison evidence is missing")
    else:
        if comparison.get("result_present") is not True:
            reasons.append("comparison result is missing")
        if comparison.get("qualified") is not True:
            reasons.append("comparison evidence is not qualified")
        if comparison.get("same_fixture_for_all_engines") is not True:
            reasons.append("comparison does not use one equivalent fixture")
        if comparison.get("includes_indexes_wal_auxiliary_replay") is not True:
            reasons.append(
                "comparison does not account for indexes/WAL/auxiliary/replay bytes"
            )
        baseline_bytes = comparison.get("measured_baseline_bytes")
        if not (
            isinstance(baseline_bytes, int)
            and not isinstance(baseline_bytes, bool)
            and baseline_bytes > 0
        ):
            reasons.append("measured baseline bytes are missing")
        targets = comparison.get("targets")
        if not isinstance(targets, dict):
            reasons.append("comparison targets are missing")
            targets = {}
        compact = targets.get("compact")
        archived = targets.get("archived_zstd_blocks")
        for label, target in (("compact", compact), ("archived_zstd_blocks", archived)):
            if not isinstance(target, dict) or target.get("measured") is not True:
                reasons.append(f"{label} target measurement is missing")
                continue
            if not (
                isinstance(target.get("counted_bytes"), int)
                and not isinstance(target.get("counted_bytes"), bool)
                and target.get("counted_bytes") > 0
            ):
                reasons.append(f"{label} target counted bytes are invalid")
            if target.get("parity_checks_all_true") is not True:
                reasons.append(f"{label} target parity evidence is missing")
    if reasons:
        base.update({
            "status": "uncertain",
            "supported_by_comparison_evidence": False,
            "reasons": reasons,
            "limitations": [
                "no approval can be implied from incomplete or non-equivalent evidence"
            ],
        })
        return base

    current = comparison["measured_baseline_bytes"]
    compact = comparison["targets"]["compact"]
    archived = comparison["targets"]["archived_zstd_blocks"]
    if not (
        compact["counted_bytes"] < current
        and archived["counted_bytes"] < current
    ):
        base.update({
            "status": "rejected",
            "supported_by_comparison_evidence": False,
            "reasons": [
                "target layouts do not reduce counted bytes versus the measured baseline"
            ],
            "limitations": [
                "reject or revisit the design if target layouts do not beat the baseline"
            ],
        })
        return base
    base.update({
        "status": "recommended-target-pending-qualification",
        "supported_by_comparison_evidence": True,
        "evidence": {
            "fixture": copy.deepcopy(comparison.get("fixture")),
            "baseline_engine": "sqlite-current",
            "baseline_counted_bytes": current,
            "compact": {
                "engine": compact.get("engine"),
                "counted_bytes": compact["counted_bytes"],
                "delta_bytes": compact["counted_bytes"] - current,
                "reduction_percent": _percent_reduction(
                    current, compact["counted_bytes"]
                ),
                "classification": compact.get("classification"),
                "production_ready": compact.get("production_ready"),
            },
            "archived_zstd_blocks": {
                "engine": archived.get("engine"),
                "counted_bytes": archived["counted_bytes"],
                "delta_bytes": archived["counted_bytes"] - current,
                "reduction_percent": _percent_reduction(
                    current, archived["counted_bytes"]
                ),
                "classification": archived.get("classification"),
                "production_ready": archived.get("production_ready"),
            },
            "combined_layout": copy.deepcopy(
                comparison["targets"].get("combined_compact_zstd")
            ),
            "source": copy.deepcopy(comparison.get("source")),
        },
        "rationale": (
            "A05 shows equivalent synthetic parity and lower exact-once counted "
            "bytes for compact SQLite and in-store Zstd blocks separately; neither "
            "prototype is production-ready or cross-platform qualified, and the "
            "combined layout has no direct measurement."
        ),
        "limitations": copy.deepcopy(comparison.get("limitations") or []),
    })
    return base


def actual_parity_evidence():
    return {
        "result_present": False,
        "passed": False,
        "covers_proposed_design": False,
        "linked_tests_present": True,
        "evidence_commit": A03_EVIDENCE["commit"],
        "paths": list(A03_EVIDENCE["paths"]),
        "tests": list(A03_EVIDENCE["tests"]),
        "file_sha256": dict(A03_EVIDENCE["file_sha256"]),
        "reason": (
            "A03 equivalence tests are linked at the frozen base, but no parity "
            "run result for a production compact+in-store-Zstd layout is attached; "
            "A05 prototype parity is exploratory"
        ),
    }


def actual_fault_evidence():
    return {
        "result_present": False,
        "passed": False,
        "covers_proposed_design": False,
        "linked_tests_present": True,
        "evidence_commit": A04_EVIDENCE["commit"],
        "paths": list(A04_EVIDENCE["paths"]),
        "tests": list(A04_EVIDENCE["tests"]),
        "file_sha256": dict(A04_EVIDENCE["file_sha256"]),
        "reason": (
            "A04 fault harness tests are linked at the frozen base and cover the "
            "current SQLite store, but no fault run result covers the proposed "
            "compact+in-store-Zstd layout"
        ),
    }


def _comparison_gate_check(comparison, missing, reasons):
    if not isinstance(comparison, dict):
        missing.append("comparison evidence")
        return {"passed": False, "reason": "comparison evidence is missing"}
    problems = []
    if comparison.get("result_present") is not True:
        problems.append("comparison result is missing")
    if comparison.get("qualified") is not True:
        problems.append("comparison evidence is not qualified")
    if comparison.get("same_fixture_for_all_engines") is not True:
        problems.append("comparison does not use one equivalent fixture")
    if comparison.get("includes_indexes_wal_auxiliary_replay") is not True:
        problems.append(
            "comparison does not include indexes/WAL/auxiliary/replay bytes"
        )
    baseline = comparison.get("measured_baseline_bytes")
    if not (
        isinstance(baseline, int)
        and not isinstance(baseline, bool)
        and baseline > 0
    ):
        problems.append("comparison measured baseline bytes are missing")
    targets = comparison.get("targets")
    if not isinstance(targets, dict) or not isinstance(targets.get("compact"), dict) or (
        not isinstance(targets.get("archived_zstd_blocks"), dict)
    ):
        problems.append("comparison compact/archived target measurements are missing")
    if problems:
        for problem in problems:
            missing.append(problem)
        return {"passed": False, "reason": "; ".join(problems)}
    return {"passed": True, "reason": None}


def _result_gate_check(name, evidence, missing):
    if not isinstance(evidence, dict):
        missing.append(f"{name} evidence")
        return {"passed": False, "reason": f"{name} evidence is missing"}
    problems = []
    if evidence.get("result_present") is not True:
        problems.append(f"{name} evidence result is missing")
    if evidence.get("covers_proposed_design") is not True:
        problems.append(f"{name} evidence does not cover the proposed design")
    if evidence.get("passed") is not True:
        problems.append(f"{name} evidence did not pass")
    if problems:
        for problem in problems:
            missing.append(problem)
        reason = evidence.get("reason")
        return {
            "passed": False,
            "reason": "; ".join(problems),
            "evidence_reason": reason if isinstance(reason, str) else None,
        }
    return {"passed": True, "reason": None}


def evaluate_qualification_gate(
    *,
    provenance_result,
    fixtures_result,
    comparison_evidence,
    parity_evidence,
    fault_evidence,
):
    """Evaluate design approval eligibility; final approval is orchestrator-owned."""
    missing = []
    reasons = []

    p_ok = isinstance(provenance_result, dict) and provenance_result.get("qualified") is True
    if not p_ok:
        for item in (provenance_result or {}).get("missing") or []:
            if item not in missing:
                missing.append(item)
        for item in (provenance_result or {}).get("reasons") or []:
            if item not in reasons:
                reasons.append(item)
        if not (provenance_result or {}).get("missing") and not (
            provenance_result or {}
        ).get("reasons"):
            missing.append("provenance qualification")
    native_ok = bool(
        p_ok
        and isinstance(provenance_result.get("native_apple_silicon"), dict)
        and provenance_result["native_apple_silicon"].get("proven") is True
        and provenance_result["native_apple_silicon"].get("distinct_from_linux") is True
    )
    if not native_ok:
        marker = "native Apple Silicon (Darwin/arm64) proof"
        if not any("native Apple Silicon" in item or "native_apple_silicon" in item
                   for item in missing):
            missing.append(marker)

    f_ok = isinstance(fixtures_result, dict) and fixtures_result.get("qualified") is True
    if not f_ok:
        for item in (fixtures_result or {}).get("missing") or []:
            if item not in missing:
                missing.append(item)
        for item in (fixtures_result or {}).get("reasons") or []:
            if item not in reasons:
                reasons.append(item)
        if not (fixtures_result or {}).get("missing") and not (
            fixtures_result or {}
        ).get("reasons"):
            missing.append("all seven A01 fixture families")
        if (fixtures_result or {}).get("passed_families") and len(
            (fixtures_result or {}).get("passed_families") or []
        ) != 7:
            missing.append("all seven A01 fixture families")
    elif len(fixtures_result.get("passed_families") or []) != 7:
        f_ok = False
        missing.append("all seven A01 fixture families")

    comparison_check = _comparison_gate_check(comparison_evidence, missing, reasons)
    parity_check = _result_gate_check("parity", parity_evidence, missing)
    fault_check = _result_gate_check("fault", fault_evidence, missing)

    eligible = bool(
        p_ok and native_ok and f_ok
        and comparison_check["passed"] and parity_check["passed"] and fault_check["passed"]
        and not reasons
    )
    if reasons:
        status = "blocked"
    elif eligible:
        status = "ready-for-orchestrator-approval"
    else:
        status = "pending"
    recommendation = recommend_storage_design(comparison_evidence)
    return {
        "schema": GATE_SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "design_id": DESIGN_ID,
        "design_name": DESIGN_NAME,
        "status": status,
        "eligible_for_approval": eligible,
        "approved": False,
        "approval_owner": "orchestrator (Beads; not written by A06)",
        "orchestrator_approval": {
            "required": True,
            "status": "pending",
            "beads_write_performed": False,
        },
        "requirements": {
            "provenance": {"passed": p_ok, "status": (provenance_result or {}).get("status")},
            "native_apple_silicon": {"passed": native_ok},
            "fixtures": {"passed": f_ok, "status": (fixtures_result or {}).get("status")},
            "comparison": comparison_check,
            "parity": parity_check,
            "fault": fault_check,
        },
        "missing": missing,
        "reasons": reasons,
        "recommendation": recommendation,
    }


def _format_fixture_metadata_for_output(fixture_result):
    return {
        "qualified": fixture_result["qualified"],
        "status": fixture_result["status"],
        "fixture_set": fixture_result["fixture_set"],
        "required_families": fixture_result["required_families"],
        "passed_families": fixture_result["passed_families"],
        "missing_families": fixture_result["missing_families"],
        "missing": fixture_result["missing"],
        "reasons": fixture_result["reasons"],
        "reports": fixture_result["reports"],
    }


def build_baseline_report(
    provenance,
    *,
    source_sha,
    tree_sha,
    seed=DEFAULT_SEED,
    fixture_set="full",
    fixture_reports=None,
    expected_source_sha=None,
    expected_tree_sha=None,
    generated_at=None,
):
    provenance_result = validate_provenance(
        provenance,
        expected_source_sha=expected_source_sha,
        expected_tree_sha=expected_tree_sha,
    )
    if fixture_reports is None:
        fixture_reports = exercise_all_fixtures(fixture_set, seed)
    fixtures_result = qualify_fixtures(
        fixture_reports, fixture_set=fixture_set, seed=seed
    )
    comparison = comparison_evidence_from_a05_reference()
    parity = actual_parity_evidence()
    fault = actual_fault_evidence()
    gate = evaluate_qualification_gate(
        provenance_result=provenance_result,
        fixtures_result=fixtures_result,
        comparison_evidence=comparison,
        parity_evidence=parity,
        fault_evidence=fault,
    )
    report = {
        "schema": SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "generated_at": generated_at,
        "seed": seed,
        "source": {
            "sha": source_sha,
            "tree": tree_sha,
            "frozen_base_sha": FROZEN_BASE_SHA,
            "frozen_base_tree": FROZEN_BASE_TREE,
            "matches_frozen_base": (
                source_sha == FROZEN_BASE_SHA and tree_sha == FROZEN_BASE_TREE
            ),
            "expected_source_sha": expected_source_sha,
            "expected_tree_sha": expected_tree_sha,
        },
        "provenance": {
            "schema": PROVENANCE_SCHEMA,
            "schema_version": SCHEMA_VERSION,
            "record": copy.deepcopy(provenance),
            "qualification": provenance_result,
        },
        "fixtures": _format_fixture_metadata_for_output(fixtures_result),
        "evidence": {
            "a01": copy.deepcopy(A01_EVIDENCE),
            "a03_parity": parity,
            "a04_fault": fault,
            "a05_comparison": comparison,
        },
        "comparison": comparison,
        "recommendation": gate["recommendation"],
        "qualification_gate": gate,
        "design_approval": {
            "status": "pending",
            "owner": "orchestrator (Beads; A06 never writes Beads)",
            "approved": False,
            "eligible_for_approval": gate["eligible_for_approval"],
        },
        "limitations": [
            "metadata-only synthetic baseline; no operator database or provider files",
            "no native Apple Silicon proof or frozen-source release binary hashes are fabricated",
            "A05 comparison is a reference study on standard-smoke; no combined compact+Zstd layout measurement exists",
            "A03 parity and A04 fault results for the proposed production layout are not attached in this run",
        ],
        "handoff": {
            "native_apple_silicon": (
                "On a native Darwin/arm64 Apple Silicon host, check out the frozen "
                "source SHA, build release --locked binaries for agenturm and "
                "agenturm-plugin-host, then run storage_v2_baseline.py "
                "--emit-provenance --binary-dir <release-dir> --source-sha "
                f"{FROZEN_BASE_SHA}; pass the emitted JSON with --provenance on "
                "the qualifying host."
            ),
            "beads": "orchestrator-owned; A06 does not write Beads",
        },
    }
    report["generated_at"] = (
        generated_at
        or (provenance.get("generated_at") if isinstance(provenance, dict) else None)
        or _utc_now()
    )
    return report


# ---------------------------------------------------------------------------
# CLI


def _git_tree_sha(repo_root, source_sha):
    if not isinstance(source_sha, str) or not HEX40.fullmatch(source_sha):
        return None
    try:
        result = subprocess.run(
            ["git", "-C", str(repo_root), "rev-parse", f"{source_sha}^{{tree}}"],
            capture_output=True, text=True, timeout=5, check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    value = (result.stdout or "").strip()
    if result.returncode == 0 and HEX40.fullmatch(value):
        return value
    return None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo-root", type=Path, default=SCRIPT_DIR.parent,
        help="repository root used only to resolve the frozen tree SHA",
    )
    parser.add_argument(
        "--source-sha", default=FROZEN_BASE_SHA,
        help="frozen integrated source commit SHA (default: A06 base)",
    )
    parser.add_argument(
        "--tree-sha", default=None,
        help="frozen source tree SHA (default: resolved with git from source-sha)",
    )
    parser.add_argument(
        "--expected-source-sha", default=FROZEN_BASE_SHA,
        help="required frozen integrated source SHA for qualification",
    )
    parser.add_argument(
        "--expected-tree-sha", default=None,
        help="optional required frozen tree SHA for qualification",
    )
    parser.add_argument(
        "--seed", type=int, default=DEFAULT_SEED,
        help="unsigned 32-bit fixture seed (default: 35035)",
    )
    parser.add_argument(
        "--fixture-set", choices=sorted(FIXTURE_SETS), default="full",
        help="full frozen seven-family set or bounded seven-family CI smoke set",
    )
    parser.add_argument(
        "--binary-dir", type=Path, default=None,
        help="explicit release binary directory containing agenturm and agenturm-plugin-host",
    )
    parser.add_argument(
        "--provenance", action="append", default=[],
        help="emit/load metadata-only provenance JSON file (repeatable when merging)",
    )
    parser.add_argument(
        "--emit-provenance", type=Path, default=None,
        help="write one metadata-only local platform provenance record and exit",
    )
    parser.add_argument(
        "--build-command", default=None,
        help="optional bounded build command string recorded in emitted provenance flags",
    )
    parser.add_argument(
        "--pretty", action="store_true",
        help="pretty-print JSON output",
    )
    parser.add_argument(
        "--output", type=Path, default=None,
        help="optional path for metadata-only JSON output",
    )
    parser.add_argument(
        "--require-qualified", action="store_true",
        help="exit 2 unless the qualification gate is eligible for approval",
    )
    args = parser.parse_args(argv)
    if not 0 <= args.seed < 2**32:
        parser.error("--seed must be an unsigned 32-bit integer")
    if not isinstance(args.source_sha, str) or not HEX40.fullmatch(args.source_sha):
        parser.error("--source-sha must be a 40-character lowercase hex commit SHA")
    if not isinstance(args.expected_source_sha, str) or not HEX40.fullmatch(
        args.expected_source_sha
    ):
        parser.error("--expected-source-sha must be a 40-character lowercase hex SHA")
    tree_sha = args.tree_sha
    if tree_sha is None:
        tree_sha = _git_tree_sha(args.repo_root, args.source_sha)
    if tree_sha is not None and not HEX40.fullmatch(tree_sha):
        parser.error("--tree-sha must be a 40-character lowercase hex tree SHA")

    if args.emit_provenance is not None:
        try:
            record = build_local_provenance(
                source_sha=args.source_sha,
                tree_sha=tree_sha,
                seed=args.seed,
                binary_dir=args.binary_dir,
                build_command=args.build_command,
                command=(
                    "python3 scripts/storage_v2_baseline.py --emit-provenance "
                    f"--source-sha {args.source_sha}"
                ),
            )
        except ValueError as error:
            parser.error(str(error))
        output = args.emit_provenance
        if output.exists() and output.is_symlink():
            parser.error("--emit-provenance path must not be a symlink")
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(
            json.dumps(
                record, sort_keys=True, allow_nan=False, indent=2 if args.pretty else None,
                separators=None if args.pretty else (",", ":"),
            ) + "\n",
            encoding="utf-8",
        )
        summary = {
            "emitted": True,
            "schema": record["schema"],
            "role": record["platforms"][0]["role"],
            "source_sha": args.source_sha,
            "binaries": [
                {"name": item["name"], "sha256": item["sha256"]}
                for item in record["platforms"][0]["binaries"]
            ],
            "native_apple_silicon_proof_present":
                isinstance(record.get("native_apple_silicon_proof"), dict),
        }
        print(json.dumps(summary, sort_keys=True))
        return 0

    try:
        if args.provenance:
            provenance = load_provenance_files(args.provenance)
        else:
            provenance = build_local_provenance(
                source_sha=args.source_sha,
                tree_sha=tree_sha,
                seed=args.seed,
                binary_dir=args.binary_dir,
                build_command=args.build_command,
                command=(
                    "python3 scripts/storage_v2_baseline.py --source-sha "
                    f"{args.source_sha}"
                ),
            )
        fixture_reports = exercise_all_fixtures(args.fixture_set, args.seed)
    except ValueError as error:
        parser.error(str(error))

    report = build_baseline_report(
        provenance,
        source_sha=args.source_sha,
        tree_sha=tree_sha,
        seed=args.seed,
        fixture_set=args.fixture_set,
        fixture_reports=fixture_reports,
        expected_source_sha=args.expected_source_sha,
        expected_tree_sha=args.expected_tree_sha,
    )
    text = json.dumps(
        report, sort_keys=True, allow_nan=False,
        indent=2 if args.pretty else None,
        separators=None if args.pretty else (",", ":"),
    )
    if args.output is not None:
        if args.output.exists() and args.output.is_symlink():
            parser.error("--output path must not be a symlink")
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(text + "\n", encoding="utf-8")
    print(text)
    if args.require_qualified and not report["qualification_gate"]["eligible_for_approval"]:
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
