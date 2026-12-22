#!/usr/bin/env python3
"""Fail-closed C10 qualification gate for compact schema-36 storage evidence.

The gate consumes an explicit evidence bundle and artifact root. It does not
create stores, run benchmarks, read Agenturm homes, or infer missing
measurements. Fixture layouts must be disposable synthetic stores; CI test
artifacts are checked against live GitHub run metadata and artifact digests.
"""

import argparse
import hashlib
import io
import json
import math
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import zipfile
from pathlib import PurePosixPath

sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import storage_v2_compare as compare  # noqa: E402
import storage_v2_profile as profile  # noqa: E402
import storage_v2_baseline as baseline  # noqa: E402


SCHEMA = "agenturm-storage-v2-compact-gate/2"
EVIDENCE_SCHEMA = "agenturm-storage-v2-compact-evidence/2"
ALLOCATION_SCHEMA = "agenturm-storage-v2-allocation-evidence/2"
RUN_RESULT_SCHEMA = "agenturm-storage-v2-compact-run-result/1"
PERFORMANCE_SCHEMA = "agenturm-storage-v2-compact-performance/1"
DEFAULT_SEED = baseline.DEFAULT_SEED
REQUIRED_FIXTURES = tuple(baseline.FAMILY_ORDER)
REQUIRED_SIZE_FIXTURES = ("standard", "tool-heavy")
# The storage objective was revised from a 50% minimum to strictly more than
# 40%. Use integer arithmetic so the exact boundary is stable across platforms.
MINIMUM_STORAGE_REDUCTION_BASIS_POINTS = 4_000
REQUIRED_A03_TESTS = (
    "v2_compact_qualification::v2_a03_compact_observation_snapshots_match_v1",
)
REQUIRED_A04_TESTS = (
    "v2_compact_qualification::v2_a04_compact_precommit_kill_preserves_checkpoint",
    "v2_compact_qualification::v2_a04_compact_postcommit_kill_keeps_replayable_commit",
    "v2_compact_qualification::v2_a04_compact_failed_admission_rolls_back_rows_receipt_and_cursor",
)
TRACE_OVERFLOW_TEST = (
    "v2_compact_qualification::v2_a03_compact_trace_overflow_matches_v1_partial_coverage"
)
REQUIRED_PERFORMANCE_TESTS = (
    "catalog_first_page_load_stays_bounded_on_telemetry_heavy_history",
)
REPOSITORY = "abhishekash/agenturm"
WORKFLOW_PATH = ".github/workflows/ci.yml"
CI_JOB_NAME = "Rust protocol and plugin adapters"
RUN_ARTIFACT_NAMES = {
    "a03": "agenturm-c10-a03",
    "a04": "agenturm-c10-a04",
}
EXPECTED_INVOCATIONS = {
    "a03": {
        "argv": [
            "cargo", "test", "--locked", "--color", "never", "-p",
            "agenturm-store", "--lib", "v2_compact_qualification::v2_a03_", "--",
            "--nocapture",
        ],
        "environment": {},
        "tests": (*REQUIRED_A03_TESTS, TRACE_OVERFLOW_TEST),
    },
    "a04": {
        "argv": [
            "cargo", "test", "--locked", "--color", "never", "-p",
            "agenturm-store", "--lib", "v2_compact_qualification::v2_a04_", "--",
            "--nocapture",
        ],
        "environment": {},
        "tests": REQUIRED_A04_TESTS,
    },
}
PERFORMANCE_COMMAND = (
    "AGENTURM_CATALOG_BENCH_REPEATS=4 cargo test --release --locked "
    "-p agenturm-store benchmark_million_observation_roster -- "
    "--ignored --nocapture"
)
INTERACTION_ROSTER_BUDGET_MS = 2_000.0
MAX_EVIDENCE_BYTES = 4 * 1024 * 1024
MAX_LAYOUT_BYTES = 2 * 1024 * 1024 * 1024
MAX_LAYOUT_FILES = 20_000
MAX_RUN_ARTIFACT_BYTES = 64 * 1024 * 1024
MAX_RUN_RESULT_BYTES = 64 * 1024
MAX_RUN_LOG_BYTES = 16 * 1024 * 1024
MAX_TEXT_LENGTH = 2_048
MAX_SUPPORTED_INTEGER = (1 << 63) - 1
HEX40 = re.compile(r"^[0-9a-f]{40}$")
HEX64 = re.compile(r"^[0-9a-f]{64}$")
TEST_LINE = re.compile(r"^test\s+([A-Za-z0-9_:]+)\s+\.\.\.\s+(ok|FAILED|ignored)\s*$")
RESULT_LINE = re.compile(r"^test result: (ok|FAILED)\.\s+(\d+) passed;\s+(\d+) failed;")
TRACE_OVERFLOW_LINE = "C10_TRACE_OVERFLOW v1=partial compact=partial"

# File inventory categories are summed once. SQLite page attribution below is
# logical database metadata, not physical bytes added to the file inventory.
FILE_ROLES = (
    "main",
    "wal",
    "shm",
    "journal",
    "index",
    "auxiliary",
    "replay",
    "blocks",
    "other",
)
SQLITE_CATEGORIES = tuple(profile.CATEGORIES)
PERFORMANCE_OPERATIONS = ("commit", "roster_refresh")
INTEGRATION_REQUIREMENTS = (
    "schema_36_compact_shape",
    "migration_from_schema_35",
    "store_open_dispatch",
    "store_collector_dispatch",
    "store_read_only_dispatch",
    "compact_admission_dispatch",
    "compact_push_export_dispatch",
    "compact_c08_c09_reader_dispatch",
    "compact_retention_grant_payload_dispatch",
    "compact_receipt_helpers_dispatch",
    "writer_lease_and_private_checks_preserved",
    "post_migration_reopen",
)


def _is_int(value):
    return isinstance(value, int) and not isinstance(value, bool)


def _valid_text(value, limit=MAX_TEXT_LENGTH):
    return (
        isinstance(value, str)
        and 0 < len(value) <= limit
        and value.isascii()
        and not any(ord(character) < 0x20 for character in value)
    )


def _nonnegative_integer(value):
    return _is_int(value) and 0 <= value <= MAX_SUPPORTED_INTEGER


def _positive_integer(value):
    return _nonnegative_integer(value) and value > 0


def _finite_nonnegative(value):
    if isinstance(value, bool) or not isinstance(value, (int, float)) or value < 0:
        return False
    try:
        return math.isfinite(value)
    except OverflowError:
        return False


def _add_missing(missing, message):
    if message not in missing:
        missing.append(message)


def _add_reason(reasons, message):
    if message not in reasons:
        reasons.append(message)


def _unique_json_object(pairs):
    value = {}
    for key, item in pairs:
        if key in value:
            raise ValueError("JSON object contains a duplicate key")
        value[key] = item
    return value


