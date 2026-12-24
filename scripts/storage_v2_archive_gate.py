#!/usr/bin/env python3
"""Fail-closed D08 archive footprint, safety, and bounded-read evidence gate.

The gate reads an explicit evidence bundle and inventories disposable fixture
layouts under an artifact root. It never creates or repairs a store and never
reads an Agenturm home. Missing measurements are BLOCKED; they are never
treated as zero or as a passing result.
"""

import argparse
import json
import os
from pathlib import Path, PurePosixPath
import re
import stat
import sys

sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import storage_v2_baseline as baseline  # noqa: E402
import storage_v2_compact_gate as compact  # noqa: E402
import storage_v2_compare as compare  # noqa: E402


SCHEMA = "agenturm-storage-v2-archive-evidence/3"
REQUIRED_FIXTURES = tuple(baseline.FAMILY_ORDER)
SIZE_RATIO_NUMERATOR = 30
SIZE_RATIO_DENOMINATOR = 100
COMPONENTS = ("locator", "replay", "blob")
SAFETY_TESTS = {
    "privacy": "v2_d07_access",
    "parity": "v2_d07_mixed",
    "corrupt_block": "v2_d07_corrupt",
}
READ_BOUNDS_TEST = "v2_d08_bounded_read"
OWNER_CAP_TEST = "v2_d08_owner_cap_and_nullable_cursor_plans_are_bounded"
MAX_AUTHORIZED_OWNERS = 256
PAGER_HARD_BOUND_TEST = "v2_d08_pager_hard_bound"
GRANT_AUTHORITY_TEST = "v2_d08g_metadata_compaction_authority"
OWNER_APPROVAL_REF = "owner-approval-2026-12-22"
MAX_EVIDENCE_BYTES = 4 * 1024 * 1024
MAX_LAYOUT_BYTES = 2 * 1024 * 1024 * 1024
MAX_LAYOUT_FILES = 20_000
HEX40 = re.compile(r"^[0-9a-f]{40}$")


def _is_int(value):
    return isinstance(value, int) and not isinstance(value, bool)


def _add_once(values, message):
    if message not in values:
        values.append(message)


def _valid_relative(value):
    if (
        not isinstance(value, str)
        or not value
        or len(value) > 512
        or not value.isascii()
        or "\\" in value
        or any(ord(char) < 0x20 for char in value)
    ):
        return False
    path = PurePosixPath(value)
    return not path.is_absolute() and all(
        part not in ("", ".", "..") for part in path.parts
    )


def _resolve(root, relative, label, *, directory, missing, failures):
    """Resolve a bounded artifact-root path without following links."""
    if not _valid_relative(relative):
        _add_once(failures, f"{label} path is invalid or escapes the artifact root")
        return None
    root = Path(root)
    try:
        root_info = os.lstat(root)
    except OSError:
        _add_once(missing, f"artifact root: {root}")
        return None
    if stat.S_ISLNK(root_info.st_mode) or not stat.S_ISDIR(root_info.st_mode):
        _add_once(failures, "artifact root is not a regular directory")
        return None
    current = root
    try:
        for part in PurePosixPath(relative).parts:
            current = current / part
            info = os.lstat(current)
            if stat.S_ISLNK(info.st_mode):
                raise ValueError("linked path")
    except FileNotFoundError:
        _add_once(missing, f"{label}: {relative}")
        return None
    except (OSError, ValueError):
        _add_once(failures, f"{label} is unreadable or contains a symlink")
        return None
    info = os.lstat(current)
    if directory and not stat.S_ISDIR(info.st_mode):
        _add_once(failures, f"{label} is not a directory")
        return None
    if not directory and not stat.S_ISREG(info.st_mode):
        _add_once(failures, f"{label} is not a regular file")
        return None
    return current


def _inventory_layout(layout, label, missing, failures):
    # Match the compact gate's bounded layout preflight before hashing files.
    preflight_reasons = []
    if not compact._preflight_layout(layout, label, preflight_reasons):
        for reason in preflight_reasons:
            _add_once(failures, reason)
        return None
    try:
        inventory = compare.inventory_layout(layout)
    except (compare.LayoutError, OSError) as error:
        _add_once(failures, f"{label} inventory failed: {error}")
        return None
    if inventory.get("status") != "ok":
        _add_once(missing, f"{label} complete file inventory")
        return None
    allocated = inventory.get("allocated_bytes")
    if not compact._nonnegative_integer(allocated) or allocated == 0:
        _add_once(
            missing,
            f"{label} filesystem-allocated byte count "
            "(st_blocks * 512; unavailable on this platform)",
        )
        return None
    return inventory


def _wal_frames(path, label, failures):
    """Return SQLite WAL frames from its bounded header and on-disk length."""
    try:
        info = os.lstat(path)
    except FileNotFoundError:
        return 0
    except OSError:
        _add_once(failures, f"{label} WAL sidecar could not be inspected")
        return None
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        _add_once(failures, f"{label} WAL sidecar is not a regular file")
        return None
    if info.st_size == 0:
        return 0
    if info.st_size < 32:
        _add_once(failures, f"{label} WAL header is truncated")
        return None
    try:
        with open(path, "rb") as stream:
            header = stream.read(32)
    except OSError:
        _add_once(failures, f"{label} WAL header could not be read")
        return None
    if len(header) != 32 or header[:4] not in (b"\x37\x7f\x06\x82", b"\x37\x7f\x06\x83"):
        _add_once(failures, f"{label} WAL header is invalid")
        return None
    page_size = int.from_bytes(header[8:12], "big")
    if page_size == 1:
        page_size = 65_536
    if page_size < 512 or page_size > 65_536 or page_size & (page_size - 1):
        _add_once(failures, f"{label} WAL page size is invalid")
        return None
    frame_bytes = 24 + page_size
    frames, remainder = divmod(info.st_size - 32, frame_bytes)
    if remainder:
        _add_once(failures, f"{label} WAL has a partial frame")
        return None
    return frames


def _validate_quiescence(arm, layout, database, label, missing, failures):
    failure_count = len(failures)
    missing_count = len(missing)

    def outcome():
        if len(failures) > failure_count:
            return "FAIL"
        if len(missing) > missing_count:
            return "BLOCKED"
        return "PASS"

    quiescence = arm.get("quiescence") if isinstance(arm, dict) else None
    if not isinstance(quiescence, dict):
        _add_once(missing, f"{label}.quiescence")
        return outcome()
    for field in ("store_stopped", "checkpointed", "connections_closed"):
        value = quiescence.get(field)
        if value is None:
            _add_once(missing, f"{label}.quiescence.{field}")
        elif value is not True:
            _add_once(failures, f"{label} store is live or was not checkpointed/closed")

    database_relative = arm.get("database")
    if not _valid_relative(database_relative):
        _add_once(missing, f"{label}.database (relative path inside the layout)")
        return outcome()
    db_path = _resolve(
        layout,
        database_relative,
        f"{label}.database",
        directory=False,
        missing=missing,
        failures=failures,
    )
    if db_path is None:
        return outcome()
    if database is not None:
        main_entries = [
            item for item in database.get("files", [])
            if item.get("path") == PurePosixPath(database_relative).as_posix()
        ]
        if len(main_entries) != 1:
            _add_once(failures, f"{label} database is not in its independent inventory")

    frames = _wal_frames(Path(str(db_path) + "-wal"), label, failures)
    if frames is not None and frames:
        _add_once(failures, f"{label} WAL still contains {frames} frame(s)")
    journal_path = Path(str(db_path) + "-journal")
    try:
        journal_info = os.lstat(journal_path)
    except FileNotFoundError:
        journal_info = None
    except OSError:
        _add_once(failures, f"{label} journal sidecar could not be inspected")
        journal_info = None
    if journal_info is not None and journal_info.st_size:
        _add_once(failures, f"{label} has a non-empty rollback journal")
    return outcome()


def _fixture_arm(root, fixture_name, arm_name, arm, missing, failures):
    label = f"fixtures.{fixture_name}.{arm_name}"
    if not isinstance(arm, dict):
        _add_once(missing, label)
        return None
    relative = arm.get("layout")
    if not _valid_relative(relative):
        _add_once(missing, f"{label}.layout")
        return None
    layout = _resolve(
        root,
        relative,
        f"{label}.layout",
        directory=True,
        missing=missing,
        failures=failures,
    )
    if layout is None:
        return None
    inventory = _inventory_layout(layout, label, missing, failures)
    if inventory is None:
        return None
    quiescent = _validate_quiescence(
        arm, layout, inventory, label, missing, failures
    )
    return {
        "layout": layout,
        "inventory": inventory,
        "quiescence_status": quiescent,
        "database": arm.get("database"),
    }


