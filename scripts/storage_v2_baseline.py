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
import tarfile

sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import storage_v2_fixtures as a01_fixtures  # noqa: E402
from storage_v2 import expected as a01_expected, source as a01_source  # noqa: E402

SCHEMA = "agenturm-storage-v2-baseline/1"
SCHEMA_VERSION = 1
PROVENANCE_SCHEMA = "agenturm-storage-v2-baseline-provenance/1"
RELEASE_ARTIFACT_SCHEMA = "agenturm-storage-v2-release-artifact-evidence/1"
FIXTURE_REPORT_SCHEMA = "agenturm-storage-v2-fixture-report/1"
GATE_SCHEMA = "agenturm-storage-v2-qualification-gate/1"
DEFAULT_SEED = 35035
FROZEN_BASE_SHA = "f7e86a31c9bbad4c4c0a2f72062377a50b077ed2"
FROZEN_BASE_TREE = "31e4c37fe5183ac722d84c608b8c0ae3bac19c0a"
FROZEN_RELEASE_VERSION = "0.3.30"
RELEASE_METADATA_SCHEMA_VERSION = 1
BASELINE_CI_EVIDENCE_SCHEMA = "agenturm-storage-v2-baseline-ci-evidence/1"
CANDIDATE_QUALIFICATION_SCHEMA = "agenturm-storage-v2-candidate-qualification/1"

CI_BASELINE_EVIDENCE = {
    "provider": "github-actions",
    "run_id": "50138436454",
    "run_url": "https://github.com/abhishekash/agenturm/actions/runs/50138436454",
    "run_name": "CI",
    "head_sha": FROZEN_BASE_SHA,
    "conclusion": "success",
    "job_name": "Rust protocol and plugin adapters",
    "job_conclusion": "success",
    "job_url": (
        "https://github.com/abhishekash/agenturm/actions/runs/50138436454/job/154604177448"
    ),
    "workflow_path": ".github/workflows/ci.yml",
    "workflow_sha256": (
        "f81a3c3e1d3c70f22c4d34802a0b16988647b665cfb92f999f6d4315a1495b1c"
    ),
    "test_step": "cargo test --workspace --locked",
    "metadata_verified_read_only": True,
    "metadata_verification_command": (
        "gh run view 50138436454 --json headSha,conclusion,url,name,jobs"
    ),
}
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
MAX_ARTIFACT_READ_BYTES = 512 * 1024 * 1024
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

A06_PREVIOUS_BASE_SHA = "4898aa107708ccbde590e810ddee3940c84861fa"