def _fixture_metadata_matches(value, family, label, missing, reasons):
    if not isinstance(value, dict):
        _add_missing(missing, f"{label} A01 fixture metadata")
        return False
    expected = baseline.FULL_FIXTURES[family]
    valid = True
    for field in ("family", "fixture", "mode", "seed", "logical_sha256",
                  "counts", "coverage"):
        if field not in value:
            _add_missing(missing, f"{label} {family} A01 {field}")
            valid = False
        elif value[field] != expected[field]:
            _add_reason(reasons, f"{label} {family} A01 {field} does not match A01")
            valid = False
    if value.get("seed") != DEFAULT_SEED:
        _add_reason(reasons, f"{label} {family} A01 seed is not {DEFAULT_SEED}")
        valid = False
    retained = value.get("retained_observations")
    if not _nonnegative_integer(retained):
        _add_missing(missing, f"{label} {family} retained observation count")
        valid = False
    elif retained != expected["counts"]["observations"]:
        _add_reason(reasons, f"{label} {family} retained observation count differs from A01")
        valid = False
    if value.get("pruned") is not False:
        _add_reason(reasons, f"{label} {family} is not proven unpruned")
        valid = False
    return valid


def _safe_relative_path(root, value, label, reasons, *, directory=False):
    if not _valid_text(value, 512) or "\\" in value:
        _add_reason(reasons, f"{label} path is invalid")
        return None
    relative = PurePosixPath(value)
    if relative.is_absolute() or any(part in ("", ".", "..") for part in relative.parts):
        _add_reason(reasons, f"{label} path escapes the artifact root")
        return None
    root = Path(root)
    try:
        root_info = os.lstat(root)
    except OSError:
        _add_reason(reasons, "artifact root is unavailable")
        return None
    if stat.S_ISLNK(root_info.st_mode) or not stat.S_ISDIR(root_info.st_mode):
        _add_reason(reasons, "artifact root is not a regular directory")
        return None
    current = root
    try:
        for part in relative.parts:
            current = current / part
            info = os.lstat(current)
            if stat.S_ISLNK(info.st_mode):
                raise ValueError("artifact path contains a symlink")
        resolved_root = root.resolve(strict=True)
        resolved = current.resolve(strict=True)
        resolved.relative_to(resolved_root)
    except (OSError, ValueError):
        _add_reason(reasons, f"{label} path is missing, linked, or outside the artifact root")
        return None
    info = os.lstat(current)
    if directory and not stat.S_ISDIR(info.st_mode):
        _add_reason(reasons, f"{label} is not a directory")
        return None
    if not directory and not stat.S_ISREG(info.st_mode):
        _add_reason(reasons, f"{label} is not a regular file")
        return None
    return current


def _preflight_layout(layout, label, reasons):
    file_count = 0
    entry_count = 0
    total_bytes = 0
    seen_inodes = set()
    walk_errors = []
    try:
        for current, dirnames, filenames in os.walk(
            layout, followlinks=False, onerror=walk_errors.append
        ):
            dirnames.sort()
            filenames.sort()
            for name in dirnames:
                entry_count += 1
                if entry_count > MAX_LAYOUT_FILES:
                    raise ValueError("layout exceeds the evidence scan limits")
                info = os.lstat(Path(current) / name)
                if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
                    raise ValueError("layout contains a linked or non-directory entry")
            for name in filenames:
                path = Path(current) / name
                info = os.lstat(path)
                if not stat.S_ISREG(info.st_mode):
                    raise ValueError("layout contains a linked or non-regular file")
                if info.st_nlink != 1:
                    raise ValueError("layout file has an external hard-link alias")
                inode = (info.st_dev, info.st_ino)
                if inode in seen_inodes:
                    raise ValueError("layout contains a hard-linked file alias")
                seen_inodes.add(inode)
                file_count += 1
                entry_count += 1
                total_bytes += info.st_size
                if entry_count > MAX_LAYOUT_FILES or total_bytes > MAX_LAYOUT_BYTES:
                    raise ValueError("layout exceeds the evidence scan limits")
    except (OSError, ValueError) as error:
        _add_reason(reasons, f"{label} cannot be independently inventoried: {error}")
        return False
    if walk_errors:
        _add_reason(reasons, f"{label} layout scan encountered an unreadable directory")
        return False
    if file_count == 0:
        _add_reason(reasons, f"{label} artifact layout is empty")
        return False
    return True


def _gate_file_role(role):
    return {
        "main": "main",
        "wal": "wal",
        "shm": "shm",
        "journal": "journal",
        "index": "index",
        "locator": "index",
        "sidecar": "auxiliary",
        "replay": "replay",
        "blocks": "blocks",
        "other": "other",
    }.get(role)


def _compare_profile_file(snapshot, actual, label, reasons):
    present = snapshot.get("present")
    if actual is None:
        if present is not False:
            _add_reason(reasons, f"{label} profiler and disk inventory disagree")
            return False
        return True
    if (
        present is not True
        or snapshot.get("bytes") != actual["bytes"]
        or snapshot.get("allocated_bytes") != actual["allocated_bytes"]
    ):
        _add_reason(reasons, f"{label} profiler and disk inventory disagree")
        return False
    return True


