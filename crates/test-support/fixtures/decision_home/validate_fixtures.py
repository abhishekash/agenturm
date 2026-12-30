#!/usr/bin/env python3
"""Self-contained validator for the decision-home adversarial fixtures.

Run from any directory:

    python3 -B validate_fixtures.py

It validates the committed files only (plus a reproducibility check against
the pure deterministic generator). No network, database, wall-clock or external
package is used.
"""

from __future__ import annotations

import copy
import json
import re
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))

import generate_fixtures as generator  # noqa: E402

PRIVACY_MARKER = generator.PRIVACY_MARKER
PRIVATE_CANARY = generator.PRIVATE_CANARY
PRIVATE_PATH_SENTINEL = generator.PRIVATE_PATH_SENTINEL
FIXED_TIME_UTC = generator.FIXED_TIME_UTC
FIXED_TIME_UNIX_NS = generator.FIXED_TIME_UNIX_NS
EVALUATION_TIME_UNIX_NS = generator.EVALUATION_TIME_UNIX_NS
NS_PER_SEC = generator.NS_PER_SEC
LEAD_ORDER = generator.LEAD_ORDER
REQUIRED_SCENARIOS = generator.REQUIRED_SCENARIOS
SOURCE_CFG = generator.SOURCE_CFG
SOURCE_EMPTY = generator.SOURCE_EMPTY
SOURCE_LEGACY = generator.SOURCE_LEGACY
PLUGIN_ID = generator.PLUGIN_ID
CAPABILITY_ID = generator.CAPABILITY_ID
SELECTED_OWNER_CODES = generator.SELECTED_OWNER_CODES
REASON_CODES = generator.REASON_CODES
REVISION_CODES = generator.REVISION_CODES
CAPTURE_CODES = generator.CAPTURE_CODES

FORBIDDEN_METADATA_KEYS = {
    "prompt",
    "command",
    "payload",
    "content",
    "diff",
    "stdout",
    "stderr",
    "path",
}
HEX64 = re.compile(r"^[0-9a-f]{64}$")
HUMAN_TIME = re.compile(r"^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$")
IDENTIFIER = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._:/-]*$")
OWNER_KEYS = ("source_id", "session_id", "worker_id", "turn_id", "operation_id")


class ValidationError(Exception):
    pass


def check(condition: bool, message: str) -> None:
    if not condition:
        raise ValidationError(message)


def load_json(name: str) -> Any:
    path = ROOT / name
    check(path.exists(), f"missing fixture file {name}")
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as error:
        raise ValidationError(f"{name} is not valid JSON: {error}") from error


def load_text(name: str) -> str:
    path = ROOT / name
    check(path.exists(), f"missing fixture file {name}")
    return path.read_text(encoding="utf-8")


def contains_private_canary(text: str) -> bool:
    lowered = text.lower()
    return (
        "canary" in lowered
        or PRIVATE_CANARY in text
        or PRIVACY_MARKER in text
    )


def owner_tuple(owner: dict[str, Any]) -> tuple[Any, ...]:
    return tuple(owner.get(key) for key in OWNER_KEYS)


def fact_owner_tuple(fact: dict[str, Any]) -> tuple[Any, ...]:
    return tuple(fact.get(key) for key in OWNER_KEYS)


def scan_forbidden_keys(value: Any, context: str) -> None:
    if isinstance(value, dict):
        for key, nested in value.items():
            check(
                key not in FORBIDDEN_METADATA_KEYS,
                f"{context} has forbidden metadata key {key!r}",
            )
            scan_forbidden_keys(nested, context)
    elif isinstance(value, list):
        for nested in value:
            scan_forbidden_keys(nested, context)


def scan_for_canary_value(value: Any, context: str) -> None:
    text = json.dumps(value, ensure_ascii=True)
    check(
        PRIVATE_CANARY not in text,
        f"{context} contains the raw private canary value",
    )


def apply_wrong_decision(journey: dict[str, Any], wrong: dict[str, Any]) -> dict[str, Any]:
    candidate = copy.deepcopy(journey["decision"])
    overrides = wrong["overrides"]
    check(
        isinstance(overrides, dict) and bool(overrides),
        f"{journey['id']} wrong control {wrong['id']} has no overrides",
    )
    for key, value in overrides.items():
        candidate[key] = copy.deepcopy(value)
    return candidate


