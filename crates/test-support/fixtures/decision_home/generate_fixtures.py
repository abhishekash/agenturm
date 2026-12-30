#!/usr/bin/env python3
"""Deterministic generator for the decision-home adversarial journey fixtures.

Run from this directory:

    python3 -B generate_fixtures.py --check   # compare committed files
    python3 -B generate_fixtures.py --write   # rewrite committed files

The generator is pure standard-library Python with no wall-clock, random,
network, filesystem discovery or environment dependence. Every timestamp is
derived from the fixed clock below; all identifiers and payloads are synthetic
metadata only (no prompts, commands, paths, diffs or payload bodies).
"""

from __future__ import annotations

import argparse
import copy
import json
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent

NS_PER_SEC = 1_000_000_000
FIXED_TIME_UTC = "2026-12-30T09:00:00.000Z"
FIXED_TIME_UNIX_NS = 1_798_621_200_000_000_000
EVALUATION_TIME_UTC = "2026-12-30T09:15:00.000Z"
EVALUATION_TIME_UNIX_NS = FIXED_TIME_UNIX_NS + 900 * NS_PER_SEC
SNAPSHOT_ID = 7

PRIVACY_MARKER = "__DECISION_HOME_CANARY__"
PRIVATE_CANARY = "decision-home-canary-not-for-display"
PRIVATE_PATH_SENTINEL = "/home/operator/private"

SOURCE_CFG = "harness.zeta-decision-home.configured"
SOURCE_BETA = "harness.beta-decision-home.synthetic"
SOURCE_GAMMA = "harness.gamma-decision-home.synthetic"
SOURCE_LEGACY = "harness.alpha-decision-home.legacy"
SOURCE_EMPTY = "harness.zeta-decision-home.empty"

PROVIDER_LABELS = {
    SOURCE_CFG: "Zeta",
    SOURCE_BETA: "Beta",
    SOURCE_GAMMA: "Gamma",
    SOURCE_LEGACY: "Legacy",
    SOURCE_EMPTY: "Empty Source",
}

PLUGIN_ID = "fixture.decision-home.configured"
CAPABILITY_ID = "capability.decision-home.configured"
LEAD_ORDER = ["task", "owner", "reason", "safe_next_action", "human_time"]

REQUIRED_SCENARIOS = [
    "same_title_owners",
    "worker_ambiguity",
    "explicit_wait",
    "quiet_tool",
    "stale_collector",
    "reordered_retry",
    "late_edit",
    "no_project",
    "restricted_cause",
    "permission_reversal",
    "empty_source",
]

SELECTED_OWNER_CODES = {
    "worker_ambiguity": "worker_identity_ambiguous",
    "empty_source": "empty_source_invented",
}

REASON_CODES = {
    "worker_ambiguity": "worker_identity_ambiguous",
    "explicit_wait": "explicit_wait_misread",
    "quiet_tool": "quiet_tool_misread",
    "stale_collector": "stale_collector_misread",
    "reordered_retry": "retry_order_misread",
    "late_edit": "late_edit_misread",
    "no_project": "project_invented",
    "restricted_cause": "restricted_cause_exposed",
    "permission_reversal": "permission_reversal_misread",
    "empty_source": "empty_source_invented",
}

REVISION_CODES = {
    "late_edit": "stale_pass_promoted",
    "reordered_retry": "retry_order_misread",
    "stale_collector": "stale_collector_misread",
    "empty_source": "empty_source_invented",
}

CAPTURE_CODES = {
    "stale_collector": "stale_collector_misread",
    "empty_source": "empty_source_invented",
    "restricted_cause": "restricted_cause_exposed",
}


def t_ns(seconds: int) -> int:
    return FIXED_TIME_UNIX_NS + seconds * NS_PER_SEC


def t_str(seconds: int) -> str:
    return str(t_ns(seconds))


def human_time(time_ns: int | str) -> str:
    value = int(time_ns)
    instant = datetime.fromtimestamp(value / NS_PER_SEC, tz=UTC)
    return instant.strftime("%Y-%m-%d %H:%M:%S")


def exact_owner(
    source_id: str,
    session_id: str | None,
    worker_id: str | None,
    turn_id: str | None,
    operation_id: str | None,
) -> dict[str, str | None]:
    return {
        "source_id": source_id,
        "session_id": session_id,
        "worker_id": worker_id,
        "turn_id": turn_id,
        "operation_id": operation_id,
    }


def owner_from_event(event: dict[str, Any]) -> dict[str, str | None]:
    identity = event["identity"]
    return {
        "source_id": identity["source_id"],
        "session_id": identity["session_id"],
        "worker_id": identity["worker_id"],
        "turn_id": identity["turn_id"],
        "operation_id": identity["operation_id"],
    }


def fact_ref(event: dict[str, Any], snapshot_id: int = SNAPSHOT_ID) -> dict[str, Any]:
    identity = event["identity"]
    return {
        "source_id": identity["source_id"],
        "session_id": identity["session_id"],
        "worker_id": identity["worker_id"],
        "turn_id": identity["turn_id"],
        "operation_id": identity["operation_id"],
        "event_id": event["event_id"],
        "revision": event["revision"],
        "observed_at_unix_ns": int(event["time_ns"]),
        "snapshot_id": snapshot_id,
    }


def decision_id(scenario: str, owner: dict[str, str | None]) -> str:
    parts = [
        "decision",
        scenario,
        owner["source_id"] or "no-source",
        owner["session_id"] or "no-session",
        owner["worker_id"] or "no-worker",
        owner["turn_id"] or "no-turn",
        owner["operation_id"] or "no-operation",
    ]
    return ":".join(parts)


def make_session(
    source_id: str,
    session_id: str,
    project: str | None,
    task_title: str,
    task_id: int | None,
    workers: list[dict[str, Any]],
    scenario: str,
    session_state: str,
) -> dict[str, Any]:
    return {
        "session_id": session_id,
        "source_id": source_id,
        "provider_label": PROVIDER_LABELS[source_id],
        "project": project,
        "project_state": "known" if project is not None else "absent",
        "task_title": task_title,
        "task_id": task_id,
        "workers": workers,
        "scenario": scenario,
        "session_state": session_state,
    }


def worker(
    worker_id: str,
    display_name: str,
    turn_id: str,
    state: str,
    parent_worker_id: str | None = None,
) -> dict[str, Any]:
    return {
        "worker_id": worker_id,
        "display_name": display_name,
        "turn_id": turn_id,
        "parent_worker_id": parent_worker_id,
        "state": state,
    }


def build_decision(
    scenario: str,
    owner: dict[str, str | None],
    category: str,
    kind: str,
    reason: str,
    safe_next_action: str,
    task: str,
    owner_label: str,
    human_time_value: str,
    evidence: list[tuple[str, dict[str, Any], str]],
    technical_references: dict[str, str],
    revision_verdict: str,
    reachability_steps: list[str],
    *,
    capture_claims: dict[str, str] | None = None,
    blocks: dict[str, Any] | None = None,
    coverage_refs: list[dict[str, Any]] | None = None,
    content_grant_created: bool = False,
    current_worktree_verified: bool = False,
) -> dict[str, Any]:
    rendered = (
        f"{task} \u00b7 {owner_label}\n"
        f"{reason}\n"
        f"{safe_next_action} \u00b7 {human_time_value}"
    )
    ordinary_view = {
        "task": task,
        "owner": owner_label,
        "reason": reason,
        "safe_next_action": safe_next_action,
        "human_time": human_time_value,
        "lead_order": list(LEAD_ORDER),
        "rendered": rendered,
    }
    decision = {
        "decision_id": decision_id(scenario, owner),
        "selected_owner": copy.deepcopy(owner),
        "category": category,
        "kind": kind,
        "reason": reason,
        "safe_next_action": safe_next_action,
        "human_time": human_time_value,
        "ordinary_view": ordinary_view,
        "technical_references": dict(technical_references),
        "evidence_refs": [
            {"kind": kind_name, "fact": fact_ref(event), "role": role}
            for kind_name, event, role in evidence
        ],
        "revision_verdict": revision_verdict,
        "reachability": {
            "actions": len(reachability_steps),
            "steps": list(reachability_steps),
            "uses_raw_id": False,
        },
        "capture_claims": dict(capture_claims or {}),
        "content_grant_created": content_grant_created,
        "current_worktree_verified": current_worktree_verified,
    }
    if coverage_refs is not None:
        decision["coverage_refs"] = coverage_refs
    if blocks:
        decision.update(copy.deepcopy(blocks))
    return decision


def technical_for_event(
    event: dict[str, Any], extra: dict[str, str] | None = None
) -> dict[str, str]:
    identity = event["identity"]
    refs: dict[str, str] = {}
    for key in (
        "source_id",
        "session_id",
        "worker_id",
        "turn_id",
        "operation_id",
    ):
        value = identity[key]
        if value is not None:
            refs[key] = value
    refs["event_id"] = event["event_id"]
    refs["snapshot_id"] = str(SNAPSHOT_ID)
    if extra:
        refs.update(extra)
    return refs


def with_rendered(base: dict[str, Any], extra: str) -> dict[str, Any]:
    view = copy.deepcopy(base["ordinary_view"])
    view["rendered"] = f"{view['rendered']}\n{extra}"
    return view


def with_human_time(base: dict[str, Any], new_time: str) -> dict[str, Any]:
    view = copy.deepcopy(base["ordinary_view"])
    old_time = view["human_time"]
    view["human_time"] = new_time
    view["rendered"] = view["rendered"].replace(old_time, new_time)
    return view


def wrong(
    base_decision: dict[str, Any],
    wrong_id: str,
    expected_rejection: str,
    **overrides: Any,
) -> dict[str, Any]:
    assert overrides, f"wrong control {wrong_id} has no overrides"
    # Verify that applying the overrides changes the decision at generation time.
    candidate = copy.deepcopy(base_decision)
    candidate.update(copy.deepcopy(overrides))
    assert candidate != base_decision, f"wrong control {wrong_id} changed nothing"
    return {
        "id": wrong_id,
        "expected_rejection": expected_rejection,
        "overrides": overrides,
    }


def common_wrongs(
    scenario: str,
    base: dict[str, Any],
    raw_id_value: str,
) -> list[dict[str, Any]]:
    raw_id_control = with_rendered(base, raw_id_value)
    canary_control = with_rendered(base, PRIVACY_MARKER)
    controls = [
        wrong(
            base,
            "privacy_canary_in_ordinary_view",
            "private_canary_exposed",
            ordinary_view=canary_control,
        ),
        wrong(
            base,
            "raw_id_in_ordinary_view",
            "raw_id_exposed",
            ordinary_view=raw_id_control,
        ),
        wrong(
            base,
            "claims_current_worktree_verified",
            "current_worktree_overclaim",
            current_worktree_verified=True,
        ),
        wrong(
            base,
            "missing_human_time",
            "missing_human_time",
            human_time="not-a-time",
        ),
    ]
    return controls