def _allocation_report(
    allocation, label, family, artifact_root, conditions, missing, reasons
):
    if not isinstance(allocation, dict):
        _add_missing(missing, f"{label} {family} allocation inventory")
        return None
    if artifact_root is None:
        _add_missing(missing, f"{label} {family} independently scanned artifact layout")
        return None
    if allocation.get("schema") != ALLOCATION_SCHEMA:
        _add_reason(reasons, f"{label} {family} allocation schema is unsupported")
        return None
    expected_fields = {
        "schema", "layout_path", "database_path", "files", "role_bytes",
        "raw_bytes", "allocated_bytes", "sqlite_pages",
    }
    if set(allocation) != expected_fields:
        _add_reason(reasons, f"{label} {family} allocation has unsupported fields")
        return None

    layout = _safe_relative_path(
        artifact_root, allocation.get("layout_path"),
        f"{label} {family} layout", reasons, directory=True,
    )
    if layout is None or not _preflight_layout(layout, f"{label} {family}", reasons):
        return None
    database_relative = allocation.get("database_path")
    database_path = _safe_relative_path(
        layout, database_relative,
        f"{label} {family} SQLite database", reasons,
    )
    if database_path is None:
        return None

    try:
        inventory = compare.inventory_layout(layout)
    except (compare.LayoutError, OSError) as error:
        _add_reason(reasons, f"{label} {family} inventory failed: {error}")
        return None
    if inventory.get("status") != "ok":
        _add_reason(reasons, f"{label} {family} layout inventory is incomplete")
        return None
    actual_files = inventory.get("files")
    if not isinstance(actual_files, list) or len(actual_files) > MAX_LAYOUT_FILES:
        _add_reason(reasons, f"{label} {family} file inventory is malformed")
        return None
    normalized_files = []
    sums = {role: {"bytes": 0, "allocated_bytes": 0} for role in FILE_ROLES}
    for item in actual_files:
        role = _gate_file_role(item.get("role"))
        raw_bytes = item.get("bytes")
        allocated_bytes = item.get("allocated_bytes")
        if (
            role not in FILE_ROLES
            or not _nonnegative_integer(raw_bytes)
            or not _nonnegative_integer(allocated_bytes)
            or not isinstance(item.get("sha256"), str)
            or not HEX64.fullmatch(item["sha256"])
        ):
            _add_reason(reasons, f"{label} {family} inventory lacks complete disk allocation")
            return None
        normalized = {
            "path": item["path"],
            "role": role,
            "bytes": raw_bytes,
            "allocated_bytes": allocated_bytes,
            "sha256": item["sha256"],
        }
        normalized_files.append(normalized)
        sums[role]["bytes"] += raw_bytes
        sums[role]["allocated_bytes"] += allocated_bytes

    main_files = [item for item in normalized_files if item["role"] == "main"]
    if (
        len(main_files) != 1
        or main_files[0]["path"] != database_path.relative_to(layout).as_posix()
    ):
        _add_reason(reasons, f"{label} {family} must profile its unique inventoried main database")
        return None

    claimed_files = allocation.get("files")
    claims_match = (
        isinstance(claimed_files, list)
        and len(claimed_files) == len(normalized_files)
    )
    if claims_match:
        for claim, actual in zip(claimed_files, normalized_files):
            if (
                not isinstance(claim, dict)
                or set(claim) != set(actual)
                or claim.get("path") != actual["path"]
                or claim.get("role") != actual["role"]
                or not _nonnegative_integer(claim.get("bytes"))
                or not _nonnegative_integer(claim.get("allocated_bytes"))
                or claim.get("bytes") != actual["bytes"]
                or claim.get("allocated_bytes") != actual["allocated_bytes"]
                or claim.get("sha256") != actual["sha256"]
            ):
                claims_match = False
                break
    if not claims_match:
        _add_reason(
            reasons,
            f"{label} {family} file manifest differs from the independently hashed layout",
        )
        return None

    actual_role_bytes = {
        role: dict(values) for role, values in sums.items()
    }
    role_claim = allocation.get("role_bytes")
    role_claim_valid = isinstance(role_claim, dict) and set(role_claim) == set(FILE_ROLES)
    if role_claim_valid:
        for role, actual in actual_role_bytes.items():
            claim = role_claim.get(role)
            if (
                not isinstance(claim, dict)
                or set(claim) != {"bytes", "allocated_bytes"}
                or not _nonnegative_integer(claim.get("bytes"))
                or not _nonnegative_integer(claim.get("allocated_bytes"))
                or claim != actual
            ):
                role_claim_valid = False
                break
    if not role_claim_valid:
        _add_reason(reasons, f"{label} {family} role totals differ from the disk inventory")
        return None
    totals = {
        "raw_bytes": inventory.get("raw_bytes"),
        "allocated_bytes": inventory.get("allocated_bytes"),
    }
    if (
        not _nonnegative_integer(totals["raw_bytes"])
        or not _nonnegative_integer(totals["allocated_bytes"])
        or totals["raw_bytes"] == 0
        or totals["allocated_bytes"] == 0
        or not _nonnegative_integer(allocation.get("raw_bytes"))
        or not _nonnegative_integer(allocation.get("allocated_bytes"))
        or allocation.get("raw_bytes") != totals["raw_bytes"]
        or allocation.get("allocated_bytes") != totals["allocated_bytes"]
    ):
        _add_reason(reasons, f"{label} {family} totals differ from actual file allocation")
        return None

    try:
        report = profile.profile_database(database_path, include_dbstat=True)
    except (OSError, profile.SnapshotError, ValueError) as error:
        _add_reason(reasons, f"{label} {family} SQLite profiler failed: {error}")
        return None
    if (
        report.get("status") != "ok"
        or report.get("database", {}).get("read_only") is not True
        or report.get("inspection", {}).get("snapshot_copy") is not True
        or report.get("inspection", {}).get("caller_opened_by_sqlite") is not False
        or report.get("dbstat", {}).get("available") is not True
        or report.get("dbstat", {}).get("coverage", {}).get("complete") is not True
    ):
        _add_reason(reasons, f"{label} {family} SQLite page attribution is not independently complete")
        return None

    if report["database"].get("journal_mode") != conditions.get("journal_mode"):
        _add_reason(
            reasons,
            f"{label} {family} SQLite journal mode differs from run conditions",
        )
        return None

    by_path = {item["path"]: item for item in normalized_files}
    db_name = database_path.relative_to(layout).as_posix()
    profiled_sidecars = {
        db_name + suffix for _name, suffix in profile.SIDECAR_SUFFIXES
    }
    permitted_sqlite_sidecars = {
        db_name + "-wal", db_name + "-shm", *profiled_sidecars,
    }
    if any(
        item["role"] in ("wal", "shm", "journal")
        and item["path"] not in permitted_sqlite_sidecars
        for item in normalized_files
    ):
        _add_reason(
            reasons,
            f"{label} {family} contains an unbound SQLite WAL/SHM/journal file",
        )
        return None
    for suffix, snapshot_name in (("", "main"), ("-wal", "wal"), ("-shm", "shm")):
        relative = db_name + suffix
        actual = by_path.get(relative)
        snapshot = report.get("files", {}).get(snapshot_name)
        if not isinstance(snapshot, dict) or not _compare_profile_file(
            snapshot, actual, f"{label} {family} {snapshot_name}", reasons
        ):
            return None
    for sidecar_label, suffix in profile.SIDECAR_SUFFIXES:
        actual = by_path.get(db_name + suffix)
        snapshot = report.get("files", {}).get("sidecars", {}).get(sidecar_label)
        if not isinstance(snapshot, dict) or not _compare_profile_file(
            snapshot, actual, f"{label} {family} {sidecar_label}", reasons
        ):
            return None

    database = report["database"]
    dbstat = report["dbstat"]
    actual_sqlite = {
        "page_size": database["page_size"],
        "page_count": database["page_count"],
        "free_pages": database["free_pages"],
        "used_pages": database["used_pages"],
        "categories": {
            category: {
                "pages": dbstat["categories"][category]["pages"],
                "bytes": dbstat["categories"][category]["bytes"],
            }
            for category in SQLITE_CATEGORIES
        },
    }
    claimed_sqlite = allocation.get("sqlite_pages")
    sqlite_claim_valid = (
        isinstance(claimed_sqlite, dict)
        and set(claimed_sqlite) == set(actual_sqlite)
    )
    if sqlite_claim_valid:
        for field in ("page_size", "page_count", "free_pages", "used_pages"):
            if not _nonnegative_integer(claimed_sqlite.get(field)):
                sqlite_claim_valid = False
                break
        categories_claim = claimed_sqlite.get("categories")
        if (
            not isinstance(categories_claim, dict)
            or set(categories_claim) != set(SQLITE_CATEGORIES)
        ):
            sqlite_claim_valid = False
        else:
            for category in SQLITE_CATEGORIES:
                values = categories_claim[category]
                if (
                    not isinstance(values, dict)
                    or set(values) != {"pages", "bytes"}
                    or not _nonnegative_integer(values.get("pages"))
                    or not _nonnegative_integer(values.get("bytes"))
                ):
                    sqlite_claim_valid = False
                    break
    if not sqlite_claim_valid or claimed_sqlite != actual_sqlite:
        _add_reason(
            reasons,
            f"{label} {family} logical SQLite page report differs from the read-only profile",
        )
        return None
    if (
        not _nonnegative_integer(actual_sqlite["page_size"])
        or actual_sqlite["page_size"] == 0
        or not _nonnegative_integer(actual_sqlite["page_count"])
        or not _nonnegative_integer(actual_sqlite["free_pages"])
        or actual_sqlite["free_pages"] > actual_sqlite["page_count"]
        or actual_sqlite["used_pages"]
        != actual_sqlite["page_count"] - actual_sqlite["free_pages"]
    ):
        _add_reason(reasons, f"{label} {family} logical SQLite page counts are inconsistent")
        return None
    for category, values in actual_sqlite["categories"].items():
        if (
            not _nonnegative_integer(values["pages"])
            or not _nonnegative_integer(values["bytes"])
            or values["bytes"] != values["pages"] * actual_sqlite["page_size"]
        ):
            _add_reason(
                reasons,
                f"{label} {family} SQLite {category} page attribution is inconsistent",
            )
            return None
    return totals