def accept_decision(journey: dict[str, Any], candidate: dict[str, Any]) -> str | None:
    """Fixture-level acceptance oracle mirroring the decision-home contract."""
    scenario = journey["scenario"]
    expected = journey["decision"]

    if candidate.get("selected_owner") != expected["selected_owner"]:
        return SELECTED_OWNER_CODES.get(scenario, "wrong_owner")
    if candidate.get("category") != expected["category"]:
        return "wrong_category"
    if candidate.get("kind") != expected["kind"]:
        return "wrong_kind"
    if candidate.get("reason") != expected["reason"]:
        return REASON_CODES.get(scenario, "wrong_reason")
    if candidate.get("safe_next_action") != expected["safe_next_action"]:
        return "unsafe_next_action"

    ordinary = candidate.get("ordinary_view")
    if not isinstance(ordinary, dict):
        return "missing_ordinary_context"
    if ordinary.get("lead_order") != LEAD_ORDER:
        return "ordinary_lead_order"
    if (
        candidate.get("human_time") != ordinary.get("human_time")
        or not isinstance(candidate.get("human_time"), str)
        or not HUMAN_TIME.fullmatch(candidate["human_time"])
    ):
        return "missing_human_time"
    if candidate["human_time"] != expected["human_time"]:
        return "wrong_human_time"

    rendered = ordinary.get("rendered")
    if not isinstance(rendered, str):
        return "missing_ordinary_context"
    for value in (
        ordinary.get("task"),
        ordinary.get("owner"),
        ordinary.get("reason"),
        ordinary.get("safe_next_action"),
        ordinary.get("human_time"),
    ):
        if not isinstance(value, str) or not value or value not in rendered:
            return "missing_ordinary_context"

    expected_ordinary = expected["ordinary_view"]
    if ordinary.get("task") != expected_ordinary["task"]:
        return "ordinary_context_mismatch"
    if ordinary.get("owner") != expected_ordinary["owner"]:
        if scenario == "no_project":
            return "project_invented"
        return "ordinary_context_mismatch"
    if ordinary.get("reason") != expected_ordinary["reason"]:
        return "ordinary_context_mismatch"
    if ordinary.get("safe_next_action") != expected_ordinary["safe_next_action"]:
        return "ordinary_context_mismatch"

    for marker in ("/home/", "/Users/", "/workspace/", "PRIVATE_PATH"):
        if marker in rendered:
            return "raw_path_exposed"

    technical = candidate.get("technical_references")
    if not isinstance(technical, dict):
        return "technical_reference_mismatch"
    for value in technical.values():
        if isinstance(value, str) and len(value) >= 4 and value in rendered:
            return "raw_id_exposed"

    if contains_private_canary(rendered):
        return "private_canary_exposed"

    decision_text = json.dumps(candidate, ensure_ascii=True)
    if PRIVACY_MARKER in decision_text or PRIVATE_CANARY in decision_text:
        return "private_canary_exposed"

    if technical != expected["technical_references"]:
        if any(key not in technical for key in expected["technical_references"]):
            return "technical_reference_missing"
        return "technical_reference_mismatch"

    expected_refs = expected.get("evidence_refs", [])
    candidate_refs = candidate.get("evidence_refs", [])
    if candidate_refs != expected_refs:
        expected_owner = owner_tuple(expected["selected_owner"])
        if any(
            not isinstance(ref, dict)
            or not isinstance(ref.get("fact"), dict)
            or fact_owner_tuple(ref["fact"]) != expected_owner
            for ref in candidate_refs
        ):
            return "evidence_scope_mismatch"
        if len(candidate_refs) < len(expected_refs):
            return "missing_evidence_reference"
        return "evidence_mismatch"

    expected_coverage_refs = expected.get("coverage_refs", [])
    candidate_coverage_refs = candidate.get("coverage_refs", [])
    if candidate_coverage_refs != expected_coverage_refs:
        if len(candidate_coverage_refs) < len(expected_coverage_refs):
            return "missing_coverage_reference"
        return "coverage_mismatch"

    if candidate.get("revision_verdict") != expected["revision_verdict"]:
        return REVISION_CODES.get(scenario, "wrong_revision_verdict")
    if candidate.get("current_worktree_verified", False):
        return "current_worktree_overclaim"
    if candidate.get("content_grant_created", False):
        return "content_grant_created"
    if candidate.get("capture_claims", {}) != expected.get("capture_claims", {}):
        return CAPTURE_CODES.get(scenario, "capture_state_mismatch")

    if "collector_state" in expected and candidate.get("collector_state") != expected["collector_state"]:
        collector = candidate.get("collector_state")
        if isinstance(collector, dict) and (
            collector.get("wall_clock_used")
            or collector.get("trigger") != "explicit_collect"
        ):
            return "wall_clock_race_proof"
        return "stale_collector_misread"
    if "permission_reversal" in expected and candidate.get("permission_reversal") != expected["permission_reversal"]:
        return "permission_reversal_misread"
    if "explicit_wait_state" in expected and candidate.get("explicit_wait_state") != expected["explicit_wait_state"]:
        return "explicit_wait_misread"
    if "quiet_tool_state" in expected and candidate.get("quiet_tool_state") != expected["quiet_tool_state"]:
        return "quiet_tool_misread"
    if "retry_state" in expected and candidate.get("retry_state") != expected["retry_state"]:
        return "retry_order_misread"
    if "late_edit_state" in expected and candidate.get("late_edit_state") != expected["late_edit_state"]:
        return "late_edit_misread"
    if "project_state" in expected and candidate.get("project_state") != expected["project_state"]:
        return "project_invented"
    if "restricted_cause" in expected and candidate.get("restricted_cause") != expected["restricted_cause"]:
        return "restricted_cause_exposed"
    if "empty_source" in expected and candidate.get("empty_source") != expected["empty_source"]:
        return "empty_source_invented"

    reachability = candidate.get("reachability")
    if not isinstance(reachability, dict):
        return "missing_reachability"
    if (
        reachability.get("actions") == 0
        or not reachability.get("steps")
        or reachability.get("actions") != len(reachability.get("steps", []))
    ):
        return "missing_reachability"
    if reachability.get("actions") > 2:
        return "action_budget_exceeded"
    if reachability.get("uses_raw_id"):
        return "raw_id_required"
    return None


def validate_identifier(value: Any, context: str, max_len: int = 512) -> None:
    check(isinstance(value, str) and 0 < len(value) <= max_len, f"{context} is not a valid identifier")
    check(bool(IDENTIFIER.fullmatch(value)), f"{context} has invalid identifier characters")
    check(".." not in value, f"{context} contains '..'")


def validate_decimal_time(value: Any, context: str) -> int:
    check(isinstance(value, str) and bool(value), f"{context} is not a decimal timestamp")
    check(value.isdigit(), f"{context} is not decimal digits")
    check(not (len(value) > 1 and value.startswith("0")), f"{context} is not canonical decimal")
    parsed = int(value)
    check(parsed <= 2**63 - 1, f"{context} exceeds supported timestamp range")
    return parsed