FROZEN_RELEASE_ARTIFACT_EVIDENCE = {
    "schema": RELEASE_ARTIFACT_SCHEMA,
    "schema_version": SCHEMA_VERSION,
    "source": {
        "sha": FROZEN_BASE_SHA,
        "tree": FROZEN_BASE_TREE,
        "linux_source_commit_file": FROZEN_BASE_SHA,
        "macos_source_commit_file": FROZEN_BASE_SHA,
        "macos_qualification_tested_sha": FROZEN_BASE_SHA,
    },
    "linux": {
        "platform_role": "linux-reference",
        "workflow_run_id": "50138436489",
        "workflow_run_url": (
            "https://github.com/abhishekash/agenturm/actions/runs/50138436489"
        ),
        "artifact_name": "agenturm-rust-linux-x86_64",
        "source_commit_file": FROZEN_BASE_SHA,
        "archive_name": "agenturm-0.3.30-linux-x86_64.tar.gz",
        "archive_sha256_sidecar":
            "6a21e0184bf1bd5d73e20f93b63261a4bea29312bc55241cff0e394f34bfc95d",
        "archive_sha256":
            "6a21e0184bf1bd5d73e20f93b63261a4bea29312bc55241cff0e394f34bfc95d",
        "archive_bytes": 19171496,
        "version": FROZEN_RELEASE_VERSION,
        "version_source": "release archive filename",
        "release_metadata": {
            "present": False,
            "reason": (
                "release-metadata.json is not present in the Linux x86_64 archive"
            ),
        },
        "release_metadata_schema_version": None,
        "release_metadata_schema_reason": (
            "not present in the Linux x86_64 archive"
        ),
        "binaries": [
            {
                "name": "agenturm", "path": "bin/agenturm", "bytes": 28106968,
                "sha256": "1aa25f6b458d5280e09872f25caa321eb26b5d6e71d85f8b0e1ca9b9006d679b",
            },
            {
                "name": "agenturm-plugin-host", "path": "bin/agenturm-plugin-host",
                "bytes": 891072,
                "sha256": "c95fbb61f7c2999e19e8d9e91eee9d299e618a5276a687cbf48d2a3884260d4f",
            },
            {
                "name": "agenturm-claude-harness",
                "path": "bin/agenturm-claude-harness", "bytes": 1098712,
                "sha256": "71f48b09d2d8194559a00741315bf6e6e0d464d1e9a8c53b866c0dbb47d9f88f",
            },
            {
                "name": "agenturm-codex-harness",
                "path": "bin/agenturm-codex-harness", "bytes": 1279248,
                "sha256": "8c1671f61c8ea0f98b030c764015af211c0ba4bc37d72fd580f2bf241398cd99",
            },
            {
                "name": "agenturm-connector",
                "path": "bin/agenturm-connector", "bytes": 5326472,
                "sha256": "b105e783052790dd0170b555b4502cc73d3d5ac67997a8394881fdd75418437a",
            },
            {
                "name": "agenturm-kiro-harness",
                "path": "bin/agenturm-kiro-harness", "bytes": 996304,
                "sha256": "d06bd02f067e6084b76e23d860def30d023b70eeb35615fc1e8dbfdf26a0725c",
            },
            {
                "name": "agenturm-opencode-harness",
                "path": "bin/agenturm-opencode-harness", "bytes": 3215464,
                "sha256": "6a0d947cc325ae172ed3a508c6ca2094ce9a2f7eea64d5e15f33fbdbf476dab2",
            },
            {
                "name": "agenturm-pi-harness",
                "path": "bin/agenturm-pi-harness", "bytes": 1338144,
                "sha256": "10ae5986cffbec613c4fb0b804d086ffc1c8824aba16cc676f679e004459c10e",
            },
            {
                "name": "agenturm-storage-service",
                "path": "bin/agenturm-storage-service", "bytes": 10543104,
                "sha256": "b6f940d8fb3a41058c932aa894d07ff8f78e34d6638b5c2cc5c5ab50ba436ef0",
            },
        ],
        "runner_metadata": {
            "metadata_scope": "ci-release-artifact",
            "platform_role": "linux-reference",
            "os_system": "Linux",
            "os_release": None,
            "os_release_reason": (
                "GitHub-hosted Linux runner OS release is not included in the "
                "downloaded artifact"
            ),
            "arch": "x86_64",
            "cpu": None,
            "cpu_reason": (
                "GitHub-hosted Linux runner CPU model is not included in the "
                "downloaded artifact"
            ),
            "ram_bytes": None,
            "ram_bytes_reason": (
                "GitHub-hosted Linux runner RAM is not included in the "
                "downloaded artifact"
            ),
            "compiler": None,
            "compiler_reason": (
                "rustc/cargo compiler versions are not included in the "
                "downloaded artifact"
            ),
            "flags": None,
            "flags_reason": (
                "exact CI cargo/rustflags are not included in the downloaded artifact"
            ),
        },
        "host_note": (
            "Linux reference host metadata in baseline provenance is collected "
            "on the local verification host (Linux x86_64), not on the GitHub "
            "Linux runner; runner CPU/RAM/compiler/flags remain null with reasons."
        ),
    },
    "macos": {
        "platform_role": "native-apple-silicon",
        "workflow_run_id": "50138436832",
        "workflow_run_url": (
            "https://github.com/abhishekash/agenturm/actions/runs/50138436832"
        ),
        "runner_url": (
            "https://github.com/abhishekash/agenturm/actions/runs/50138436832/job/candidate"
        ),
        "artifact_name": "agenturm-rust-macos-aarch64-candidate",
        "source_commit_file": FROZEN_BASE_SHA,
        "archive_name": "agenturm-0.3.30-macos-aarch64.tar.gz",
        "archive_sha256_sidecar":
            "5a8551a4cbcff065dc891327e16ea89f3941b92d7e4cd1926ff03745e0c55efc",
        "archive_sha256":
            "5a8551a4cbcff065dc891327e16ea89f3941b92d7e4cd1926ff03745e0c55efc",
        "archive_bytes": 11261161,
        "version": "agenturm 0.3.30",
        "version_source": (
            "macos-qualification.txt version field and release-metadata.json"
        ),
        "release_metadata": {
            "schema_version": 1,
            "target": "aarch64-apple-darwin",
            "architectures": ["arm64"],
            "minimum_macos": "13.0",
            "distribution": "direct-github-release",
            "signature": "unsigned",
            "notarization": "none",
            "integrity": "HTTPS download plus SHA-256 sidecar",
            "collection_mode": "foreground-cockpit",
            "unsupported": [
                "x86_64-apple-darwin", "Rosetta", "systemd",
                "managed-background-service", "Linux-only-process-inspection",
                "workspace-backup-restore", "private-content-capture",
            ],
        },
        "release_metadata_schema_version": 1,
        "binaries": [
            {
                "name": "agenturm", "path": "bin/agenturm", "bytes": 22255936,
                "sha256": "8c5d7a6b46e9a3107b13710cc773232167d988b7a8533b8bd8701f090176a20c",
            },
            {
                "name": "agenturm-plugin-host", "path": "bin/agenturm-plugin-host",
                "bytes": 804112,
                "sha256": "7761b28ccab023484465ca1f282e6a536657c7f65f763b3254a3b14f43f59fca",
            },
            {
                "name": "agenturm-claude-harness",
                "path": "bin/agenturm-claude-harness", "bytes": 979600,
                "sha256": "0411a25e00c2a264efe3708d3472cf8a8bcbd0526de5a34414f5073e221dfa6c",
            },
            {
                "name": "agenturm-codex-harness",
                "path": "bin/agenturm-codex-harness", "bytes": 1120880,
                "sha256": "3d6f5d7871b8a9ab09ff0ca03bfa71b3d655cb76fd36f238f44964ee3f42b91e",
            },
            {
                "name": "agenturm-kiro-harness",
                "path": "bin/agenturm-kiro-harness", "bytes": 879568,
                "sha256": "c64da385fe36b37d8fec8ee7ce08f15a3d200935b9ffb498d4558e61cffc0f70",
            },
            {
                "name": "agenturm-opencode-harness",
                "path": "bin/agenturm-opencode-harness", "bytes": 2832048,
                "sha256": "9dfa7d2090cfebecf59ac0330e5d4e0c1188f5dfd461bf2480cb21387aed6d33",
            },
            {
                "name": "agenturm-pi-harness",
                "path": "bin/agenturm-pi-harness", "bytes": 1161200,
                "sha256": "81b94bbaf658b2e9e69d80216d3621c2c9af6a8f27c64a853371f4f5eb0e0075",
            },
        ],
        "macos_qualification": {
            "version": "agenturm 0.3.30",
            "archive_name": "agenturm-0.3.30-macos-aarch64.tar.gz",
            "archive_sha256":
                "5a8551a4cbcff065dc891327e16ea89f3941b92d7e4cd1926ff03745e0c55efc",
            "verifier_checks": 33,
            "platform": "Darwin",
            "architecture": "arm64",
            "tested_sha": FROZEN_BASE_SHA,
            "runner_url": (
                "https://github.com/abhishekash/agenturm/actions/runs/50138436832/job/candidate"
            ),
            "explicit_entry_path": "passed",
            "live_entry_path": "passed",
            "doctor_capabilities": "prompt_history,native_names",
            "pagination_101": "passed",
            "local_calendar_boundary": "passed",
            "source_mutation_refusal": "passed",
            "private_sentinel_absence": "passed",
            "private_operation_denial": "passed",
        },
        "verifier_log": {
            "archive_sha256_line_ok": True,
            "native_apple_silicon_candidate_verified": True,
            "verifier_checks": 33,
            "archive_sha256":
                "5a8551a4cbcff065dc891327e16ea89f3941b92d7e4cd1926ff03745e0c55efc",
            "summary": (
                "Verified native Apple Silicon candidate agenturm 0.3.30: "
                "isolated CLI, discovery/collection, doctor, five-provider prompts, "
                "101-prompt pagination, live cockpit, local calendar date, source "
                "mutation refusal, reopen and backup (33 checks); archive SHA-256 "
                "5a8551a4cbcff065dc891327e16ea89f3941b92d7e4cd1926ff03745e0c55efc"
            ),
        },
        "install_verifier_log": {
            "archive_sha256_line_ok": True,
            "direct_download_install_repeated_install_uninstall_verified": True,
            "summary": (
                "Verified direct-download install 0.3.30, repeated install, launch "
                "without Python/toolchain, uninstall, retained history/config and "
                "unrelated files"
            ),
        },
        "runner_metadata": {
            "metadata_scope": "ci-release-artifact",
            "platform_role": "native-apple-silicon",
            "os_system": "Darwin",
            "os_release": None,
            "os_release_reason": (
                "GitHub macOS runner OS release is not included in the downloaded "
                "artifact; macos-qualification.txt records platform=Darwin only"
            ),
            "arch": "arm64",
            "cpu": None,
            "cpu_reason": (
                "GitHub macOS runner CPU/chip model is not included in the "
                "downloaded artifact or macos-qualification.txt"
            ),
            "ram_bytes": None,
            "ram_bytes_reason": (
                "GitHub macOS runner RAM is not included in the downloaded artifact"
            ),
            "compiler": None,
            "compiler_reason": (
                "rustc/cargo compiler versions are not included in the downloaded "
                "artifact; release-metadata.json records target aarch64-apple-darwin "
                "but not compiler versions"
            ),
            "flags": None,
            "flags_reason": (
                "exact CI cargo/rustflags are not included in the downloaded artifact"
            ),
        },
    },
}


# ---------------------------------------------------------------------------
# Release artifact verification and artifact-backed provenance


def _read_regular_bounded(path, limit):
    try:
        info = os.lstat(path)
    except OSError as error:
        raise ValueError(f"required artifact file is missing: {Path(path).name}") from error
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise ValueError(f"artifact path is not a regular file: {Path(path).name}")
    if info.st_size > limit:
        raise ValueError(f"artifact file exceeds size limit: {Path(path).name}")
    try:
        with open(path, "rb") as stream:
            raw = stream.read(limit + 1)
    except OSError as error:
        raise ValueError(f"artifact file could not be read: {Path(path).name}") from error
    if len(raw) > limit:
        raise ValueError(f"artifact file exceeds size limit: {Path(path).name}")
    return raw


