#!/usr/bin/env python3
"""Fail-closed C10 qualification gate for compact schema-36 storage evidence.

The gate consumes an explicitly supplied JSON evidence bundle. It does not
create a compact store, run benchmarks, read operator data, or infer missing
measurements. All fixture and performance evidence must come from disposable,
synthetic stores.
"""

import argparse
import json
import math
import os
from pathlib import Path
import re
import stat
import sys

sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import storage_v2_baseline as baseline  # noqa: E402


SCHEMA = "agenturm-storage-v2-compact-gate/1"
EVIDENCE_SCHEMA = "agenturm-storage-v2-compact-evidence/1"
ALLOCATION_SCHEMA = "agenturm-storage-v2-allocation-evidence/1"
A03_SCHEMA = "agenturm-storage-v2-compact-a03/1"
A04_SCHEMA = "agenturm-storage-v2-compact-a04/1"
PERFORMANCE_SCHEMA = "agenturm-storage-v2-compact-performance/1"
DEFAULT_SEED = baseline.DEFAULT_SEED
REQUIRED_FIXTURES = tuple(baseline.FAMILY_ORDER)
REQUIRED_SIZE_FIXTURES = ("standard", "tool-heavy")
REQUIRED_A03_TESTS = tuple(baseline.A03_EVIDENCE["tests"])
REQUIRED_A04_TESTS = tuple(baseline.A04_EVIDENCE["tests"])
TRACE_OVERFLOW_TEST = "v2_c10_trace_overflow_parity"
REQUIRED_PERFORMANCE_TESTS = (
    "catalog_first_page_load_stays_bounded_on_telemetry_heavy_history",
)
PERFORMANCE_COMMAND = (
    "AGENTURM_CATALOG_BENCH_REPEATS=4 cargo test --release --locked "
    "-p agenturm-store benchmark_million_observation_roster -- "
    "--ignored --nocapture"
)
INTERACTION_ROSTER_BUDGET_MS = 2_000.0
MAX_EVIDENCE_BYTES = 4 * 1024 * 1024
MAX_TEXT_LENGTH = 2_048
MAX_SUPPORTED_INTEGER = (1 << 63) - 1
HEX40 = re.compile(r"^[0-9a-f]{40}$")

# File inventory categories are summed once. SQLite page attribution below is
# a breakdown of the main file and is deliberately never added a second time.
FILE_ROLES = (
    "main",
    "wal",
    "shm",
    "journal",
    "index",
    "dictionary",
    "auxiliary",
    "receipts",
    "replay",
    "blocks",
    "other",
)
SQLITE_CATEGORIES = (
    "tables",
    "indexes",
    "receipts",
    "retired_identities",
    "auxiliary_metadata",
    "replay",
    "other",
)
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