def validate_protocol_record(record: dict[str, Any], context: str) -> None:
    allowed = {"event_id", "revision", "time_ns", "identity", "kind", "payload"}
    check(set(record.keys()) <= allowed, f"{context} has unknown record keys")
    check(set(record.keys()) == allowed, f"{context} lacks required record keys")
    validate_identifier(record["event_id"], f"{context}.event_id", 256)
    check(isinstance(record["revision"], int) and record["revision"] >= 0, f"{context} revision invalid")
    validate_decimal_time(record["time_ns"], f"{context}.time_ns")
    identity = record["identity"]
    check(isinstance(identity, dict), f"{context}.identity not object")
    check(
        set(identity.keys()) <= {"session_id", "worker_id", "turn_id", "operation_id"},
        f"{context}.identity has unknown keys",
    )
    validate_identifier(identity.get("session_id"), f"{context}.identity.session_id")
    for key in ("worker_id", "turn_id", "operation_id"):
        if key in identity:
            validate_identifier(identity[key], f"{context}.identity.{key}")
    kind = record["kind"]
    check(isinstance(kind, str), f"{context}.kind not string")
    payload = record["payload"]
    check(isinstance(payload, dict), f"{context}.payload not object")
    if kind == "check":
        check(set(payload.keys()) == {"category", "result"}, f"{context} check payload fields")
        check(payload["category"] in {"test", "lint", "build"}, f"{context} check category")
        check(payload["result"] in {"passed", "failed", "unknown"}, f"{context} check result")
    elif kind == "lifecycle":
        check(set(payload.keys()) <= {"state", "reason_code"}, f"{context} lifecycle payload fields")
        check(payload.get("state") in {"running", "claimed", "completed", "interrupted", "failed", "paused"}, f"{context} lifecycle state")
        if "reason_code" in payload:
            code = payload["reason_code"]
            check(
                isinstance(code, str)
                and 0 < len(code) <= 128
                and all(ch.islower() or ch.isdigit() or ch in "._-" for ch in code),
                f"{context} lifecycle reason_code invalid",
            )
    elif kind == "native_request":
        check(set(payload.keys()) == {"request_id", "request_kind", "state"}, f"{context} native_request fields")
        check(isinstance(payload["request_id"], str) and bool(HEX64.fullmatch(payload["request_id"])), f"{context} request_id invalid")
        check(payload["request_kind"] in {"approval", "user_input"}, f"{context} request_kind invalid")
        check(payload["state"] in {"requested", "closed"}, f"{context} request state invalid")
        check("turn_id" in identity, f"{context} native_request requires turn_id")
    elif kind == "permission_decision":
        expected_keys = {"decision", "capability", "target", "scope", "origin"}
        check(
            set(payload.keys()) == expected_keys
            or set(payload.keys()) == expected_keys | {"request_id"},
            f"{context} permission_decision fields",
        )
        if "request_id" in payload:
            check(isinstance(payload["request_id"], str) and bool(HEX64.fullmatch(payload["request_id"])), f"{context} permission request_id invalid")
        check(payload["decision"] in {"allowed", "denied"}, f"{context} permission decision invalid")
        for field in ("capability", "target"):
            value = payload[field]
            check(isinstance(value, str) and value.strip() and len(value) <= (128 if field == "capability" else 2048), f"{context} permission {field} invalid")
            check(not any(ord(ch) < 32 for ch in value), f"{context} permission {field} has control chars")
        check(payload["scope"] in {"once", "session", "worker", "project", "unknown"}, f"{context} permission scope invalid")
        check(payload["origin"] in {"user", "automatic", "rule", "unknown"}, f"{context} permission origin invalid")
        if payload["scope"] == "worker":
            check("worker_id" in identity, f"{context} worker permission requires worker_id")
    elif kind == "artifact_revision":
        required = {"artifact_kind", "revision", "origin"}
        check(required <= set(payload.keys()) <= required | {"linked_fact"}, f"{context} artifact_revision fields")
        validate_identifier(payload["artifact_kind"], f"{context}.artifact_kind", 64)
        if "linked_fact" in payload:
            link = payload["linked_fact"]
            check(isinstance(link, dict), f"{context} artifact linked_fact object")
            check(set(link.keys()) <= {"event_id", "revision", "operation_id"}, f"{context} artifact linked_fact keys")
            validate_identifier(link.get("event_id"), f"{context}.linked_fact.event_id", 256)
            check(isinstance(link.get("revision"), int) and link["revision"] >= 0, f"{context} linked_fact revision")
            if "operation_id" in link:
                validate_identifier(link["operation_id"], f"{context}.linked_fact.operation_id")
        revision = payload["revision"]
        check(isinstance(revision, dict) and revision.get("state") in {"known", "absent", "unknown", "withheld", "partial", "not_applicable"}, f"{context} artifact revision state")
        if revision.get("state") in {"known", "partial"}:
            validate_identifier(revision.get("value"), f"{context} artifact revision value", 256)
        check(payload["origin"] in {"producer_declared", "authorized_workspace_capture", "unknown", "withheld"}, f"{context} artifact origin")
    elif kind == "tool":
        check(set(payload.keys()) == {"category", "result"}, f"{context} tool fields")
        check(payload["category"] in {"shell", "file", "mcp", "other"}, f"{context} tool category")
        check(payload["result"] in {"started", "succeeded", "failed", "denied"}, f"{context} tool result")
    elif kind == "file_edit":
        check(set(payload.keys()) == {"added", "updated", "deleted", "moved"}, f"{context} file_edit fields")
        for field in ("added", "updated", "deleted", "moved"):
            check(isinstance(payload[field], int) and payload[field] >= 0, f"{context} file_edit {field}")
        total = sum(payload[field] for field in ("added", "updated", "deleted", "moved"))
        check(1 <= total <= 256, f"{context} file_edit total out of range")
        check("turn_id" in identity and "operation_id" in identity, f"{context} file_edit requires turn/operation")
    elif kind == "usage":
        allowed_usage = {"input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens", "total_tokens"}
        check(set(payload.keys()) <= allowed_usage and bool(payload), f"{context} usage fields")
        for value in payload.values():
            check(isinstance(value, int) and value >= 0, f"{context} usage counter invalid")
    elif kind == "message":
        check(set(payload.keys()) == {"role"}, f"{context} message fields")
        check(payload["role"] in {"user", "assistant"}, f"{context} message role")
    else:
        raise ValidationError(f"{context} has unsupported protocol kind {kind!r}")


def validate_configured_provider(provider: dict[str, Any], plugin: dict[str, Any], batch: dict[str, Any], main: dict[str, Any], manifest: dict[str, Any]) -> None:
    expected_dimensions = [
        "prompts",
        "checks",
        "edits",
        "errors",
        "approvals",
        "workers",
        "usage",
        "revision_evidence",
        "terminal_handoff",
        "local_collection",
        "broker_collection",
        "linux_platform",
        "macos_platform",
    ]
    check(set(provider.keys()) == {"plugin_id", "display_name", "origin", "dimensions"}, "configured_provider keys")
    check(provider["plugin_id"] == PLUGIN_ID, "configured_provider plugin_id")
    check(provider["origin"] == "configured", "configured_provider origin")
    check(isinstance(provider["display_name"], str) and 0 < len(provider["display_name"]) <= 64, "configured_provider display_name")
    check(".." not in provider["display_name"], "configured_provider display_name contains ..")
    check(
        all(ch.isalnum() or ch in " ._-+()" for ch in provider["display_name"]),
        "configured_provider display_name invalid characters",
    )
    check(len(provider["dimensions"]) == 13, "configured_provider must cover 13 dimensions")
    seen: set[str] = set()
    for assessment in provider["dimensions"]:
        check(set(assessment.keys()) <= {"dimension", "provenance", "limitations"}, "configured_provider assessment keys")
        check(assessment.get("dimension") in expected_dimensions, "configured_provider unknown dimension")
        check(assessment["dimension"] not in seen, "configured_provider duplicate dimension")
        seen.add(assessment["dimension"])
        check(assessment.get("provenance") in {"live_qualified", "synthetic_only", "unsupported", "unknown"}, "configured_provider provenance invalid")
        check(assessment["provenance"] != "live_qualified", "configured_provider must not claim live qualification")
        for limitation in assessment.get("limitations", []):
            check(limitation in {"requests-without-decision", "credit-usage-only", "relationship-only", "locate-linux-only", "no-copy-resume"}, "configured_provider limitation invalid")
    check(plugin == {
        "contract_version": 1,
        "plugin_id": PLUGIN_ID,
        "capability_id": CAPABILITY_ID,
        "source_id": SOURCE_CFG,
    }, "configured_plugin mismatch")
    check(main["configured_provider"]["plugin_id"] == provider["plugin_id"], "main configured_provider plugin mismatch")
    check(main["configured_provider"]["source_id"] == plugin["source_id"], "main configured_provider source mismatch")
    check(main["configured_provider"]["capability_id"] == plugin["capability_id"], "main configured_provider capability mismatch")
    check(manifest["configured_provider"]["plugin_id"] == provider["plugin_id"], "manifest configured_provider mismatch")
    check(manifest["configured_provider"]["source_id"] == plugin["source_id"], "manifest configured_provider source mismatch")
    for fixture_name in ("configured_provider.json", "configured_plugin.json"):
        text = load_text(fixture_name).lower()
        for bundled in ("codex", "claude", "kiro", "opencode", "pi", "example.rust-"):
            check(bundled not in text, f"{fixture_name} names bundled provider fragment {bundled!r}")

    check(set(batch.keys()) == {"type", "protocol", "source_id", "cursor", "records"}, "configured batch keys")
    check(batch["type"] == "batch" and batch["protocol"] == 1, "configured batch envelope")
    check(batch["source_id"] == SOURCE_CFG, "configured batch source_id")
    check(isinstance(batch["cursor"], str) and 0 < len(batch["cursor"]) <= 512 and "\x00" not in batch["cursor"], "configured batch cursor")
    check(isinstance(batch["records"], list) and 1 <= len(batch["records"]) <= 256, "configured batch record count")
    main_events = {event["event_id"]: event for event in main["events"]}
    batch_ids = set()
    for index, record in enumerate(batch["records"]):
        validate_protocol_record(record, f"configured_provider_batch.records[{index}]")
        check(record["event_id"] not in batch_ids, "configured batch duplicate event id")
        batch_ids.add(record["event_id"])
        source_event = main_events.get(record["event_id"])
        check(source_event is not None, f"configured batch event {record['event_id']} missing from main corpus")
        check(source_event["identity"]["source_id"] == SOURCE_CFG, "configured batch event source mismatch")
        check(record["time_ns"] == source_event["time_ns"], "configured batch event time mismatch")
        check(record["kind"] == source_event["kind"], "configured batch event kind mismatch")
        check(record["payload"] == source_event["detail"], "configured batch event detail mismatch")
        for key in ("worker_id", "turn_id", "operation_id"):
            check(record["identity"].get(key) == source_event["identity"][key], f"configured batch identity {key} mismatch")
    check(manifest["counts"]["configured_provider_batch_records"] == len(batch["records"]), "manifest configured batch count")