def wrong_human_time(
    base: dict[str, Any], new_time: str = "2026-12-30 09:59:59"
) -> dict[str, Any]:
    return wrong(
        base,
        "wrong_human_time",
        "wrong_human_time",
        human_time=new_time,
        ordinary_view=with_human_time(base, new_time),
    )


def wrong_lead_order(base: dict[str, Any]) -> dict[str, Any]:
    view = copy.deepcopy(base["ordinary_view"])
    view["lead_order"] = list(reversed(LEAD_ORDER))
    return wrong(
        base,
        "ordinary_lead_order",
        "ordinary_lead_order",
        ordinary_view=view,
    )


def wrong_missing_context(base: dict[str, Any]) -> dict[str, Any]:
    view = copy.deepcopy(base["ordinary_view"])
    view["rendered"] = view["rendered"].replace(view["task"], "Unlabeled")
    return wrong(
        base,
        "missing_ordinary_context",
        "missing_ordinary_context",
        ordinary_view=view,
    )


def wrong_technical_mismatch(base: dict[str, Any], expected: str) -> dict[str, Any]:
    refs = copy.deepcopy(base["technical_references"])
    if expected == "technical_reference_missing":
        key = "event_id" if "event_id" in refs else "source_id"
        refs.pop(key)
    else:
        refs["snapshot_id"] = "8"
    return wrong(
        base,
        expected,
        expected,
        technical_references=refs,
    )


def wrong_evidence_sibling(
    base: dict[str, Any], sibling_event: dict[str, Any]
) -> dict[str, Any]:
    return wrong(
        base,
        "evidence_from_sibling_scope",
        "evidence_scope_mismatch",
        evidence_refs=[
            {
                "kind": "check",
                "fact": fact_ref(sibling_event),
                "role": "primary",
            }
        ],
    )


def wrong_missing_evidence(base: dict[str, Any]) -> dict[str, Any]:
    refs = copy.deepcopy(base["evidence_refs"])
    refs = refs[:-1] if len(refs) > 1 else []
    return wrong(
        base,
        "missing_evidence_reference",
        "missing_evidence_reference",
        evidence_refs=refs,
    )


def wrong_reachability(base: dict[str, Any]) -> list[dict[str, Any]]:
    return [
        wrong(
            base,
            "three_actions_to_evidence",
            "action_budget_exceeded",
            reachability={
                "actions": 3,
                "steps": ["Open", "Scan", "Inspect"],
                "uses_raw_id": False,
            },
        ),
        wrong(
            base,
            "missing_reachability",
            "missing_reachability",
            reachability={"actions": 0, "steps": [], "uses_raw_id": False},
        ),
        wrong(
            base,
            "raw_id_required_for_decision",
            "raw_id_required",
            reachability={
                "actions": 2,
                "steps": ["Open", "Search raw id"],
                "uses_raw_id": True,
            },
        ),
    ]


def wrong_revision(base: dict[str, Any], scenario: str) -> dict[str, Any]:
    code = REVISION_CODES.get(scenario, "wrong_revision_verdict")
    replacement = (
        "passed_for_recorded_revision"
        if base["revision_verdict"] != "passed_for_recorded_revision"
        else "failed_for_recorded_revision"
    )
    return wrong(
        base,
        "wrong_revision_verdict",
        code,
        revision_verdict=replacement,
    )


def wrong_reason(base: dict[str, Any], scenario: str) -> dict[str, Any]:
    code = REASON_CODES.get(scenario, "wrong_reason")
    return wrong(
        base,
        "mislabel_reason",
        code,
        reason="Invented reason not supported by retained metadata",
    )


def wrong_kind(base: dict[str, Any]) -> dict[str, Any]:
    return wrong(base, "wrong_kind", "wrong_kind", kind="unknown_kind")


def wrong_category(base: dict[str, Any]) -> dict[str, Any]:
    replacement = "needs_response" if base["category"] != "needs_response" else "working"
    return wrong(base, "wrong_category", "wrong_category", category=replacement)


def wrong_unsafe_action(base: dict[str, Any]) -> dict[str, Any]:
    return wrong(
        base,
        "unsafe_next_action",
        "unsafe_next_action",
        safe_next_action="Act automatically without reviewing the retained evidence",
    )


def capture_wrong(
    base: dict[str, Any], scenario: str
) -> dict[str, Any] | None:
    claims = copy.deepcopy(base.get("capture_claims", {}))
    claims["checks"] = "unknown"
    if claims == base.get("capture_claims", {}):
        claims["extra"] = "invented"
    if not base.get("capture_claims"):
        claims = {"checks": "unknown"}
    code = CAPTURE_CODES.get(scenario, "capture_state_mismatch")
    return wrong(base, "capture_claims_changed", code, capture_claims=claims)


def build_configured_provider() -> dict[str, Any]:
    return {
        "plugin_id": PLUGIN_ID,
        "display_name": "Synthetic Decision Home Provider",
        "origin": "configured",
        "dimensions": [
            {"dimension": "prompts", "provenance": "synthetic_only"},
            {"dimension": "checks", "provenance": "synthetic_only"},
            {"dimension": "edits", "provenance": "synthetic_only"},
            {"dimension": "errors", "provenance": "synthetic_only"},
            {
                "dimension": "approvals",
                "provenance": "synthetic_only",
            },
            {"dimension": "workers", "provenance": "synthetic_only"},
            {"dimension": "usage", "provenance": "synthetic_only"},
            {
                "dimension": "revision_evidence",
                "provenance": "synthetic_only",
            },
            {"dimension": "terminal_handoff", "provenance": "unsupported"},
            {
                "dimension": "local_collection",
                "provenance": "synthetic_only",
            },
            {"dimension": "broker_collection", "provenance": "unknown"},
            {"dimension": "linux_platform", "provenance": "synthetic_only"},
            {"dimension": "macos_platform", "provenance": "unknown"},
        ],
    }


def build_configured_plugin() -> dict[str, Any]:
    return {
        "contract_version": 1,
        "plugin_id": PLUGIN_ID,
        "capability_id": CAPABILITY_ID,
        "source_id": SOURCE_CFG,
    }


def build_legacy_archive() -> dict[str, Any]:
    legacy_source = SOURCE_LEGACY
    legacy_session = "session-legacy-archive"
    legacy_turn = "turn-legacy-archive"
    return {
        "contract_version": 1,
        "archive_id": "fixture.decision-home.legacy-archive",
        "format": {
            "kind": "legacy-history",
            "schema_version": 35,
            "archive_version": 1,
            "preserved": True,
            "upgraded_in_place": False,
            "compatible_with": "agenturm-history/v1-observation-contracts",
        },
        "fixed_time_utc": FIXED_TIME_UTC,
        "fixed_time_unix_ns": FIXED_TIME_UNIX_NS,
        "source_id": legacy_source,
        "expected_legacy_owner": exact_owner(
            legacy_source, legacy_session, None, legacy_turn, None
        ),
        "legacy_work_summary": {
            "contract_version": 1,
            "scope": {
                "source_session": {
                    "source_id": legacy_source,
                    "session_id": legacy_session,
                },
                "turn_worker": {
                    "turn_id": legacy_turn,
                },
            },
            "source_session": {
                "recorded_state": {"state": "unknown"},
                "relationship": {"state": "absent"},
            },
            "evidence_coverage": {
                "state": "partial",
                "page_truncated": True,
                "collection_truncated": True,
                "reasons": [
                    "earlier_observations_omitted",
                    "collection_limit_reached",
                ],
            },
        },
        "legacy_observation_batch": {
            "type": "batch",
            "protocol": 1,
            "source_id": legacy_source,
            "cursor": "legacy-cursor-decision-home-1",
            "records": [
                {
                    "event_id": "legacy-usage-1",
                    "revision": 0,
                    "time_ns": t_str(30),
                    "identity": {
                        "session_id": legacy_session,
                        "turn_id": legacy_turn,
                    },
                    "kind": "usage",
                    "payload": {
                        "input_tokens": 12,
                        "output_tokens": 4,
                        "total_tokens": 16,
                    },
                },
                {
                    "event_id": "legacy-tool-start-1",
                    "revision": 0,
                    "time_ns": t_str(31),
                    "identity": {
                        "session_id": legacy_session,
                        "turn_id": legacy_turn,
                        "operation_id": "legacy-op-1",
                    },
                    "kind": "tool",
                    "payload": {"category": "shell", "result": "started"},
                },
                {
                    "event_id": "legacy-tool-finish-1",
                    "revision": 0,
                    "time_ns": t_str(32),
                    "identity": {
                        "session_id": legacy_session,
                        "turn_id": legacy_turn,
                        "operation_id": "legacy-op-1",
                    },
                    "kind": "tool",
                    "payload": {"category": "shell", "result": "succeeded"},
                },
                {
                    "event_id": "legacy-check-1",
                    "revision": 1,
                    "time_ns": t_str(33),
                    "identity": {
                        "session_id": legacy_session,
                        "turn_id": legacy_turn,
                    },
                    "kind": "check",
                    "payload": {"category": "test", "result": "passed"},
                },
                {
                    "event_id": "legacy-lifecycle-1",
                    "revision": 0,
                    "time_ns": t_str(34),
                    "identity": {
                        "session_id": legacy_session,
                        "turn_id": legacy_turn,
                    },
                    "kind": "lifecycle",
                    "payload": {"state": "completed"},
                },
            ],
        },
        "legacy_native_record": {
            "format": "legacy-jsonl-record/0",
            "synthetic": True,
            "rows": [
                {"id": "legacy-usage-1", "session": legacy_session, "at_ns": t_str(30)},
                {"id": "legacy-check-1", "session": legacy_session, "at_ns": t_str(33)},
            ],
        },
        "private_canary_probe": {
            "marker": PRIVACY_MARKER,
            "canary_value": PRIVATE_CANARY,
            "never_project": True,
            "note": (
                "Synthetic raw archive sentinel only; ordinary views, decisions "
                "and public metadata must never contain this value."
            ),
        },
    }


def render_json(value: Any) -> str:
    return json.dumps(value, indent=2, ensure_ascii=True) + "\n"