def parse_key_value_file(text):
    values = {}
    for line in text.splitlines():
        if not line.strip():
            continue
        if "=" not in line:
            raise ValueError("artifact metadata line is not key=value")
        key, value = line.split("=", 1)
        key = key.strip()
        if not key or key in values:
            raise ValueError("artifact metadata key is invalid or duplicated")
        values[key] = value.strip()
    return values


def parse_sha256_sidecar(text, expected_archive_name):
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if len(lines) != 1:
        raise ValueError("archive SHA-256 sidecar must contain exactly one line")
    parts = lines[0].split()
    if len(parts) != 2:
        raise ValueError("archive SHA-256 sidecar format is invalid")
    digest, name = parts
    if not HEX64.fullmatch(digest):
        raise ValueError("archive SHA-256 sidecar digest is malformed")
    if name.lstrip("*") != expected_archive_name:
        raise ValueError("archive SHA-256 sidecar name does not match archive")
    return digest


def _hash_stream_bounded(stream, label):
    digest = hashlib.sha256()
    total = 0
    while True:
        chunk = stream.read(1024 * 1024)
        if not chunk:
            break
        total += len(chunk)
        if total > MAX_ARTIFACT_READ_BYTES:
            raise ValueError(f"artifact member exceeds bounded read limit: {label}")
        digest.update(chunk)
    return digest.hexdigest(), total


def _hash_regular_file_bounded(path):
    try:
        info = os.lstat(path)
    except OSError as error:
        raise ValueError(f"artifact archive is missing: {Path(path).name}") from error
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise ValueError(f"artifact archive is not a regular file: {Path(path).name}")
    if info.st_size > MAX_ARTIFACT_READ_BYTES:
        raise ValueError("artifact archive exceeds bounded read limit")
    try:
        with open(path, "rb") as stream:
            digest, total = _hash_stream_bounded(stream, Path(path).name)
    except OSError as error:
        raise ValueError("artifact archive could not be read") from error
    return digest, total


def _binary_by_name(binaries):
    return {item["name"]: item for item in binaries if isinstance(item, dict)
            and isinstance(item.get("name"), str)}


def _verify_archive_binaries(archive_path, expected_binaries):
    expected_by_path = {
        item["path"]: item for item in expected_binaries if "path" in item
    }
    found = {}
    release_metadata = None
    with tarfile.open(archive_path, "r:gz") as archive:
        for member in archive:
            if not member.isfile():
                continue
            name = member.name
            parts = name.split("/")
            if len(parts) == 3 and parts[1] == "bin":
                path = f"{parts[1]}/{parts[2]}"
                if path not in expected_by_path:
                    raise ValueError(f"unexpected release binary in archive: {path}")
                stream = archive.extractfile(member)
                if stream is None:
                    raise ValueError(f"release binary could not be read: {path}")
                digest, total = _hash_stream_bounded(stream, path)
                if total != member.size:
                    raise ValueError(f"release binary size mismatch: {path}")
                found[path] = {
                    "name": parts[2],
                    "path": path,
                    "bytes": total,
                    "sha256": digest,
                }
            elif name.endswith("/release-metadata.json"):
                stream = archive.extractfile(member)
                raw = stream.read(64 * 1024 + 1) if stream is not None else b""
                if len(raw) > 64 * 1024:
                    raise ValueError("release-metadata.json exceeds size limit")
                try:
                    release_metadata = json.loads(raw.decode("utf-8"))
                except (UnicodeDecodeError, ValueError, RecursionError, OverflowError) as error:
                    raise ValueError("release-metadata.json is not valid JSON") from error
    missing = sorted(set(expected_by_path) - set(found))
    if missing:
        raise ValueError("release archive is missing expected binaries: " + ", ".join(missing))
    for path, expected in expected_by_path.items():
        actual = found[path]
        for field in ("name", "bytes", "sha256"):
            if actual[field] != expected[field]:
                raise ValueError(f"release binary {field} mismatch for {path}")
    return list(found.values()), release_metadata


def verify_release_artifact(platform_key, artifact_dir, *, expected=None):
    """Verify one downloaded CI release artifact against recorded frozen evidence."""
    if platform_key not in ("linux", "macos"):
        raise ValueError("unknown release artifact platform")
    evidence = copy.deepcopy(
        expected if expected is not None else FROZEN_RELEASE_ARTIFACT_EVIDENCE
    )
    spec = evidence[platform_key]
    directory = Path(artifact_dir)
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError(f"--{platform_key}-artifact-dir is not a regular directory")
    source_text = _read_regular_bounded(directory / "source-commit.txt", 4096).decode(
        "utf-8", errors="strict"
    ).strip()
    if source_text != FROZEN_BASE_SHA or source_text != spec["source_commit_file"]:
        raise ValueError(f"{platform_key} source-commit.txt does not match frozen source SHA")
    archive_path = directory / spec["archive_name"]
    archive_sha, archive_bytes = _hash_regular_file_bounded(archive_path)
    if archive_sha != spec["archive_sha256"]:
        raise ValueError(f"{platform_key} archive SHA-256 does not match recorded evidence")
    if archive_bytes != spec["archive_bytes"]:
        raise ValueError(f"{platform_key} archive byte size does not match recorded evidence")
    sidecar_path = directory / (spec["archive_name"] + ".sha256")
    sidecar_text = _read_regular_bounded(sidecar_path, 4096).decode(
        "utf-8", errors="strict"
    )
    sidecar_sha = parse_sha256_sidecar(sidecar_text, spec["archive_name"])
    if sidecar_sha != spec["archive_sha256_sidecar"] or sidecar_sha != archive_sha:
        raise ValueError(f"{platform_key} archive SHA-256 sidecar mismatch")
    binaries, metadata = _verify_archive_binaries(archive_path, spec["binaries"])
    live = {
        "artifact_dir_supplied": True,
        "live_verified": True,
        "source_commit_file_matches": True,
        "archive_sha256_sidecar_matches": True,
        "archive_sha256_matches_recorded": True,
        "archive_bytes_match_recorded": True,
        "extracted_binaries_match_recorded": True,
        "binaries_verified": len(binaries),
    }
    if platform_key == "macos":
        if not isinstance(metadata, dict):
            raise ValueError("macOS release-metadata.json is missing from archive")
        if metadata.get("schema_version") != RELEASE_METADATA_SCHEMA_VERSION:
            raise ValueError("macOS release-metadata.json schema version mismatch")
        for key, value in spec["release_metadata"].items():
            if metadata.get(key) != value:
                raise ValueError(f"macOS release-metadata.json mismatch for {key}")
        qualification_path = directory / "macos-qualification.txt"
        parsed_qualification = parse_key_value_file(
            _read_regular_bounded(qualification_path, 64 * 1024).decode(
                "utf-8", errors="strict"
            )
        )
        expected_qualification = spec["macos_qualification"]
        if parsed_qualification.get("verifier_checks") != str(
            expected_qualification["verifier_checks"]
        ):
            raise ValueError("macOS qualification verifier_checks mismatch")
        for key, value in expected_qualification.items():
            raw_expected = str(value)
            if key == "verifier_checks":
                continue
            if parsed_qualification.get(key) != raw_expected:
                raise ValueError(f"macOS qualification field mismatch for {key}")
        if parsed_qualification.get("tested_sha") != FROZEN_BASE_SHA:
            raise ValueError("macOS qualification tested_sha does not match frozen source")
        verifier_text = _read_regular_bounded(
            directory / "verifier.log", 64 * 1024
        ).decode("utf-8", errors="replace")
        install_text = _read_regular_bounded(
            directory / "install-verifier.log", 64 * 1024
        ).decode("utf-8", errors="replace")
        archive_ok_line = f"{spec['archive_name']}: OK"
        if archive_ok_line not in verifier_text or spec["archive_sha256"] not in verifier_text:
            raise ValueError("macOS verifier.log does not confirm archive SHA-256")
        if "native Apple Silicon" not in verifier_text or "33 checks" not in verifier_text:
            raise ValueError("macOS verifier.log does not confirm native Apple Silicon 33 checks")
        if archive_ok_line not in install_text:
            raise ValueError("macOS install-verifier.log does not confirm archive SHA-256")
        live.update({
            "release_metadata_matches_recorded": True,
            "macos_qualification_fields_match_recorded": True,
            "macos_qualification_tested_sha_matches": True,
            "verifier_log_confirms_native_apple_silicon_33_checks": True,
            "install_verifier_log_confirms_archive_ok": True,
        })
    else:
        if metadata is not None:
            raise ValueError("unexpected release-metadata.json in Linux archive")
        spec["release_metadata"] = {
            "present": False,
            "reason": "release-metadata.json is not present in the Linux x86_64 archive",
        }
    spec["source_commit_file"] = source_text
    spec["live_verification"] = live
    return evidence