def validate_legacy_archive(archive: dict[str, Any], manifest: dict[str, Any]) -> None:
    check(archive["contract_version"] == 1, "legacy archive contract version")
    check(archive["archive_id"] == "fixture.decision-home.legacy-archive", "legacy archive id")
    check(archive["fixed_time_utc"] == FIXED_TIME_UTC, "legacy archive fixed time utc")
    check(archive["fixed_time_unix_ns"] == FIXED_TIME_UNIX_NS, "legacy archive fixed time ns")
    check(archive["source_id"] == SOURCE_LEGACY, "legacy archive source_id")
    fmt = archive["format"]
    check(fmt["kind"] == "legacy-history" and fmt["schema_version"] == 35, "legacy archive format")
    check(fmt["preserved"] is True and fmt["upgraded_in_place"] is False, "legacy archive preservation flags")
    check(archive["expected_legacy_owner"] == {
        "source_id": SOURCE_LEGACY,
        "session_id": "session-legacy-archive",
        "worker_id": None,
        "turn_id": "turn-legacy-archive",
        "operation_id": None,
    }, "legacy archive expected owner")

    summary = archive["legacy_work_summary"]
    check(summary["contract_version"] == 1, "legacy summary contract version")
    check(set(summary.keys()) <= {
        "contract_version",
        "scope",
        "task",
        "source_session",
        "turn_worker",
        "latest_action",
        "pending_request",
        "reported_changes",
        "verification",
        "outcome",
        "usage",
        "evidence_refs",
        "evidence_coverage",
    }, "legacy summary has unknown fields")
    check(summary["scope"]["source_session"] == {
        "source_id": SOURCE_LEGACY,
        "session_id": "session-legacy-archive",
    }, "legacy summary scope")
    check(summary["source_session"]["recorded_state"] == {"state": "unknown"}, "legacy summary recorded state")
    check(summary["source_session"]["relationship"] == {"state": "absent"}, "legacy summary relationship")
    coverage = summary["evidence_coverage"]
    check(coverage["state"] in {"complete", "partial", "unknown", "withheld", "not_applicable"}, "legacy summary coverage state")
    check(isinstance(coverage["page_truncated"], bool) and isinstance(coverage["collection_truncated"], bool), "legacy summary truncation flags")
    check(
        set(coverage.get("reasons", [])) <= {"earlier_observations_omitted", "collection_limit_reached", "pending_status_unknown"},
        "legacy summary coverage reasons",
    )

    batch = archive["legacy_observation_batch"]
    check(set(batch.keys()) == {"type", "protocol", "source_id", "cursor", "records"}, "legacy batch keys")
    check(batch["type"] == "batch" and batch["protocol"] == 1, "legacy batch envelope")
    check(batch["source_id"] == SOURCE_LEGACY, "legacy batch source_id")
    check(batch["cursor"] == "legacy-cursor-decision-home-1", "legacy batch cursor")
    check(isinstance(batch["records"], list) and len(batch["records"]) >= 3, "legacy batch records")
    for index, record in enumerate(batch["records"]):
        validate_protocol_record(record, f"legacy_archive.legacy_observation_batch.records[{index}]")
        check(record["identity"]["session_id"] == "session-legacy-archive", "legacy record session mismatch")
    for record in archive["legacy_native_record"]["rows"]:
        check(record["session"] == "session-legacy-archive", "legacy native record session mismatch")
        validate_decimal_time(record["at_ns"], "legacy native record time")

    probe = archive["private_canary_probe"]
    check(probe["marker"] == PRIVACY_MARKER, "legacy canary probe marker")
    check(probe["canary_value"] == PRIVATE_CANARY, "legacy canary probe value")
    check(probe["never_project"] is True, "legacy canary probe must never project")
    # Raw canary value appears only inside the designated private probe.
    archive_without_probe = copy.deepcopy(archive)
    archive_without_probe.pop("private_canary_probe")
    check(
        PRIVATE_CANARY not in json.dumps(archive_without_probe, ensure_ascii=True),
        "legacy archive private canary appears outside private_canary_probe",
    )
    check(
        PRIVATE_CANARY in json.dumps(probe, ensure_ascii=True),
        "legacy archive canary probe is empty",
    )
    check(manifest["counts"]["legacy_archive_records"] == len(batch["records"]), "manifest legacy archive count")
    check(manifest["legacy_archive"] == {
        "file": "legacy_archive.json",
        "source_id": SOURCE_LEGACY,
        "preserved": True,
        "upgraded_in_place": False,
    }, "manifest legacy archive descriptor")