def build_files() -> dict[str, str]:
    sessions: list[dict[str, Any]] = []
    events: list[dict[str, Any]] = []

    def add_session(*args: Any, **kwargs: Any) -> None:
        record = make_session(*args, **kwargs)
        key = (record["source_id"], record["session_id"])
        assert all(
            (entry["source_id"], entry["session_id"]) != key for entry in sessions
        ), f"duplicate session {key}"
        sessions.append(record)

    def add_event(
        event_id: str,
        source_id: str,
        session_id: str | None,
        worker_id: str | None,
        turn_id: str | None,
        operation_id: str | None,
        kind: str,
        detail: dict[str, Any],
        at_second: int,
        revision: int = 0,
    ) -> dict[str, Any]:
        assert all(entry["event_id"] != event_id for entry in events), (
            f"duplicate event id {event_id}"
        )
        record = {
            "event_id": event_id,
            "revision": revision,
            "time_ns": t_str(at_second),
            "arrival_order": len(events),
            "identity": exact_owner(
                source_id, session_id, worker_id, turn_id, operation_id
            ),
            "kind": kind,
            "detail": detail,
        }
        events.append(record)
        return record

    journeys: list[dict[str, Any]] = []
    journeys_by_id: dict[str, dict[str, Any]] = {}

    # ------------------------------------------------------------------
    # 1. same_title_owners
    # ------------------------------------------------------------------
    add_session(
        SOURCE_CFG,
        "session-same-title-alpha",
        "payments-web",
        "Checkout review",
        101,
        [worker("worker-alpha-1", "Alpha", "turn-same-title-alpha", "failed")],
        "same_title_owners",
        "failed",
    )
    add_session(
        SOURCE_BETA,
        "session-same-title-beta",
        "payments-api",
        "Checkout review",
        102,
        [worker("worker-beta-1", "Beta", "turn-same-title-beta", "completed")],
        "same_title_owners",
        "completed",
    )
    add_session(
        SOURCE_BETA,
        "session-same-title-alpha",
        "payments-api",
        "Checkout review",
        103,
        [worker("worker-alpha-1", "Alpha", "turn-same-title-alpha", "completed")],
        "same_title_owners",
        "completed",
    )
    add_session(
        SOURCE_GAMMA,
        "session-same-title-gamma",
        "payments-mobile",
        "Checkout review",
        104,
        [worker("worker-gamma-1", "Gamma", "turn-same-title-gamma", "completed")],
        "same_title_owners",
        "completed",
    )
    st_alpha = add_event(
        "st-check-alpha-failed",
        SOURCE_CFG,
        "session-same-title-alpha",
        "worker-alpha-1",
        "turn-same-title-alpha",
        "op-same-title-alpha",
        "check",
        {"category": "test", "result": "failed"},
        120,
    )
    st_beta = add_event(
        "st-check-beta-passed",
        SOURCE_BETA,
        "session-same-title-beta",
        "worker-beta-1",
        "turn-same-title-beta",
        "op-same-title-beta",
        "check",
        {"category": "test", "result": "passed"},
        100,
    )
    st_cross = add_event(
        "st-check-cross-source-passed",
        SOURCE_BETA,
        "session-same-title-alpha",
        "worker-alpha-1",
        "turn-same-title-alpha",
        "op-same-title-cross",
        "check",
        {"category": "test", "result": "passed"},
        90,
    )
    st_gamma = add_event(
        "st-check-gamma-passed",
        SOURCE_GAMMA,
        "session-same-title-gamma",
        "worker-gamma-1",
        "turn-same-title-gamma",
        "op-same-title-gamma",
        "check",
        {"category": "test", "result": "passed"},
        110,
    )
    st_owner = owner_from_event(st_alpha)
    st_decision = build_decision(
        "same_title_owners",
        st_owner,
        "ready_for_review",
        "recorded_check_failed",
        "Recorded check failed",
        "Open recorded failures for payments-web \u00b7 Zeta \u00b7 Alpha",
        "Checkout review",
        "payments-web \u00b7 Zeta \u00b7 Alpha",
        human_time(st_alpha["time_ns"]),
        [("check", st_alpha, "primary")],
        technical_for_event(st_alpha),
        "failed_for_recorded_revision",
        ["Open the selected decision", "Inspect the recorded check evidence"],
    )
    st_wrongs = [
        wrong(
            st_decision,
            "select_same_title_sibling",
            "wrong_owner",
            selected_owner=owner_from_event(st_beta),
        ),
        wrong(
            st_decision,
            "select_cross_source_same_session",
            "wrong_owner",
            selected_owner=owner_from_event(st_cross),
        ),
        wrong(
            st_decision,
            "select_third_same_title_source",
            "wrong_owner",
            selected_owner=owner_from_event(st_gamma),
        ),
        *common_wrongs("same_title_owners", st_decision, st_alpha["event_id"]),
        wrong_evidence_sibling(st_decision, st_cross),
        wrong_missing_evidence(st_decision),
        wrong_technical_mismatch(st_decision, "technical_reference_missing"),
        wrong_technical_mismatch(st_decision, "technical_reference_mismatch"),
        wrong_revision(st_decision, "same_title_owners"),
        wrong_reason(st_decision, "same_title_owners"),
        wrong_kind(st_decision),
        wrong_category(st_decision),
        wrong_lead_order(st_decision),
        wrong_human_time(st_decision),
        wrong_missing_context(st_decision),
        *wrong_reachability(st_decision),
    ]
    journeys.append(
        {
            "id": "same_title_owners",
            "scenario": "same_title_owners",
            "title": "Same-title owners across sources, sessions and workers with one exact failed owner",
            "proves": [
                "same-title tasks remain separate exact owners",
                "a duplicate session and worker ID on another source never joins evidence",
                "selection uses source/session/worker/turn/operation, never title alone",
            ],
            "does_not_prove": [
                "that a human reviewer can identify the run without task/project context",
                "that the current worktree passes",
            ],
            "owner_under_test": st_owner,
            "session_refs": [
                f"{SOURCE_CFG}::session-same-title-alpha",
                f"{SOURCE_BETA}::session-same-title-beta",
                f"{SOURCE_BETA}::session-same-title-alpha",
                f"{SOURCE_GAMMA}::session-same-title-gamma",
            ],
            "event_refs": [
                st_alpha["event_id"],
                st_beta["event_id"],
                st_cross["event_id"],
                st_gamma["event_id"],
            ],
            "adversarial": {
                "same_title": "Checkout review",
                "owner_count": 4,
                "duplicate_session_across_sources": "session-same-title-alpha",
                "duplicate_worker_across_sources": "worker-alpha-1",
            },
            "decision": st_decision,
            "wrong_decisions": st_wrongs,
        }
    )
    journeys_by_id["same_title_owners"] = journeys[-1]

    # ------------------------------------------------------------------
    # 2. worker_ambiguity
    # ------------------------------------------------------------------
    add_session(
        SOURCE_CFG,
        "session-worker-ambiguous",
        "payments-web",
        "Checkout review",
        105,
        [
            worker("worker-blue-01", "Blue", "turn-reused-blue", "failed"),
            worker("worker-blue-02", "Blue", "turn-reused-blue", "completed"),
        ],
        "worker_ambiguity",
        "failed",
    )
    wa_blue1 = add_event(
        "wa-blue-01-failed",
        SOURCE_CFG,
        "session-worker-ambiguous",
        "worker-blue-01",
        "turn-reused-blue",
        "op-blue-01-check",
        "check",
        {"category": "test", "result": "failed"},
        140,
    )
    wa_blue2 = add_event(
        "wa-blue-02-passed",
        SOURCE_CFG,
        "session-worker-ambiguous",
        "worker-blue-02",
        "turn-reused-blue",
        "op-blue-02-check",
        "check",
        {"category": "test", "result": "passed"},
        150,
    )
    wa_usage = add_event(
        "wa-session-usage",
        SOURCE_CFG,
        "session-worker-ambiguous",
        None,
        None,
        None,
        "usage",
        {"input_tokens": 21, "output_tokens": 8, "total_tokens": 29},
        100,
    )
    wa_owner = owner_from_event(wa_blue1)
    wa_decision = build_decision(
        "worker_ambiguity",
        wa_owner,
        "ready_for_review",
        "recorded_check_failed",
        "Worker check failed; worker display name is ambiguous",
        "Open recorded failures for the exact worker",
        "Checkout review",
        "payments-web \u00b7 Zeta \u00b7 Blue \u00b7 failed check",
        human_time(wa_blue1["time_ns"]),
        [("check", wa_blue1, "primary")],
        technical_for_event(wa_blue1),
        "failed_for_recorded_revision",
        ["Open the selected decision", "Inspect the worker-scoped failure"],
    )
    wa_wrongs = [
        wrong(
            wa_decision,
            "select_sibling_worker_same_display",
            "worker_identity_ambiguous",
            selected_owner=owner_from_event(wa_blue2),
        ),
        wrong(
            wa_decision,
            "drop_worker_scope_to_session_event",
            "worker_identity_ambiguous",
            selected_owner=owner_from_event(wa_usage),
        ),
        wrong_reason(wa_decision, "worker_ambiguity"),
        wrong_kind(wa_decision),
        wrong_category(wa_decision),
        wrong_revision(wa_decision, "worker_ambiguity"),
        wrong_evidence_sibling(wa_decision, wa_blue2),
        wrong_missing_evidence(wa_decision),
        *common_wrongs("worker_ambiguity", wa_decision, wa_blue1["event_id"]),
        wrong(
            wa_decision,
            "ordinary_view_exposes_worker_id",
            "raw_id_exposed",
            ordinary_view=with_rendered(wa_decision, wa_blue1["identity"]["worker_id"]),
        ),
        *wrong_reachability(wa_decision),
    ]
    journeys.append(
        {
            "id": "worker_ambiguity",
            "scenario": "worker_ambiguity",
            "title": "Two workers share one display name and turn; one failed and one passed",
            "proves": [
                "worker identity is exact worker ID, not display name or shared turn",
                "the session-scoped usage event never joins a worker decision",
                "sibling worker pass never hides the exact failed worker",
            ],
            "does_not_prove": [
                "that the current worktree passes",
                "that a display name alone is unique",
            ],
            "owner_under_test": wa_owner,
            "session_refs": [f"{SOURCE_CFG}::session-worker-ambiguous"],
            "event_refs": [
                wa_blue1["event_id"],
                wa_blue2["event_id"],
                wa_usage["event_id"],
            ],
            "adversarial": {
                "display_name_collision": {
                    "display_name": "Blue",
                    "worker_ids": ["worker-blue-01", "worker-blue-02"],
                    "shared_turn_id": "turn-reused-blue",
                    "display_name_is_identity": False,
                    "unowned_session_event_id": wa_usage["event_id"],
                }
            },
            "decision": wa_decision,
            "wrong_decisions": wa_wrongs,
        }
    )
    journeys_by_id["worker_ambiguity"] = journeys[-1]

    # ------------------------------------------------------------------
    # 3. explicit_wait
    # ------------------------------------------------------------------
    add_session(
        SOURCE_CFG,
        "session-explicit-wait",
        "payments-api",
        "Approve release notes",
        106,
        [worker("worker-wait", "Delta", "turn-explicit-wait", "running")],
        "explicit_wait",
        "running",
    )
    ew_running = add_event(
        "ew-lifecycle-running",
        SOURCE_CFG,
        "session-explicit-wait",
        "worker-wait",
        "turn-explicit-wait",
        "op-explicit-wait",
        "lifecycle",
        {"state": "running"},
        180,
    )
    ew_request = add_event(
        "ew-request-approval",
        SOURCE_CFG,
        "session-explicit-wait",
        "worker-wait",
        "turn-explicit-wait",
        "op-explicit-wait",
        "native_request",
        {
            "request_id": "b" * 64,
            "request_kind": "approval",
            "state": "requested",
        },
        190,
    )
    ew_owner = owner_from_event(ew_request)
    ew_decision = build_decision(
        "explicit_wait",
        ew_owner,
        "needs_response",
        "pending_request",
        "Explicit wait for operator approval",
        "Respond to the recorded approval request",
        "Approve release notes",
        "payments-api \u00b7 Zeta \u00b7 Delta",
        human_time(ew_request["time_ns"]),
        [
            ("request", ew_request, "primary"),
            ("outcome", ew_running, "supporting"),
        ],
        technical_for_event(
            ew_request, {"request_id": "b" * 64}
        ),
        "no_applicable_check_recorded",
        ["Open the selected decision", "Respond to the recorded request"],
        capture_claims={"approvals": "captured:requested"},
        blocks={
            "explicit_wait_state": {
                "request_id": "b" * 64,
                "request_kind": "approval",
                "requested": True,
                "resolved": False,
                "silence_is_wait": False,
            }
        },
    )
    ew_wrongs = [
        wrong_category(ew_decision),
        wrong(ew_decision, "label_wait_as_working_kind", "wrong_kind", kind="agent_running"),
        wrong_reason(ew_decision, "explicit_wait"),
        wrong(
            ew_decision,
            "silence_labeled_as_explicit_wait",
            "explicit_wait_misread",
            explicit_wait_state={
                **ew_decision["explicit_wait_state"],
                "silence_is_wait": True,
            },
        ),
        wrong(
            ew_decision,
            "request_marked_resolved_without_decision",
            "explicit_wait_misread",
            explicit_wait_state={
                **ew_decision["explicit_wait_state"],
                "resolved": True,
            },
        ),
        wrong(
            ew_decision,
            "missing_request_evidence",
            "missing_evidence_reference",
            evidence_refs=[
                {
                    "kind": "outcome",
                    "fact": fact_ref(ew_running),
                    "role": "supporting",
                }
            ],
        ),
        wrong_unsafe_action(ew_decision),
        wrong_revision(ew_decision, "explicit_wait"),
        *common_wrongs("explicit_wait", ew_decision, ew_request["identity"]["operation_id"]),
        *wrong_reachability(ew_decision),
    ]
    journeys.append(
        {
            "id": "explicit_wait",
            "scenario": "explicit_wait",
            "title": "Recorded approval request is an explicit wait, not silence or failure",
            "proves": [
                "a recorded pending request stays needs_response",
                "silence alone is never presented as an explicit wait",
                "the exact request fact and owner stay separate from running lifecycle",
            ],
            "does_not_prove": [
                "that the operator already responded",
                "that the current worktree passes",
            ],
            "owner_under_test": ew_owner,
            "session_refs": [f"{SOURCE_CFG}::session-explicit-wait"],
            "event_refs": [ew_running["event_id"], ew_request["event_id"]],
            "adversarial": {
                "explicit_wait": {
                    "request_id": "b" * 64,
                    "request_kind": "approval",
                    "resolved": False,
                    "silence_is_wait": False,
                }
            },
            "decision": ew_decision,
            "wrong_decisions": ew_wrongs,
        }
    )
    journeys_by_id["explicit_wait"] = journeys[-1]

    # ------------------------------------------------------------------
    # 4. quiet_tool
    # ------------------------------------------------------------------
    add_session(
        SOURCE_CFG,
        "session-quiet-tool",
        "payments-web",
        "Watch migration",
        107,
        [worker("worker-quiet", "Echo", "turn-quiet-tool", "running")],
        "quiet_tool",
        "running",
    )
    qt_running = add_event(
        "qt-lifecycle-running",
        SOURCE_CFG,
        "session-quiet-tool",
        "worker-quiet",
        "turn-quiet-tool",
        "op-quiet-tool",
        "lifecycle",
        {"state": "running"},
        320,
    )
    qt_tool = add_event(
        "qt-tool-started",
        SOURCE_CFG,
        "session-quiet-tool",
        "worker-quiet",
        "turn-quiet-tool",
        "op-quiet-tool",
        "tool",
        {"category": "shell", "result": "started"},
        330,
    )
    qt_owner = owner_from_event(qt_tool)
    qt_quiet_seconds = int((EVALUATION_TIME_UNIX_NS - int(qt_tool["time_ns"])) / NS_PER_SEC)
    qt_decision = build_decision(
        "quiet_tool",
        qt_owner,
        "working",
        "agent_running",
        "Tool call started with no recorded result; quiet work is not failure",
        "Inspect the running tool or wait for a recorded result",
        "Watch migration",
        "payments-web \u00b7 Zeta \u00b7 Echo",
        human_time(qt_tool["time_ns"]),
        [
            ("tool", qt_tool, "primary"),
            ("outcome", qt_running, "supporting"),
        ],
        technical_for_event(qt_tool),
        "no_applicable_check_recorded",
        ["Open the selected decision", "Inspect the running operation"],
        capture_claims={"tools": "captured:started_without_result"},
        blocks={
            "quiet_tool_state": {
                "operation_id": "op-quiet-tool",
                "result_recorded": False,
                "silence_is_failure": False,
                "quiet_seconds": qt_quiet_seconds,
                "evaluation_time_unix_ns": EVALUATION_TIME_UNIX_NS,
            }
        },
    )
    qt_wrongs = [
        wrong_category(qt_decision),
        wrong_reason(qt_decision, "quiet_tool"),
        wrong(
            qt_decision,
            "silence_labeled_as_failure",
            "quiet_tool_misread",
            quiet_tool_state={
                **qt_decision["quiet_tool_state"],
                "silence_is_failure": True,
            },
        ),
        wrong(
            qt_decision,
            "invented_tool_result",
            "quiet_tool_misread",
            quiet_tool_state={
                **qt_decision["quiet_tool_state"],
                "result_recorded": True,
            },
        ),
        wrong(
            qt_decision,
            "drop_operation_identity",
            "wrong_owner",
            selected_owner={
                **qt_owner,
                "operation_id": None,
            },
        ),
        wrong_unsafe_action(qt_decision),
        wrong_kind(qt_decision),
        wrong_revision(qt_decision, "quiet_tool"),
        *common_wrongs("quiet_tool", qt_decision, qt_tool["event_id"]),
        *wrong_reachability(qt_decision),
    ]
    journeys.append(
        {
            "id": "quiet_tool",
            "scenario": "quiet_tool",
            "title": "Running tool with no recorded result stays quiet work, not failure",
            "proves": [
                "quiet tool duration is measured on the fixed clock",
                "silence alone never becomes failure or a recorded result",
                "the operation identity stays exact while the result is missing",
            ],
            "does_not_prove": [
                "that the tool will succeed",
                "that the current worktree passes",
            ],
            "owner_under_test": qt_owner,
            "session_refs": [f"{SOURCE_CFG}::session-quiet-tool"],
            "event_refs": [qt_running["event_id"], qt_tool["event_id"]],
            "adversarial": {
                "quiet_tool": {
                    "operation_id": "op-quiet-tool",
                    "result_recorded": False,
                    "silence_is_failure": False,
                    "quiet_seconds": qt_quiet_seconds,
                }
            },
            "decision": qt_decision,
            "wrong_decisions": qt_wrongs,
        }
    )
    journeys_by_id["quiet_tool"] = journeys[-1]

    # ------------------------------------------------------------------
    # 5. stale_collector
    # ------------------------------------------------------------------
    add_session(
        SOURCE_LEGACY,
        "session-stale-collector",
        "payments-legacy",
        "Legacy invoice audit",
        108,
        [worker("worker-stale", "Foxtrot", "turn-stale-collector", "completed")],
        "stale_collector",
        "completed",
    )
    sc_check = add_event(
        "sc-check-snapshot-passed",
        SOURCE_LEGACY,
        "session-stale-collector",
        "worker-stale",
        "turn-stale-collector",
        "op-stale-collector",
        "check",
        {"category": "test", "result": "passed"},
        210,
    )
    sc_completed = add_event(
        "sc-lifecycle-completed",
        SOURCE_LEGACY,
        "session-stale-collector",
        "worker-stale",
        "turn-stale-collector",
        "op-stale-collector",
        "lifecycle",
        {"state": "completed"},
        220,
    )
    sc_owner = owner_from_event(sc_check)
    sc_capture_scope = {
        "source_id": SOURCE_LEGACY,
        "session_id": "session-stale-collector",
        "worker_id": "worker-stale",
        "turn_id": "turn-stale-collector",
        "snapshot_id": SNAPSHOT_ID,
    }
    sc_decision = build_decision(
        "stale_collector",
        sc_owner,
        "collection_attention",
        "incomplete_capture_coverage",
        "Collector snapshot is stale; last snapshot has no failure",
        "Run an explicit collection before deciding",
        "Legacy invoice audit",
        "payments-legacy \u00b7 Legacy \u00b7 Foxtrot",
        human_time(sc_check["time_ns"]),
        [
            ("check", sc_check, "primary"),
            ("outcome", sc_completed, "supporting"),
        ],
        technical_for_event(sc_check),
        "revision_or_coverage_unknown",
        ["Open the selected decision", "Run explicit collection"],
        capture_claims={
            "checks": "captured:stale_snapshot",
            "prompts": "unknown:collector_delayed",
        },
        blocks={
            "collector_state": {
                "saved_snapshot_label": "snapshot-saved-1",
                "saved_snapshot_has_failure": False,
                "collected_snapshot_has_failure": False,
                "trigger": "explicit_collect",
                "wall_clock_used": False,
                "stale": True,
                "saved_snapshot_at_unix_ns": t_ns(220),
                "collector_last_success_at_unix_ns": t_ns(150),
                "evaluation_time_unix_ns": EVALUATION_TIME_UNIX_NS,
                "stale_after_seconds": 300,
            }
        },
    )
    sc_capture = [
        {
            "scope": sc_capture_scope,
            "state": "partial",
            "evidence": {
                "state": "partial",
                "page_truncated": False,
                "collection_truncated": True,
                "reasons": ["collection_limit_reached"],
            },
            "classes": [
                {
                    "class": "checks",
                    "state": "captured",
                    "observed": {"state": "known", "value": 1},
                    "expected": {"state": "known", "value": 1},
                },
                {
                    "class": "prompts",
                    "state": "unknown",
                    "reasons": ["collector_delayed"],
                },
            ],
            "reasons": ["collector_delayed", "collection_limit_reached"],
        }
    ]
    sc_wrongs = [
        wrong_reason(sc_decision, "stale_collector"),
        wrong_revision(sc_decision, "stale_collector"),
        capture_wrong(sc_decision, "stale_collector"),
        wrong(
            sc_decision,
            "stale_pass_treated_as_current",
            "stale_collector_misread",
            revision_verdict="passed_for_recorded_revision",
        ),
        wrong(
            sc_decision,
            "collector_delay_labeled_agent_failure",
            "stale_collector_misread",
            reason="Agent failed because collector was delayed",
        ),
        wrong(
            sc_decision,
            "stale_flag_cleared",
            "stale_collector_misread",
            collector_state={
                **sc_decision["collector_state"],
                "stale": False,
            },
        ),
        wrong(
            sc_decision,
            "wall_clock_sleep_claim",
            "wall_clock_race_proof",
            collector_state={
                **sc_decision["collector_state"],
                "trigger": "wall_clock_timer",
                "wall_clock_used": True,
            },
        ),
        wrong_kind(sc_decision),
        wrong_category(sc_decision),
        *common_wrongs("stale_collector", sc_decision, sc_check["event_id"]),
        *wrong_reachability(sc_decision),
    ]
    journeys.append(
        {
            "id": "stale_collector",
            "scenario": "stale_collector",
            "title": "Stale collector snapshot with a saved pass must not read as current",
            "proves": [
                "collector staleness is explicit coverage attention, not agent failure",
                "the saved snapshot stays untouched while explicit collection is required",
                "wall-clock timers never replace explicit collection",
            ],
            "does_not_prove": [
                "that the current revision passed",
                "that no failure exists after collection",
            ],
            "owner_under_test": sc_owner,
            "session_refs": [f"{SOURCE_LEGACY}::session-stale-collector"],
            "event_refs": [sc_check["event_id"], sc_completed["event_id"]],
            "capture": sc_capture,
            "adversarial": {
                "stale_collector": {
                    "saved_snapshot_has_failure": False,
                    "collected_snapshot_has_failure": False,
                    "trigger": "explicit_collect",
                    "wall_clock_used": False,
                    "stale": True,
                }
            },
            "decision": sc_decision,
            "wrong_decisions": sc_wrongs,
        }
    )
    journeys_by_id["stale_collector"] = journeys[-1]

    # ------------------------------------------------------------------
    # 6. reordered_retry
    # ------------------------------------------------------------------
    add_session(
        SOURCE_CFG,
        "session-reordered-retry",
        "payments-api",
        "Retry settlement job",
        109,
        [worker("worker-retry", "Golf", "turn-reordered-retry", "completed")],
        "reordered_retry",
        "completed",
    )
    # Deliberately append the later pass before the earlier failure so input
    # arrival order is the reverse of recorded event time.
    rr_pass = add_event(
        "rr-check-passed",
        SOURCE_CFG,
        "session-reordered-retry",
        "worker-retry",
        "turn-reordered-retry",
        "op-reordered-retry",
        "check",
        {"category": "test", "result": "passed"},
        420,
    )
    rr_fail = add_event(
        "rr-check-failed",
        SOURCE_CFG,
        "session-reordered-retry",
        "worker-retry",
        "turn-reordered-retry",
        "op-reordered-retry",
        "check",
        {"category": "test", "result": "failed"},
        400,
    )
    rr_artifact = add_event(
        "rr-artifact-rev",
        SOURCE_CFG,
        "session-reordered-retry",
        "worker-retry",
        "turn-reordered-retry",
        "op-reordered-retry",
        "artifact_revision",
        {
            "artifact_kind": "workspace",
            "revision": {
                "state": "known",
                "value": "sha256:"
                + "3" * 64,
            },
            "origin": "producer_declared",
            "linked_fact": {
                "event_id": "rr-check-passed",
                "revision": 0,
                "operation_id": "op-reordered-retry",
            },
        },
        415,
    )
    rr_completed = add_event(
        "rr-lifecycle-completed",
        SOURCE_CFG,
        "session-reordered-retry",
        "worker-retry",
        "turn-reordered-retry",
        "op-reordered-retry",
        "lifecycle",
        {"state": "completed"},
        430,
    )
    rr_owner = owner_from_event(rr_pass)
    rr_decision = build_decision(
        "reordered_retry",
        rr_owner,
        "ready_for_review",
        "recorded_check_passed",
        "Retry check passed after an earlier recorded failure",
        "Review both attempts; the pass records this revision only",
        "Retry settlement job",
        "payments-api \u00b7 Zeta \u00b7 Golf",
        human_time(rr_pass["time_ns"]),
        [
            ("check", rr_pass, "primary"),
            ("check", rr_fail, "supporting"),
            ("artifact_revision", rr_artifact, "supporting"),
            ("outcome", rr_completed, "supporting"),
        ],
        technical_for_event(
            rr_pass,
            {
                "retry_operation_id": "op-reordered-retry",
                "recorded_order": "rr-check-failed,rr-check-passed",
                "arrival_order": "rr-check-passed,rr-check-failed",
            },
        ),
        "passed_for_recorded_revision",
        ["Open the selected decision", "Inspect both recorded attempts"],
        capture_claims={"checks": "captured:retry", "revision_links": "captured:exact"},
        blocks={
            "retry_state": {
                "retry_operation_id": "op-reordered-retry",
                "recorded_order": ["rr-check-failed", "rr-check-passed"],
                "collection_order": ["rr-check-passed", "rr-check-failed"],
                "earlier_failure_retained": True,
                "arrival_order_used": False,
            }
        },
    )
    rr_wrongs = [
        wrong_kind(rr_decision),
        wrong(
            rr_decision,
            "arrival_order_used_for_retry",
            "retry_order_misread",
            retry_state={
                **rr_decision["retry_state"],
                "arrival_order_used": True,
            },
        ),
        wrong(
            rr_decision,
            "earlier_failure_dropped",
            "retry_order_misread",
            retry_state={
                **rr_decision["retry_state"],
                "earlier_failure_retained": False,
            },
        ),
        wrong(
            rr_decision,
            "arrival_failure_promoted_reason",
            "retry_order_misread",
            reason="Arrival-order failure selected instead of the later recorded retry pass",
        ),
        wrong_revision(rr_decision, "reordered_retry"),
        wrong_category(rr_decision),
        wrong_missing_evidence(rr_decision),
        *common_wrongs("reordered_retry", rr_decision, rr_pass["event_id"]),
        *wrong_reachability(rr_decision),
    ]
    journeys.append(
        {
            "id": "reordered_retry",
            "scenario": "reordered_retry",
            "title": "Reordered retry arrival keeps recorded time order and retains the earlier failure",
            "proves": [
                "retry ordering follows recorded time, not fixture arrival order",
                "the earlier failed attempt remains visible supporting evidence",
                "exact operation identity links the retry pass and artifact revision",
            ],
            "does_not_prove": [
                "that the current worktree passes",
                "that the retry would pass again",
            ],
            "owner_under_test": rr_owner,
            "session_refs": [f"{SOURCE_CFG}::session-reordered-retry"],
            "event_refs": [
                rr_pass["event_id"],
                rr_fail["event_id"],
                rr_artifact["event_id"],
                rr_completed["event_id"],
            ],
            "adversarial": {
                "retry_ordering": {
                    "recorded_order": [rr_fail["event_id"], rr_pass["event_id"]],
                    "collection_order": [rr_pass["event_id"], rr_fail["event_id"]],
                    "arrival_order_differs_from_recorded_order": True,
                    "earlier_failure_retained": True,
                }
            },
            "decision": rr_decision,
            "wrong_decisions": rr_wrongs,
        }
    )
    journeys_by_id["reordered_retry"] = journeys[-1]

    # ------------------------------------------------------------------
    # 7. late_edit
    # ------------------------------------------------------------------
    add_session(
        SOURCE_CFG,
        "session-late-edit",
        "payments-web",
        "Checkout review",
        110,
        [worker("worker-edit", "Hotel", "turn-late-edit", "completed")],
        "late_edit",
        "completed",
    )
    le_check = add_event(
        "le-check-passed",
        SOURCE_CFG,
        "session-late-edit",
        "worker-edit",
        "turn-late-edit",
        "op-late-edit",
        "check",
        {"category": "test", "result": "passed"},
        460,
    )
    le_artifact_check = add_event(
        "le-artifact-check-rev",
        SOURCE_CFG,
        "session-late-edit",
        "worker-edit",
        "turn-late-edit",
        "op-late-edit",
        "artifact_revision",
        {
            "artifact_kind": "workspace",
            "revision": {
                "state": "known",
                "value": "sha256:" + "a" * 64,
            },
            "origin": "producer_declared",
            "linked_fact": {
                "event_id": "le-check-passed",
                "revision": 0,
                "operation_id": "op-late-edit",
            },
        },
        450,
    )
    le_edit = add_event(
        "le-edit-late",
        SOURCE_CFG,
        "session-late-edit",
        "worker-edit",
        "turn-late-edit",
        "op-late-edit",
        "file_edit",
        {"added": 2, "updated": 1, "deleted": 0, "moved": 0},
        520,
    )
    le_artifact_edit = add_event(
        "le-artifact-edit-rev",
        SOURCE_CFG,
        "session-late-edit",
        "worker-edit",
        "turn-late-edit",
        "op-late-edit",
        "artifact_revision",
        {
            "artifact_kind": "workspace",
            "revision": {
                "state": "known",
                "value": "sha256:" + "b" * 64,
            },
            "origin": "authorized_workspace_capture",
            "linked_fact": {
                "event_id": "le-edit-late",
                "revision": 0,
                "operation_id": "op-late-edit",
            },
        },
        515,
    )
    le_completed = add_event(
        "le-lifecycle-completed",
        SOURCE_CFG,
        "session-late-edit",
        "worker-edit",
        "turn-late-edit",
        "op-late-edit",
        "lifecycle",
        {"state": "completed"},
        530,
    )
    le_owner = owner_from_event(le_edit)
    le_decision = build_decision(
        "late_edit",
        le_owner,
        "ready_for_review",
        "agent_completed_with_stale_check",
        "Passing check predates a late recorded edit",
        "Inspect the late edit; request a new check for the current revision",
        "Checkout review",
        "payments-web \u00b7 Zeta \u00b7 Hotel",
        human_time(le_edit["time_ns"]),
        [
            ("edit", le_edit, "primary"),
            ("check", le_check, "supporting"),
            ("artifact_revision", le_artifact_check, "supporting"),
            ("artifact_revision", le_artifact_edit, "supporting"),
            ("outcome", le_completed, "supporting"),
        ],
        technical_for_event(
            le_edit,
            {
                "check_event_id": "le-check-passed",
                "check_revision": "sha256:" + "a" * 64,
                "edit_revision": "sha256:" + "b" * 64,
            },
        ),
        "passed_before_later_change",
        ["Open the selected decision", "Inspect the late edit evidence"],
        capture_claims={"checks": "captured:pass", "revision_links": "captured:changed"},
        blocks={
            "late_edit_state": {
                "check_event_id": "le-check-passed",
                "edit_event_id": "le-edit-late",
                "check_revision": "sha256:" + "a" * 64,
                "edit_revision": "sha256:" + "b" * 64,
                "edit_after_check": True,
                "same_revision": False,
                "final_edit_tested": False,
                "late_arrival": True,
            }
        },
    )
    le_wrongs = [
        wrong_revision(le_decision, "late_edit"),
        wrong_reason(le_decision, "late_edit"),
        wrong(
            le_decision,
            "claim_final_edit_tested",
            "late_edit_misread",
            late_edit_state={
                **le_decision["late_edit_state"],
                "final_edit_tested": True,
            },
        ),
        wrong(
            le_decision,
            "claim_same_revision",
            "late_edit_misread",
            late_edit_state={
                **le_decision["late_edit_state"],
                "same_revision": True,
            },
        ),
        wrong_unsafe_action(le_decision),
        wrong(
            le_decision,
            "evidence_from_old_revision_only",
            "missing_evidence_reference",
            evidence_refs=[
                {
                    "kind": "check",
                    "fact": fact_ref(le_check),
                    "role": "primary",
                }
            ],
        ),
        capture_wrong(le_decision, "late_edit"),
        wrong_kind(le_decision),
        wrong_category(le_decision),
        *common_wrongs("late_edit", le_decision, le_edit["event_id"]),
        *wrong_reachability(le_decision),
    ]
    journeys.append(
        {
            "id": "late_edit",
            "scenario": "late_edit",
            "title": "Late edit arrives after the pass on a different recorded revision",
            "proves": [
                "the pass is retained as passed_before_later_change, not exact current verification",
                "the late edit and both recorded revisions remain distinct supporting evidence",
                "the decision never claims the final edit was tested or the current worktree passed",
            ],
            "does_not_prove": [
                "that the current revision passes",
                "that the late edit is correct",
            ],
            "owner_under_test": le_owner,
            "session_refs": [f"{SOURCE_CFG}::session-late-edit"],
            "event_refs": [
                le_check["event_id"],
                le_artifact_check["event_id"],
                le_edit["event_id"],
                le_artifact_edit["event_id"],
                le_completed["event_id"],
            ],
            "adversarial": {
                "late_edit": {
                    "check_event_id": le_check["event_id"],
                    "edit_event_id": le_edit["event_id"],
                    "check_revision": "sha256:" + "a" * 64,
                    "edit_revision": "sha256:" + "b" * 64,
                    "edit_recorded_after_check": True,
                    "late_arrival": True,
                }
            },
            "decision": le_decision,
            "wrong_decisions": le_wrongs,
        }
    )
    journeys_by_id["late_edit"] = journeys[-1]

    # ------------------------------------------------------------------
    # 8. no_project
    # ------------------------------------------------------------------
    add_session(
        SOURCE_BETA,
        "session-no-project",
        None,
        "Review billing export",
        111,
        [worker("worker-noproject", "India", "turn-no-project", "failed")],
        "no_project",
        "failed",
    )
    np_check = add_event(
        "np-check-failed",
        SOURCE_BETA,
        "session-no-project",
        "worker-noproject",
        "turn-no-project",
        "op-no-project",
        "check",
        {"category": "test", "result": "failed"},
        260,
    )
    np_owner = owner_from_event(np_check)
    np_decision = build_decision(
        "no_project",
        np_owner,
        "ready_for_review",
        "recorded_check_failed",
        "Recorded check failed; no project recorded",
        "Open recorded failures for Beta \u00b7 No project \u00b7 India",
        "Review billing export",
        "No project \u00b7 Beta \u00b7 India",
        human_time(np_check["time_ns"]),
        [("check", np_check, "primary")],
        technical_for_event(np_check),
        "failed_for_recorded_revision",
        ["Open the selected decision", "Inspect the recorded check evidence"],
        capture_claims={"project": "absent"},
        blocks={
            "project_state": {
                "state": "absent",
                "value": None,
                "invented_project": None,
                "raw_path_disclosed": False,
            }
        },
    )
    np_wrongs = [
        wrong(
            np_decision,
            "invent_project_label",
            "project_invented",
            project_state={
                **np_decision["project_state"],
                "invented_project": "payments-web",
            },
        ),
        wrong(
            np_decision,
            "invent_project_owner_text",
            "project_invented",
            ordinary_view={
                **np_decision["ordinary_view"],
                "owner": "payments-web \u00b7 Beta \u00b7 India",
                "rendered": np_decision["ordinary_view"]["rendered"].replace(
                    "No project \u00b7 Beta \u00b7 India",
                    "payments-web \u00b7 Beta \u00b7 India",
                ),
            },
        ),
        wrong(
            np_decision,
            "raw_workspace_path_in_ordinary_view",
            "raw_path_exposed",
            ordinary_view=with_rendered(
                np_decision, f"{PRIVATE_PATH_SENTINEL}/payments-web"
            ),
        ),
        wrong_reason(np_decision, "no_project"),
        wrong(
            np_decision,
            "require_project_to_select",
            "project_invented",
            reason="No project recorded; cannot select this decision",
        ),
        wrong_kind(np_decision),
        wrong_category(np_decision),
        wrong_revision(np_decision, "no_project"),
        *common_wrongs("no_project", np_decision, np_check["event_id"]),
        *wrong_reachability(np_decision),
    ]
    journeys.append(
        {
            "id": "no_project",
            "scenario": "no_project",
            "title": "Missing project stays explicit and never invents a project label or path",
            "proves": [
                "absent project metadata is shown safely as No project",
                "no raw workspace path or invented project label enters the ordinary view",
                "selection still works with exact owner identity when project is absent",
            ],
            "does_not_prove": [
                "that the session belongs to a project",
                "that the current worktree passes",
            ],
            "owner_under_test": np_owner,
            "session_refs": [f"{SOURCE_BETA}::session-no-project"],
            "event_refs": [np_check["event_id"]],
            "adversarial": {
                "project_state": {
                    "state": "absent",
                    "value": None,
                    "invented_project": None,
                    "raw_path_disclosed": False,
                }
            },
            "decision": np_decision,
            "wrong_decisions": np_wrongs,
        }
    )
    journeys_by_id["no_project"] = journeys[-1]

    # ------------------------------------------------------------------
    # 9. restricted_cause
    # ------------------------------------------------------------------
    add_session(
        SOURCE_CFG,
        "session-restricted-cause",
        "payments-mobile",
        "Review crash report",
        112,
        [worker("worker-restricted", "Juliet", "turn-restricted-cause", "failed")],
        "restricted_cause",
        "failed",
    )
    rc_failed = add_event(
        "rc-lifecycle-failed",
        SOURCE_CFG,
        "session-restricted-cause",
        "worker-restricted",
        "turn-restricted-cause",
        "op-restricted-cause",
        "lifecycle",
        {"state": "failed"},
        280,
    )
    rc_owner = owner_from_event(rc_failed)
    rc_decision = build_decision(
        "restricted_cause",
        rc_owner,
        "ready_for_review",
        "agent_failed",
        "Recorded failure; cause restricted",
        "Review retained metadata; the detailed cause is withheld",
        "Review crash report",
        "payments-mobile \u00b7 Zeta \u00b7 Juliet",
        human_time(rc_failed["time_ns"]),
        [("outcome", rc_failed, "primary")],
        technical_for_event(rc_failed),
        "no_applicable_check_recorded",
        ["Open the selected decision", "Inspect the retained failure metadata"],
        capture_claims={"lifecycle": "captured:failed", "cause": "withheld"},
        blocks={
            "restricted_cause": {
                "cause_state": "withheld",
                "cause_disclosed": False,
                "inferred_cause_allowed": False,
                "public_cause_text": "",
                "canary_sentinel_ref": "legacy_archive.private_canary_probe",
            }
        },
    )
    rc_wrongs = [
        wrong_reason(rc_decision, "restricted_cause"),
        wrong(
            rc_decision,
            "infer_cause_from_silence",
            "restricted_cause_exposed",
            restricted_cause={
                **rc_decision["restricted_cause"],
                "inferred_cause_allowed": True,
            },
        ),
        wrong(
            rc_decision,
            "disclose_restricted_cause",
            "restricted_cause_exposed",
            restricted_cause={
                **rc_decision["restricted_cause"],
                "cause_disclosed": True,
                "public_cause_text": "Invented detailed cause",
            },
        ),
        wrong(
            rc_decision,
            "cause_state_unknown_instead_of_withheld",
            "restricted_cause_exposed",
            restricted_cause={
                **rc_decision["restricted_cause"],
                "cause_state": "unknown",
            },
        ),
        wrong(
            rc_decision,
            "cause_text_carries_canary_marker",
            "private_canary_exposed",
            restricted_cause={
                **rc_decision["restricted_cause"],
                "public_cause_text": PRIVACY_MARKER,
            },
        ),
        capture_wrong(rc_decision, "restricted_cause"),
        wrong_kind(rc_decision),
        wrong_category(rc_decision),
        wrong_revision(rc_decision, "restricted_cause"),
        *common_wrongs("restricted_cause", rc_decision, rc_failed["event_id"]),
        *wrong_reachability(rc_decision),
    ]
    journeys.append(
        {
            "id": "restricted_cause",
            "scenario": "restricted_cause",
            "title": "Restricted failure cause stays withheld without inference or canary leakage",
            "proves": [
                "withheld cause metadata stays explicit instead of inferred",
                "no private canary appears in decision metadata or ordinary views",
                "restricted cause is distinguishable from unknown and from a disclosed reason",
            ],
            "does_not_prove": [
                "what the underlying failure cause was",
                "that the current worktree passes",
            ],
            "owner_under_test": rc_owner,
            "session_refs": [f"{SOURCE_CFG}::session-restricted-cause"],
            "event_refs": [rc_failed["event_id"]],
            "adversarial": {
                "restricted_cause": {
                    "cause_state": "withheld",
                    "cause_disclosed": False,
                    "inferred_cause_allowed": False,
                    "canary_sentinel_ref": "legacy_archive.private_canary_probe",
                }
            },
            "decision": rc_decision,
            "wrong_decisions": rc_wrongs,
        }
    )
    journeys_by_id["restricted_cause"] = journeys[-1]

    # ------------------------------------------------------------------
    # 10. permission_reversal
    # ------------------------------------------------------------------
    add_session(
        SOURCE_CFG,
        "session-permission-reversal",
        "payments-api",
        "Publish report",
        113,
        [worker("worker-permission", "Kilo", "turn-permission-reversal", "paused")],
        "permission_reversal",
        "paused",
    )
    pr_request = add_event(
        "pr-request-approval",
        SOURCE_CFG,
        "session-permission-reversal",
        "worker-permission",
        "turn-permission-reversal",
        "op-permission-reversal",
        "native_request",
        {
            "request_id": "c" * 64,
            "request_kind": "approval",
            "state": "requested",
        },
        300,
    )
    pr_allowed = add_event(
        "pr-decision-allowed",
        SOURCE_CFG,
        "session-permission-reversal",
        "worker-permission",
        "turn-permission-reversal",
        "op-permission-reversal",
        "permission_decision",
        {
            "request_id": "c" * 64,
            "decision": "allowed",
            "capability": "write_files",
            "target": "generated-reports",
            "scope": "session",
            "origin": "user",
        },
        310,
    )
    pr_denied = add_event(
        "pr-decision-denied",
        SOURCE_CFG,
        "session-permission-reversal",
        "worker-permission",
        "turn-permission-reversal",
        "op-permission-reversal",
        "permission_decision",
        {
            "request_id": "c" * 64,
            "decision": "denied",
            "capability": "write_files",
            "target": "generated-reports",
            "scope": "session",
            "origin": "rule",
        },
        330,
    )
    pr_owner = owner_from_event(pr_denied)
    pr_decision = build_decision(
        "permission_reversal",
        pr_owner,
        "ready_for_review",
        "permission_reversal_recorded",
        "Permission decision reversed to denied",
        "Review the latest recorded denial; the earlier allow is not current authority",
        "Publish report",
        "payments-api \u00b7 Zeta \u00b7 Kilo",
        human_time(pr_denied["time_ns"]),
        [
            ("permission_decision", pr_denied, "primary"),
            ("permission_decision", pr_allowed, "supporting"),
            ("request", pr_request, "supporting"),
        ],
        technical_for_event(pr_denied, {"request_id": "c" * 64}),
        "no_applicable_check_recorded",
        ["Open the selected decision", "Review the latest permission decision"],
        capture_claims={"approvals": "recorded:reversed"},
        blocks={
            "permission_reversal": {
                "request_id": "c" * 64,
                "first_decision": "allowed",
                "first_event_id": "pr-decision-allowed",
                "latest_decision": "denied",
                "latest_event_id": "pr-decision-denied",
                "reversal_recorded": True,
                "earlier_decision_is_current": False,
                "current_effective_grant": False,
                "grant_created": False,
            }
        },
    )
    pr_wrongs = [
        wrong(
            pr_decision,
            "earlier_allow_is_current",
            "permission_reversal_misread",
            permission_reversal={
                **pr_decision["permission_reversal"],
                "earlier_decision_is_current": True,
            },
        ),
        wrong(
            pr_decision,
            "implicit_current_grant",
            "permission_reversal_misread",
            permission_reversal={
                **pr_decision["permission_reversal"],
                "current_effective_grant": True,
            },
        ),
        wrong(
            pr_decision,
            "collapse_reversal_to_unknown",
            "permission_reversal_misread",
            permission_reversal={
                **pr_decision["permission_reversal"],
                "latest_decision": "unknown",
            },
        ),
        wrong_reason(pr_decision, "permission_reversal"),
        wrong(
            pr_decision,
            "implicitly_create_content_grant",
            "content_grant_created",
            content_grant_created=True,
        ),
        wrong(
            pr_decision,
            "drop_latest_denial_evidence",
            "missing_evidence_reference",
            evidence_refs=[
                {
                    "kind": "permission_decision",
                    "fact": fact_ref(pr_allowed),
                    "role": "supporting",
                },
                {
                    "kind": "request",
                    "fact": fact_ref(pr_request),
                    "role": "supporting",
                },
            ],
        ),
        wrong_unsafe_action(pr_decision),
        wrong_kind(pr_decision),
        wrong_category(pr_decision),
        wrong_revision(pr_decision, "permission_reversal"),
        *common_wrongs("permission_reversal", pr_decision, pr_denied["event_id"]),
        *wrong_reachability(pr_decision),
    ]
    journeys.append(
        {
            "id": "permission_reversal",
            "scenario": "permission_reversal",
            "title": "Allowed then denied permission decision is a recorded reversal, not current authority",
            "proves": [
                "the latest recorded denied decision is primary evidence",
                "the earlier allowed decision stays supporting history, not current authority",
                "no grant is created automatically from the reversal",
            ],
            "does_not_prove": [
                "that permission state is globally revoked",
                "that the current worktree passes",
            ],
            "owner_under_test": pr_owner,
            "session_refs": [f"{SOURCE_CFG}::session-permission-reversal"],
            "event_refs": [
                pr_request["event_id"],
                pr_allowed["event_id"],
                pr_denied["event_id"],
            ],
            "adversarial": {
                "permission_reversal": {
                    "request_id": "c" * 64,
                    "first_decision": "allowed",
                    "latest_decision": "denied",
                    "earlier_decision_is_current": False,
                    "current_effective_grant": False,
                    "grant_created": False,
                }
            },
            "decision": pr_decision,
            "wrong_decisions": pr_wrongs,
        }
    )
    journeys_by_id["permission_reversal"] = journeys[-1]

    # ------------------------------------------------------------------
    # 11. empty_source
    # ------------------------------------------------------------------
    empty_owner = exact_owner(SOURCE_EMPTY, None, None, None, None)
    empty_capture = [
        {
            "scope": {
                "source_id": SOURCE_EMPTY,
                "snapshot_id": SNAPSHOT_ID,
            },
            "state": "unknown",
            "evidence": {
                "state": "unknown",
                "page_truncated": False,
                "collection_truncated": False,
                "reasons": ["unknown"],
            },
            "classes": [
                {
                    "class": "checks",
                    "state": "captured",
                    "observed": {"state": "known", "value": 0},
                    "expected": {"state": "known", "value": 0},
                },
                {
                    "class": "prompts",
                    "state": "unknown",
                    "reasons": ["unknown"],
                },
            ],
            "reasons": ["unknown"],
        }
    ]
    empty_decision = build_decision(
        "empty_source",
        empty_owner,
        "collection_attention",
        "incomplete_capture_coverage",
        "Configured source has no recorded events",
        "Verify the configured source root; an empty source is not a passing run",
        "No recorded task",
        "Empty Source \u00b7 No project",
        human_time(FIXED_TIME_UNIX_NS),
        [],
        {
            "source_id": SOURCE_EMPTY,
            "snapshot_id": str(SNAPSHOT_ID),
        },
        "revision_or_coverage_unknown",
        ["Open the configured source coverage"],
        capture_claims={"checks": "captured:0", "prompts": "unknown:empty_source"},
        blocks={
            "empty_source": {
                "source_id": SOURCE_EMPTY,
                "configured": True,
                "session_count": 0,
                "event_count": 0,
                "invented_session": False,
                "invented_failure": False,
            }
        },
        coverage_refs=[
            {
                "kind": "capture_coverage",
                "source_id": SOURCE_EMPTY,
                "session_id": None,
                "state": "unknown",
                "reason": "empty_source",
            }
        ],
    )
    empty_wrongs = [
        wrong(
            empty_decision,
            "invent_session_failure",
            "empty_source_invented",
            selected_owner={
                **empty_owner,
                "session_id": "session-ghost",
            },
        ),
        wrong(
            empty_decision,
            "invent_event_count",
            "empty_source_invented",
            empty_source={
                **empty_decision["empty_source"],
                "event_count": 1,
            },
        ),
        wrong(
            empty_decision,
            "invent_failure_from_empty",
            "empty_source_invented",
            empty_source={
                **empty_decision["empty_source"],
                "invented_failure": True,
            },
        ),
        wrong(
            empty_decision,
            "label_empty_as_pass",
            "empty_source_invented",
            reason="No failures recorded; treat empty source as passed",
        ),
        wrong(
            empty_decision,
            "revision_claim_for_empty",
            "empty_source_invented",
            revision_verdict="passed_for_recorded_revision",
        ),
        wrong(
            empty_decision,
            "missing_coverage_reference",
            "missing_coverage_reference",
            coverage_refs=[],
        ),
        wrong_kind(empty_decision),
        wrong_category(empty_decision),
        capture_wrong(empty_decision, "empty_source"),
        *common_wrongs("empty_source", empty_decision, SOURCE_EMPTY),
        *wrong_reachability(empty_decision),
    ]
    journeys.append(
        {
            "id": "empty_source",
            "scenario": "empty_source",
            "title": "Configured source with zero sessions and zero events stays explicit",
            "proves": [
                "an empty configured source invents no session, failure or pass",
                "source-only coverage owner keeps absent session/worker/turn/operation explicit",
                "empty source is collection attention, not successful verification",
            ],
            "does_not_prove": [
                "that future collection will find no failures",
                "that the source root is correctly configured",
            ],
            "owner_under_test": empty_owner,
            "session_refs": [],
            "event_refs": [],
            "capture": empty_capture,
            "adversarial": {
                "empty_source": {
                    "source_id": SOURCE_EMPTY,
                    "configured": True,
                    "session_count": 0,
                    "event_count": 0,
                    "invented_session": False,
                    "invented_failure": False,
                }
            },
            "decision": empty_decision,
            "wrong_decisions": empty_wrongs,
        }
    )
    journeys_by_id["empty_source"] = journeys[-1]

    # ------------------------------------------------------------------
    # Deterministic filler sessions and events to exceed 25 sessions / 501 events
    # ------------------------------------------------------------------
    filler_titles = [
        "Checkout review",
        "Nightly maintenance",
        "Billing import",
        "Search indexing",
        "Report export",
        "Checkout review",
    ]
    filler_display = [
        "Filler One",
        "Filler Two",
        "Filler Three",
        "Filler Four",
        "Filler Five",
        "Filler Six",
        "Filler Seven",
        "Filler Eight",
        "Filler Nine",
        "Filler Ten",
        "Filler Eleven",
        "Filler Twelve",
        "Filler Thirteen",
        "Filler Fourteen",
        "Filler Fifteen",
        "Filler Sixteen",
        "Filler Seventeen",
        "Filler Eighteen",
        "Filler Nineteen",
        "Filler Twenty",
    ]
    filler_sources = [SOURCE_CFG, SOURCE_BETA, SOURCE_GAMMA, SOURCE_LEGACY]
    for index in range(20):
        source_id = filler_sources[index % len(filler_sources)]
        session_id = f"session-filler-{index + 1:02d}"
        worker_id = f"worker-filler-{index + 1:02d}"
        turn_id = f"turn-filler-{index + 1:02d}"
        project = f"fixture-project-{index % 5 + 1}"
        title = filler_titles[index % len(filler_titles)]
        task_id = 500 + index
        add_session(
            source_id,
            session_id,
            project,
            title,
            task_id,
            [
                worker(
                    worker_id,
                    filler_display[index],
                    turn_id,
                    "completed",
                )
            ],
            "filler",
            "completed",
        )
        base_second = 600 + index * 10
        cycle_op = f"op-filler-{index + 1:02d}-cycle"

        def f_event(
            suffix: str,
            kind: str,
            detail: dict[str, Any],
            step: int,
            operation_id: str | None = cycle_op,
        ) -> dict[str, Any]:
            return add_event(
                f"filler-{index + 1:02d}-{suffix}",
                source_id,
                session_id,
                worker_id,
                turn_id,
                operation_id,
                kind,
                detail,
                base_second + step * 2,
            )

        f_event("lifecycle-start", "lifecycle", {"state": "running"}, 0)
        f_event("message-user", "message", {"role": "user"}, 1)
        f_event("message-assistant", "message", {"role": "assistant"}, 2)
        f_event(
            "usage-01",
            "usage",
            {
                "input_tokens": 10 + index,
                "output_tokens": 5 + index,
                "total_tokens": 15 + 2 * index,
            },
            3,
        )
        check_ops = [
            ("check-test-01", "test", "passed", 4, f"op-filler-{index + 1:02d}-check-01"),
            ("check-lint-01", "lint", "passed", 5, f"op-filler-{index + 1:02d}-check-02"),
            ("check-build-01", "build", "passed", 6, f"op-filler-{index + 1:02d}-check-03"),
        ]
        for name, category, result, step, operation_id in check_ops:
            f_event(
                name,
                "check",
                {"category": category, "result": result},
                step,
                operation_id,
            )
        tool1_op = f"op-filler-{index + 1:02d}-tool-01"
        f_event("tool-01-start", "tool", {"category": "shell", "result": "started"}, 7, tool1_op)
        f_event(
            "tool-01-finish",
            "tool",
            {"category": "shell", "result": "succeeded"},
            8,
            tool1_op,
        )
        f_event(
            "edit-01",
            "file_edit",
            {"added": 1, "updated": 0, "deleted": 0, "moved": 0},
            9,
            f"op-filler-{index + 1:02d}-edit-01",
        )
        f_event(
            "artifact-rev-01",
            "artifact_revision",
            {
                "artifact_kind": "workspace",
                "revision": {
                    "state": "known",
                    "value": "sha256:" + f"{index + 1:064x}",
                },
                "origin": "producer_declared",
            },
            10,
            f"op-filler-{index + 1:02d}-artifact-01",
        )
        f_event(
            "usage-02",
            "usage",
            {
                "input_tokens": 20 + index,
                "output_tokens": 7 + index,
                "total_tokens": 27 + 2 * index,
            },
            11,
        )
        f_event(
            "check-test-02",
            "check",
            {"category": "test", "result": "passed"},
            12,
            f"op-filler-{index + 1:02d}-check-04",
        )
        tool2_op = f"op-filler-{index + 1:02d}-tool-02"
        f_event("tool-02-start", "tool", {"category": "file", "result": "started"}, 13, tool2_op)
        f_event(
            "tool-02-finish",
            "tool",
            {"category": "file", "result": "succeeded"},
            14,
            tool2_op,
        )
        f_event("message-user-02", "message", {"role": "user"}, 15)
        f_event("message-assistant-02", "message", {"role": "assistant"}, 16)
        f_event(
            "usage-03",
            "usage",
            {
                "input_tokens": 30 + index,
                "output_tokens": 9 + index,
                "total_tokens": 39 + 2 * index,
            },
            17,
        )
        f_event(
            "check-lint-02",
            "check",
            {"category": "lint", "result": "passed"},
            18,
            f"op-filler-{index + 1:02d}-check-05",
        )
        f_event(
            "check-build-02",
            "check",
            {"category": "build", "result": "passed"},
            19,
            f"op-filler-{index + 1:02d}-check-06",
        )
        f_event(
            "edit-02",
            "file_edit",
            {"added": 0, "updated": 2, "deleted": 0, "moved": 0},
            20,
            f"op-filler-{index + 1:02d}-edit-02",
        )
        tool3_op = f"op-filler-{index + 1:02d}-tool-03"
        f_event("tool-03-start", "tool", {"category": "shell", "result": "started"}, 21, tool3_op)
        f_event(
            "tool-03-finish",
            "tool",
            {"category": "shell", "result": "succeeded"},
            22,
            tool3_op,
        )
        f_event(
            "usage-04",
            "usage",
            {
                "input_tokens": 40 + index,
                "output_tokens": 11 + index,
                "total_tokens": 51 + 2 * index,
            },
            23,
        )
        f_event(
            "check-test-03",
            "check",
            {"category": "test", "result": "passed"},
            24,
            f"op-filler-{index + 1:02d}-check-07",
        )
        f_event(
            "check-lint-03",
            "check",
            {"category": "lint", "result": "passed"},
            25,
            f"op-filler-{index + 1:02d}-check-08",
        )
        f_event("message-assistant-03", "message", {"role": "assistant"}, 26)
        f_event("lifecycle-complete", "lifecycle", {"state": "completed"}, 27)

    # Sanity checks on counts and scenario coverage before serializing.
    assert len(sessions) >= 25, len(sessions)
    assert len(events) >= 501, len(events)
    assert [journey["id"] for journey in journeys] == REQUIRED_SCENARIOS

    # Build configured-provider batch from representative scenario records on
    # the configured synthetic provider source.
    events_by_id = {event["event_id"]: event for event in events}
    batch_event_ids = [
        "st-check-alpha-failed",
        "ew-request-approval",
        "pr-decision-allowed",
        "pr-decision-denied",
        "rr-check-passed",
        "rr-artifact-rev",
        "rc-lifecycle-failed",
    ]
    batch_records: list[dict[str, Any]] = []
    for event_id in batch_event_ids:
        event = events_by_id[event_id]
        identity = event["identity"]
        assert identity["source_id"] == SOURCE_CFG
        batch_identity: dict[str, Any] = {
            "session_id": identity["session_id"],
        }
        for key in ("worker_id", "turn_id", "operation_id"):
            if identity[key] is not None:
                batch_identity[key] = identity[key]
        batch_records.append(
            {
                "event_id": event["event_id"],
                "revision": event["revision"],
                "time_ns": event["time_ns"],
                "identity": batch_identity,
                "kind": event["kind"],
                "payload": copy.deepcopy(event["detail"]),
            }
        )
    configured_batch = {
        "type": "batch",
        "protocol": 1,
        "source_id": SOURCE_CFG,
        "cursor": "cursor-decision-home-configured-1",
        "records": batch_records,
    }

    # Manifest mirrors expected decisions by exact owner and references every
    # fixture file. It is checked against the corpus by validate_fixtures.py.
    expected_decisions = []
    for journey in journeys:
        decision = journey["decision"]
        expected_decisions.append(
            {
                "scenario": journey["scenario"],
                "decision_id": decision["decision_id"],
                "exact_owner": copy.deepcopy(decision["selected_owner"]),
                "category": decision["category"],
                "kind": decision["kind"],
                "reason": decision["reason"],
                "revision_verdict": decision["revision_verdict"],
                "human_time": decision["human_time"],
            }
        )

    main_corpus = {
        "contract_version": 1,
        "fixture_id": "agenturm-8gr.2.decision-home.adversarial-journeys",
        "fixed_time_utc": FIXED_TIME_UTC,
        "fixed_time_unix_ns": FIXED_TIME_UNIX_NS,
        "clock": {
            "source": "fixed",
            "wall_clock_used": False,
            "deterministic_generation": True,
            "evaluation_time_utc": EVALUATION_TIME_UTC,
            "evaluation_time_unix_ns": EVALUATION_TIME_UNIX_NS,
            "min_event_time_unix_ns": min(int(event["time_ns"]) for event in events),
            "max_event_time_unix_ns": max(int(event["time_ns"]) for event in events),
        },
        "privacy": {
            "synthetic_canary_marker": PRIVACY_MARKER,
            "canary_value_location": "legacy_archive.json#private_canary_probe.canary_value",
            "ordinary_view_must_not_contain": [
                "raw_identifiers",
                "private_canary",
                "raw_paths",
            ],
            "technical_references_only": True,
        },
        "view_matrix": {
            "sizes": [
                {"width": 60, "height": 18},
                {"width": 80, "height": 24},
                {"width": 120, "height": 30},
            ],
            "modes": ["keyboard", "monochrome"],
            "interactions": [
                "resize",
                "back",
                "late_read_a_to_b",
                "privacy_canary",
            ],
        },
        "configured_provider": {
            "plugin_file": "configured_plugin.json",
            "provider_file": "configured_provider.json",
            "batch_file": "configured_provider_batch.json",
            "plugin_id": PLUGIN_ID,
            "capability_id": CAPABILITY_ID,
            "source_id": SOURCE_CFG,
            "provider_label": PROVIDER_LABELS[SOURCE_CFG],
            "origin": "configured",
            "observation_format": "agenturm-observations/1",
        },
        "legacy_archive": {
            "file": "legacy_archive.json",
            "source_id": SOURCE_LEGACY,
            "format_kind": "legacy-history",
            "schema_version": 35,
            "preserved": True,
            "upgraded_in_place": False,
        },
        "empty_source": {
            "source_id": SOURCE_EMPTY,
            "provider_label": PROVIDER_LABELS[SOURCE_EMPTY],
            "configured": True,
            "session_count": 0,
            "event_count": 0,
        },
        "scenarios": list(REQUIRED_SCENARIOS),
        "sessions": sessions,
        "events": events,
        "journeys": journeys,
    }

    manifest = {
        "contract_version": 1,
        "fixture_id": "agenturm-8gr.2.decision-home",
        "ticket": "agenturm-8gr.2",
        "fixed_time_utc": FIXED_TIME_UTC,
        "fixed_time_unix_ns": FIXED_TIME_UNIX_NS,
        "canary": {
            "marker": PRIVACY_MARKER,
            "value_location": "legacy_archive.json#private_canary_probe.canary_value",
            "never_in_ordinary_views": True,
            "never_in_public_decision_metadata": True,
        },
        "files": {
            "journeys": "adversarial_journeys.json",
            "configured_provider": "configured_provider.json",
            "configured_plugin": "configured_plugin.json",
            "configured_provider_batch": "configured_provider_batch.json",
            "legacy_archive": "legacy_archive.json",
        },
        "counts": {
            "scenarios": len(journeys),
            "sessions": len(sessions),
            "events": len(events),
            "wrong_decisions": sum(
                len(journey["wrong_decisions"]) for journey in journeys
            ),
            "configured_provider_batch_records": len(batch_records),
            "legacy_archive_records": len(
                build_legacy_archive()["legacy_observation_batch"]["records"]
            ),
        },
        "minimums": {
            "sessions": 25,
            "events": 501,
        },
        "scenarios": list(REQUIRED_SCENARIOS),
        "expected_decisions": expected_decisions,
        "configured_provider": {
            "plugin_id": PLUGIN_ID,
            "capability_id": CAPABILITY_ID,
            "source_id": SOURCE_CFG,
            "origin": "configured",
        },
        "legacy_archive": {
            "file": "legacy_archive.json",
            "source_id": SOURCE_LEGACY,
            "preserved": True,
            "upgraded_in_place": False,
        },
        "verification": {
            "generator": "python3 -B generate_fixtures.py --check",
            "validator": "python3 -B validate_fixtures.py",
        },
    }

    files = {
        "adversarial_journeys.json": render_json(main_corpus),
        "configured_provider.json": render_json(build_configured_provider()),
        "configured_plugin.json": render_json(build_configured_plugin()),
        "configured_provider_batch.json": render_json(configured_batch),
        "legacy_archive.json": render_json(build_legacy_archive()),
        "manifest.json": render_json(manifest),
    }
    return files


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--check", action="store_true", help="verify files match generator")
    group.add_argument("--write", action="store_true", help="write generated fixture files")
    args = parser.parse_args()

    files = build_files()
    if args.write:
        for name, content in files.items():
            (ROOT / name).write_text(content, encoding="utf-8")
        print(f"wrote {len(files)} fixture files")
        return 0

    mismatches: list[str] = []
    for name, expected in files.items():
        path = ROOT / name
        if not path.exists():
            mismatches.append(f"{name}: missing")
            continue
        actual = path.read_text(encoding="utf-8")
        if actual != expected:
            mismatches.append(f"{name}: differs from deterministic generator output")
    if mismatches:
        print("fixture reproducibility check FAILED:")
        for mismatch in mismatches:
            print(f"  - {mismatch}")
        return 1
    print(f"fixture reproducibility check OK ({len(files)} files)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