def verify_release_artifacts(
    linux_dir=None,
    macos_dir=None,
    *,
    expected=None,
    expected_source_sha=FROZEN_BASE_SHA,
):
    evidence = copy.deepcopy(
        expected if expected is not None else FROZEN_RELEASE_ARTIFACT_EVIDENCE
    )
    if not isinstance(evidence, dict) or evidence.get("schema") != RELEASE_ARTIFACT_SCHEMA:
        raise ValueError("release artifact evidence schema is not supported")
    if not isinstance(evidence.get("source"), dict) or (
        evidence["source"].get("sha") != expected_source_sha
    ):
        raise ValueError("release artifact evidence source does not match frozen source")
    if evidence["source"].get("linux_source_commit_file") != expected_source_sha or (
        evidence["source"].get("macos_source_commit_file") != expected_source_sha
    ) or evidence["source"].get("macos_qualification_tested_sha") != expected_source_sha:
        raise ValueError("recorded source commit proof does not match frozen source")
    if linux_dir is not None:
        evidence = verify_release_artifact("linux", linux_dir, expected=evidence)
    else:
        evidence["linux"]["live_verification"] = {
            "artifact_dir_supplied": False,
            "live_verified": False,
            "reason": "Linux artifact directory not supplied; recorded frozen evidence used",
        }
    if macos_dir is not None:
        evidence = verify_release_artifact("macos", macos_dir, expected=evidence)
    else:
        evidence["macos"]["live_verification"] = {
            "artifact_dir_supplied": False,
            "live_verified": False,
            "reason": "macOS artifact directory not supplied; recorded frozen evidence used",
        }
    linux_live = evidence["linux"]["live_verification"].get("live_verified") is True
    macos_live = evidence["macos"]["live_verification"].get("live_verified") is True
    if linux_live and macos_live:
        status = "live-verified"
    elif linux_live or macos_live:
        status = "partial-live-verified"
    else:
        status = "frozen-recorded"
    evidence["verification_status"] = status
    evidence["verified_at"] = _utc_now()
    return evidence


def validate_release_artifact_evidence(evidence, *, expected_source_sha=FROZEN_BASE_SHA):
    missing = []
    reasons = []

    def add_missing(message):
        if message not in missing:
            missing.append(message)

    def add_reason(message):
        if message not in reasons:
            reasons.append(message)

    if not isinstance(evidence, dict):
        add_reason("release artifact evidence is not an object")
        return {"valid": False, "missing": missing, "reasons": reasons}
    if evidence.get("schema") != RELEASE_ARTIFACT_SCHEMA:
        add_reason("release artifact evidence schema is not supported")
    source = evidence.get("source")
    if not isinstance(source, dict):
        add_missing("release artifact source proof")
    else:
        if source.get("sha") in (None, ""):
            add_missing("release artifact source SHA")
        elif source.get("sha") != expected_source_sha:
            add_reason("release artifact source SHA does not match frozen source")
        if not isinstance(source.get("tree"), str) or not HEX40.fullmatch(source["tree"]):
            add_missing("release artifact source tree")
        for key in (
            "linux_source_commit_file", "macos_source_commit_file",
            "macos_qualification_tested_sha",
        ):
            if source.get(key) in (None, ""):
                add_missing(f"release artifact {key}")
            elif source.get(key) != expected_source_sha:
                add_reason(f"release artifact {key} does not match frozen source")
    for platform_key, role in (
        ("linux", "linux-reference"), ("macos", "native-apple-silicon")
    ):
        item = evidence.get(platform_key)
        if not isinstance(item, dict):
            add_missing(f"{platform_key} release artifact evidence")
            continue
        if item.get("platform_role") != role:
            add_reason(f"{platform_key} release artifact platform role mismatch")
        for field in ("workflow_run_url", "artifact_name", "archive_name", "version"):
            if not _valid_text(item.get(field), 512):
                add_missing(f"{platform_key} release artifact {field}")
        archive_sha = item.get("archive_sha256")
        if not isinstance(archive_sha, str) or not HEX64.fullmatch(archive_sha):
            add_missing(f"{platform_key} release archive SHA-256")
        sidecar = item.get("archive_sha256_sidecar")
        if isinstance(archive_sha, str) and sidecar != archive_sha:
            add_reason(f"{platform_key} archive SHA-256 sidecar does not match archive")
        if item.get("source_commit_file") != expected_source_sha:
            add_missing(f"{platform_key} source-commit.txt proof")
        binaries = _binary_by_name(item.get("binaries"))
        for required_name in REQUIRED_BINARIES:
            binary = binaries.get(required_name)
            if binary is None:
                add_missing(f"{platform_key} extracted binary {required_name}")
                continue
            if not isinstance(binary.get("sha256"), str) or not HEX64.fullmatch(
                binary["sha256"]
            ):
                add_missing(f"{platform_key} extracted binary digest {required_name}")
        runner = item.get("runner_metadata")
        if not isinstance(runner, dict):
            add_missing(f"{platform_key} runner metadata")
        else:
            expected_arch = "x86_64" if platform_key == "linux" else "arm64"
            expected_system = "Linux" if platform_key == "linux" else "Darwin"
            if runner.get("os_system") != expected_system or runner.get("arch") != expected_arch:
                add_reason(f"{platform_key} runner OS/architecture mismatch")
            for field, reason_field in (
                ("cpu", "cpu_reason"), ("ram_bytes", "ram_bytes_reason"),
                ("os_release", "os_release_reason"), ("compiler", "compiler_reason"),
                ("flags", "flags_reason"),
            ):
                if runner.get(field) is None:
                    if not _valid_text(runner.get(reason_field), 512):
                        add_missing(f"{platform_key} runner {field} unavailable reason")
                elif field in ("cpu", "os_release") and not isinstance(runner[field], str):
                    add_reason(f"{platform_key} runner {field} is invalid")
    mac = evidence.get("macos") if isinstance(evidence.get("macos"), dict) else {}
    qualification = mac.get("macos_qualification")
    if not isinstance(qualification, dict):
        add_missing("macos qualification proof fields")
    else:
        if qualification.get("platform") != "Darwin" or (
            qualification.get("architecture") != "arm64"
        ):
            add_reason("macOS qualification must be Darwin/arm64")
        if qualification.get("tested_sha") != expected_source_sha:
            add_reason("macOS qualification tested_sha does not match frozen source")
        if qualification.get("verifier_checks") != 33:
            add_missing("macOS qualification verifier_checks = 33")
        if qualification.get("archive_sha256") != mac.get("archive_sha256"):
            add_reason("macOS qualification archive SHA-256 mismatch")
        if not _valid_text(qualification.get("runner_url"), 512):
            add_missing("macOS qualification runner URL")
        for key in (
            "explicit_entry_path", "live_entry_path", "pagination_101",
            "local_calendar_boundary", "source_mutation_refusal",
            "private_sentinel_absence", "private_operation_denial",
        ):
            if qualification.get(key) != "passed":
                add_missing(f"macOS qualification check {key}")
    valid = not missing and not reasons
    return {"valid": valid, "missing": missing, "reasons": reasons}