def _component_accounting(arm, measured, label, missing, failures):
    accounting = arm.get("accounting") if isinstance(arm, dict) else None
    if not isinstance(accounting, dict):
        _add_once(missing, f"{label}.accounting")
        return False
    total = accounting.get("total_allocated_bytes")
    actual_total = measured["inventory"].get("allocated_bytes")
    if total is None:
        _add_once(missing, f"{label}.accounting.total_allocated_bytes")
    elif not compact._nonnegative_integer(total) or total != actual_total:
        _add_once(
            failures,
            f"{label} accounting total does not equal independent allocated inventory",
        )

    database_relative = PurePosixPath(measured["database"]).as_posix()
    main_files = [
        item for item in measured["inventory"].get("files", [])
        if item.get("path") == database_relative
    ]
    main_digest = main_files[0].get("sha256") if len(main_files) == 1 else None
    components = accounting.get("components")
    if not isinstance(components, dict):
        _add_once(missing, f"{label}.accounting.components (locator, replay, blob)")
        return False
    for component in COMPONENTS:
        detail = components.get(component)
        if not isinstance(detail, dict):
            _add_once(missing, f"{label}.accounting.components.{component}")
            continue
        amount = detail.get("bytes")
        if amount is None:
            _add_once(missing, f"{label}.accounting.components.{component}.bytes")
        elif not compact._nonnegative_integer(amount):
            _add_once(
                failures,
                f"{label} {component} byte attribution is not a nonnegative integer",
            )
        included = detail.get("included_in_total")
        if included is None:
            _add_once(
                missing,
                f"{label}.accounting.components.{component}.included_in_total",
            )
        elif included is not True:
            _add_once(
                failures,
                f"{label} {component} bytes are omitted from archive total",
            )
        digest = detail.get("database_sha256")
        if digest is None:
            _add_once(
                missing,
                f"{label}.accounting.components.{component}.database_sha256",
            )
        elif digest != main_digest:
            _add_once(
                failures,
                f"{label} {component} attribution is not bound to the inventoried main database",
            )

    if (
        fixture_name_is_payload_heavy(label)
        and isinstance(components.get("blob"), dict)
        and compact._nonnegative_integer(components["blob"].get("bytes"))
        and components["blob"]["bytes"] == 0
    ):
        _add_once(failures, f"{label} payload-heavy fixture has no accounted BLOB bytes")
    return True


def fixture_name_is_payload_heavy(label):
    return label.startswith("fixtures.payload-heavy.")


def _status(failures, missing):
    if failures:
        return "FAIL"
    if missing:
        return "BLOCKED"
    return "PASS"


def _validate_size(fixtures, scanned, missing, failures):
    details = {}
    for family in REQUIRED_FIXTURES:
        reference = scanned.get((family, "baseline"))
        archive = scanned.get((family, "archive"))
        label = f"fixtures.{family}"
        if reference is None:
            _add_once(missing, f"{label}.baseline.layout/database/quiescence")
        if archive is None:
            _add_once(missing, f"{label}.archive.layout/database/quiescence")
        reference_bytes = (
            reference["inventory"].get("allocated_bytes")
            if reference is not None else None
        )
        archive_bytes = (
            archive["inventory"].get("allocated_bytes")
            if archive is not None else None
        )
        ratio = None
        fixture_status = "BLOCKED"
        reason = "baseline and archive allocated-byte measurements are required"
        quiescence_statuses = [
            item["quiescence_status"]
            for item in (reference, archive)
            if item is not None
        ]
        if "FAIL" in quiescence_statuses:
            fixture_status = "FAIL"
            reason = "baseline or archive store is live or not quiescent"
        elif "BLOCKED" in quiescence_statuses:
            reason = "baseline and archive quiescence evidence is required"
        elif reference_bytes is not None and archive_bytes is not None:
            ratio = archive_bytes / reference_bytes
            passed = (
                archive_bytes * SIZE_RATIO_DENOMINATOR
                <= reference_bytes * SIZE_RATIO_NUMERATOR
            )
            fixture_status = "PASS" if passed else "FAIL"
            reason = (
                "archive allocation is at or below 30% of baseline"
                if passed else "archive allocation exceeds the 0.30 ratio ceiling"
            )
            if not passed:
                _add_once(failures, f"{label} {reason}")
        details[family] = {
            "baseline_allocated_bytes": reference_bytes,
            "archive_allocated_bytes": archive_bytes,
            "ratio": ratio,
            "status": fixture_status,
            "reason": reason,
        }
    return {
        "status": _status(failures, missing),
        "fixtures": details,
        "missing": list(missing),
        "failures": list(failures),
    }


def _validate_overhead(fixtures, scanned, missing, failures):
    for family in REQUIRED_FIXTURES:
        arm = fixtures.get(family, {}).get("archive")
        measured = scanned.get((family, "archive"))
        label = f"fixtures.{family}.archive"
        if arm is None or measured is None:
            _add_once(missing, f"{label}.layout and accounting")
            continue
        _component_accounting(arm, measured, label, missing, failures)
    return {
        "status": _status(failures, missing),
        "missing": list(missing),
        "failures": list(failures),
    }


def _validate_safety(evidence, missing, failures):
    item = evidence.get("safety")
    if not isinstance(item, dict):
        missing_tests = ", ".join(
            f"{key} ({test})" for key, test in SAFETY_TESTS.items()
        )
        _add_once(
            missing,
            "safety Rust test outcomes: " + missing_tests,
        )
        return {"status": "BLOCKED", "missing": list(missing), "failures": []}
    candidate_sha = item.get("candidate_sha")
    if not isinstance(candidate_sha, str) or not HEX40.fullmatch(candidate_sha):
        _add_once(missing, "safety.candidate_sha (exact Rust test candidate)")
    checks = item.get("checks")
    if not isinstance(checks, dict):
        _add_once(missing, "safety.checks (privacy, parity, corrupt_block)")
        checks = {}
    for key, expected_test in SAFETY_TESTS.items():
        result = checks.get(key)
        label = f"safety.checks.{key}"
        if not isinstance(result, dict):
            _add_once(missing, f"{label} ({expected_test})")
            continue
        if result.get("test") != expected_test:
            _add_once(failures, f"{label} does not name existing Rust test {expected_test}")
        if result.get("candidate_sha") != candidate_sha:
            _add_once(failures, f"{label} is not bound to the safety candidate SHA")
        outcome = result.get("outcome")
        if outcome is None:
            _add_once(missing, f"{label}.outcome")
        elif outcome != "passed":
            _add_once(failures, f"existing Rust integrity test {expected_test} did not pass")
    return {
        "status": _status(failures, missing),
        "missing": list(missing),
        "failures": list(failures),
    }