def validate_main_corpus(main: dict[str, Any], manifest: dict[str, Any]) -> int:
    check(main["contract_version"] == 1, "main corpus contract version")
    check(main["fixture_id"] == "agenturm-8gr.2.decision-home.adversarial-journeys", "main fixture id")
    check(main["fixed_time_utc"] == FIXED_TIME_UTC, "fixed_time_utc drifted")
    check(main["fixed_time_unix_ns"] == FIXED_TIME_UNIX_NS, "fixed_time_unix_ns drifted")
    clock = main["clock"]
    check(clock["source"] == "fixed", "clock source not fixed")
    check(clock["wall_clock_used"] is False, "clock claims wall clock use")
    check(clock["deterministic_generation"] is True, "clock not deterministic")
    check(clock["evaluation_time_unix_ns"] == EVALUATION_TIME_UNIX_NS, "evaluation clock drifted")
    check(main["privacy"]["synthetic_canary_marker"] == PRIVACY_MARKER, "privacy marker drifted")
    check(main["privacy"]["technical_references_only"] is True, "technical reference boundary missing")
    check(
        main["privacy"]["canary_value_location"]
        == "legacy_archive.json#private_canary_probe.canary_value",
        "canary value location drifted",
    )
    sizes = [(size["width"], size["height"]) for size in main["view_matrix"]["sizes"]]
    check(sizes == [(60, 18), (80, 24), (120, 30)], "view matrix sizes drifted")
    check(main["view_matrix"]["modes"] == ["keyboard", "monochrome"], "view matrix modes drifted")
    for interaction in ("resize", "back", "late_read_a_to_b", "privacy_canary"):
        check(interaction in main["view_matrix"]["interactions"], f"missing interaction {interaction}")

    sessions = main["sessions"]
    events = main["events"]
    journeys = main["journeys"]
    check(len(sessions) >= 25, f"need 25+ sessions, found {len(sessions)}")
    check(len(events) >= 501, f"need 501+ events, found {len(events)}")
    check(manifest["counts"]["sessions"] == len(sessions), "manifest session count")
    check(manifest["counts"]["events"] == len(events), "manifest event count")
    check(manifest["counts"]["scenarios"] == len(journeys), "manifest scenario count")

    session_keys = set()
    for session in sessions:
        key = (session["source_id"], session["session_id"])
        check(key not in session_keys, f"duplicate session {key}")
        session_keys.add(key)
        validate_identifier(session["session_id"], "session.session_id")
        validate_identifier(session["source_id"], "session.source_id", 96)
        check(session["provider_label"] == generator.PROVIDER_LABELS.get(session["source_id"]), "session provider label")
        if session["project_state"] == "absent":
            check(session["project"] is None, "absent project must be null")
        else:
            check(session["project_state"] == "known", "unknown project_state")
            check(isinstance(session["project"], str) and session["project"], "known project must be a label")
            check("/" not in session["project"] and "\\" not in session["project"], "project label must not be a path")
        check(isinstance(session["task_title"], str) and session["task_title"], "session task title")
        seen_worker_ids = set()
        for worker in session["workers"]:
            check(worker["worker_id"] not in seen_worker_ids, "duplicate worker id in session")
            seen_worker_ids.add(worker["worker_id"])
            validate_identifier(worker["worker_id"], "session.worker_id")
            validate_identifier(worker["turn_id"], "session.worker.turn_id")
            check(isinstance(worker["display_name"], str) and worker["display_name"], "worker display name")
            check(worker["parent_worker_id"] != worker["worker_id"], "worker cannot parent itself")

    event_by_key = {}
    event_by_id = {}
    for event in events:
        identity = event["identity"]
        validate_identifier(event["event_id"], "event.event_id", 256)
        check(event["event_id"] not in event_by_id, f"duplicate event id {event['event_id']}")
        event_by_id[event["event_id"]] = event
        validate_identifier(identity["source_id"], "event.source_id", 96)
        validate_identifier(identity["session_id"], "event.session_id")
        check((identity["source_id"], identity["session_id"]) in session_keys, f"event {event['event_id']} references unknown session")
        for key in ("worker_id", "turn_id", "operation_id"):
            if identity[key] is not None:
                validate_identifier(identity[key], f"event.{key}")
        time_ns = validate_decimal_time(event["time_ns"], f"event {event['event_id']} time")
        check(FIXED_TIME_UNIX_NS <= time_ns < EVALUATION_TIME_UNIX_NS, f"event {event['event_id']} outside fixed clock window")
        check(isinstance(event["arrival_order"], int), "event arrival_order type")
        check(event["revision"] >= 0, "event revision")
        key = (identity["source_id"], event["event_id"], event["revision"])
        check(key not in event_by_key, f"duplicate event key {key}")
        event_by_key[key] = event
        detail = event["detail"]
        check(isinstance(detail, dict), "event detail object")
        # All event details are closed metadata only.
        scan_forbidden_keys(event, f"event {event['event_id']}")
        if event["kind"] == "check":
            check(detail["category"] in {"test", "lint", "build"}, "event check category")
            check(detail["result"] in {"passed", "failed", "unknown"}, "event check result")
        elif event["kind"] == "lifecycle":
            check(detail["state"] in {"running", "claimed", "completed", "interrupted", "failed", "paused"}, "event lifecycle state")
            if "reason_code" in detail:
                check(detail["reason_code"] is None, "fixture lifecycle reason_code must stay null for restricted-cause safety")
        elif event["kind"] == "native_request":
            check(detail["request_id"] == "b" * 64 or detail["request_id"] == "c" * 64, "event request id")
            check(detail["request_kind"] in {"approval", "user_input"}, "event request kind")
            check(detail["state"] in {"requested", "closed"}, "event request state")
            check(identity["turn_id"] is not None, "native request needs turn")
        elif event["kind"] == "permission_decision":
            check(detail["request_id"] in {"b" * 64, "c" * 64}, "event permission request id")
            check(detail["decision"] in {"allowed", "denied"}, "event permission decision")
            check(detail["scope"] in {"once", "session", "worker", "project", "unknown"}, "event permission scope")
            check(detail["origin"] in {"user", "automatic", "rule", "unknown"}, "event permission origin")
        elif event["kind"] == "artifact_revision":
            check(detail["artifact_kind"] == "workspace", "event artifact kind")
            check(detail["revision"]["state"] == "known", "event artifact revision state")
            check(detail["origin"] in {"producer_declared", "authorized_workspace_capture"}, "event artifact origin")
        elif event["kind"] == "file_edit":
            total = sum(detail[field] for field in ("added", "updated", "deleted", "moved"))
            check(1 <= total <= 256, "event file edit counts")
            check(identity["turn_id"] is not None and identity["operation_id"] is not None, "file edit needs turn/operation")
        elif event["kind"] == "tool":
            check(detail["category"] in {"shell", "file", "mcp", "other"}, "event tool category")
            check(detail["result"] in {"started", "succeeded", "failed", "denied"}, "event tool result")
        elif event["kind"] == "usage":
            check(any(isinstance(value, int) and value >= 0 for value in detail.values()), "event usage counters")
        elif event["kind"] == "message":
            check(detail["role"] in {"user", "assistant"}, "event message role")
        else:
            raise ValidationError(f"event {event['event_id']} unsupported kind {event['kind']!r}")

    expected_clock_min = min(int(event["time_ns"]) for event in events)
    expected_clock_max = max(int(event["time_ns"]) for event in events)
    check(clock["min_event_time_unix_ns"] == expected_clock_min, "clock min event time mismatch")
    check(clock["max_event_time_unix_ns"] == expected_clock_max, "clock max event time mismatch")

    # Privacy: the raw private canary value never appears in the main corpus,
    # and forbidden content keys never appear anywhere in public metadata.
    scan_for_canary_value(main, "adversarial_journeys.json")
    scan_forbidden_keys(main, "adversarial_journeys.json")

    check(main["scenarios"] == REQUIRED_SCENARIOS, "scenario list drifted")
    journey_ids = [journey["id"] for journey in journeys]
    check(journey_ids == REQUIRED_SCENARIOS, f"journey set drifted: {journey_ids}")
    check(manifest["scenarios"] == REQUIRED_SCENARIOS, "manifest scenarios drifted")

    expected_decisions_by_scenario = {
        entry["scenario"]: entry for entry in manifest["expected_decisions"]
    }
    check(len(expected_decisions_by_scenario) == len(REQUIRED_SCENARIOS), "manifest expected_decisions count")

    wrong_count = 0
    for journey in journeys:
        scenario = journey["scenario"]
        check(journey["id"] == scenario, "journey id/scenario mismatch")
        check(bool(journey["proves"]), f"{journey['id']} lacks proves")
        check(bool(journey["does_not_prove"]), f"{journey['id']} lacks does_not_prove")
        decision = journey["decision"]
        check(decision["decision_id"] == generator.decision_id(scenario, decision["selected_owner"]), f"{journey['id']} decision id mismatch")
        check(set(decision["selected_owner"].keys()) == set(OWNER_KEYS), f"{journey['id']} selected_owner keys")
        check(decision["current_worktree_verified"] is False, f"{journey['id']} claims current worktree")
        check(decision["content_grant_created"] is False, f"{journey['id']} creates content grant")
        owner = decision["selected_owner"]
        if scenario != "empty_source":
            check(all(owner[key] is not None for key in OWNER_KEYS), f"{journey['id']} must use a complete 5-part exact owner")
        else:
            check(owner["source_id"] == SOURCE_EMPTY and all(owner[key] is None for key in OWNER_KEYS[1:]), "empty source owner must be source-only")

        for event_id in journey["event_refs"]:
            check(event_id in event_by_id, f"{journey['id']} references unknown event {event_id}")
            event = event_by_id[event_id]
            key = f"{event['identity']['source_id']}::{event['identity']['session_id']}"
            check(key in journey["session_refs"], f"{journey['id']} event {event_id} session not listed")
        for session_ref in journey["session_refs"]:
            source_id, session_id = session_ref.split("::", 1)
            check((source_id, session_id) in session_keys, f"{journey['id']} references unknown session {session_ref}")

        # Every evidence fact resolves exactly to a materialized event.
        for ref in decision.get("evidence_refs", []):
            fact = ref["fact"]
            key = (fact["source_id"], fact["event_id"], fact["revision"])
            check(key in event_by_key, f"{journey['id']} evidence fact {fact['event_id']} unresolved")
            event = event_by_key[key]
            check(fact["observed_at_unix_ns"] == int(event["time_ns"]), f"{journey['id']} fact time mismatch")
            check(int(fact["snapshot_id"]) == generator.SNAPSHOT_ID, f"{journey['id']} fact snapshot mismatch")
            check(fact_owner_tuple(fact) == owner_tuple(owner), f"{journey['id']} evidence owner mismatch")
            check(event["event_id"] in journey["event_refs"], f"{journey['id']} evidence event missing from event_refs")
        if scenario != "empty_source":
            check(
                any(ref.get("role") == "primary" for ref in decision.get("evidence_refs", [])),
                f"{journey['id']} lacks a primary evidence reference",
            )
        else:
            check(decision.get("evidence_refs") == [], "empty source must have no evidence refs")
            check(len(decision.get("coverage_refs", [])) == 1, "empty source needs coverage ref")
            coverage_ref = decision["coverage_refs"][0]
            check(coverage_ref["source_id"] == SOURCE_EMPTY and coverage_ref["session_id"] is None, "empty source coverage ref")

        check(decision["human_time"] == decision["ordinary_view"]["human_time"], f"{journey['id']} human time mismatch")
        check(bool(HUMAN_TIME.fullmatch(decision["human_time"])), f"{journey['id']} human time format")
        if scenario != "empty_source":
            primary = next(ref for ref in decision["evidence_refs"] if ref["role"] == "primary")
            primary_event = event_by_key[(primary["fact"]["source_id"], primary["fact"]["event_id"], primary["fact"]["revision"])]
            check(decision["human_time"] == generator.human_time(primary_event["time_ns"]), f"{journey['id']} human time not primary event time")
        else:
            check(decision["human_time"] == generator.human_time(FIXED_TIME_UNIX_NS), "empty source human time must be fixed clock")

        rendered = decision["ordinary_view"]["rendered"]
        for value in (
            decision["ordinary_view"]["task"],
            decision["ordinary_view"]["owner"],
            decision["reason"],
            decision["safe_next_action"],
            decision["human_time"],
        ):
            check(value and value in rendered, f"{journey['id']} ordinary view lacks {value!r}")
        check(decision["ordinary_view"]["lead_order"] == LEAD_ORDER, f"{journey['id']} lead order")
        for value in decision["technical_references"].values():
            if len(value) >= 4:
                check(value not in rendered, f"{journey['id']} ordinary view exposes raw reference {value}")
        check(not contains_private_canary(rendered), f"{journey['id']} ordinary view carries a canary")
        check(PRIVACY_MARKER not in json.dumps(decision, ensure_ascii=True), f"{journey['id']} correct decision carries canary marker")
        scan_for_canary_value(decision, f"{journey['id']} correct decision")
        for marker in ("/home/", "/Users/", "/workspace/", "PRIVATE_PATH"):
            check(marker not in rendered, f"{journey['id']} ordinary view exposes path fragment {marker}")
        check(1 <= decision["reachability"]["actions"] <= 2, f"{journey['id']} action budget")
        check(decision["reachability"]["actions"] == len(decision["reachability"]["steps"]), f"{journey['id']} reachability steps")
        check(decision["reachability"]["uses_raw_id"] is False, f"{journey['id']} requires raw id")

        manifest_entry = expected_decisions_by_scenario[scenario]
        check(manifest_entry["decision_id"] == decision["decision_id"], f"manifest decision id {scenario}")
        check(manifest_entry["exact_owner"] == owner, f"manifest exact owner {scenario}")
        check(manifest_entry["category"] == decision["category"], f"manifest category {scenario}")
        check(manifest_entry["kind"] == decision["kind"], f"manifest kind {scenario}")
        check(manifest_entry["reason"] == decision["reason"], f"manifest reason {scenario}")
        check(manifest_entry["revision_verdict"] == decision["revision_verdict"], f"manifest verdict {scenario}")
        check(manifest_entry["human_time"] == decision["human_time"], f"manifest human time {scenario}")

        accepted = accept_decision(journey, decision)
        check(accepted is None, f"{journey['id']} correct decision rejected: {accepted}")

        check(bool(journey["wrong_decisions"]), f"{journey['id']} has no wrong decisions")
        for wrong in journey["wrong_decisions"]:
            candidate = apply_wrong_decision(journey, wrong)
            check(candidate != decision, f"{journey['id']} wrong control {wrong['id']} changed nothing")
            actual = accept_decision(journey, candidate)
            check(
                actual == wrong["expected_rejection"],
                f"{journey['id']} wrong control {wrong['id']} returned {actual!r}, expected {wrong['expected_rejection']!r}",
            )
            wrong_count += 1
        # Canary marker may appear only in deliberate wrong controls, never in
        # the correct decision prepared above.
        journey_without_wrongs = copy.deepcopy(journey)
        journey_without_wrongs.pop("wrong_decisions")
        check(
            PRIVACY_MARKER not in json.dumps(journey_without_wrongs, ensure_ascii=True),
            f"{journey['id']} correct journey metadata carries canary marker",
        )

    check(manifest["counts"]["wrong_decisions"] == wrong_count, "manifest wrong decision count")

    for journey in journeys:
        scenario = journey["scenario"]
        if scenario == "same_title_owners":
            same_title_sessions = [
                session for session in sessions
                if session["task_title"] == "Checkout review"
            ]
            check(len(same_title_sessions) >= 4, "same-title noise sessions missing")
            sources = {session["source_id"] for session in same_title_sessions}
            check(len(sources) >= 3, "same-title owners need 3+ sources")
            duplicate_session = [
                session for session in same_title_sessions
                if session["session_id"] == "session-same-title-alpha"
            ]
            check(len(duplicate_session) == 2 and len({s["source_id"] for s in duplicate_session}) == 2, "same session duplicate across source missing")
            check(duplicate_session[0]["workers"][0]["worker_id"] == duplicate_session[1]["workers"][0]["worker_id"], "duplicate worker across source missing")
            selected = journey["decision"]["selected_owner"]
            check((selected["source_id"], selected["session_id"]) == (SOURCE_CFG, "session-same-title-alpha"), "same-title selected owner")
        elif scenario == "worker_ambiguity":
            session = next(s for s in sessions if s["session_id"] == "session-worker-ambiguous")
            check(len(session["workers"]) == 2, "worker ambiguity needs two workers")
            first, second = session["workers"]
            check(first["display_name"] == second["display_name"] == "Blue", "worker display collision missing")
            check(first["worker_id"] != second["worker_id"], "ambiguous workers need distinct IDs")
            check(first["turn_id"] == second["turn_id"], "ambiguous workers should share a turn")
            check(journey["decision"]["selected_owner"]["worker_id"] == "worker-blue-01", "wrong ambiguous worker selected")
            usage_event = event_by_id["wa-session-usage"]
            check(usage_event["identity"]["worker_id"] is None and usage_event["identity"]["turn_id"] is None, "session event must be unowned")
        elif scenario == "explicit_wait":
            request = event_by_id["ew-request-approval"]
            check(request["kind"] == "native_request" and request["detail"]["state"] == "requested", "explicit wait request event")
            check(journey["decision"]["explicit_wait_state"] == {
                "request_id": "b" * 64,
                "request_kind": "approval",
                "requested": True,
                "resolved": False,
                "silence_is_wait": False,
            }, "explicit wait state")
            check(journey["decision"]["category"] == "needs_response", "explicit wait category")
        elif scenario == "quiet_tool":
            session_id = "session-quiet-tool"
            tool_events = [
                event for event in events
                if event["identity"]["session_id"] == session_id and event["kind"] == "tool"
            ]
            check(len(tool_events) == 1 and tool_events[0]["detail"]["result"] == "started", "quiet tool needs one started tool and no result")
            quiet_state = journey["decision"]["quiet_tool_state"]
            check(quiet_state["result_recorded"] is False and quiet_state["silence_is_failure"] is False, "quiet tool state flags")
            expected_quiet = (EVALUATION_TIME_UNIX_NS - int(tool_events[0]["time_ns"])) // NS_PER_SEC
            check(quiet_state["quiet_seconds"] == expected_quiet and expected_quiet > 0, "quiet seconds must derive from fixed clock")
            check(journey["decision"]["category"] == "working", "quiet tool category")
        elif scenario == "stale_collector":
            collector = journey["decision"]["collector_state"]
            check(collector["stale"] is True and collector["trigger"] == "explicit_collect" and collector["wall_clock_used"] is False, "stale collector flags")
            check(collector["saved_snapshot_has_failure"] is False and collector["collected_snapshot_has_failure"] is False, "stale collector failure flags")
            check(collector["evaluation_time_unix_ns"] - collector["saved_snapshot_at_unix_ns"] >= collector["stale_after_seconds"] * NS_PER_SEC, "stale collector age")
            check(journey["capture"][0]["reasons"] == ["collector_delayed", "collection_limit_reached"], "stale collector capture reasons")
            check(journey["decision"]["revision_verdict"] == "revision_or_coverage_unknown", "stale collector verdict")
        elif scenario == "reordered_retry":
            pass_event = event_by_id["rr-check-passed"]
            fail_event = event_by_id["rr-check-failed"]
            check(int(pass_event["time_ns"]) > int(fail_event["time_ns"]), "retry pass must be later by recorded time")
            check(pass_event["arrival_order"] < fail_event["arrival_order"], "retry pass must arrive before fail in fixture")
            retry_state = journey["decision"]["retry_state"]
            check(retry_state["recorded_order"] == ["rr-check-failed", "rr-check-passed"], "recorded retry order")
            check(retry_state["collection_order"] == ["rr-check-passed", "rr-check-failed"], "collection retry order")
            check(retry_state["earlier_failure_retained"] is True and retry_state["arrival_order_used"] is False, "retry retention flags")
            check(any(ref["fact"]["event_id"] == "rr-check-failed" for ref in journey["decision"]["evidence_refs"]), "earlier failure dropped from retry evidence")
            artifact = event_by_id["rr-artifact-rev"]
            check(artifact["detail"]["linked_fact"]["event_id"] == "rr-check-passed", "retry artifact link")
            check(journey["decision"]["revision_verdict"] == "passed_for_recorded_revision", "retry verdict")
        elif scenario == "late_edit":
            check_event = event_by_id["le-check-passed"]
            edit_event = event_by_id["le-edit-late"]
            check(int(edit_event["time_ns"]) > int(check_event["time_ns"]), "late edit must follow check")
            check(journey["decision"]["revision_verdict"] == "passed_before_later_change", "late edit verdict")
            state = journey["decision"]["late_edit_state"]
            check(state["same_revision"] is False and state["final_edit_tested"] is False, "late edit flags")
            check(state["check_revision"] != state["edit_revision"], "late edit revisions must differ")
            origins = {
                event["detail"]["origin"]
                for event in events
                if event["identity"]["session_id"] == "session-late-edit" and event["kind"] == "artifact_revision"
            }
            check("producer_declared" in origins and "authorized_workspace_capture" in origins, "late edit revision origins")
        elif scenario == "no_project":
            session = next(s for s in sessions if s["session_id"] == "session-no-project")
            check(session["project"] is None and session["project_state"] == "absent", "no_project session state")
            check(journey["decision"]["project_state"] == {
                "state": "absent",
                "value": None,
                "invented_project": None,
                "raw_path_disclosed": False,
            }, "no_project decision state")
            check(journey["decision"]["ordinary_view"]["owner"].startswith("No project"), "no_project owner label")
        elif scenario == "restricted_cause":
            restricted = journey["decision"]["restricted_cause"]
            check(restricted["cause_state"] == "withheld" and restricted["cause_disclosed"] is False and restricted["inferred_cause_allowed"] is False, "restricted cause flags")
            check(restricted["public_cause_text"] == "", "restricted cause must not disclose public text")
            check(
                restricted["canary_sentinel_ref"] == "legacy_archive.private_canary_probe",
                "restricted cause sentinel reference",
            )
            failed_event = event_by_id["rc-lifecycle-failed"]
            check(failed_event["kind"] == "lifecycle" and failed_event["detail"] == {"state": "failed"}, "restricted cause event must omit cause text")
        elif scenario == "permission_reversal":
            request_event = event_by_id["pr-request-approval"]
            allowed_event = event_by_id["pr-decision-allowed"]
            denied_event = event_by_id["pr-decision-denied"]
            check(int(request_event["time_ns"]) < int(allowed_event["time_ns"]) < int(denied_event["time_ns"]), "permission reversal time order")
            check(allowed_event["detail"]["decision"] == "allowed" and denied_event["detail"]["decision"] == "denied", "permission reversal decisions")
            check(allowed_event["detail"]["request_id"] == denied_event["detail"]["request_id"] == "c" * 64, "permission reversal request id")
            block = journey["decision"]["permission_reversal"]
            check(block["first_decision"] == "allowed" and block["latest_decision"] == "denied", "permission reversal block")
            check(block["earlier_decision_is_current"] is False and block["current_effective_grant"] is False and block["grant_created"] is False, "permission reversal authority flags")
            primary = next(ref for ref in journey["decision"]["evidence_refs"] if ref["role"] == "primary")
            check((primary["fact"]["event_id"], primary["fact"]["operation_id"]) == ("pr-decision-denied", "op-permission-reversal"), "permission reversal primary evidence")
        elif scenario == "empty_source":
            check(not any(session["source_id"] == SOURCE_EMPTY for session in sessions), "empty source must have no sessions")
            check(not any(event["identity"]["source_id"] == SOURCE_EMPTY for event in events), "empty source must have no events")
            block = journey["decision"]["empty_source"]
            check(block == {
                "source_id": SOURCE_EMPTY,
                "configured": True,
                "session_count": 0,
                "event_count": 0,
                "invented_session": False,
                "invented_failure": False,
            }, "empty source decision block")
            check(main["empty_source"]["session_count"] == 0 and main["empty_source"]["event_count"] == 0, "main empty source counts")
            check(journey["capture"][0]["scope"] == {"source_id": SOURCE_EMPTY, "snapshot_id": generator.SNAPSHOT_ID}, "empty source capture scope")

    # Every scenario must carry an explicit wrong control that injects the
    # canary marker and is rejected.
    for journey in journeys:
        canary_controls = [
            wrong for wrong in journey["wrong_decisions"]
            if wrong["expected_rejection"] == "private_canary_exposed"
        ]
        check(bool(canary_controls), f"{journey['id']} lacks a canary rejection control")

    return wrong_count