def _conditions_match(arm, conditions, label, family, missing, reasons):
    if not isinstance(arm, dict):
        _add_missing(missing, f"{label} {family} measurement")
        return False
    arm_conditions = arm.get("conditions")
    if not isinstance(arm_conditions, dict):
        _add_missing(missing, f"{label} {family} run conditions")
        return False
    if arm_conditions != conditions:
        _add_reason(reasons, f"{label} {family} run conditions differ")
        return False
    return True


def _validate_fixtures(evidence, artifact_root, missing, reasons):
    conditions = evidence.get("conditions")
    conditions_valid = True
    if not isinstance(conditions, dict):
        _add_missing(missing, "matched run conditions")
        conditions = {}
        conditions_valid = False
    if conditions.get("seed") != DEFAULT_SEED:
        _add_reason(reasons, f"matched run seed must be {DEFAULT_SEED}")
        conditions_valid = False
    if conditions.get("retention") != "unpruned":
        _add_reason(reasons, "matched run conditions must be unpruned")
        conditions_valid = False
    if not _valid_text(conditions.get("hardware")):
        _add_missing(missing, "hardware identity")
        conditions_valid = False
    if not _valid_text(conditions.get("os")):
        _add_missing(missing, "operating system identity")
        conditions_valid = False
    if not _valid_text(conditions.get("compiler")):
        _add_missing(missing, "compiler identity")
        conditions_valid = False
    if not _valid_text(conditions.get("journal_mode")):
        _add_missing(missing, "journal mode")
        conditions_valid = False
    if not _valid_text(conditions.get("sqlite_version")):
        _add_missing(missing, "SQLite version")
        conditions_valid = False
    for field in ("baseline_binary_sha256", "candidate_binary_sha256"):
        value = conditions.get(field)
        if not isinstance(value, str) or not HEX64.fullmatch(value):
            _add_missing(missing, f"{field.replace('_', ' ')}")
            conditions_valid = False
    baseline_binary = conditions.get("baseline_binary_sha256")
    candidate_binary = conditions.get("candidate_binary_sha256")
    if (
        isinstance(baseline_binary, str)
        and isinstance(candidate_binary, str)
        and HEX64.fullmatch(baseline_binary)
        and HEX64.fullmatch(candidate_binary)
        and baseline_binary == candidate_binary
    ):
        _add_reason(
            reasons,
            "baseline and candidate release binaries must be distinct builds",
        )
        conditions_valid = False
    sample_counts = conditions.get("sample_counts")
    if (
        not isinstance(sample_counts, dict)
        or not sample_counts
        or any(not _valid_text(key) or not _positive_integer(value)
               for key, value in sample_counts.items())
    ):
        _add_missing(missing, "measurement sample counts")
        conditions_valid = False
    fixture_digests = conditions.get("fixture_digests")
    if not isinstance(fixture_digests, dict):
        _add_missing(missing, "A01 fixture logical digests")
        conditions_valid = False
    elif set(fixture_digests) != set(REQUIRED_FIXTURES):
        _add_reason(reasons, "fixture logical digests must cover exactly the seven full A01 families")
        conditions_valid = False
    else:
        for family in REQUIRED_FIXTURES:
            expected_digest = baseline.FULL_FIXTURES[family]["logical_sha256"]
            actual_digest = fixture_digests.get(family)
            if not isinstance(actual_digest, str) or not HEX64.fullmatch(actual_digest):
                _add_missing(missing, f"{family} fixture logical digest")
                conditions_valid = False
            elif actual_digest != expected_digest:
                _add_reason(reasons, f"{family} fixture logical digest differs from A01")
                conditions_valid = False
    source_sha = conditions.get("source_sha")
    if not isinstance(source_sha, str) or not HEX40.fullmatch(source_sha):
        _add_missing(missing, "source commit SHA")
        conditions_valid = False
    elif conditions.get("source_sha") != evidence.get("candidate_sha"):
        _add_reason(reasons, "fixture run source SHA differs from candidate evidence SHA")
        conditions_valid = False

    fixtures = evidence.get("fixtures")
    if not isinstance(fixtures, dict):
        _add_missing(missing, "all seven full A01 fixture measurements")
        return {}, False
    fixture_valid = conditions_valid
    validated_totals = {}
    for family in REQUIRED_FIXTURES:
        fixture = fixtures.get(family)
        if not isinstance(fixture, dict):
            _add_missing(missing, f"{family} A01 fixture comparison")
            fixture_valid = False
            continue
        for arm_name in ("reference", "compact"):
            arm = fixture.get(arm_name)
            arm_valid = _fixture_metadata_matches(
                arm.get("a01") if isinstance(arm, dict) else None,
                family,
                f"{arm_name}",
                missing,
                reasons,
            )
            arm_valid = _conditions_match(
                arm, conditions, arm_name, family, missing, reasons
            ) and arm_valid
            if not isinstance(arm, dict):
                fixture_valid = False
                continue
            if arm.get("status") != "ok":
                _add_reason(reasons, f"{arm_name} {family} measurement did not complete")
                arm_valid = False
            totals = _allocation_report(
                arm.get("allocation"), arm_name, family, artifact_root,
                conditions, missing, reasons,
            )
            if totals is not None:
                validated_totals[(family, arm_name)] = totals
            else:
                arm_valid = False
            fixture_valid = fixture_valid and arm_valid
        reference = fixture.get("reference")
        compact = fixture.get("compact")
        if isinstance(reference, dict) and isinstance(compact, dict):
            for key in ("a01",):
                if reference.get(key) != compact.get(key):
                    _add_reason(reasons, f"{family} reference and compact fixture facts differ")
            for field in ("retained_observations", "pruned"):
                if reference.get(field) != compact.get(field):
                    _add_reason(reasons, f"{family} reference and compact {field} differ")
            if (
                reference.get("retained_observations")
                != baseline.FULL_FIXTURES[family]["counts"]["observations"]
            ):
                _add_reason(reasons, f"{family} stores do not retain all A01 observations")
            if reference.get("pruned") is not False or compact.get("pruned") is not False:
                _add_reason(reasons, f"{family} comparison includes pruning")
                fixture_valid = False
            if (
                reference.get("retained_observations")
                != baseline.FULL_FIXTURES[family]["counts"]["observations"]
            ):
                fixture_valid = False
            if reference.get("a01") != compact.get("a01"):
                fixture_valid = False
        else:
            fixture_valid = False
    extra = set(fixtures) - set(REQUIRED_FIXTURES)
    if extra:
        _add_reason(reasons, "fixture set must be exactly the seven full A01 families")
        fixture_valid = False

    reduction = {}
    for family in REQUIRED_SIZE_FIXTURES:
        fixture = fixtures.get(family)
        if not isinstance(fixture, dict):
            continue
        reference = fixture.get("reference")
        compact = fixture.get("compact")
        if not isinstance(reference, dict) or not isinstance(compact, dict):
            continue
        ref_totals = validated_totals.get((family, "reference"))
        compact_totals = validated_totals.get((family, "compact"))
        if not isinstance(ref_totals, dict) or not isinstance(compact_totals, dict):
            continue
        family_result = {}
        for field in ("raw_bytes", "allocated_bytes"):
            ref_bytes = ref_totals[field]
            compact_bytes = compact_totals[field]
            passed = _exceeds_storage_reduction_target(ref_bytes, compact_bytes)
            family_result[field] = {
                "reference_bytes": ref_bytes,
                "compact_bytes": compact_bytes,
                "ratio": compact_bytes / ref_bytes if ref_bytes else None,
                "passed": passed,
            }
            if not passed:
                _add_reason(
                    reasons,
                    f"{family} compact {field} does not exceed 40% smaller",
                )
        reduction[family] = family_result
    return reduction, fixture_valid