def _allocation_report(allocation, label, family, missing, reasons):
    if not isinstance(allocation, dict):
        _add_missing(missing, f"{label} {family} allocation inventory")
        return None

    file_valid = True
    sqlite_valid = True
    if allocation.get("schema") != ALLOCATION_SCHEMA:
        _add_reason(reasons, f"{label} {family} allocation schema is unsupported")
        file_valid = False
    if allocation.get("inventory_complete") is not True:
        _add_reason(reasons, f"{label} {family} file inventory is incomplete")
        file_valid = False
    if allocation.get("included_once") is not True:
        _add_reason(reasons, f"{label} {family} files are not proven included once")
        file_valid = False
    if allocation.get("double_counted") is not False:
        _add_reason(reasons, f"{label} {family} allocation may be double-counted")
        file_valid = False

    files = allocation.get("files")
    if not isinstance(files, list) or not files:
        _add_missing(missing, f"{label} {family} file inventory")
        files = []
    seen_ids = set()
    sums = {role: {"bytes": 0, "allocated_bytes": 0} for role in FILE_ROLES}
    for index, item in enumerate(files):
        item_label = f"{label} {family} file {index}"
        if not isinstance(item, dict):
            _add_reason(reasons, f"{item_label} inventory entry is malformed")
            file_valid = False
            continue
        file_id = item.get("id")
        role = item.get("role")
        if (
            not _valid_text(file_id, 128)
            or "/" in file_id
            or "\\" in file_id
            or file_id in seen_ids
        ):
            _add_reason(reasons, f"{item_label} identifier is invalid or duplicated")
            file_valid = False
        else:
            seen_ids.add(file_id)
        if role not in FILE_ROLES:
            _add_reason(reasons, f"{item_label} role is unrecognized")
            file_valid = False
            continue
        raw_bytes = item.get("bytes")
        allocated_bytes = item.get("allocated_bytes")
        if not _nonnegative_integer(raw_bytes):
            _add_missing(missing, f"{item_label} raw bytes")
            file_valid = False
        if not _nonnegative_integer(allocated_bytes):
            _add_missing(missing, f"{item_label} allocated bytes")
            file_valid = False
        if _nonnegative_integer(raw_bytes) and _nonnegative_integer(allocated_bytes):
            sums[role]["bytes"] += raw_bytes
            sums[role]["allocated_bytes"] += allocated_bytes

    if sum(1 for item in files if isinstance(item, dict)
           and item.get("role") == "main") != 1:
        _add_reason(reasons, f"{label} {family} must inventory exactly one main database")
        file_valid = False

    role_bytes = allocation.get("role_bytes")
    if not isinstance(role_bytes, dict):
        _add_missing(missing, f"{label} {family} role allocation totals")
        role_bytes = {}
        file_valid = False
    elif set(role_bytes) - set(FILE_ROLES):
        _add_reason(reasons, f"{label} {family} role totals contain unrecognized roles")
        file_valid = False
    for role in FILE_ROLES:
        entry = role_bytes.get(role)
        if not isinstance(entry, dict):
            _add_missing(missing, f"{label} {family} {role} allocation total")
            file_valid = False
            continue
        for field in ("bytes", "allocated_bytes"):
            actual = entry.get(field)
            if not _nonnegative_integer(actual):
                _add_missing(missing, f"{label} {family} {role} {field}")
                file_valid = False
            elif actual != sums[role][field]:
                _add_reason(
                    reasons,
                    f"{label} {family} {role} {field} does not match its file inventory",
                )
                file_valid = False

    totals = {}
    for field in ("raw_bytes", "allocated_bytes"):
        role_field = "bytes" if field == "raw_bytes" else field
        total = allocation.get(field)
        if not _nonnegative_integer(total) or total == 0:
            _add_missing(missing, f"{label} {family} total {field}")
            file_valid = False
        elif total != sum(values[role_field] for values in sums.values()):
            _add_reason(
                reasons,
                f"{label} {family} total {field} does not match inventoried files",
            )
            file_valid = False
        else:
            totals[field] = total

    sqlite = allocation.get("sqlite_pages")
    sqlite_valid = isinstance(sqlite, dict)
    if not sqlite_valid:
        _add_missing(missing, f"{label} {family} SQLite page attribution")
        sqlite = {}
    if sqlite.get("complete") is not True:
        _add_reason(reasons, f"{label} {family} SQLite page attribution is incomplete")
        sqlite_valid = False
    page_size = sqlite.get("page_size")
    page_count = sqlite.get("page_count")
    free_pages = sqlite.get("free_pages")
    allocated_pages = sqlite.get("allocated_pages")
    attributed_pages = sqlite.get("attributed_pages")
    if not all(_nonnegative_integer(value) for value in (
        page_size, page_count, free_pages, allocated_pages, attributed_pages
    )) or page_size == 0:
        _add_missing(missing, f"{label} {family} SQLite page counts")
        sqlite_valid = False
    elif (
        allocated_pages != page_count
        or free_pages > allocated_pages
        or attributed_pages != allocated_pages - free_pages
    ):
        _add_reason(reasons, f"{label} {family} SQLite page coverage is inconsistent")
        sqlite_valid = False

    categories = sqlite.get("categories")
    if not isinstance(categories, dict):
        _add_missing(missing, f"{label} {family} SQLite allocation categories")
        categories = {}
        sqlite_valid = False
    elif set(categories) - set(SQLITE_CATEGORIES):
        _add_reason(
            reasons,
            f"{label} {family} SQLite attribution contains unrecognized categories",
        )
        sqlite_valid = False
    category_pages = 0
    category_bytes = 0
    for category in SQLITE_CATEGORIES:
        item = categories.get(category)
        if not isinstance(item, dict):
            _add_missing(missing, f"{label} {family} SQLite {category} attribution")
            sqlite_valid = False
            continue
        pages = item.get("pages")
        page_bytes = item.get("bytes")
        if not _nonnegative_integer(pages) or not _nonnegative_integer(page_bytes):
            _add_missing(missing, f"{label} {family} SQLite {category} page bytes")
            sqlite_valid = False
            continue
        if _nonnegative_integer(page_size) and page_bytes != pages * page_size:
            _add_reason(
                reasons,
                f"{label} {family} SQLite {category} bytes do not match page count",
            )
            sqlite_valid = False
        category_pages += pages
        category_bytes += page_bytes
    if _nonnegative_integer(attributed_pages) and category_pages != attributed_pages:
        _add_reason(reasons, f"{label} {family} SQLite categories omit used pages")
        sqlite_valid = False
    main_bytes = sums["main"]["bytes"]
    if category_bytes > main_bytes:
        _add_reason(reasons, f"{label} {family} SQLite page breakdown exceeds main file")
        sqlite_valid = False
    if not file_valid or not sqlite_valid:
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