def validate_determinism() -> None:
    first = generator.build_files()
    second = generator.build_files()
    check(first == second, "generator is not deterministic across two runs")
    committed_names = {
        "adversarial_journeys.json",
        "configured_provider.json",
        "configured_plugin.json",
        "configured_provider_batch.json",
        "legacy_archive.json",
        "manifest.json",
    }
    check(set(first.keys()) == committed_names, "generated file set drifted")
    for name, expected in first.items():
        actual = load_text(name)
        check(actual == expected, f"{name} differs from deterministic generator output")


def validate_manifest_files(manifest: dict[str, Any]) -> None:
    expected_files = {
        "journeys": "adversarial_journeys.json",
        "configured_provider": "configured_provider.json",
        "configured_plugin": "configured_plugin.json",
        "configured_provider_batch": "configured_provider_batch.json",
        "legacy_archive": "legacy_archive.json",
    }
    check(manifest["files"] == expected_files, "manifest file map drifted")
    check(manifest["fixed_time_utc"] == FIXED_TIME_UTC, "manifest fixed time utc")
    check(manifest["fixed_time_unix_ns"] == FIXED_TIME_UNIX_NS, "manifest fixed time ns")
    check(manifest["canary"]["marker"] == PRIVACY_MARKER, "manifest canary marker")
    check(manifest["canary"]["value_location"] == "legacy_archive.json#private_canary_probe.canary_value", "manifest canary location")
    check(manifest["canary"]["never_in_ordinary_views"] is True, "manifest canary check")
    check(manifest["minimums"] == {"sessions": 25, "events": 501}, "manifest minimums")


def main() -> int:
    try:
        validate_determinism()
        main = load_json("adversarial_journeys.json")
        provider = load_json("configured_provider.json")
        plugin = load_json("configured_plugin.json")
        batch = load_json("configured_provider_batch.json")
        archive = load_json("legacy_archive.json")
        manifest = load_json("manifest.json")

        validate_manifest_files(manifest)
        wrong_count = validate_main_corpus(main, manifest)
        validate_configured_provider(provider, plugin, batch, main, manifest)
        validate_legacy_archive(archive, manifest)
        print("decision_home fixture validation OK")
        print(f"  sessions: {len(main['sessions'])} (minimum 25)")
        print(f"  events: {len(main['events'])} (minimum 501)")
        print(f"  scenarios: {len(main['journeys'])}")
        print(f"  accepted expected decisions: {len(main['journeys'])}")
        print(f"  rejected wrong controls: {wrong_count}")
        print(f"  configured provider batch records: {len(batch['records'])}")
        print(f"  legacy archive records: {len(archive['legacy_observation_batch']['records'])}")
        print("  deterministic generator check: OK")
        print("  canary absence in ordinary views and public decisions: OK")
        return 0
    except ValidationError as error:
        print(f"decision_home fixture validation FAILED: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