def _exceeds_storage_reduction_target(reference_bytes, compact_bytes):
    """Require a reduction strictly greater than 40%, without float rounding."""
    return (
        isinstance(reference_bytes, int)
        and not isinstance(reference_bytes, bool)
        and isinstance(compact_bytes, int)
        and not isinstance(compact_bytes, bool)
        and reference_bytes > 0
        and compact_bytes >= 0
        and compact_bytes * 10_000
        < reference_bytes * (10_000 - MINIMUM_STORAGE_REDUCTION_BASIS_POINTS)
    )


class GitHubArtifactVerifier:
    """Fetch run/artifact provenance from GitHub rather than the evidence bundle."""

    @staticmethod
    def _api(path):
        try:
            response = subprocess.run(
                ["gh", "api", "--hostname", "github.com", path],
                check=False,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=60,
            )
        except (OSError, subprocess.TimeoutExpired) as error:
            raise ValueError("GitHub Actions provenance could not be queried") from error
        if response.returncode != 0:
            raise ValueError("GitHub Actions provenance query failed")
        try:
            value = json.loads(response.stdout.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as error:
            raise ValueError("GitHub Actions API returned invalid JSON") from error
        if not isinstance(value, dict):
            raise ValueError("GitHub Actions API returned an unsupported response")
        return value

    def verify(self, run_id, run_attempt, artifact_id, artifact_name, candidate_sha):
        run = self._api(f"repos/{REPOSITORY}/actions/runs/{run_id}")
        repository = run.get("repository")
        if not isinstance(repository, dict):
            repository = {}
        run_head_sha = run.get("head_sha")
        event = run.get("event")
        if event == "pull_request":
            pull_requests = run.get("pull_requests")
            candidate_matches = [
                request for request in pull_requests
                if isinstance(request, dict)
                and isinstance(request.get("head"), dict)
                and request["head"].get("sha") == candidate_sha
            ] if isinstance(pull_requests, list) else []
        else:
            candidate_matches = [run_head_sha] if run_head_sha == candidate_sha else []
        if (
            repository.get("full_name") != REPOSITORY
            or run.get("id") != run_id
            or run.get("run_attempt") != run_attempt
            or not isinstance(run_head_sha, str)
            or not HEX40.fullmatch(run_head_sha)
            or len(candidate_matches) != 1
            or run.get("status") != "completed"
            or run.get("conclusion") != "success"
            or not isinstance(run.get("path"), str)
            or run["path"].split("@", 1)[0] != WORKFLOW_PATH
        ):
            raise ValueError("GitHub Actions run is not a successful exact-candidate CI run")

        jobs = self._api(
            f"repos/{REPOSITORY}/actions/runs/{run_id}/jobs?per_page=100"
        ).get("jobs")
        if not isinstance(jobs, list):
            raise ValueError("GitHub Actions job results are unsupported")
        matching_jobs = [
            job for job in jobs
            if isinstance(job, dict)
            and job.get("name") == CI_JOB_NAME
            and job.get("run_attempt") == run_attempt
        ]
        if (
            len(matching_jobs) != 1
            or matching_jobs[0].get("status") != "completed"
            or matching_jobs[0].get("conclusion") != "success"
        ):
            raise ValueError("required CI job did not pass for this run attempt")

        artifacts = self._api(
            f"repos/{REPOSITORY}/actions/runs/{run_id}/artifacts?per_page=100"
        ).get("artifacts")
        if not isinstance(artifacts, list):
            raise ValueError("GitHub Actions artifact results are unsupported")
        matches = [
            artifact for artifact in artifacts
            if isinstance(artifact, dict)
            and artifact.get("id") == artifact_id
            and artifact.get("name") == artifact_name
        ]
        if len(matches) != 1:
            raise ValueError("run artifact is missing or ambiguous")
        artifact = matches[0]
        workflow_run = artifact.get("workflow_run")
        if (
            artifact.get("expired") is not False
            or not isinstance(workflow_run, dict)
            or workflow_run.get("id") != run_id
            or workflow_run.get("head_sha") != run_head_sha
        ):
            raise ValueError("GitHub artifact is not bound to the exact candidate run")
        digest = artifact.get("digest")
        if not isinstance(digest, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
            raise ValueError("GitHub artifact has no supported SHA-256 digest")
        return {
            "repository": repository["full_name"],
            "run_id": run_id,
            "run_attempt": run_attempt,
            "head_sha": candidate_sha,
            "workflow_path": WORKFLOW_PATH,
            "run_status": run["status"],
            "run_conclusion": run["conclusion"],
            "job_name": CI_JOB_NAME,
            "job_status": matching_jobs[0]["status"],
            "job_conclusion": matching_jobs[0]["conclusion"],
            "artifact_id": artifact_id,
            "artifact_name": artifact_name,
            "artifact_digest": digest,
        }


def _read_run_archive(archive_path, expected_digest, suite, candidate_sha,
                      run_id, run_attempt, missing, reasons):
    try:
        fd = os.open(
            archive_path,
            os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0),
        )
        with os.fdopen(fd, "rb") as stream:
            info = os.fstat(stream.fileno())
            if not stat.S_ISREG(info.st_mode):
                raise ValueError("artifact archive is not a regular file")
            if info.st_size > MAX_RUN_ARTIFACT_BYTES:
                _add_reason(reasons, f"{suite} artifact archive exceeds the size limit")
                return None
            archive_bytes = stream.read(MAX_RUN_ARTIFACT_BYTES + 1)
        if len(archive_bytes) > MAX_RUN_ARTIFACT_BYTES:
            _add_reason(reasons, f"{suite} artifact archive exceeds the size limit")
            return None
    except (OSError, ValueError):
        _add_missing(missing, f"{suite} run-result artifact archive")
        return None
    if "sha256:" + hashlib.sha256(archive_bytes).hexdigest() != expected_digest:
        _add_reason(reasons, f"{suite} artifact archive digest differs from GitHub")
        return None
    try:
        with zipfile.ZipFile(io.BytesIO(archive_bytes)) as archive:
            entries = archive.infolist()
            if len(entries) != 3 or {entry.filename for entry in entries} != {
                "result.json", "stdout.log", "stderr.log"
            }:
                raise ValueError("artifact must contain exactly the run result and two logs")
            contents = {}
            total_size = 0
            for entry in entries:
                mode = entry.external_attr >> 16
                file_type = stat.S_IFMT(mode)
                if (
                    entry.is_dir()
                    or file_type not in (0, stat.S_IFREG)
                    or entry.flag_bits & 0x1
                ):
                    raise ValueError("artifact contains a linked or unsupported file")
                limit = (
                    MAX_RUN_RESULT_BYTES if entry.filename == "result.json"
                    else MAX_RUN_LOG_BYTES
                )
                if entry.file_size > limit:
                    raise ValueError("artifact member exceeds the size limit")
                total_size += entry.file_size
                if total_size > MAX_RUN_RESULT_BYTES + 2 * MAX_RUN_LOG_BYTES:
                    raise ValueError("artifact uncompressed size exceeds the limit")
                contents[entry.filename] = archive.read(entry)
    except (OSError, zipfile.BadZipFile, RuntimeError, ValueError) as error:
        _add_reason(reasons, f"{suite} run-result artifact is unsupported: {error}")
        return None

    try:
        result = json.loads(
            contents["result.json"].decode("utf-8"),
            object_pairs_hook=_unique_json_object,
        )
        stdout = contents["stdout.log"].decode("utf-8")
        stderr = contents["stderr.log"].decode("utf-8")
    except (UnicodeDecodeError, json.JSONDecodeError, RecursionError, ValueError) as error:
        _add_reason(reasons, f"{suite} run-result artifact content is invalid: {error}")
        return None
    if not isinstance(result, dict):
        _add_reason(reasons, f"{suite} run-result metadata is not an object")
        return None
    expected_fields = {
        "schema", "suite", "candidate_sha", "candidate_schema_version",
        "run_id", "run_attempt", "invocation", "exit_code",
        "stdout_sha256", "stderr_sha256",
    }
    if set(result) != expected_fields:
        _add_reason(reasons, f"{suite} run-result metadata has unsupported fields")
    if (
        result.get("schema") != RUN_RESULT_SCHEMA
        or result.get("suite") != suite
        or result.get("candidate_sha") != candidate_sha
        or result.get("candidate_schema_version") != 36
        or result.get("run_id") != run_id
        or result.get("run_attempt") != run_attempt
    ):
        _add_reason(reasons, f"{suite} run-result metadata is not bound to this candidate and run")
    expected_invocation = EXPECTED_INVOCATIONS[suite]
    if result.get("invocation") != {
        "argv": expected_invocation["argv"],
        "environment": expected_invocation["environment"],
    }:
        _add_reason(reasons, f"{suite} invocation differs from the required test command")
    if result.get("exit_code") != 0 or not _is_int(result.get("exit_code")):
        _add_reason(reasons, f"{suite} command did not exit successfully")
    stdout_bytes = contents["stdout.log"]
    stderr_bytes = contents["stderr.log"]
    if (
        result.get("stdout_sha256") != hashlib.sha256(stdout_bytes).hexdigest()
        or result.get("stderr_sha256") != hashlib.sha256(stderr_bytes).hexdigest()
    ):
        _add_reason(reasons, f"{suite} raw test logs differ from their recorded digests")

    invocation_marker = "C10_INVOKE " + json.dumps(
        {
            "argv": expected_invocation["argv"],
            "environment": expected_invocation["environment"],
        },
        sort_keys=True,
        separators=(",", ":"),
    )
    run_marker = (
        f"C10_CANDIDATE suite={suite} schema=36 sha={candidate_sha} "
        f"run={run_id} attempt={run_attempt}"
    )
    lines = stdout.splitlines()
    if lines.count(invocation_marker) != 1 or lines.count(run_marker) != 1:
        _add_reason(reasons, f"{suite} raw log lacks the exact invocation and candidate markers")

    parsed_tests = {}
    summaries = []
    for line in lines:
        match = TEST_LINE.fullmatch(line)
        if match:
            name, outcome = match.groups()
            if name in parsed_tests:
                _add_reason(reasons, f"{suite} raw log repeats test result {name}")
            parsed_tests[name] = outcome
        summary = RESULT_LINE.match(line)
        if summary:
            summaries.append((summary.group(1), int(summary.group(2)), int(summary.group(3))))
    expected_tests = EXPECTED_INVOCATIONS[suite]["tests"]
    if set(parsed_tests) != set(expected_tests):
        _add_reason(reasons, f"{suite} raw test names differ from the required test set")
    if any(parsed_tests.get(test) != "ok" for test in expected_tests):
        _add_reason(reasons, f"{suite} has a missing, failed, or ignored required test")
    if (
        len(summaries) != 1
        or summaries[0] != ("ok", len(expected_tests), 0)
    ):
        _add_reason(reasons, f"{suite} raw Cargo summary is missing or inconsistent")
    result["parsed_tests"] = parsed_tests
    result["stdout"] = stdout
    return result


def _verify_test_artifact(item, *, suite, label, candidate_sha, artifact_root,
                          ci_verifier, missing, reasons):
    if not isinstance(item, dict):
        _add_missing(missing, f"{label} run-result artifact descriptor")
        return None
    required_fields = {
        "run_id", "run_attempt", "artifact_id", "artifact_name", "archive",
    }
    if set(item) != required_fields:
        _add_reason(reasons, f"{label} artifact descriptor has unsupported fields")
        return None
    run_id = item.get("run_id")
    run_attempt = item.get("run_attempt")
    artifact_id = item.get("artifact_id")
    artifact_name = item.get("artifact_name")
    if (
        not _is_int(run_id) or run_id <= 0
        or not _is_int(run_attempt) or run_attempt <= 0
        or not _is_int(artifact_id) or artifact_id <= 0
        or artifact_name != RUN_ARTIFACT_NAMES[suite]
    ):
        _add_reason(reasons, f"{label} run or artifact identity is unsupported")
        return None
    if ci_verifier is None:
        _add_missing(missing, f"{label} live GitHub Actions provenance")
        return None
    if artifact_root is None:
        _add_missing(missing, f"{label} independently retained artifact archive")
        return None
    try:
        verified = ci_verifier.verify(
            run_id, run_attempt, artifact_id, artifact_name, candidate_sha
        )
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        _add_reason(reasons, f"{label} GitHub artifact verification failed: {error}")
        return None
    if not isinstance(verified, dict):
        _add_reason(reasons, f"{label} GitHub verifier returned unsupported provenance")
        return None
    expected_provenance = {
        "repository": REPOSITORY,
        "run_id": run_id,
        "run_attempt": run_attempt,
        "head_sha": candidate_sha,
        "workflow_path": WORKFLOW_PATH,
        "run_status": "completed",
        "run_conclusion": "success",
        "job_name": CI_JOB_NAME,
        "job_status": "completed",
        "job_conclusion": "success",
        "artifact_id": artifact_id,
        "artifact_name": artifact_name,
    }
    if any(verified.get(key) != value for key, value in expected_provenance.items()):
        _add_reason(reasons, f"{label} GitHub provenance is not bound to the exact successful run")
        return None
    digest = verified.get("artifact_digest")
    if not isinstance(digest, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        _add_reason(reasons, f"{label} GitHub artifact digest is unsupported")
        return None
    archive_path = _safe_relative_path(
        artifact_root, item.get("archive"), f"{label} artifact archive",
        reasons,
    )
    if archive_path is None:
        return None
    try:
        if archive_path.stat().st_size > MAX_RUN_ARTIFACT_BYTES:
            _add_reason(reasons, f"{label} artifact archive exceeds the size limit")
            return None
    except OSError:
        _add_missing(missing, f"{label} run-result artifact archive")
        return None
    return _read_run_archive(
        archive_path, digest, suite, candidate_sha, run_id, run_attempt,
        missing, reasons,
    )


def _validate_a03(item, candidate_sha, artifact_root, ci_verifier, missing, reasons):
    before = (len(missing), len(reasons))
    result = _verify_test_artifact(
        item, suite="a03", label="A03 parity", candidate_sha=candidate_sha,
        artifact_root=artifact_root, ci_verifier=ci_verifier,
        missing=missing, reasons=reasons,
    )
    if result is None:
        return False
    overflow_lines = [
        line for line in result["stdout"].splitlines()
        if line.startswith("C10_TRACE_OVERFLOW ")
    ]
    if overflow_lines != [TRACE_OVERFLOW_LINE]:
        _add_reason(
            reasons,
            "trace-overflow parity fails: expected the raw-run outcome "
            "V1 partial and compact partial",
        )
    return (len(missing), len(reasons)) == before


def _validate_a04(item, candidate_sha, artifact_root, ci_verifier, missing, reasons):
    before = (len(missing), len(reasons))
    result = _verify_test_artifact(
        item, suite="a04", label="A04 fault", candidate_sha=candidate_sha,
        artifact_root=artifact_root, ci_verifier=ci_verifier,
        missing=missing, reasons=reasons,
    )
    return result is not None and (len(missing), len(reasons)) == before


def _median(values):
    ordered = sorted(values)
    middle = len(ordered) // 2
    if len(ordered) % 2:
        return float(ordered[middle])
    return (ordered[middle - 1] + ordered[middle]) / 2.0


def _validate_performance(item, expected_conditions, expected_candidate_sha,
                          missing, reasons):
    if not isinstance(item, dict):
        _add_missing(missing, "million-observation performance evidence")
        return {}
    if item.get("schema") != PERFORMANCE_SCHEMA:
        _add_reason(reasons, "performance evidence schema is unsupported")
    if item.get("command") != PERFORMANCE_COMMAND:
        _add_reason(reasons, "performance evidence command does not match the required run")
    if item.get("result_present") is not True or item.get("passed") is not True:
        _add_missing(missing, "passing candidate million-row benchmark result")
    if not _is_int(item.get("exit_code")) or item.get("exit_code") != 0:
        _add_reason(reasons, "million-row benchmark did not exit successfully")
    candidate_sha = item.get("candidate_sha")
    if not isinstance(candidate_sha, str) or not HEX40.fullmatch(candidate_sha):
        _add_missing(missing, "million-row candidate source SHA")
    elif candidate_sha != expected_candidate_sha:
        _add_reason(reasons, "million-row candidate SHA differs from the evidence bundle")
    if not isinstance(item.get("conditions"), dict):
        _add_missing(missing, "million-row matched run conditions")
    elif item.get("conditions") != expected_conditions:
        _add_reason(reasons, "million-row run conditions differ from A01 measurements")
    if item.get("repeats") != 4:
        _add_reason(reasons, "million-row benchmark must use exactly four repeats")

    fixture = item.get("fixture")
    if not isinstance(fixture, dict):
        _add_missing(missing, "million-observation fixture metadata")
        fixture = {}
    if fixture.get("observations") != 1_000_000:
        _add_reason(reasons, "performance evidence is not the million-observation fixture")
    if fixture.get("seed") != DEFAULT_SEED:
        _add_reason(reasons, f"million-observation fixture seed must be {DEFAULT_SEED}")
    if fixture.get("retention") != "unpruned":
        _add_reason(reasons, "million-observation fixture must be unpruned")
    if fixture.get("matched_conditions") is not True:
        _add_reason(reasons, "million-row reference and compact conditions are not matched")
    expected_large_digest = baseline.FULL_FIXTURES["large"]["logical_sha256"]
    if fixture.get("logical_sha256") != expected_large_digest:
        _add_missing(missing, "million-row A01 fixture logical digest")

    measurements = item.get("measurements_ms")
    if not isinstance(measurements, dict):
        _add_missing(missing, "million-row operation measurements")
        measurements = {}
    validated = {}
    for arm in ("reference", "compact"):
        arm_values = measurements.get(arm)
        if not isinstance(arm_values, dict):
            _add_missing(missing, f"million-row {arm} measurements")
            continue
        validated[arm] = {}
        for operation in PERFORMANCE_OPERATIONS:
            metric = arm_values.get(operation)
            label = f"{arm} {operation}"
            if not isinstance(metric, dict):
                _add_missing(missing, f"million-row {label} samples")
                continue
            samples = metric.get("samples_ms")
            if (
                not isinstance(samples, list)
                or len(samples) != 4
                or any(not _finite_nonnegative(value) for value in samples)
            ):
                _add_missing(missing, f"four valid {label} samples")
                continue
            p50 = metric.get("p50_ms")
            p95 = metric.get("p95_ms")
            expected_p50 = _median(samples)
            expected_p95 = max(samples)
            if not _finite_nonnegative(p50) or not math.isclose(
                p50, expected_p50, rel_tol=1e-9, abs_tol=1e-9
            ):
                _add_reason(reasons, f"{label} p50 does not match its four samples")
            if not _finite_nonnegative(p95) or not math.isclose(
                p95, expected_p95, rel_tol=1e-9, abs_tol=1e-9
            ):
                _add_reason(reasons, f"{label} p95 does not match its four samples")
            validated[arm][operation] = {"p50_ms": p50, "p95_ms": p95}

    for operation in PERFORMANCE_OPERATIONS:
        reference = validated.get("reference", {}).get(operation)
        compact = validated.get("compact", {}).get(operation)
        if reference is None or compact is None:
            continue
        if compact["p95_ms"] > reference["p95_ms"]:
            _add_reason(
                reasons,
                f"million-row {operation} p95 regressed against the matched reference",
            )
        if operation == "roster_refresh" and (
            compact["p95_ms"] > INTERACTION_ROSTER_BUDGET_MS
        ):
            _add_reason(
                reasons,
                "million-row compact roster refresh exceeds the existing "
                f"{INTERACTION_ROSTER_BUDGET_MS:.0f} ms interaction budget",
            )

    interaction = item.get("interaction_budget_tests")
    if not isinstance(interaction, dict):
        _add_missing(missing, "existing interaction-budget test evidence")
        interaction = {}
    for test in REQUIRED_PERFORMANCE_TESTS:
        result = interaction.get(test)
        if not isinstance(result, dict):
            _add_missing(missing, f"interaction budget result {test}")
            continue
        if result.get("candidate_schema_version") != 36:
            _add_reason(reasons, f"interaction budget test {test} is not schema 36")
        if result.get("candidate_sha") != expected_candidate_sha:
            _add_reason(reasons, f"interaction budget test {test} is for another candidate")
        if result.get("passed") is not True:
            _add_reason(reasons, f"interaction budget test {test} failed")
        observed = result.get("observed_ms")
        budget = result.get("budget_ms")
        if not _finite_nonnegative(observed) or budget != INTERACTION_ROSTER_BUDGET_MS:
            _add_missing(missing, f"interaction budget measurement for {test}")
        elif observed >= budget:
            _add_reason(reasons, f"interaction budget test {test} exceeded its budget")
    if set(interaction) - set(REQUIRED_PERFORMANCE_TESTS):
        _add_reason(reasons, "interaction-budget result set contains unrecognized cases")
    return validated


def _validate_integration(item, missing, reasons):
    if not isinstance(item, dict):
        _add_missing(missing, "schema-36 integration status")
        return
    if item.get("schema_version") != 36:
        _add_reason(reasons, "integrated compact schema version must be 36")
    requirements = item.get("requirements")
    if not isinstance(requirements, dict):
        _add_missing(missing, "schema-36 migration and Store dispatch requirements")
        requirements = {}
    for requirement in INTEGRATION_REQUIREMENTS:
        if requirements.get(requirement) is not True:
            _add_missing(missing, f"orchestrator integration: {requirement}")


def evaluate_evidence(evidence, *, artifact_root=None, ci_verifier=None):
    """Evaluate one evidence bundle; malformed or absent evidence never passes."""
    missing = []
    reasons = []
    if not isinstance(evidence, dict):
        evidence = {}
        _add_missing(missing, "evidence object")
    if evidence.get("schema") != EVIDENCE_SCHEMA:
        _add_reason(reasons, "evidence schema is unsupported")
    if evidence.get("candidate_schema_version") != 36:
        _add_reason(reasons, "candidate evidence must target schema 36")
    source_sha = evidence.get("candidate_sha")
    if not isinstance(source_sha, str) or not HEX40.fullmatch(source_sha):
        _add_missing(missing, "candidate source SHA")

    reduction, fixtures_valid = _validate_fixtures(
        evidence, artifact_root, missing, reasons
    )
    a03_valid = _validate_a03(
        evidence.get("a03"), source_sha, artifact_root, ci_verifier,
        missing, reasons,
    )
    a04_valid = _validate_a04(
        evidence.get("a04"), source_sha, artifact_root, ci_verifier,
        missing, reasons,
    )
    performance_missing_before = len(missing)
    performance_reasons_before = len(reasons)
    performance = _validate_performance(
        evidence.get("performance"),
        evidence.get("conditions"),
        source_sha,
        missing,
        reasons,
    )
    performance_valid = (
        len(missing) == performance_missing_before
        and len(reasons) == performance_reasons_before
    )
    _validate_integration(evidence.get("integration"), missing, reasons)

    requirements = {
        "all_full_a01_fixtures_matched_and_unpruned": fixtures_valid,
        "standard_and_tool_heavy_reduction_strictly_over_40_percent": (
            set(reduction) == set(REQUIRED_SIZE_FIXTURES)
            and all(
                all(measurement["passed"] for measurement in family.values())
                for family in reduction.values()
            )
        ),
        "a03_candidate_parity": a03_valid,
        "a04_candidate_fault": a04_valid,
        "million_row_performance_and_interaction_budgets": (
            performance_valid
            and isinstance(evidence.get("performance"), dict)
            and evidence["performance"].get("passed") is True
            and all(
                arm in performance
                and all(operation in performance[arm] for operation in PERFORMANCE_OPERATIONS)
                for arm in ("reference", "compact")
            )
        ),
        "schema_36_migration_and_store_dispatch": (
            isinstance(evidence.get("integration"), dict)
            and evidence["integration"].get("schema_version") == 36
            and isinstance(evidence["integration"].get("requirements"), dict)
            and all(
                evidence["integration"]["requirements"].get(requirement) is True
                for requirement in INTEGRATION_REQUIREMENTS
            )
        ),
    }
    qualified = (
        all(requirements.values())
        and not missing
        and not reasons
    )
    integration_blockers = [
        "Replace the schema-36 candidate's baseline-wide shape with the compact "
        "dictionary/index layout and update its shape validation; route the "
        "schema-35 migration into that shape.",
        "Wire the schema-35 to schema-36 migration to the compact schema, preserving "
        "bounded progress, resumability, and atomic verification.",
        "Dispatch Store::open, Store::open_collector, Store::open_read_only, "
        "standard and push-export admission, C08/C09 readers, and retention, "
        "grant, and payload paths through the compact schema-36 implementation.",
        "Replace the C03 wide-observation receipt helpers with compact observation "
        "reference/digest routing; preserve writer-lease and private-storage checks "
        "and avoid dual writes.",
        "Run the full A01, candidate A03, candidate A04, and four-repeat million-row "
        "performance evidence against that wired implementation.",
        "Verify trace-overflow partial-coverage parity through the integrated "
        "schema-36 Store dispatch; the compact fixture does not exercise that dispatch.",
    ]
    return {
        "schema": SCHEMA,
        "status": "qualified" if qualified else "blocked",
        "qualified": qualified,
        "candidate_sha": source_sha,
        "requirements": requirements,
        "size_reduction": reduction,
        "missing": missing,
        "reasons": reasons,
        "orchestrator_integration_requirements": integration_blockers,
        "approval": {
            "owner": "orchestrator",
            "status": "not_requested",
            "beads_write_performed": False,
        },
    }


def _read_evidence(path):
    try:
        info = os.lstat(path)
    except OSError as error:
        raise ValueError("evidence file could not be inspected") from error
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise ValueError("evidence path is not a regular file")
    if info.st_size > MAX_EVIDENCE_BYTES:
        raise ValueError("evidence file exceeds the size limit")
    try:
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
        with os.fdopen(fd, "rb") as stream:
            current = os.fstat(stream.fileno())
            if not stat.S_ISREG(current.st_mode):
                raise ValueError("evidence path is not a regular file")
            if current.st_size > MAX_EVIDENCE_BYTES:
                raise ValueError("evidence file exceeds the size limit")
            raw = stream.read(MAX_EVIDENCE_BYTES + 1)
        if len(raw) > MAX_EVIDENCE_BYTES:
            raise ValueError("evidence file exceeds the size limit")
        value = json.loads(
            raw.decode("utf-8"), object_pairs_hook=_unique_json_object
        )
    except (OSError, UnicodeDecodeError, json.JSONDecodeError,
            RecursionError, OverflowError) as error:
        raise ValueError("evidence file is not valid bounded JSON") from error
    return value


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--evidence",
        required=True,
        help="explicit JSON evidence bundle from synthetic stores and test runs",
    )
    parser.add_argument(
        "--artifact-root",
        help="root directory containing fixture layouts and downloaded CI artifact ZIPs",
    )
    parser.add_argument("--pretty", action="store_true")
    args = parser.parse_args(argv)
    try:
        evidence = _read_evidence(args.evidence)
        report = evaluate_evidence(
            evidence,
            artifact_root=args.artifact_root,
            ci_verifier=GitHubArtifactVerifier() if args.artifact_root else None,
        )
    except ValueError as error:
        report = evaluate_evidence(None)
        report["reasons"].append(str(error))
    print(json.dumps(
        report,
        sort_keys=True,
        indent=2 if args.pretty else None,
        separators=None if args.pretty else (",", ":"),
        allow_nan=False,
    ))
    return 0 if report["qualified"] else 2


if __name__ == "__main__":
    sys.exit(main())