def _validate_fixtures(evidence, missing, reasons):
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
    if not _valid_text(conditions.get("journal_mode")):
        _add_missing(missing, "journal mode")
        conditions_valid = False
    if not _valid_text(conditions.get("sqlite_version")):
        _add_missing(missing, "SQLite version")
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
                arm.get("allocation"), arm_name, family, missing, reasons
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
            passed = ref_bytes > 0 and compact_bytes * 2 <= ref_bytes
            family_result[field] = {
                "reference_bytes": ref_bytes,
                "compact_bytes": compact_bytes,
                "ratio": compact_bytes / ref_bytes if ref_bytes else None,
                "passed": passed,
            }
            if not passed:
                _add_reason(
                    reasons,
                    f"{family} compact {field} is not at least 50% smaller",
                )
        reduction[family] = family_result
    return reduction, fixture_valid


def _validate_test_evidence(item, *, schema, scope, required_tests, label,
                            expected_candidate_sha, missing, reasons):
    if not isinstance(item, dict):
        _add_missing(missing, f"{label} candidate evidence")
        return
    if item.get("schema") != schema:
        _add_reason(reasons, f"{label} candidate evidence schema is unsupported")
    if item.get("scope") != scope:
        _add_reason(reasons, f"{label} evidence does not cover the compact candidate")
    if item.get("candidate_schema_version") != 36:
        _add_reason(reasons, f"{label} evidence is not for schema 36")
    if item.get("result_present") is not True:
        _add_missing(missing, f"{label} candidate test result")
    if item.get("passed") is not True:
        _add_reason(reasons, f"{label} candidate test run did not pass")
    if not _valid_text(item.get("command")):
        _add_missing(missing, f"{label} test command")
    if not _is_int(item.get("exit_code")) or item.get("exit_code") != 0:
        _add_reason(reasons, f"{label} test command did not exit successfully")
    candidate_sha = item.get("candidate_sha")
    if not isinstance(candidate_sha, str) or not HEX40.fullmatch(candidate_sha):
        _add_missing(missing, f"{label} candidate source SHA")
    elif candidate_sha != expected_candidate_sha:
        _add_reason(reasons, f"{label} candidate SHA differs from the evidence bundle")
    tests = item.get("tests")
    if not isinstance(tests, dict):
        _add_missing(missing, f"{label} named test results")
        tests = {}
    for test in required_tests:
        if tests.get(test) is not True:
            _add_reason(reasons, f"{label} test {test} is missing or failed")
    extras = set(tests) - set(required_tests)
    if extras:
        _add_reason(reasons, f"{label} test result set contains unrecognized cases")


def _validate_a03(item, candidate_sha, missing, reasons):
    required = (*REQUIRED_A03_TESTS, TRACE_OVERFLOW_TEST)
    _validate_test_evidence(
        item,
        schema=A03_SCHEMA,
        scope="candidate-compact-schema-36",
        required_tests=required,
        label="A03 parity",
        expected_candidate_sha=candidate_sha,
        missing=missing,
        reasons=reasons,
    )
    if not isinstance(item, dict):
        return
    overflow = item.get("trace_overflow")
    if not isinstance(overflow, dict):
        _add_missing(missing, "A03 trace-overflow parity evidence")
        return
    v1 = overflow.get("v1")
    compact = overflow.get("compact")
    if not _valid_text(v1, 128) or not _valid_text(compact, 128):
        _add_missing(missing, "A03 trace-overflow outcomes")
        return
    if overflow.get("passed") is not True or v1 != "partial" or compact != "partial":
        _add_reason(
            reasons,
            "trace-overflow parity fails: V1 reports partial coverage while compact "
            "returns an error; preserve equivalent semantics before qualification",
        )


def _validate_a04(item, candidate_sha, missing, reasons):
    _validate_test_evidence(
        item,
        schema=A04_SCHEMA,
        scope="candidate-compact-schema-36",
        required_tests=REQUIRED_A04_TESTS,
        label="A04 fault",
        expected_candidate_sha=candidate_sha,
        missing=missing,
        reasons=reasons,
    )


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


def evaluate_evidence(evidence):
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

    reduction, fixtures_valid = _validate_fixtures(evidence, missing, reasons)
    a03_missing_before = len(missing)
    a03_reasons_before = len(reasons)
    _validate_a03(evidence.get("a03"), source_sha, missing, reasons)
    a03_valid = (
        len(missing) == a03_missing_before
        and len(reasons) == a03_reasons_before
    )
    a04_missing_before = len(missing)
    a04_reasons_before = len(reasons)
    _validate_a04(evidence.get("a04"), source_sha, missing, reasons)
    a04_valid = (
        len(missing) == a04_missing_before
        and len(reasons) == a04_reasons_before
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
        "standard_and_tool_heavy_reduction_at_least_50_percent": (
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
        "Resolve trace-overflow parity: V1 returns partial coverage while compact "
        "currently fails with TraceScopeTooLarge; do not waive this mismatch.",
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
        value = json.loads(raw.decode("utf-8"))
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
    parser.add_argument("--pretty", action="store_true")
    args = parser.parse_args(argv)
    try:
        evidence = _read_evidence(args.evidence)
        report = evaluate_evidence(evidence)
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