def artifact_provenance_from_evidence(
    artifacts,
    *,
    local_platform=None,
    generated_at=None,
    seed=DEFAULT_SEED,
    command=None,
):
    """Build provenance from verified release artifacts plus honest local host metadata."""
    check = validate_release_artifact_evidence(artifacts)
    if not check["valid"]:
        detail = "; ".join(check["missing"] + check["reasons"])
        raise ValueError(f"release artifact evidence is incomplete or invalid: {detail}")
    timestamp = generated_at or artifacts.get("verified_at") or _utc_now()
    artifacts_copy = copy.deepcopy(artifacts)
    artifacts_copy.setdefault("verification_status", "frozen-recorded")
    artifacts_copy.setdefault("verified_at", timestamp)
    if local_platform is None:
        local_platform = collect_local_platform(generated_at=timestamp)
    local_ok = (
        isinstance(local_platform, dict)
        and local_platform.get("role") == "linux-reference"
        and isinstance(local_platform.get("os"), dict)
        and local_platform["os"].get("system") == "Linux"
        and local_platform.get("arch") == "x86_64"
    )
    linux = artifacts["linux"]
    macos = artifacts["macos"]
    linux_binaries = copy.deepcopy(linux["binaries"])
    macos_binaries = copy.deepcopy(macos["binaries"])
    linux_unavailable = {} if local_ok else {
        "os.release": "local verification host is not Linux/x86_64",
        "cpu": "local verification host is not Linux/x86_64",
        "ram_bytes": "local verification host is not Linux/x86_64",
        "compiler": "local verification host is not Linux/x86_64",
        "flags": "local verification host is not Linux/x86_64",
    }
    linux_platform = {
        "role": "linux-reference",
        "metadata_scope": "local-verification-host",
        "os": {
            "system": "Linux",
            "release": local_platform["os"].get("release") if local_ok else None,
        },
        "arch": "x86_64",
        "cpu": local_platform.get("cpu") if local_ok else None,
        "ram_bytes": local_platform.get("ram_bytes") if local_ok else None,
        "compiler": (
            copy.deepcopy(local_platform.get("compiler")) if local_ok else None
        ),
        "flags": copy.deepcopy(local_platform.get("flags")) if local_ok else None,
        "binaries": linux_binaries,
        "python": local_platform.get("python") if local_ok else None,
        "sqlite": local_platform.get("sqlite") if local_ok else None,
        "unavailable": linux_unavailable,
        "host_metadata_source": "local-verification-host",
        "ci_runner_metadata": copy.deepcopy(linux["runner_metadata"]),
        "ci_release_artifact": {
            "workflow_run_url": linux["workflow_run_url"],
            "workflow_run_id": linux["workflow_run_id"],
            "artifact_name": linux["artifact_name"],
            "archive_name": linux["archive_name"],
            "archive_sha256": linux["archive_sha256"],
            "version": linux["version"],
        },
    }
    macos_unavailable = {
        "os.release": macos["runner_metadata"]["os_release_reason"],
        "cpu": macos["runner_metadata"]["cpu_reason"],
        "ram_bytes": macos["runner_metadata"]["ram_bytes_reason"],
        "compiler": macos["runner_metadata"]["compiler_reason"],
        "flags": macos["runner_metadata"]["flags_reason"],
    }
    native_platform = {
        "role": "native-apple-silicon",
        "metadata_scope": "ci-release-artifact",
        "os": {"system": "Darwin", "release": None},
        "arch": "arm64",
        "cpu": None,
        "ram_bytes": None,
        "compiler": None,
        "flags": None,
        "binaries": macos_binaries,
        "unavailable": macos_unavailable,
        "ci_runner_metadata": copy.deepcopy(macos["runner_metadata"]),
        "ci_release_artifact": {
            "workflow_run_url": macos["workflow_run_url"],
            "runner_url": macos["runner_url"],
            "workflow_run_id": macos["workflow_run_id"],
            "artifact_name": macos["artifact_name"],
            "archive_name": macos["archive_name"],
            "archive_sha256": macos["archive_sha256"],
            "version": macos["version"],
            "release_metadata_schema_version": macos[
                "release_metadata_schema_version"
            ],
        },
    }
    qualification = copy.deepcopy(macos["macos_qualification"])
    proof = {
        "source_sha": qualification["tested_sha"],
        "os_system": qualification["platform"],
        "os_release": None,
        "arch": qualification["architecture"],
        "chip": None,
        "unavailable": {
            "os_release": "not recorded in macos-qualification.txt",
            "chip": (
                "not recorded in macos-qualification.txt or the downloaded "
                "release artifact"
            ),
        },
        "collected_at": timestamp,
        "command": command or (
            "sha256sum -c agenturm-0.3.30-macos-aarch64.tar.gz.sha256; "
            "python3 scripts/storage_v2_baseline.py --linux-artifact-dir "
            "<linux-artifact> --macos-artifact-dir <macos-artifact>"
        ),
        "version": qualification["version"],
        "tested_sha": qualification["tested_sha"],
        "archive_name": qualification["archive_name"],
        "archive_sha256": qualification["archive_sha256"],
        "verifier_checks": qualification["verifier_checks"],
        "runner_url": qualification["runner_url"],
        "qualification_fields": qualification,
        "verifier_log": copy.deepcopy(macos["verifier_log"]),
        "install_verifier_log": copy.deepcopy(macos["install_verifier_log"]),
    }
    return {
        "schema": PROVENANCE_SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "generated_at": timestamp,
        "seed": seed,
        "source": {
            "sha": artifacts["source"]["sha"],
            "tree": artifacts["source"]["tree"],
            "source_commit_proof": copy.deepcopy(artifacts["source"]),
        },
        "platforms": [linux_platform, native_platform],
        "native_apple_silicon_proof": proof,
        "release_artifacts": artifacts_copy,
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

        unavailable = item.get("unavailable")
        if not isinstance(unavailable, dict):
            unavailable = {}

        def unavailable_reason(field):
            value = unavailable.get(field)
            return value if _valid_text(value, 512) else None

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
                if release is None and unavailable_reason("os.release"):
                    release = None
                elif release is not None:
                    add_reason(f"OS release for {role_label} is invalid")
                    release = None
                else:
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
            if not unavailable_reason("cpu"):
                add_missing(f"CPU metadata for {role_label}")
        elif not _valid_text(cpu, MAX_TEXT_LENGTH):
            add_reason(f"CPU metadata for {role_label} is invalid")

        ram_bytes = item.get("ram_bytes")
        if ram_bytes is None:
            if not unavailable_reason("ram_bytes"):
                add_missing(f"RAM bytes for {role_label}")
        elif (
            isinstance(ram_bytes, bool)
            or not isinstance(ram_bytes, int)
            or not 0 < ram_bytes <= (1 << 63) - 1
        ):
            add_reason(f"RAM bytes for {role_label} is invalid")

        compiler = item.get("compiler")
        if compiler is None:
            if not unavailable_reason("compiler"):
                add_missing(f"compiler metadata for {role_label}")
        elif not isinstance(compiler, dict):
            add_reason(f"compiler metadata for {role_label} is invalid")
        else:
            for tool in ("rustc", "cargo"):
                value = compiler.get(tool)
                if _valid_text(value, MAX_TEXT_LENGTH):
                    continue
                if value is None and unavailable_reason("compiler"):
                    continue
                if value is None:
                    add_missing(f"compiler {tool} version for {role_label}")
                else:
                    add_reason(f"compiler {tool} version for {role_label} is invalid")

        flags = item.get("flags")
        if flags is None:
            if not unavailable_reason("flags"):
                add_missing(f"build flags for {role_label}")
        elif not isinstance(flags, dict):
            add_reason(f"build flags for {role_label} is invalid")
        else:
            if not _valid_text(flags.get("profile"), 64):
                if flags.get("profile") is None and unavailable_reason("flags"):
                    pass
                elif flags.get("profile") is not None:
                    add_reason(f"build profile flag for {role_label} is invalid")
                else:
                    add_missing(f"build profile flag for {role_label}")
            cargo_flags = flags.get("cargo_flags")
            if cargo_flags is None and unavailable_reason("flags"):
                pass
            elif not isinstance(cargo_flags, list) or any(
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
            "metadata_scope": item.get("metadata_scope"),
            "unavailable": copy.deepcopy(unavailable),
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
        proof_unavailable = proof.get("unavailable")
        if not isinstance(proof_unavailable, dict):
            proof_unavailable = {}
        chip = proof.get("chip")
        if chip in (None, ""):
            if not _valid_text(proof_unavailable.get("chip"), 512):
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
            "verifier_checks": proof.get("verifier_checks"),
            "runner_url": proof.get("runner_url") if isinstance(
                proof.get("runner_url"), str
            ) else None,
            "unavailable": copy.deepcopy(proof_unavailable),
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


def baseline_ci_result():
    return copy.deepcopy(CI_BASELINE_EVIDENCE)


def baseline_parity_evidence():
    """Passing A03 baseline-SQLite CI evidence; candidate parity is deferred."""
    return {
        "schema": BASELINE_CI_EVIDENCE_SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "kind": "a03-baseline-parity",
        "ticket": A03_EVIDENCE["ticket"],
        "evidence_commit": A03_EVIDENCE["commit"],
        "paths": list(A03_EVIDENCE["paths"]),
        "tests": list(A03_EVIDENCE["tests"]),
        "file_sha256": dict(A03_EVIDENCE["file_sha256"]),
        "source_sha": FROZEN_BASE_SHA,
        "scope": "baseline-sqlite",
        "scope_statement": (
            "Baseline SQLite at frozen f7e86a31; candidate compact+Zstd parity "
            "deferred to C10 qualification"
        ),
        "covers_baseline_design_decision": True,
        "candidate_result_claimed": False,
        "candidate_qualification_deferred_to": "C10",
        "result_present": True,
        "passed": True,
        "result": baseline_ci_result(),
        "reason": None,
    }


def baseline_fault_evidence():
    """Passing A04 baseline-SQLite CI evidence; candidate fault is deferred."""
    return {
        "schema": BASELINE_CI_EVIDENCE_SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "kind": "a04-baseline-fault",
        "ticket": A04_EVIDENCE["ticket"],
        "evidence_commit": A04_EVIDENCE["commit"],
        "paths": list(A04_EVIDENCE["paths"]),
        "tests": list(A04_EVIDENCE["tests"]),
        "file_sha256": dict(A04_EVIDENCE["file_sha256"]),
        "source_sha": FROZEN_BASE_SHA,
        "scope": "baseline-sqlite",
        "scope_statement": (
            "Baseline SQLite at frozen f7e86a31; candidate compact+Zstd fault "
            "evidence deferred to D08 qualification"
        ),
        "covers_baseline_design_decision": True,
        "candidate_result_claimed": False,
        "candidate_qualification_deferred_to": "D08",
        "result_present": True,
        "passed": True,
        "result": baseline_ci_result(),
        "reason": None,
    }


def candidate_qualification_status():
    """Candidate compact+Zstd qualification remains pending and unattached."""
    return {
        "schema": CANDIDATE_QUALIFICATION_SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "design_id": DESIGN_ID,
        "design_name": DESIGN_NAME,
        "status": "pending-candidate-qualification",
        "result_present": False,
        "passed": None,
        "blocks_design_approval": False,
        "blocks_production_acceptance": True,
        "required_for": ["C10", "D08"],
        "a03_candidate_parity": {
            "status": "pending",
            "result_present": False,
            "passed": None,
            "scope": "candidate compact SQLite with in-store Zstd blocks",
            "deferred_to": "C10",
            "required_evidence": (
                "A03 cross-store equivalence tests and passing result for the "
                "implemented compact+Zstd candidate layout"
            ),
        },
        "a04_candidate_fault": {
            "status": "pending",
            "result_present": False,
            "passed": None,
            "scope": "candidate compact SQLite with in-store Zstd blocks",
            "deferred_to": "D08",
            "required_evidence": (
                "A04 crash/writer-race fault tests and passing result for the "
                "implemented compact+Zstd candidate layout"
            ),
        },
        "note": (
            "Candidate compact+Zstd A03/A04 results are not attached and are not "
            "claimed; baseline CI evidence supports design approval only. C10/D08 "
            "must qualify the candidate layout before production acceptance."
        ),
    }


# Backward-compatible names retained for existing callers/tests; both now
# return baseline CI evidence rather than fabricated candidate results.
def actual_parity_evidence():
    return baseline_parity_evidence()


def actual_fault_evidence():
    return baseline_fault_evidence()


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
    if not isinstance(targets, dict):
        problems.append("comparison compact/archived target measurements are missing")
    else:
        for key, label in (
            ("compact", "compact"), ("archived_zstd_blocks", "archived zstd-blocks")
        ):
            target = targets.get(key)
            if not isinstance(target, dict):
                problems.append(f"comparison {label} target measurements are missing")
                continue
            if target.get("measured") is not True:
                problems.append(f"comparison {label} target measurement is missing")
            if target.get("parity_checks_all_true") is not True:
                problems.append(f"comparison {label} target parity evidence is missing")
            counted = target.get("counted_bytes")
            if not (
                isinstance(counted, int)
                and not isinstance(counted, bool)
                and counted > 0
            ):
                problems.append(f"comparison {label} target counted bytes are missing")
    if problems:
        for problem in problems:
            missing.append(problem)
        return {"passed": False, "reason": "; ".join(problems)}
    return {"passed": True, "reason": None}


BASELINE_EVIDENCE_EXPECTATIONS = {
    "a03-baseline-parity": {
        "commit": A03_EVIDENCE["commit"],
        "paths": A03_EVIDENCE["paths"],
        "tests": A03_EVIDENCE["tests"],
        "file_sha256": A03_EVIDENCE["file_sha256"],
        "deferred_to": "C10",
        "scope_terms": ("baseline sqlite", "candidate compact+zstd", "parity", "c10"),
    },
    "a04-baseline-fault": {
        "commit": A04_EVIDENCE["commit"],
        "paths": A04_EVIDENCE["paths"],
        "tests": A04_EVIDENCE["tests"],
        "file_sha256": A04_EVIDENCE["file_sha256"],
        "deferred_to": "D08",
        "scope_terms": ("baseline sqlite", "candidate compact+zstd", "fault", "d08"),
    },
}

CI_PROVENANCE_KEYS = (
    "provider", "run_id", "run_url", "run_name", "head_sha", "conclusion",
    "job_name", "job_conclusion", "job_url", "workflow_path",
    "workflow_sha256", "test_step", "metadata_verification_command",
)


def _baseline_evidence_gate_check(label, evidence, kind, missing, reasons):
    """Validate baseline-SQLite A03/A04 CI evidence for the design decision.

    Missing/malformed/failed baseline CI evidence blocks design approval; the
    candidate compact+Zstd qualification is tracked separately and never
    fabricated as present here.
    """
    if not isinstance(evidence, dict):
        missing.append(f"{label} evidence")
        return {"passed": False, "reason": f"{label} evidence is missing"}
    expected = BASELINE_EVIDENCE_EXPECTATIONS[kind]
    problems = []
    if evidence.get("schema") != BASELINE_CI_EVIDENCE_SCHEMA:
        problems.append(f"{label} evidence schema is not supported")
    if evidence.get("schema_version") != SCHEMA_VERSION:
        problems.append(f"{label} evidence schema version is not supported")
    if evidence.get("kind") != kind:
        problems.append(f"{label} evidence kind does not match")
    if evidence.get("source_sha") != FROZEN_BASE_SHA:
        problems.append(
            f"{label} evidence frozen source SHA does not match {FROZEN_BASE_SHA}"
        )
    if evidence.get("scope") != "baseline-sqlite":
        problems.append(f"{label} evidence scope must be baseline-sqlite")
    scope_statement = evidence.get("scope_statement")
    if not _valid_text(scope_statement, 512) or not all(
        term in scope_statement.lower() for term in expected["scope_terms"]
    ):
        problems.append(
            f"{label} evidence scope statement is missing or does not defer "
            f"candidate compact+Zstd qualification to {expected['deferred_to']}"
        )
    if evidence.get("covers_baseline_design_decision") is not True:
        problems.append(f"{label} evidence does not cover the baseline design decision")
    if evidence.get("candidate_result_claimed") is not False:
        problems.append(f"{label} evidence must not claim candidate compact+Zstd results")
    if evidence.get("candidate_qualification_deferred_to") != expected["deferred_to"]:
        problems.append(
            f"{label} evidence must defer candidate qualification to "
            f"{expected['deferred_to']}"
        )
    if evidence.get("evidence_commit") != expected["commit"]:
        problems.append(
            f"{label} evidence commit does not match linked evidence "
            f"{expected['commit']}"
        )
    if list(evidence.get("paths") or []) != list(expected["paths"]):
        problems.append(f"{label} evidence paths do not match linked files")
    if list(evidence.get("tests") or []) != list(expected["tests"]):
        problems.append(f"{label} evidence tests do not match linked tests")
    if evidence.get("file_sha256") != expected["file_sha256"]:
        problems.append(f"{label} evidence file hashes do not match linked files")
    if evidence.get("result_present") is not True:
        problems.append(f"{label} evidence result is missing")
    if evidence.get("passed") is not True:
        problems.append(f"{label} evidence did not pass")
    result = evidence.get("result")
    if not isinstance(result, dict):
        problems.append(f"{label} evidence CI result provenance is missing")
    else:
        for key in CI_PROVENANCE_KEYS:
            if result.get(key) != CI_BASELINE_EVIDENCE[key]:
                problems.append(
                    f"{label} evidence CI provenance {key} does not match the "
                    "frozen baseline CI run"
                )
        if result.get("metadata_verified_read_only") is not True:
            problems.append(
                f"{label} evidence CI metadata verification is not recorded"
            )
    if problems:
        for problem in problems:
            if problem not in missing:
                missing.append(problem)
        reason = evidence.get("reason")
        return {
            "passed": False,
            "reason": "; ".join(problems),
            "result_present": evidence.get("result_present") is True,
            "scope": evidence.get("scope") if isinstance(evidence.get("scope"), str) else None,
            "evidence_reason": reason if isinstance(reason, str) else None,
        }
    return {
        "passed": True,
        "reason": None,
        "result_present": True,
        "scope": "baseline-sqlite",
    }


def evaluate_qualification_gate(
    *,
    provenance_result,
    fixtures_result,
    comparison_evidence,
    baseline_parity_evidence=None,
    baseline_fault_evidence=None,
    parity_evidence=None,
    fault_evidence=None,
):
    """Evaluate design approval eligibility; final approval is orchestrator-owned.

    Baseline A03/A04 CI evidence supports the A06 design decision. Candidate
    compact+Zstd parity/fault qualification remains pending for C10/D08 and is
    reported separately, never fabricated as present and never blocking A06
    design approval once baseline evidence and A05 comparison are qualified.
    """
    if baseline_parity_evidence is None:
        baseline_parity_evidence = parity_evidence
    if baseline_fault_evidence is None:
        baseline_fault_evidence = fault_evidence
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

    fixtures_qualified = (
        isinstance(fixtures_result, dict) and fixtures_result.get("qualified") is True
    )
    fixtures_full = bool(
        fixtures_qualified
        and fixtures_result.get("fixture_set") == "full"
        and fixtures_result.get("all_seven_required") is True
        and list(fixtures_result.get("required_families") or []) == list(FAMILY_ORDER)
    )
    if not fixtures_qualified:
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
        missing.append("all seven A01 fixture families")
        fixtures_full = False
    if fixtures_qualified and not fixtures_full:
        if fixtures_result.get("fixture_set") != "full":
            missing.append(
                f"fixture_set {fixtures_result.get('fixture_set')!r} is not full "
                "for final approval"
            )
        if fixtures_result.get("all_seven_required") is not True:
            missing.append("full seven-family A01 fixture set")
        if list(fixtures_result.get("required_families") or []) != list(FAMILY_ORDER):
            missing.append("all seven full A01 fixture families")
    f_ok = bool(fixtures_qualified and fixtures_full and len(
        fixtures_result.get("passed_families") or []
    ) == 7)

    comparison_check = _comparison_gate_check(comparison_evidence, missing, reasons)
    parity_check = _baseline_evidence_gate_check(
        "baseline A03 parity", baseline_parity_evidence,
        "a03-baseline-parity", missing, reasons,
    )
    fault_check = _baseline_evidence_gate_check(
        "baseline A04 fault", baseline_fault_evidence,
        "a04-baseline-fault", missing, reasons,
    )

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
    candidate_qualification = candidate_qualification_status()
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
        "design_approval": {
            "status": "eligible-for-orchestrator-approval" if eligible else "pending",
            "eligible_for_approval": eligible,
            "approved": False,
            "owner": "orchestrator (Beads; not written by A06)",
            "orchestrator_action_required": True,
            "beads_write_performed": False,
        },
        "candidate_qualification": copy.deepcopy(candidate_qualification),
        "production_acceptance": {
            "status": "pending-candidate-qualification",
            "eligible": False,
            "required_for": ["C10", "D08"],
            "blocked_until": [
                "C10 candidate compact+Zstd A03 parity qualification",
                "D08 candidate compact+Zstd A04 fault qualification",
            ],
            "blocks_design_approval": False,
            "design_approval_does_not_imply_production_acceptance": True,
        },
        "requirements": {
            "provenance": {"passed": p_ok, "status": (provenance_result or {}).get("status")},
            "native_apple_silicon": {"passed": native_ok},
            "fixtures": {
                "passed": f_ok,
                "status": (fixtures_result or {}).get("status"),
                "fixture_set": (fixtures_result or {}).get("fixture_set"),
                "full_set_required": True,
            },
            "comparison": comparison_check,
            "baseline_a03_parity": parity_check,
            "baseline_a04_fault": fault_check,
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
    release_artifacts=None,
    tree_override_reason=None,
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
    parity = baseline_parity_evidence()
    fault = baseline_fault_evidence()
    gate = evaluate_qualification_gate(
        provenance_result=provenance_result,
        fixtures_result=fixtures_result,
        comparison_evidence=comparison,
        baseline_parity_evidence=parity,
        baseline_fault_evidence=fault,
    )
    if release_artifacts is None and isinstance(provenance, dict):
        embedded = provenance.get("release_artifacts")
        if isinstance(embedded, dict):
            release_artifacts = embedded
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
            "tree_override_reason": tree_override_reason,
        },
        "provenance": {
            "schema": PROVENANCE_SCHEMA,
            "schema_version": SCHEMA_VERSION,
            "record": copy.deepcopy(provenance),
            "qualification": provenance_result,
        },
        "release_artifacts": (
            copy.deepcopy(release_artifacts) if isinstance(release_artifacts, dict)
            else None
        ),
        "fixtures": _format_fixture_metadata_for_output(fixtures_result),
        "evidence": {
            "a01": copy.deepcopy(A01_EVIDENCE),
            "baseline_a03_parity": parity,
            "baseline_a04_fault": fault,
            "a05_comparison": comparison,
        },
        "baseline_evidence": {
            "schema": BASELINE_CI_EVIDENCE_SCHEMA,
            "schema_version": SCHEMA_VERSION,
            "scope": "baseline-sqlite",
            "a03_parity": copy.deepcopy(parity),
            "a04_fault": copy.deepcopy(fault),
            "candidate_compact_zstd_results_attached": False,
        },
        "candidate_qualification": copy.deepcopy(gate["candidate_qualification"]),
        "production_acceptance": copy.deepcopy(gate["production_acceptance"]),
        "comparison": comparison,
        "recommendation": gate["recommendation"],
        "qualification_gate": gate,
        "design_approval": {
            "status": (
                "ready-for-orchestrator-approval"
                if gate["eligible_for_approval"] else "pending"
            ),
            "owner": "orchestrator (Beads; A06 never writes Beads)",
            "approved": False,
            "eligible_for_approval": gate["eligible_for_approval"],
            "orchestrator_action_required": True,
            "beads_write_performed": False,
        },
        "limitations": [
            "metadata-only synthetic baseline; no operator database or provider files",
            "release artifact hashes and native proof are never fabricated; check release_artifacts verification status for live-verified versus recorded frozen evidence",
            "A01 full workloads were not executed on the native Apple Silicon release binaries; fixture counts/digests come from the deterministic expected projection",
            "A05 comparison is a reference study on standard-smoke; no combined compact+Zstd layout measurement exists",
            "baseline A03 parity and A04 fault evidence comes from successful CI run 50138436454 at frozen f7e86a31 for baseline SQLite; candidate compact+Zstd A03/A04 results are not attached and remain pending for C10/D08 production acceptance",
        ],
        "handoff": {
            "native_apple_silicon": (
                "Verify downloaded CI release artifacts with --linux-artifact-dir "
                "and --macos-artifact-dir against the frozen source SHA "
                f"{FROZEN_BASE_SHA}; candidate compact+Zstd parity/fault qualification "
                "is deferred to C10/D08 production acceptance."
            ),
            "beads": (
                "orchestrator-owned; once baseline CI evidence, provenance, full "
                "fixtures and A05 comparison are independently verified, orchestrator "
                "may record design approval in Beads; candidate layout results remain "
                "required for C10/D08 production acceptance"
            ),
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


def validate_tree_override(args):
    """Require an explicit justification for overriding the frozen base tree."""
    override = (
        args.expected_tree_sha != FROZEN_BASE_TREE
        or (args.tree_sha is not None and args.tree_sha != FROZEN_BASE_TREE)
    )
    if override and not _valid_text(args.tree_override_reason, 512):
        raise ValueError("explicit tree SHA override requires --tree-override-reason")
    return True


def build_arg_parser():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo-root", type=Path, default=SCRIPT_DIR.parent,
        help="repository root used only to resolve the frozen tree SHA",
    )
    parser.add_argument(
        "--source-sha", default=FROZEN_BASE_SHA,
        help="frozen integrated source commit SHA (default: A06 frozen base)",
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
        "--expected-tree-sha", default=FROZEN_BASE_TREE,
        help=(
            "required frozen tree SHA for qualification "
            "(default: frozen A06 base tree)"
        ),
    )
    parser.add_argument(
        "--tree-override-reason", default=None,
        help="required justification when overriding the frozen tree SHA explicitly",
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
        "--linux-artifact-dir", type=Path, default=None,
        help="downloaded Linux x86_64 CI release artifact directory to verify live",
    )
    parser.add_argument(
        "--macos-artifact-dir", type=Path, default=None,
        help="downloaded macOS arm64 CI release artifact directory to verify live",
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
    return parser


def main(argv=None):
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    if not 0 <= args.seed < 2**32:
        parser.error("--seed must be an unsigned 32-bit integer")
    if not isinstance(args.source_sha, str) or not HEX40.fullmatch(args.source_sha):
        parser.error("--source-sha must be a 40-character lowercase hex commit SHA")
    if not isinstance(args.expected_source_sha, str) or not HEX40.fullmatch(
        args.expected_source_sha
    ):
        parser.error("--expected-source-sha must be a 40-character lowercase hex SHA")
    if not isinstance(args.expected_tree_sha, str) or not HEX40.fullmatch(
        args.expected_tree_sha
    ):
        parser.error("--expected-tree-sha must be a 40-character lowercase hex tree SHA")
    try:
        validate_tree_override(args)
    except ValueError as error:
        parser.error(str(error))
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

    timestamp = _utc_now()
    release_artifacts = None
    try:
        if args.provenance:
            provenance = load_provenance_files(args.provenance)
            if args.linux_artifact_dir or args.macos_artifact_dir:
                release_artifacts = verify_release_artifacts(
                    args.linux_artifact_dir, args.macos_artifact_dir,
                    expected_source_sha=FROZEN_BASE_SHA,
                )
        elif args.binary_dir is not None:
            provenance = build_local_provenance(
                source_sha=args.source_sha,
                tree_sha=tree_sha,
                seed=args.seed,
                binary_dir=args.binary_dir,
                build_command=args.build_command,
                generated_at=timestamp,
                command=(
                    "python3 scripts/storage_v2_baseline.py --source-sha "
                    f"{args.source_sha}"
                ),
            )
        elif args.source_sha == FROZEN_BASE_SHA:
            release_artifacts = verify_release_artifacts(
                args.linux_artifact_dir, args.macos_artifact_dir,
                expected_source_sha=FROZEN_BASE_SHA,
            )
            provenance = artifact_provenance_from_evidence(
                release_artifacts,
                generated_at=timestamp,
                seed=args.seed,
            )
        else:
            if args.linux_artifact_dir or args.macos_artifact_dir:
                raise ValueError(
                    "release artifact directories require the frozen integrated source SHA"
                )
            provenance = build_local_provenance(
                source_sha=args.source_sha,
                tree_sha=tree_sha,
                seed=args.seed,
                binary_dir=args.binary_dir,
                build_command=args.build_command,
                generated_at=timestamp,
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
        release_artifacts=release_artifacts,
        tree_override_reason=args.tree_override_reason,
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
