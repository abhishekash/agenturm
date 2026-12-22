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
    parser.add_argument("--evidence", required=True, help="D08 evidence JSON bundle")
    parser.add_argument(
        "--artifact-root",
        required=True,
        help="root containing disposable V1 baseline and V2 archive fixture layouts",
    )
    args = parser.parse_args(argv)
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