def _validate_read_bounds(evidence, missing, failures):
    item = evidence.get("read_bounds")
    if not isinstance(item, dict):
        _add_once(
            missing,
            "read_bounds Rust instrumentation: locator work, exact statement VM steps, "
            "progress callbacks, pager page acquisitions, and approved ceilings",
        )
        return {"status": "BLOCKED", "missing": list(missing), "failures": []}
    candidate_sha = item.get("candidate_sha")
    if not isinstance(candidate_sha, str) or not HEX40.fullmatch(candidate_sha):
        _add_once(missing, "read_bounds.candidate_sha (instrumented Rust candidate)")
    if item.get("test") != READ_BOUNDS_TEST:
        _add_once(
            missing,
            f"read_bounds.test ({READ_BOUNDS_TEST}; Rust instrumentation is not present)",
        )
    if item.get("owner_cap_test") != OWNER_CAP_TEST:
        _add_once(missing, f"read_bounds.owner_cap_test ({OWNER_CAP_TEST})")
    owner_limit = item.get("max_authorized_owners")
    if owner_limit is None:
        _add_once(missing, "read_bounds.max_authorized_owners")
    elif not compact._nonnegative_integer(owner_limit) or owner_limit != MAX_AUTHORIZED_OWNERS:
        _add_once(failures, "read_bounds.max_authorized_owners must equal 256")
    if item.get("owner_cap_outcome") is None:
        _add_once(missing, "read_bounds.owner_cap_outcome")
    elif item.get("owner_cap_outcome") != "passed":
        _add_once(failures, "read_bounds authorized-owner cap test did not pass")
    measurements = item.get("workloads")
    if not isinstance(measurements, dict):
        _add_once(missing, "read_bounds.workloads (sparse and continuous)")
        measurements = {}
    for workload in ("sparse", "continuous"):
        result = measurements.get(workload)
        label = f"read_bounds.workloads.{workload}"
        if not isinstance(result, dict):
            _add_once(missing, f"{label} bounded-work measurements")
            continue
        for field in (
            "locator_work_units",
            "max_locator_work_units",
            "sqlite_vm_steps",
            "max_sqlite_vm_steps",
            "completed_sql_statements",
            "progress_callbacks",
            "pager_page_acquisitions",
            "pager_cache_misses",
            "max_pager_page_acquisitions",
            "pager_page_acquisition_overshoot",
            "coverage",
        ):
            value = result.get(field)
            if value is None:
                _add_once(missing, f"{label}.{field}")
            elif field != "coverage" and not compact._nonnegative_integer(value):
                _add_once(failures, f"{label}.{field} is not a nonnegative integer")
        if result.get("approval_ref") != OWNER_APPROVAL_REF:
            _add_once(
                failures,
                f"{label}.approval_ref does not match {OWNER_APPROVAL_REF}",
            )
        if result.get("coverage") != "complete":
            _add_once(failures, f"{label} did not complete its bounded read")
        metrics = (
            ("locator_work_units", "max_locator_work_units"),
            ("sqlite_vm_steps", "max_sqlite_vm_steps"),
            ("pager_page_acquisitions", "max_pager_page_acquisitions"),
        )
        for measured_field, bound_field in metrics:
            measured_value = result.get(measured_field)
            bound = result.get(bound_field)
            if (
                compact._nonnegative_integer(measured_value)
                and compact._nonnegative_integer(bound)
                and measured_value > bound
            ):
                _add_once(
                    failures,
                    f"{label}.{measured_field} exceeds its approved measured ceiling",
                )
        acquisitions = result.get("pager_page_acquisitions")
        maximum = result.get("max_pager_page_acquisitions")
        overshoot = result.get("pager_page_acquisition_overshoot")
        if (
            compact._nonnegative_integer(acquisitions)
            and compact._nonnegative_integer(maximum)
            and compact._nonnegative_integer(overshoot)
            and overshoot != max(0, acquisitions - maximum)
        ):
            _add_once(failures, f"{label}.pager_page_acquisition_overshoot is inconsistent")
        misses = result.get("pager_cache_misses")
        if (
            compact._nonnegative_integer(acquisitions)
            and compact._nonnegative_integer(misses)
            and misses > acquisitions
        ):
            _add_once(
                failures,
                f"{label}.pager_cache_misses exceeds total pager page acquisitions",
            )
    return {
        "status": _status(failures, missing),
        "missing": list(missing),
        "failures": list(failures),
    }


def _validate_candidate_proof(evidence, field, expected_test, label, missing, failures):
    item = evidence.get(field)
    if not isinstance(item, dict):
        _add_once(missing, f"{label} candidate-bound proof ({expected_test})")
        return {"status": "BLOCKED", "missing": list(missing), "failures": list(failures)}
    candidate_sha = item.get("candidate_sha")
    if not isinstance(candidate_sha, str) or not HEX40.fullmatch(candidate_sha):
        _add_once(missing, f"{label}.candidate_sha")
    if item.get("test") != expected_test:
        _add_once(missing, f"{label}.test ({expected_test})")
    if item.get("outcome") is None:
        _add_once(missing, f"{label}.outcome")
    elif item.get("outcome") != "passed":
        _add_once(failures, f"{label} proof did not pass")
    read_bounds = evidence.get("read_bounds")
    measured_sha = read_bounds.get("candidate_sha") if isinstance(read_bounds, dict) else None
    if measured_sha is None:
        _add_once(missing, f"{label} matching read_bounds.candidate_sha")
    elif item.get("candidate_sha") != measured_sha:
        _add_once(failures, f"{label} is not bound to the measured read candidate")
    return {
        "status": _status(failures, missing),
        "missing": list(missing),
        "failures": list(failures),
    }


def evaluate_evidence(evidence, *, artifact_root=None, input_error=None):
    """Evaluate D08 checks; PASS is possible only when all checks pass."""
    check_results = {}
    if input_error is not None:
        check_results = {
            name: {
                "status": "FAIL",
                "missing": [],
                "failures": [input_error],
            }
            for name in (
                "v2_d08_size",
                "v2_d08_overhead",
                "v2_d08_safety",
                "v2_d08_read_bounds",
                "v2_d08_pager_hard_bound",
                "v2_d08_grant_authority",
            )
        }
        return {"status": "FAIL", "checks": check_results, "fixtures": {}}
    if not isinstance(evidence, dict):
        evidence = {}
    top_failures = []
    top_missing = []
    if evidence.get("schema") != SCHEMA:
        if evidence.get("schema") is None:
            _add_once(top_missing, f"evidence.schema = {SCHEMA}")
        else:
            _add_once(top_failures, f"unsupported evidence schema (expected {SCHEMA})")

    fixture_input = evidence.get("fixtures")
    if not isinstance(fixture_input, dict):
        fixture_input = {}
        _add_once(top_missing, "fixtures object containing all seven full A01 families")
    else:
        extra_fixtures = set(fixture_input) - set(REQUIRED_FIXTURES)
        if extra_fixtures:
            _add_once(
                top_failures,
                "fixture set must be exactly the seven full A01 families; "
                "unexpected: " + ", ".join(sorted(map(str, extra_fixtures))),
            )
    scanned = {}
    for family in REQUIRED_FIXTURES:
        fixture = fixture_input.get(family)
        if not isinstance(fixture, dict):
            _add_once(top_missing, f"fixtures.{family}")
            continue
        for arm_name in ("baseline", "archive"):
            arm = fixture.get(arm_name)
            if arm is None:
                _add_once(top_missing, f"fixtures.{family}.{arm_name}")
                continue
            if artifact_root is None:
                _add_once(top_missing, f"artifact root for fixtures.{family}.{arm_name}")
                continue
            measured = _fixture_arm(
                artifact_root,
                family,
                arm_name,
                arm,
                top_missing,
                top_failures,
            )
            if measured is not None:
                scanned[(family, arm_name)] = measured

    # Quiescence is a precondition for either size check. A claimed live or
    # uncheckpointed store therefore invalidates its corresponding measurement.
    size = _validate_size(
        fixture_input, scanned, list(top_missing), list(top_failures)
    )
    overhead = _validate_overhead(
        fixture_input, scanned, list(top_missing), list(top_failures)
    )
    global_missing = [
        item for item in top_missing
        if not item.startswith("fixtures.")
        and not item.startswith("artifact root for fixtures.")
    ]
    global_failures = [
        item for item in top_failures if not item.startswith("fixtures.")
    ]
    safety = _validate_safety(evidence, list(global_missing), list(global_failures))
    read_bounds = _validate_read_bounds(
        evidence, list(global_missing), list(global_failures)
    )
    pager_hard_bound = _validate_candidate_proof(
        evidence,
        "pager_runtime_bound",
        PAGER_HARD_BOUND_TEST,
        "pager_runtime_bound",
        list(global_missing),
        list(global_failures),
    )
    grant_authority = _validate_candidate_proof(
        evidence,
        "grant_authority",
        GRANT_AUTHORITY_TEST,
        "grant_authority",
        list(global_missing),
        list(global_failures),
    )
    check_results = {
        "v2_d08_size": size,
        "v2_d08_overhead": overhead,
        "v2_d08_safety": safety,
        "v2_d08_read_bounds": read_bounds,
        "v2_d08_pager_hard_bound": pager_hard_bound,
        "v2_d08_grant_authority": grant_authority,
    }
    # Include global schema/layout failures in each affected check rather than
    # letting an invalid bundle appear to have completed with green rows.
    for name, result in check_results.items():
        relevant_failures = (
            top_failures
            if name in ("v2_d08_size", "v2_d08_overhead")
            else global_failures
        )
        relevant_missing = (
            top_missing
            if name in ("v2_d08_size", "v2_d08_overhead")
            else global_missing
        )
        for failure in relevant_failures:
            _add_once(result["failures"], failure)
        for missing in relevant_missing:
            _add_once(result["missing"], missing)
        result["status"] = _status(result["failures"], result["missing"])
    statuses = [result["status"] for result in check_results.values()]
    overall = (
        "FAIL" if "FAIL" in statuses
        else "BLOCKED" if "BLOCKED" in statuses
        else "PASS"
    )
    return {
        "status": overall,
        "checks": check_results,
        "fixtures": size["fixtures"],
    }



D14_SCHEMA = "agenturm-storage-v2-d14-evidence/1"
D14_CHECKSUM_SCHEMA = "agenturm-storage-v2-d14-checksums/1"
D14_ATTESTATION_SCHEMA = "agenturm-storage-v2-d14-attestation/1"
D14_SEED = 35035
D14_BOUNDED_READ_LIMIT = 16
D14_WORKLOAD_ORDER = (
    "tool-heavy",
    "tiny",
    "standard",
    "large",
    "telemetry-heavy",
    "payload-heavy",
    "long-id",
)
D14_RATIO_NUMERATOR = 30
D14_RATIO_DENOMINATOR = 100
D14_APPROVED_READ_LIMITS = {
    "approval_ref": "owner-approval-2026-12-22",
    "sparse": {
        "max_locator_work_units": 536,
        "max_sqlite_vm_steps": 65536,
        "max_pager_page_acquisitions": 4096,
        "max_decoded_records": 512,
        "max_decoded_bytes": 4194304,
        "max_block_reads": 32,
        "max_candidate_keys": 4096,
    },
    "continuous": {
        "max_locator_work_units": 136,
        "max_sqlite_vm_steps": 65536,
        "max_pager_page_acquisitions": 2048,
        "max_decoded_records": 512,
        "max_decoded_bytes": 4194304,
        "max_block_reads": 16,
        "max_candidate_keys": 4096,
    },
    "max_authorized_owners": 256,
}
D14_CANDIDATE_READ_API = "v2_d14_candidate::CandidateStore::query_candidate_in"
D14_CANDIDATE_COMPACTION_API = (
    "archive_lab::encode_or_keep_hot_external+write_compact_blocks::ExternalInlineReplay"
)
D14_CANDIDATE_REPLAY_API = "archive_lab::exact_lookup::ExternalInlineReplay"
D14_CANDIDATE_FORMAT_UNDER_TEST = (
    "D10/D11-composed block-index research candidate (archive arm); "
    "frozen V5 comparison arm preserved"
)
D14_LAYOUT_ROLES = (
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
HEX64 = re.compile(r"^[0-9a-f]{64}$")


def _d14_fail(failures, message):
    _add_once(failures, message)


def _d14_int(value, key, label, failures, *, positive=False):
    item = value.get(key) if isinstance(value, dict) else None
    if not _is_int(item) or item < 0 or (positive and item == 0):
        _d14_fail(failures, f"{label}: {key} must be a valid nonnegative integer")
        return None
    return item


def _d14_sha(value, key, label, failures):
    item = value.get(key) if isinstance(value, dict) else None
    if not isinstance(item, str) or not HEX64.fullmatch(item):
        _d14_fail(failures, f"{label}: {key} must be a lowercase sha256")
        return None
    return item


def _d14_layout(value, label, failures):
    if not isinstance(value, dict):
        _d14_fail(failures, f"{label}: layout must be an object")
        return None
    files = value.get("files")
    if not isinstance(files, list) or not files:
        _d14_fail(failures, f"{label}: missing file inventory")
        return None
    raw_sum = 0
    allocated_sum = 0
    seen = set()
    role_raw = {role: 0 for role in D14_LAYOUT_ROLES}
    role_allocated = {role: 0 for role in D14_LAYOUT_ROLES}
    has_main = False
    for entry in files:
        if not isinstance(entry, dict):
            _d14_fail(failures, f"{label}: file entry is not an object")
            return None
        path = entry.get("path")
        if not _valid_relative(path):
            _d14_fail(failures, f"{label}: file path is invalid")
            return None
        if path in seen:
            _d14_fail(failures, f"{label}: duplicate file path {path}")
            return None
        seen.add(path)
        role = entry.get("role")
        if role not in D14_LAYOUT_ROLES:
            _d14_fail(failures, f"{label}: unknown sidecar role accounting for {path}")
            return None
        size = _d14_int(entry, "bytes", f"{label} {path}", failures)
        allocated = _d14_int(entry, "allocated_bytes", f"{label} {path}", failures)
        _d14_sha(entry, "sha256", f"{label} {path}", failures)
        if size is None or allocated is None:
            return None
        raw_sum += size
        allocated_sum += allocated
        role_raw[role] += size
        role_allocated[role] += allocated
        if role == "main":
            has_main = True
    if not has_main:
        _d14_fail(failures, f"{label}: missing main database file")
    raw_total = _d14_int(value, "raw_bytes", label, failures)
    allocated_total = _d14_int(value, "allocated_bytes", label, failures)
    if raw_total is not None and raw_total != raw_sum:
        _d14_fail(failures, f"{label}: raw_bytes differs from file inventory sum")
    if allocated_total is not None and allocated_total != allocated_sum:
        _d14_fail(failures, f"{label}: allocated_bytes differs from file inventory sum")
    roles = value.get("role_bytes")
    if not isinstance(roles, dict):
        _d14_fail(failures, f"{label}: missing sidecar role accounting")
        return None
    for role in D14_LAYOUT_ROLES:
        entry = roles.get(role)
        if not isinstance(entry, dict):
            _d14_fail(failures, f"{label}: missing sidecar role {role} accounting")
            continue
        size = _d14_int(entry, "bytes", f"{label} role {role}", failures)
        allocated = _d14_int(entry, "allocated_bytes", f"{label} role {role}", failures)
        if size is not None and size != role_raw[role]:
            _d14_fail(failures, f"{label}: role {role} bytes mismatch")
        if allocated is not None and allocated != role_allocated[role]:
            _d14_fail(failures, f"{label}: role {role} allocated bytes mismatch")
    return {
        "raw_bytes": raw_sum,
        "allocated_bytes": allocated_sum,
        "files": {entry["path"]: entry for entry in files if isinstance(entry, dict) and isinstance(entry.get("path"), str)},
    }


def _d14_attribution(value, label, failures):
    if not isinstance(value, dict):
        _d14_fail(failures, f"{label}: attribution must be an object")
        return None
    database_sha = _d14_sha(value, "database_sha256", label, failures)
    page_size = _d14_int(value, "page_size", label, failures, positive=True)
    page_count = _d14_int(value, "page_count", label, failures, positive=True)
    free_pages = _d14_int(value, "free_pages", label, failures)
    _d14_int(value, "main_raw_bytes", label, failures)
    if page_size is not None and page_size == 0:
        _d14_fail(failures, f"{label}: page_size must be positive")
    if page_count is not None and free_pages is not None and free_pages > page_count:
        _d14_fail(failures, f"{label}: free pages exceed page count")
    components = value.get("components")
    if not isinstance(components, dict):
        _d14_fail(failures, f"{label}: missing component attribution")
        return database_sha
    for component in COMPONENTS:
        entry = components.get(component)
        if not isinstance(entry, dict):
            _d14_fail(failures, f"{label}: missing component {component}")
            continue
        bytes_value = entry.get("bytes")
        included = entry.get("included_in_total")
        if bytes_value is not None and (not _is_int(bytes_value) or bytes_value < 0):
            _d14_fail(failures, f"{label}: component {component} bytes invalid")
        if not isinstance(included, bool) or included != _is_int(bytes_value):
            _d14_fail(failures, f"{label}: component {component} inclusion disagrees with bytes")
        sha = _d14_sha(entry, "database_sha256", f"{label} component {component}", failures)
        if sha is not None and database_sha is not None and sha != database_sha:
            _d14_fail(failures, f"{label}: component {component} database digest mismatch")
    return database_sha


def _d14_read_pages(value, label, failures):
    if not isinstance(value, dict):
        _d14_fail(failures, f"{label}: read evidence must be an object")
        return
    if value.get("candidate_sha") is None or not HEX40.fullmatch(str(value.get("candidate_sha", ""))):
        _d14_fail(failures, f"{label}: read evidence candidate_sha invalid")
    if value.get("api") != D14_CANDIDATE_READ_API:
        _d14_fail(failures, f"{label}: read evidence must come from {D14_CANDIDATE_READ_API}")
    pages = value.get("pages")
    if not isinstance(pages, list) or len(pages) < 2:
        _d14_fail(failures, f"{label}: expected sparse and continuous bounded reads")
        return
    seen = set()
    for page in pages:
        if not isinstance(page, dict):
            _d14_fail(failures, f"{label}: read page is not an object")
            continue
        workload = page.get("workload")
        if workload not in ("sparse", "continuous"):
            _d14_fail(failures, f"{label}: unexpected read workload {workload!r}")
            continue
        seen.add(workload)
        expected = D14_APPROVED_READ_LIMITS[workload]
        budgets = page.get("budgets")
        if not isinstance(budgets, dict):
            _d14_fail(failures, f"{label}: {workload} read lacks budgets")
        else:
            for key, value_limit in expected.items():
                if budgets.get(key) != value_limit:
                    _d14_fail(failures, f"{label}: {workload} read budget {key} differs from pinned approval")
        if page.get("limit") != D14_BOUNDED_READ_LIMIT or page.get("latest_revision_only") is not True:
            _d14_fail(failures, f"{label}: {workload} bounded read does not use the approved page shape")
        if page.get("coverage") != "complete":
            _d14_fail(failures, f"{label}: {workload} bounded read did not complete")
        work = page.get("work")
        if not isinstance(work, dict) or not work:
            _d14_fail(failures, f"{label}: {workload} read lacks measured work")
        expected_non_empty = page.get("expected_non_empty")
        result_count = page.get("result_count")
        if not isinstance(expected_non_empty, bool):
            _d14_fail(failures, f"{label}: {workload} bounded read missing fixture row expectation")
        elif expected_non_empty and (not _is_int(result_count) or result_count <= 0):
            _d14_fail(failures, f"{label}: {workload} bounded read returned no observations")
        elif expected_non_empty is False and (not _is_int(result_count) or result_count != 0):
            _d14_fail(failures, f"{label}: {workload} bounded read observed rows for a zero-row fixture owner")
    if seen != {"sparse", "continuous"}:
        _d14_fail(failures, f"{label}: missing sparse or continuous read page")
    if value.get("max_authorized_owners") != 256:
        _d14_fail(failures, f"{label}: owner cap differs from 256")


def _d14_reclamation(value, candidate_sha, label, failures):
    if not isinstance(value, dict):
        _d14_fail(failures, f"{label}: missing supported reclamation evidence")
        return
    if value.get("candidate_sha") != candidate_sha:
        _d14_fail(failures, f"{label}: reclamation candidate_sha mismatch")
    if value.get("supported_lifecycle") is not True or value.get("offline_vacuum_into_substitute") is not False:
        _d14_fail(failures, f"{label}: reclamation is not supported bounded lifecycle")
    if not isinstance(value.get("staging_policy"), str) or not value["staging_policy"].strip():
        _d14_fail(failures, f"{label}: reclamation missing owner-only staging policy")
    before = value.get("before")
    after = value.get("after")
    if not isinstance(before, dict) or not isinstance(after, dict):
        _d14_fail(failures, f"{label}: reclamation missing before/after layouts")
        return
    before_layout = _d14_layout(before.get("layout"), f"{label} before layout", failures)
    after_layout = _d14_layout(after.get("layout"), f"{label} after layout", failures)
    before_sha = _d14_sha(before, "main_sha256", f"{label} before", failures)
    after_sha = _d14_sha(after, "main_sha256", f"{label} after", failures)
    before_attr = _d14_attribution(before.get("attribution"), f"{label} before attribution", failures)
    after_attr = _d14_attribution(after.get("attribution"), f"{label} after attribution", failures)
    if before_sha and before_attr and before_sha != before_attr:
        _d14_fail(failures, f"{label}: reclamation before attribution digest mismatch")
    if after_sha and after_attr and after_sha != after_attr:
        _d14_fail(failures, f"{label}: reclamation after attribution digest mismatch")
    before_allocated = _d14_int(before, "allocated_bytes", f"{label} before", failures)
    after_allocated = _d14_int(after, "allocated_bytes", f"{label} after", failures)
    if before_layout and before_allocated is not None and before_allocated != before_layout["allocated_bytes"]:
        _d14_fail(failures, f"{label}: before allocated bytes differ from layout inventory")
    if after_layout and after_allocated is not None and after_allocated != after_layout["allocated_bytes"]:
        _d14_fail(failures, f"{label}: after allocated bytes differ from layout inventory")
    if before_allocated is not None and after_allocated is not None:
        if value.get("reclaimed_allocated_bytes") != max(0, before_allocated - after_allocated):
            _d14_fail(failures, f"{label}: reclaimed allocated bytes mismatch")
    if not _is_int(value.get("all_files_in_final_layout_counted")) or value.get("all_files_in_final_layout_counted") <= 0:
        _d14_fail(failures, f"{label}: reclamation does not count every final file")
    if value.get("sidecars_once") is not True or value.get("reader_interference_accounted") is not True:
        _d14_fail(failures, f"{label}: reclamation does not account sidecars and readers once")
    interference = value.get("active_reader_interference")
    if (
        not isinstance(interference, dict)
        or interference.get("attempted") is not True
        or interference.get("rejected") is not True
        or interference.get("bytes_unchanged") is not True
        or interference.get("status") != "error"
        or not isinstance(interference.get("reason"), str)
        or not interference["reason"].strip()
    ):
        _d14_fail(failures, f"{label}: active reader interference not honestly accounted")
    report = value.get("report")
    if not isinstance(report, dict):
        _d14_fail(failures, f"{label}: reclamation report missing")
        return
    if (
        report.get("schema") != "agenturm-storage-v2-compaction/1"
        or report.get("status") != "ok"
        or report.get("supported_local_mode") is not True
        or report.get("active_exclusion_verified") is not True
        or report.get("owner_only_permissions") is not True
        or report.get("integrity_verified") is not True
        or report.get("logical_equivalence_verified") is not True
    ):
        _d14_fail(failures, f"{label}: reclamation report lacks required verification")
    free_space = report.get("free_space")
    if not isinstance(free_space, dict) or free_space.get("sufficient") is not True:
        _d14_fail(failures, f"{label}: reclamation lacks successful free-space preflight")
    for key, layout in (("before", before_layout), ("after", after_layout)):
        footprint = report.get(key)
        if not isinstance(footprint, dict):
            _d14_fail(failures, f"{label}: report {key} footprint missing")
        elif layout is not None and footprint.get("total_bytes") != layout["raw_bytes"]:
            _d14_fail(failures, f"{label}: report {key} footprint does not match final file inventory")
    peak = value.get("peak_and_write_cost")
    if not isinstance(peak, dict):
        _d14_fail(failures, f"{label}: reclamation peak/write cost missing")
    else:
        peak_disk = _d14_int(peak, "conservative_peak_disk_bytes", label, failures)
        _d14_int(peak, "conservative_write_bytes", label, failures)
        if peak_disk is not None and before_allocated is not None and peak_disk < before_allocated:
            _d14_fail(failures, f"{label}: peak disk undercounts pre-reclamation bytes")


def _d14_verify_artifacts(evidence, artifact_root, failures, missing):
    root = Path(artifact_root)
    manifest_path = root / "checksums.json"
    try:
        manifest = _read_evidence(manifest_path)
    except FileNotFoundError:
        _add_once(missing, f"artifact checksum manifest: {manifest_path}")
        return
    except (OSError, UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
        _d14_fail(failures, f"D14 artifact checksum manifest invalid: {error}")
        return
    if not isinstance(manifest, dict) or manifest.get("schema") != D14_CHECKSUM_SCHEMA:
        _d14_fail(failures, "D14 artifact checksum manifest schema mismatch")
        return
    entries = manifest.get("files")
    if not isinstance(entries, list) or not entries:
        _d14_fail(failures, "D14 artifact checksum manifest has no files")
        return
    manifest_map = {}
    for entry in entries:
        if not isinstance(entry, dict) or not _valid_relative(entry.get("path")):
            _d14_fail(failures, "D14 artifact checksum manifest has invalid file path")
            continue
        rel = entry["path"]
        if rel in manifest_map:
            _d14_fail(failures, f"D14 artifact checksum manifest duplicates {rel}")
            continue
        if not _is_int(entry.get("bytes")) or not _is_int(entry.get("allocated_bytes")):
            _d14_fail(failures, f"D14 artifact checksum manifest invalid size for {rel}")
            continue
        if not isinstance(entry.get("sha256"), str) or not HEX64.fullmatch(entry["sha256"]):
            _d14_fail(failures, f"D14 artifact checksum manifest invalid sha for {rel}")
            continue
        resolved = _resolve(root, rel, f"artifact {rel}", directory=False, missing=missing, failures=failures)
        if resolved is None:
            continue
        info = os.lstat(resolved)
        if info.st_size != entry["bytes"]:
            _d14_fail(failures, f"D14 artifact byte count mismatch for {rel}")
        digest = compare.sha256_file(resolved) if hasattr(compare, "sha256_file") else None
        if digest is None:
            import hashlib
            with open(resolved, "rb") as stream:
                digest = hashlib.sha256(stream.read()).hexdigest()
        if digest != entry["sha256"]:
            _d14_fail(failures, f"D14 artifact checksum mismatch for {rel}")
        manifest_map[rel] = entry
    # Require every regular non-checksums file under the artifact root to be listed.
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        filenames.sort()
        for dirname in dirnames:
            candidate = Path(dirpath) / dirname
            if os.path.islink(candidate):
                _d14_fail(failures, f"D14 artifact root contains symlink {candidate.relative_to(root)}")
        for filename in filenames:
            candidate = Path(dirpath) / filename
            rel = candidate.relative_to(root).as_posix()
            if rel == "checksums.json":
                continue
            if os.path.islink(candidate) or not os.path.isfile(candidate):
                _d14_fail(failures, f"D14 artifact root contains non-regular file {rel}")
                continue
            if rel not in manifest_map:
                _d14_fail(failures, f"D14 artifact root contains unlisted file {rel}")
    # Bind sealed baseline/archive and final reclamation files to evidence hashes.
    workloads = evidence.get("workloads") if isinstance(evidence, dict) else None
    if isinstance(workloads, list):
        for workload in workloads:
            if not isinstance(workload, dict):
                continue
            name = workload.get("workload")
            if name not in D14_WORKLOAD_ORDER:
                continue
            layout = workload.get("layout", {})
            for arm, layout_key in (("sealed-baseline", "baseline"), ("sealed-archive", "archive")):
                arm_layout = layout.get(layout_key)
                if not isinstance(arm_layout, dict) or not isinstance(arm_layout.get("files"), list):
                    continue
                for item in arm_layout["files"]:
                    if not isinstance(item, dict) or not _valid_relative(item.get("path")):
                        continue
                    rel = f"work/work-{name}/{arm}/{item['path']}"
                    entry = manifest_map.get(rel)
                    if entry is None:
                        _d14_fail(failures, f"D14 sealed layout file missing from artifact manifest: {rel}")
                    elif entry.get("sha256") != item.get("sha256") or entry.get("bytes") != item.get("bytes"):
                        _d14_fail(failures, f"D14 sealed layout binding mismatch for {rel}")
            reclamation = workload.get("reclamation")
            if isinstance(reclamation, dict) and isinstance(reclamation.get("after"), dict):
                after_layout = reclamation["after"].get("layout")
                if isinstance(after_layout, dict) and isinstance(after_layout.get("files"), list):
                    for item in after_layout["files"]:
                        if not isinstance(item, dict) or not _valid_relative(item.get("path")):
                            continue
                        rel = f"work/work-{name}/reclaim/{item['path']}"
                        entry = manifest_map.get(rel)
                        if entry is None:
                            _d14_fail(failures, f"D14 reclaimed layout file missing from artifact manifest: {rel}")
                        elif entry.get("sha256") != item.get("sha256") or entry.get("bytes") != item.get("bytes"):
                            _d14_fail(failures, f"D14 reclaimed layout binding mismatch for {rel}")
    # Attestation and evidence must themselves be present in the manifest.
    for rel in ("d14-evidence.json", "d14-attestation.json"):
        if rel not in manifest_map:
            _d14_fail(failures, f"D14 artifact manifest omits {rel}")


def evaluate_d14_evidence(evidence, artifact_root=None):
    failures = []
    missing = []
    if not isinstance(evidence, dict):
        _d14_fail(failures, "D14 evidence bundle must be a JSON object")
        return {"status": "FAIL", "failures": failures, "missing": missing, "workloads": {}}
    if evidence.get("schema") != D14_SCHEMA:
        _d14_fail(failures, "D14 evidence schema mismatch")
    if evidence.get("seed") != D14_SEED:
        _d14_fail(failures, "D14 seed differs from pinned 35035")
    candidate_sha = evidence.get("candidate_sha")
    if not isinstance(candidate_sha, str) or not HEX40.fullmatch(candidate_sha):
        _d14_fail(failures, "D14 candidate_sha is not a 40-hex commit")
    binding = evidence.get("binding")
    if (
        not isinstance(binding, dict)
        or binding.get("candidate_sha") != candidate_sha
        or binding.get("seed") != D14_SEED
        or binding.get("format_under_test") != D14_CANDIDATE_FORMAT_UNDER_TEST
        or binding.get("candidate_archive_arm") != D14_CANDIDATE_READ_API
        or binding.get("candidate_compaction_api") != D14_CANDIDATE_COMPACTION_API
        or binding.get("comparison_arm_preserved") is not True
        or binding.get("size_gate_basis") != "physically_reclaimed_after_layout"
    ):
        _d14_fail(
            failures,
            "D14 binding does not identify the composed research candidate with preserved V5 comparison arm",
        )
    expected_ratio = {
        "numerator": D14_RATIO_NUMERATOR,
        "denominator": D14_RATIO_DENOMINATOR,
        "average_used": False,
        "pruning_used": False,
        "free_pages_are_savings": False,
    }
    if evidence.get("ratio_policy") != expected_ratio:
        _d14_fail(failures, "D14 ratio policy changed or uses averages/pruning/free pages")
    if evidence.get("approved_read_limits") != D14_APPROVED_READ_LIMITS:
        _d14_fail(failures, "D14 approved read limits differ from pinned owner approval")
    workloads = evidence.get("workloads")
    if not isinstance(workloads, list):
        _d14_fail(failures, "D14 workloads list is missing")
        workloads = []
    names = [item.get("workload") for item in workloads if isinstance(item, dict)]
    if tuple(names) != D14_WORKLOAD_ORDER:
        _d14_fail(failures, "D14 evidence must contain all seven unpruned A01 workloads in pinned order")
    workload_statuses = {}
    for workload in workloads:
        if not isinstance(workload, dict):
            _d14_fail(failures, "D14 workload entry is not an object")
            continue
        name = workload.get("workload")
        label = f"D14 workload {name}"
        if workload.get("seed") != D14_SEED or workload.get("candidate_sha") != candidate_sha:
            _d14_fail(failures, f"{label}: mixed candidate_sha or seed binding")
        _d14_sha(workload, "fixture_digest", label, failures)
        admission = workload.get("admission")
        if not isinstance(admission, dict):
            _d14_fail(failures, f"{label}: admission evidence missing")
        compaction = workload.get("compaction")
        if (
            not isinstance(compaction, dict)
            or compaction.get("api") != D14_CANDIDATE_COMPACTION_API
            or not _is_int(compaction.get("archived_records"))
            or compaction.get("archived_records") <= 0
            or compaction.get("max_records_per_block") != 128
            or compaction.get("max_block_uncompressed_bytes") != 262144
        ):
            _d14_fail(failures, f"{label}: research candidate D10 block compaction evidence incomplete")
        grants = workload.get("grants")
        if (
            not isinstance(grants, dict)
            or not _is_int(grants.get("grant_count"))
            or grants.get("grant_count") <= 0
            or grants.get("revocation_denied_grant_changed") is not True
            or grants.get("revocation_denied_exact_replay") is not True
        ):
            _d14_fail(failures, f"{label}: typed grant and revocation evidence missing")
        replay = workload.get("replay")
        if (
            not isinstance(replay, dict)
            or replay.get("probe_replayed") is not True
            or replay.get("exact_lookup_archived") is not True
            or replay.get("fixture_last_batch") != "replayed"
            or not isinstance(replay.get("inventory"), dict)
            or not replay["inventory"]
        ):
            _d14_fail(failures, f"{label}: D06 exact replay evidence missing or skipped")
        integrity = workload.get("integrity")
        if (
            not isinstance(integrity, dict)
            or integrity.get("check_integrity") is not True
            or integrity.get("corrupt_block_rejected") is not True
        ):
            _d14_fail(failures, f"{label}: D07 integrity/corruption evidence missing")
        reads = workload.get("reads")
        _d14_read_pages(reads, f"{label} reads", failures)
        if isinstance(reads, dict) and reads.get("candidate_sha") != candidate_sha:
            _d14_fail(failures, f"{label}: mixed candidate_sha in D05 read evidence")
        layout = workload.get("layout")
        if not isinstance(layout, dict):
            _d14_fail(failures, f"{label}: baseline/archive layout missing")
            baseline_layout = archive_layout = None
            baseline_attr = archive_attr = None
        else:
            baseline_layout = _d14_layout(layout.get("baseline"), f"{label} baseline layout", failures)
            archive_layout = _d14_layout(layout.get("archive"), f"{label} archive layout", failures)
            baseline_attr = _d14_attribution(layout.get("baseline_attribution"), f"{label} baseline attribution", failures)
            archive_attr = _d14_attribution(layout.get("archive_attribution"), f"{label} archive attribution", failures)
            if baseline_layout and baseline_attr:
                main = baseline_layout["files"].get("history.sqlite")
                if main is None or main.get("sha256") != baseline_attr:
                    _d14_fail(failures, f"{label}: baseline layout main digest disagrees with attribution")
            if archive_layout and archive_attr:
                main = archive_layout["files"].get("history.sqlite")
                if main is None or main.get("sha256") != archive_attr:
                    _d14_fail(failures, f"{label}: archive layout main digest disagrees with attribution")
            if (
                archive_layout
                and layout.get("sealed_archive_allocated_bytes") != archive_layout["allocated_bytes"]
            ):
                _d14_fail(failures, f"{label}: sealed archive layout bytes disagree with size gate")
        separation = workload.get("work_summary_separation")
        if (
            not isinstance(separation, dict)
            or separation.get("candidate_schema_omits_work_summary_tables") is not True
            or separation.get("v5_comparison_arm_preserved") is not True
            or separation.get("included_in_historical_size_gate") is not False
            or separation.get("bytes_in_historical_size_gate") != 0
        ):
            _d14_fail(failures, f"{label}: work-summary separation evidence incomplete")
        gate = workload.get("size_gate")
        baseline_allocated = archive_allocated = None
        computed_passes = False
        if not isinstance(gate, dict):
            _d14_fail(failures, f"{label}: size gate missing")
        else:
            baseline_allocated = _d14_int(gate, "baseline_allocated_bytes", f"{label} size gate", failures, positive=True)
            archive_allocated = _d14_int(gate, "archive_allocated_bytes", f"{label} size gate", failures, positive=True)
            sealed_before = _d14_int(
                gate, "sealed_before_archive_allocated_bytes", f"{label} size gate", failures, positive=True
            )
            if gate.get("rule") != "archive_allocated_bytes * 100 <= baseline_allocated_bytes * 30":
                _d14_fail(failures, f"{label}: size gate threshold/rule changed")
            if gate.get("basis") != "physically_reclaimed_after":
                _d14_fail(failures, f"{label}: size gate does not gate on physically reclaimed layout")
            if baseline_layout and baseline_allocated is not None and baseline_allocated != baseline_layout["allocated_bytes"]:
                _d14_fail(failures, f"{label}: baseline allocated bytes differ from layout")
            if archive_layout and sealed_before is not None and sealed_before != archive_layout["allocated_bytes"]:
                _d14_fail(failures, f"{label}: size gate sealed bytes disagree with layout")
            reclamation = workload.get("reclamation")
            if (
                isinstance(reclamation, dict)
                and isinstance(reclamation.get("after"), dict)
                and archive_allocated is not None
                and reclamation["after"].get("allocated_bytes") != archive_allocated
            ):
                _d14_fail(
                    failures,
                    f"{label}: size gate archive allocated bytes disagree with reclaimed layout",
                )
            if baseline_allocated is not None and archive_allocated is not None:
                computed_passes = archive_allocated * D14_RATIO_DENOMINATOR <= baseline_allocated * D14_RATIO_NUMERATOR
                expected_status = "PASS" if computed_passes else "FAIL"
                if gate.get("status") != expected_status:
                    _d14_fail(failures, f"{label}: size gate status disagrees with 30% ratio rule")
        blocker = workload.get("payload_blocker")
        if blocker is not None and (not isinstance(blocker, str) or not blocker.strip()):
            _d14_fail(failures, f"{label}: payload blocker must be a non-empty string")
        elif isinstance(blocker, str) and computed_passes:
            _d14_fail(failures, f"{label}: payload blocker present despite passing computed size gate")
        status = workload.get("status")
        if status not in ("PASS", "FAIL"):
            _d14_fail(failures, f"{label}: status must be PASS or FAIL")
        if status == "PASS" and (not computed_passes or blocker is not None):
            _d14_fail(failures, f"{label}: status PASS contradicts computed size/blocker facts")
        if status == "FAIL" and computed_passes and blocker is None:
            _d14_fail(failures, f"{label}: status FAIL without failed ratio or blocker")
        if name == "payload-heavy":
            table = workload.get("payload_table")
            if not isinstance(table, dict):
                _d14_fail(failures, f"{label}: payload table accounting missing")
            else:
                if table.get("measurement_stage") != "post_compaction":
                    _d14_fail(failures, f"{label}: payload table accounting is not post-compaction")
                payload_rows = _d14_int(table, "rows", label, failures, positive=True)
                payload_raw_bytes = _d14_int(table, "raw_bytes", label, failures, positive=True)
                admission_payload_rows = (
                    _d14_int(admission, "payload_rows", f"{label} admission", failures, positive=True)
                    if isinstance(admission, dict)
                    else None
                )
                admission_payload_bytes = (
                    _d14_int(admission, "payload_bytes", f"{label} admission", failures, positive=True)
                    if isinstance(admission, dict)
                    else None
                )
                if (
                    payload_rows is not None
                    and admission_payload_rows is not None
                    and payload_rows != admission_payload_rows
                ):
                    _d14_fail(
                        failures,
                        f"{label}: post-compaction payload row count differs from independent admission oracle",
                    )
                # Admission payload_bytes counts raw UTF-8 text. The archived table's
                # uncompressed_json_bytes also includes canonical JSON serialization overhead.
                if (
                    payload_raw_bytes is not None
                    and admission_payload_bytes is not None
                    and payload_raw_bytes < admission_payload_bytes
                ):
                    _d14_fail(
                        failures,
                        f"{label}: uncompressed JSON bytes are below admitted raw-text payload bytes",
                    )
                archived_rows = _d14_int(table, "archived_rows", label, failures, positive=True)
                history_sequence_rows = _d14_int(table, "history_sequence_rows", label, failures, positive=True)
                archive_locator_rows = _d14_int(table, "archive_locator_rows", label, failures, positive=True)
                hot_rows = _d14_int(table, "unsupported_hot_rows", label, failures)
                hot_raw_bytes = _d14_int(table, "unsupported_hot_raw_bytes", label, failures)
                frame_bytes = _d14_int(table, "compressed_frame_bytes", label, failures, positive=True)
                uncompressed_bytes = _d14_int(table, "uncompressed_json_bytes", label, failures, positive=True)
                table_bytes = _d14_int(table, "table_allocated_bytes", label, failures, positive=True)
                index_bytes = _d14_int(table, "supporting_index_allocated_bytes", label, failures, positive=True)
                table_and_index_bytes = _d14_int(table, "table_and_index_allocated_bytes", label, failures, positive=True)
                if payload_rows is not None and archived_rows is not None and archived_rows != payload_rows:
                    _d14_fail(failures, f"{label}: attached payload rows were dropped before archival")
                if payload_rows is not None and (
                    history_sequence_rows != payload_rows or archive_locator_rows != payload_rows
                ):
                    _d14_fail(failures, f"{label}: payload rows lack complete history-sequence/archive-locator bindings")
                if payload_raw_bytes is not None and uncompressed_bytes is not None and payload_raw_bytes != uncompressed_bytes:
                    _d14_fail(failures, f"{label}: uncompressed payload byte accounting disagrees")
                if frame_bytes is not None and table_bytes is not None and frame_bytes > table_bytes:
                    _d14_fail(failures, f"{label}: compressed payload frames exceed table allocation")
                if table_bytes is not None and index_bytes is not None and table_and_index_bytes is not None:
                    expected_total = table_bytes + index_bytes
                    if table_and_index_bytes != expected_total:
                        _d14_fail(failures, f"{label}: payload table/index allocation total disagrees")
                    if archive_allocated is not None and table_and_index_bytes > archive_allocated:
                        _d14_fail(failures, f"{label}: payload table/index allocation exceeds full archive")

                unsupported_hot = (
                    hot_rows is not None
                    and hot_raw_bytes is not None
                    and (hot_rows > 0 or hot_raw_bytes > 0)
                )
                if unsupported_hot and (not isinstance(blocker, str) or not blocker.strip()):
                    _d14_fail(failures, f"{label}: unsupported hot payload requires an explicit blocker")
                if not unsupported_hot and blocker is not None:
                    _d14_fail(failures, f"{label}: payload blocker claims unsupported hot bytes that are absent")

            storage = workload.get("payload_storage")
            if not isinstance(storage, dict):
                _d14_fail(failures, f"{label}: full-footprint payload storage accounting missing")
            else:
                full_bytes = _d14_int(storage, "full_archive_allocated_bytes", label, failures, positive=True)
                metadata_only_bytes = _d14_int(storage, "metadata_only_allocated_bytes", label, failures, positive=True)
                storage_table_bytes = _d14_int(storage, "payload_table_and_index_allocated_bytes", label, failures, positive=True)
                if full_bytes is not None and archive_allocated is not None and full_bytes != archive_allocated:
                    _d14_fail(failures, f"{label}: payload full-footprint bytes disagree with size gate")
                if full_bytes is not None and metadata_only_bytes is not None and metadata_only_bytes > full_bytes:
                    _d14_fail(failures, f"{label}: metadata-only footprint exceeds full archive")
                if table is not None and isinstance(table, dict) and storage_table_bytes is not None:
                    table_and_index_bytes = table.get("table_and_index_allocated_bytes")
                    if _is_int(table_and_index_bytes) and storage_table_bytes != table_and_index_bytes:
                        _d14_fail(failures, f"{label}: payload storage and table/index totals disagree")
                permitted = storage.get("permitted_lossless_high_entropy_overhead")
                if not isinstance(permitted, dict):
                    _d14_fail(failures, f"{label}: lossless high-entropy payload exception is undocumented")
                elif (
                    permitted.get("counts_toward_unchanged_size_gate") is not True
                    or permitted.get("cross_source_or_cross_grant_sharing") is not False
                    or permitted.get("pruning_or_silent_drop") is not False
                    or not isinstance(permitted.get("classification"), str)
                    or not permitted["classification"].strip()
                    or not isinstance(permitted.get("note"), str)
                    or not permitted["note"].strip()
                ):
                    _d14_fail(failures, f"{label}: payload exception weakens accounting or source isolation")
        _d14_reclamation(workload.get("reclamation"), candidate_sha, f"{label} reclamation", failures)
        workload_statuses[name] = status
    computed_overall = "PASS" if len(workload_statuses) == 7 and all(value == "PASS" for value in workload_statuses.values()) else "FAIL"
    if evidence.get("overall_size_gate_status") != computed_overall:
        _d14_fail(failures, "D14 overall size gate status disagrees with per-workload results")
    blockers = evidence.get("blockers")
    if not isinstance(blockers, list) or (computed_overall == "FAIL" and not blockers):
        _d14_fail(failures, "D14 failed qualification must preserve non-empty blockers")
    bounds = evidence.get("bounds_support")
    expected_bounds = {
        "measured_pager_ceiling_is_hard_bound": False,
        "strict_pager_runtime_bound_status": "BLOCKED",
        "decode_memory_bound_status": "BLOCKED",
        "safety_proof_status": "BLOCKED",
        "supported_bounds_complete": False,
    }
    if bounds != expected_bounds:
        _d14_fail(failures, "D14 bounds support overclaims blocked proofs or measured ceilings")
    decision = evidence.get("format_decision")
    if not isinstance(decision, dict):
        _d14_fail(failures, "D14 format decision missing")
    else:
        if decision.get("decision") != "DO_NOT_PROMOTE":
            _d14_fail(failures, "D14 format decision overclaims promotion eligibility")
        if (
            decision.get("safety_proof_status") != "BLOCKED"
            or decision.get("strict_pager_runtime_bound") != "BLOCKED"
            or decision.get("decode_memory_bound") != "BLOCKED"
            or decision.get("size_gate_status") != computed_overall
        ):
            _d14_fail(failures, "D14 format decision disagrees with blocked proof or size status")
    if artifact_root is not None:
        _d14_verify_artifacts(evidence, artifact_root, failures, missing)
    size_failures = []
    if computed_overall != "PASS":
        size_failures.append("D14 size gate failed: per-workload ratio failures or unsupported payload blockers remain")
    structure_failures = list(failures)
    combined_failures = structure_failures + [item for item in size_failures if item not in structure_failures]
    if combined_failures:
        status_value = "FAIL"
    elif missing:
        status_value = "BLOCKED"
    else:
        status_value = "PASS"
    return {
        "status": status_value,
        "failures": combined_failures,
        "missing": missing,
        "workloads": workload_statuses,
        "checks": {
            "v2_d14_structure": {"status": "FAIL" if structure_failures else ("BLOCKED" if missing else "PASS"), "failures": structure_failures, "missing": list(missing)},
            "v2_d14_size": {"status": "FAIL" if computed_overall != "PASS" else ("BLOCKED" if missing else "PASS"), "failures": size_failures, "missing": []},
            "v2_d14_bounds": {"status": "BLOCKED", "failures": [], "missing": ["strict pager runtime hard bound: BLOCKED", "decode memory bound: BLOCKED", "safety proof: BLOCKED"]},
        },
    }


def render_d14_summary(report):
    lines = ["D14 composed portfolio gate", "", "Workload              Status", "--------------------  -------"]
    for name in D14_WORKLOAD_ORDER:
        lines.append(f"{name:<20}  {report.get('workloads', {}).get(name, 'MISSING')}")
    lines.extend(["", f"OVERALL: {report['status']}"])
    for item in report.get("missing", []):
        lines.append(f"BLOCKED: {item}")
    for item in report.get("failures", []):
        lines.append(f"FAIL: {item}")
    lines.append("v2_d14_bounds BLOCKED: measured pager ceilings are not hard bounds; decode-memory and D08 safety proofs remain blocked")
    return "\n".join(lines)


def _format_bytes(value):
    return "—" if value is None else str(value)


def render_summary(report):
    lines = [
        "D08 archive footprint gate",
        "",
        "Fixture                 Baseline allocated   Archive allocated   Ratio    Size",
        "----------------------  ------------------   -----------------   -------  -------",
    ]
    for family in REQUIRED_FIXTURES:
        row = report.get("fixtures", {}).get(family, {})
        ratio = row.get("ratio")
        ratio_text = "—" if ratio is None else f"{ratio:.6f}"
        lines.append(
            f"{family:<23} "
            f"{_format_bytes(row.get('baseline_allocated_bytes')):>18}   "
            f"{_format_bytes(row.get('archive_allocated_bytes')):>17}   "
            f"{ratio_text:>7}  {row.get('status', 'BLOCKED')}"
        )
    lines.extend(["", "Check             Status", "----------------  -------"])
    for name in (
        "v2_d08_size",
        "v2_d08_overhead",
        "v2_d08_safety",
        "v2_d08_read_bounds",
        "v2_d08_pager_hard_bound",
        "v2_d08_grant_authority",
    ):
        lines.append(f"{name:<17} {report['checks'][name]['status']}")
    lines.extend(["", f"OVERALL: {report['status']}"])
    for name, result in report["checks"].items():
        if result["missing"]:
            lines.append(f"{name} BLOCKED inputs:")
            lines.extend(f"  - {item}" for item in result["missing"])
        if result["failures"]:
            lines.append(f"{name} failures:")
            lines.extend(f"  - {item}" for item in result["failures"])
    return "\n".join(lines)


def _read_evidence(path):
    info = os.lstat(path)
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise ValueError("evidence path is not a regular file")
    if info.st_size > MAX_EVIDENCE_BYTES:
        raise ValueError("evidence file exceeds the 4 MiB limit")
    with open(path, "rb") as stream:
        raw = stream.read(MAX_EVIDENCE_BYTES + 1)
    if len(raw) > MAX_EVIDENCE_BYTES:
        raise ValueError("evidence file exceeds the 4 MiB limit")
    return json.loads(raw.decode("utf-8"), object_pairs_hook=compact._unique_json_object)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--evidence", help="D08 evidence JSON bundle")
    group.add_argument("--d14-evidence", help="D14 composed evidence JSON bundle")
    parser.add_argument(
        "--artifact-root",
        required=True,
        help="root containing disposable baseline/archive fixture layouts and artifact checksums",
    )
    args = parser.parse_args(argv)
    if args.d14_evidence:
        try:
            evidence = _read_evidence(args.d14_evidence)
            report = evaluate_d14_evidence(evidence, artifact_root=args.artifact_root)
        except FileNotFoundError:
            report = evaluate_d14_evidence(None, artifact_root=None)
            report["status"] = "BLOCKED"
            report["missing"] = [f"evidence file: {args.d14_evidence}"]
            report["failures"] = []
        except (OSError, UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
            report = evaluate_d14_evidence(None, artifact_root=None)
            report["failures"] = [f"invalid D14 evidence: {error}"]
            report["status"] = "FAIL"
        print(render_d14_summary(report))
        return {"PASS": 0, "FAIL": 1, "BLOCKED": 2}[report["status"]]
    try:
        evidence = _read_evidence(args.evidence)
        report = evaluate_evidence(evidence, artifact_root=args.artifact_root)
    except FileNotFoundError:
        report = evaluate_evidence(
            None,
            artifact_root=args.artifact_root,
        )
        for result in report["checks"].values():
            result["status"] = "BLOCKED"
            result["failures"] = []
            result["missing"] = [
                f"evidence file: {args.evidence}",
            ]
        report["status"] = "BLOCKED"
    except (OSError, UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
        report = evaluate_evidence(None, input_error=f"invalid evidence: {error}")
    print(render_summary(report))
    return {"PASS": 0, "FAIL": 1, "BLOCKED": 2}[report["status"]]


if __name__ == "__main__":
    sys.exit(main())
