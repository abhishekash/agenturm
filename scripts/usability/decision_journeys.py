#!/usr/bin/env python3
"""Deterministic synthetic acceptance stories for core decision journeys.

The fixture corpus lives at
`crates/test-support/fixtures/decision_journeys/journeys.json` and contains
synthetic metadata and deliberately incorrect decisions only. This runner
validates that corpus, then builds disposable synthetic archives through the
configured adapter path and exercises the cockpit/CLI where the base UI already
exposes the journey. Journeys that need the opt-in review inbox or native
re-route wiring remain fixture-level checks and are named as such in the
handoff for ER-09/ER-05.

No real archive, native transcript, network, or wall-clock sleep is used.
"""

import argparse
import copy
import json
import re
import shutil
import sqlite3
import sys
import tempfile
from contextlib import closing, contextmanager
from datetime import UTC, datetime, timedelta
from pathlib import Path

from audit import require, terminal
from fixture import CANARY, Fixture, configured_harnesses

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "crates/test-support/fixtures/decision_journeys/journeys.json"
PRIVACY_MARKER = "__PRIVACY_CANARY__"
SIZES = [(60, 18), (80, 24), (120, 30)]
MONOCHROME_SIZE = (80, 24)
ALPHA = "harness.pi.journey-alpha"
BETA = "harness.claude.journey-beta"
GAMMA = "harness.codex.journey-gamma"
SHARED_SESSION = "session-shared-7c1e"
WORKER_SESSION = "session-worker-3c2f"
REVIEW_SESSION = "session-review-5e7b"
EXACT_SESSION = "session-exact-2d9c"
PARENT_SESSION = "session-parent-6f3a"
METADATA_SESSION = "session-metadata-4c8e"
DELAYED_SESSION = "session-delayed-7d2a"
LATE_A_SESSION = "session-late-a"
LATE_B_SESSION = "session-late-b"
HUMAN_TIME = re.compile(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d")

REQUIRED_JOURNEYS = [
    "same_title_three_sources",
    "worker_turn_reuse",
    "many_newer_non_failures",
    "fail_pass_later_edit",
    "exact_same_revision_pass",
    "completed_parent_failed_worker",
    "permission_denied",
    "metadata_only",
    "delayed_collector",
    "vanished_native_target",
    "late_read_a_to_b",
]
FORBIDDEN_KEYS = {"prompt", "command", "payload", "content", "diff", "stdout", "stderr", "path"}
LEAD_ORDER = ["task", "owner", "reason", "safe_next_action", "human_time"]


def load_fixture():
    return json.loads(FIXTURES.read_text(encoding="utf-8"))


def fixture_journey(fixture, identifier):
    for entry in fixture["journeys"]:
        if entry["id"] == identifier:
            return entry
    raise ValueError(f"missing decision journey {identifier}")


def private_free(text):
    require(CANARY not in text, "private fixture canary escaped its source")
    require(PRIVACY_MARKER not in text, "privacy marker escaped its fixture control")
    return text


def expect_rejected(label, check):
    try:
        check()
    except ValueError:
        return
    raise ValueError(f"deliberately incorrect control was accepted: {label}")


def owner_scope(owner):
    return (
        owner["source_id"],
        owner["session_id"],
        owner.get("worker_id"),
        owner.get("turn_id"),
    )


def fact_scope(fact):
    return (
        fact["source_id"],
        fact.get("session_id"),
        fact.get("worker_id"),
        fact.get("turn_id"),
    )


def accept_decision(journey, candidate):
    """Python mirror of the fixture acceptance oracle (same rejection codes)."""
    expected = journey["decision"]
    scenario = journey["scenario"]
    if candidate["selected_owner"] != expected["selected_owner"]:
        if scenario == "completed_parent_failed_worker":
            return "hidden_worker_failure"
        if scenario == "many_newer_non_failures":
            return "missed_retained_failure"
        return "wrong_owner"
    if candidate["category"] != expected["category"]:
        return "wrong_category"
    if candidate["reason"] != expected["reason"]:
        return {
            "completed_parent_failed_worker": "hidden_worker_failure",
            "many_newer_non_failures": "missed_retained_failure",
            "permission_denied": "permission_collapsed_or_bypassed",
            "metadata_only": "metadata_only_erased",
            "delayed_collector": "delayed_collector_misread",
        }.get(scenario, "wrong_reason")
    if candidate["safe_next_action"] != expected["safe_next_action"]:
        return "unsafe_next_action"
    ordinary = candidate["ordinary_view"]
    if ordinary["lead_order"] != LEAD_ORDER:
        return "ordinary_lead_order"
    if (
        candidate["human_time"] != ordinary["human_time"]
        or not re.fullmatch(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d", candidate["human_time"])
    ):
        return "missing_human_time"
    if candidate["human_time"] != expected["human_time"]:
        return "wrong_human_time"
    rendered = ordinary["rendered"]
    for value in [
        ordinary["task"],
        ordinary["owner"],
        ordinary["reason"],
        ordinary["safe_next_action"],
        ordinary["human_time"],
    ]:
        if not value or value not in rendered:
            return "missing_ordinary_context"
    for value in candidate["technical_references"].values():
        if len(value) >= 4 and value in rendered:
            return "raw_id_exposed"
    if "canary" in rendered.lower() or "fixture-payload-not-for-display" in rendered:
        return "private_canary_exposed"
    if candidate["technical_references"] != expected["technical_references"]:
        if any(key not in candidate["technical_references"] for key in expected["technical_references"]):
            return "technical_reference_missing"
        return "technical_reference_mismatch"
    if candidate["evidence_refs"] != expected["evidence_refs"]:
        scope = owner_scope(expected["selected_owner"])
        refs = candidate["evidence_refs"]
        if any(fact_scope(ref["fact"]) != scope for ref in refs):
            return "evidence_scope_mismatch"
        if len(refs) < len(expected["evidence_refs"]):
            return "missing_evidence_reference"
        return "evidence_mismatch"
    if candidate["revision_verdict"] != expected["revision_verdict"]:
        return {
            "fail_pass_later_edit": "stale_pass_promoted",
            "exact_same_revision_pass": "revision_truth_mismatch",
        }.get(scenario, "wrong_revision_verdict")
    if candidate.get("current_worktree_verified", False):
        return "current_worktree_overclaim"
    if candidate.get("content_grant_created", False):
        return "content_grant_created"
    if candidate.get("capture_claims", {}) != expected.get("capture_claims", {}):
        return {
            "metadata_only": "metadata_only_erased",
            "permission_denied": "permission_collapsed_or_bypassed",
        }.get(scenario, "capture_state_mismatch")
    expected_route = expected.get("native_route")
    if expected_route is not None and candidate.get("native_route") != expected_route:
        route = candidate.get("native_route")
        if route is None:
            return "wrong_native_route_state"
        if route["guessed_target"]:
            return "guessed_native_target"
        if route["auto_executed"]:
            return "unsafe_native_execution"
        return "wrong_native_route_state"
    expected_collector = expected.get("collector_state")
    if expected_collector is not None and candidate.get("collector_state") != expected_collector:
        collector = candidate.get("collector_state")
        if collector is not None and (
            collector["wall_clock_used"] or collector["trigger"] != "explicit_collect"
        ):
            return "wall_clock_race_proof"
        return "delayed_collector_misread"
    expected_late = expected.get("late_read")
    if expected_late is not None:
        late = candidate.get("late_read")
        if late is None:
            return "late_read_missing"
        if late["response_owner"] != expected["selected_owner"]:
            return "late_read_wrong_owner"
        if not late["late_response_dropped"]:
            return "stale_evidence_under_new_owner"
        if (
            late["back_restores_owner"] != expected_late["back_restores_owner"]
            or not late["back_restores_filters"]
            or not late["back_restores_scroll"]
        ):
            return "back_context_lost"
        if late != expected_late:
            return "late_read_state_mismatch"
    reachability = candidate["reachability"]
    if (
        reachability["actions"] == 0
        or not reachability["steps"]
        or reachability["actions"] != len(reachability["steps"])
    ):
        return "missing_reachability"
    if reachability["actions"] > 2:
        return "action_budget_exceeded"
    if reachability["uses_raw_id"]:
        return "raw_id_required"
    return None


def scan_fixture_privacy(value):
    if isinstance(value, dict):
        for key, nested in value.items():
            require(key not in FORBIDDEN_KEYS, f"fixture metadata has forbidden key {key}")
            scan_fixture_privacy(nested)
    elif isinstance(value, list):
        for nested in value:
            scan_fixture_privacy(nested)
    elif isinstance(value, str):
        require("fixture-payload-not-for-display" not in value, "fixture metadata contains the private canary")


def validate_fixture_corpus(fixture):
    require(fixture["contract_version"] == 1, "wrong decision fixture contract version")
    require(fixture["fixed_time_utc"] == "2026-12-30T09:00:00.000Z", "fixture clock is not fixed")
    require(fixture["fixed_time_unix_ns"] == 1_798_621_200_000_000_000, "fixture ns clock is not fixed")
    require(
        fixture["privacy"]["synthetic_canary_marker"] == PRIVACY_MARKER,
        "fixture privacy marker changed",
    )
    require(fixture["privacy"]["technical_references_only"] is True, "technical reference boundary missing")
    sizes = [(size["width"], size["height"]) for size in fixture["view_matrix"]["sizes"]]
    require(sizes == SIZES, f"fixture sizes drifted: {sizes}")
    require(fixture["view_matrix"]["modes"] == ["keyboard", "monochrome"], "fixture modes drifted")
    for interaction in ("resize", "back", "late_read_a_to_b", "privacy_canary"):
        require(interaction in fixture["view_matrix"]["interactions"], f"missing interaction {interaction}")
    scan_fixture_privacy(fixture)
    ids = [entry["id"] for entry in fixture["journeys"]]
    require(sorted(ids) == sorted(REQUIRED_JOURNEYS), f"journey set drifted: {ids}")
    wrong_count = 0
    for entry in fixture["journeys"]:
        require(entry["proves"] and entry["does_not_prove"], f"{entry['id']} lacks semantics lists")
        decision = entry["decision"]
        require(decision["current_worktree_verified"] is False, f"{entry['id']} claims current worktree")
        rendered = decision["ordinary_view"]["rendered"]
        require("canary" not in rendered.lower(), f"{entry['id']} correct view carries canary")
        require(PRIVACY_MARKER not in rendered, f"{entry['id']} correct view carries privacy marker")
        require(accept_decision(entry, decision) is None, f"{entry['id']} correct decision rejected")
        require(entry["wrong_decisions"], f"{entry['id']} has no deliberately incorrect decision")
        for wrong in entry["wrong_decisions"]:
            mutated = copy.deepcopy(decision)
            for key, value in wrong["overrides"].items():
                mutated[key] = value
            require(mutated != decision, f"{entry['id']} wrong control {wrong['id']} changed nothing")
            actual = accept_decision(entry, mutated)
            require(
                actual == wrong["expected_rejection"],
                f"{entry['id']} wrong control {wrong['id']} returned {actual!r}, expected {wrong['expected_rejection']!r}",
            )
            wrong_count += 1
    return wrong_count


def verify_private_free_screen(screen):
    private_free(screen)


def verify_ordinary_screen(screen, decision):
    text = private_free(screen)
    for value in [
        decision["ordinary_view"]["task"],
        decision["ordinary_view"]["owner"],
        decision["ordinary_view"]["reason"],
        decision["ordinary_view"]["safe_next_action"],
    ]:
        require(value in text, f"ordinary view lacks {value!r}:\n{text}")
    require(HUMAN_TIME.search(text), f"ordinary view lacks human time:\n{text}")
    for value in decision["technical_references"].values():
        if len(value) >= 4:
            require(value not in text, f"ordinary view exposed raw reference {value!r}:\n{text}")


def verify_late_read_screen(screen, forbidden):
    text = private_free(screen)
    for term in forbidden:
        require(term not in text, f"stale previous-owner evidence {term!r} remained visible:\n{text}")


def run_failing_controls(fixture):
    same = fixture_journey(fixture, "same_title_three_sources")
    decision = same["decision"]
    good_screen = decision["ordinary_view"]["rendered"]
    verify_ordinary_screen(good_screen, decision)
    expect_rejected("private canary", lambda: verify_private_free_screen(f"{good_screen} {CANARY}"))
    expect_rejected(
        "raw id in ordinary view",
        lambda: verify_ordinary_screen(
            f"{good_screen}\n{decision['technical_references']['session_id']}", decision
        ),
    )
    expect_rejected(
        "missing human time",
        lambda: verify_ordinary_screen(good_screen.replace(decision["human_time"], ""), decision),
    )
    expect_rejected(
        "stale A evidence under B",
        lambda: verify_late_read_screen("Release notes · Checkout review · Check failed", ("Check failed",)),
    )
    leaked_decision = copy.deepcopy(decision)
    leaked_decision["ordinary_view"]["rendered"] += f" {PRIVACY_MARKER}"
    require(
        accept_decision(same, leaked_decision) == "private_canary_exposed",
        "fixture oracle did not reject an injected privacy marker",
    )
    stale_b = copy.deepcopy(fixture_journey(fixture, "late_read_a_to_b")["decision"])
    stale_b["late_read"]["response_owner"] = stale_b["late_read"]["late_response_for"]
    require(
        accept_decision(fixture_journey(fixture, "late_read_a_to_b"), stale_b) == "late_read_wrong_owner",
        "fixture oracle did not reject a late A response under B",
    )
    return 6


@contextmanager
def cockpit(fixture, size, *, monochrome=False, verify_exit=False, evidence_inbox=False):
    with terminal(
        fixture, *size, monochrome=monochrome, evidence_inbox=evidence_inbox, classic=True
    ) as send:
        def key(value):
            send("key", key=value)
            if value == "\x1b":
                private_free(send("wait", present=[], absent=[]))

        def wait(*present, absent=()):
            return private_free(send("wait", present=present, absent=absent))

        def resize(width, height):
            send("resize", width=width, height=height)

        yield key, wait, resize
        if verify_exit:
            send("wait-exit")


def fixed_base(fixture):
    raw = fixture["fixed_time_utc"].replace("Z", "+00:00")
    return datetime.fromisoformat(raw)


def stamp(base, offset):
    return (base + timedelta(seconds=offset)).isoformat(timespec="milliseconds").replace("+00:00", "Z")


def pi_message(base, offset, event, role, **data):
    return {
        "type": "message",
        "id": event,
        "timestamp": stamp(base, offset),
        "message": {"role": role, **data},
    }


def claude_message(base, session, offset, event, role, *, agent=None, **data):
    row = {
        "type": role,
        "sessionId": session,
        "uuid": event,
        "timestamp": stamp(base, offset),
        "message": {"role": role, **data},
    }
    if agent is not None:
        row["agentId"] = agent
    return row


def add_task(fixture, title, source, session, project):
    workspace = fixture.home / project
    workspace.mkdir()
    task = str(fixture.data("task", "add", "--title", title, "--workspace", workspace)["id"])
    fixture.cli("task", "link", task, "--source-id", source, "--session-id", session)
    return task


def failure_page(fixture, source, session, *options):
    rows = [
        json.loads(line)
        for line in private_free(
            fixture.cli(
                "investigate", "failures", "--source-id", source, "--session-id", session, *options
            )
        ).splitlines()
    ]
    coverage = rows.pop()
    require(coverage["type"] == "coverage" and coverage["matched"] == len(rows), "wrong failure coverage")
    return rows, coverage


def assert_grants_empty(fixture, *paths):
    for path in paths or (fixture.db,):
        with closing(sqlite3.connect(path)) as database:
            grants = database.execute("SELECT COUNT(*) FROM agenturm_content_grants").fetchone()[0]
        require(grants == 0, f"story created a content grant in {path.name}")


def assert_human_time(screen, label):
    require(HUMAN_TIME.search(screen), f"{label}: ordinary view lacks human time:\n{screen}")


def assert_clock_time(screen, label):
    compact = "".join(screen.split())
    require(
        re.search(r"\d\d:\d\d:\d\d", compact),
        f"{label}: ordinary view lacks human-readable time:\n{screen}",
    )


def assert_no_private_ids(screen, entry, extra=()):
    text = private_free(screen)
    compact = "".join(text.split())
    values = list(entry["decision"]["technical_references"].values()) + list(extra)
    for value in values:
        if len(value) >= 4 and (value in text or value in compact):
            raise ValueError(f"{entry['id']}: raw reference {value!r} escaped technical references:\n{text}")


def assert_reference(screen, label, value):
    lines = screen.splitlines()
    expected = f"{label}  {value}"
    for index, row in enumerate(lines):
        if row.strip().startswith(label + "  "):
            reference = [row.strip()]
            if label == "Event":
                for continuation in lines[index + 1:]:
                    stripped = continuation.strip()
                    if stripped.startswith(("Revision  ", "Snapshot  ", "Observed", "Result  ")):
                        break
                    reference.append(stripped)
            if "".join(reference) == expected:
                return
    raise ValueError(f"{label} does not show the expected exact value {value!r}:\n{screen}")


def build_same_title_archive(root, binaries, fixture):
    base = fixed_base(fixture)
    f = Fixture(root, binaries)
    pi_rows = [
        {"type": "session", "id": SHARED_SESSION, "timestamp": stamp(base, 0)},
        pi_message(base, 60, "request-alpha", "user", content=CANARY),
        pi_message(
            base,
            120,
            "check-alpha-failed",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        pi_message(
            base,
            130,
            "completed-alpha",
            "assistant",
            stopReason="stop",
            content=[{"type": "text", "text": "Synthetic outcome"}],
        ),
    ]
    claude_rows = [
        claude_message(base, SHARED_SESSION, 30, "request-beta", "user", content=CANARY),
        claude_message(
            base,
            SHARED_SESSION,
            90,
            "check-beta-passed",
            "assistant",
            stop_reason="end_turn",
            content=[{"type": "text", "text": "Synthetic done"}],
        ),
    ]
    codex_rows = [
        {"type": "session_meta", "payload": {"id": SHARED_SESSION}},
        {
            "type": "event_msg",
            "timestamp": stamp(base, 40),
            "payload": {"type": "task_started", "turn_id": "turn-shared-9f02"},
        },
        {
            "type": "event_msg",
            "timestamp": stamp(base, 60),
            "payload": {"type": "task_complete", "turn_id": "turn-shared-9f02"},
        },
    ]
    config = configured_harnesses(
        f,
        [
            ("pi", "same-alpha", ALPHA, pi_rows),
            ("claude", "same-beta", BETA, claude_rows),
            ("codex", "same-gamma", GAMMA, codex_rows),
        ],
    )
    f.cli("collect", "--config", config)
    add_task(f, "Checkout review", ALPHA, SHARED_SESSION, "payments-web")
    add_task(f, "Checkout review", BETA, SHARED_SESSION, "payments-api")
    add_task(f, "Release notes", GAMMA, SHARED_SESSION, "payments-mobile")
    return f


def story_same_title_three_sources(root, binaries, fixture, entry):
    f = build_same_title_archive(root, binaries, fixture)
    for source in (ALPHA, BETA, GAMMA):
        rows = json.loads(
            private_free(
                f.cli("query", "--harness-id", source, "--session-id", SHARED_SESSION, "--limit", "20")
            )
        )["observations"]
        require(
            rows
            and all(
                row["harness_id"] == source
                and row["identity"]["session_id"] == SHARED_SESSION
                for row in rows
            ),
            f"{source} lost the shared native session scope",
        )
    tasks = f.data("task", "list", "--search", "Checkout review", "--all", "--limit", "10")["items"]
    require(
        len(tasks) == 2
        and {
            (task["anchor"]["source_id"], Path(task["workspace_directory"]).name) for task in tasks
        }
        == {(ALPHA, "payments-web"), (BETA, "payments-api")},
        "same-title tasks lost exact native owners",
    )
    alpha_failures, coverage = failure_page(f, ALPHA, SHARED_SESSION)
    require(
        {(row["kind"], row["reported_result"]) for row in alpha_failures}
        == {("check", "failed"), ("tool", "failed")}
        and coverage["scope_exhausted"],
        "the intended Pi failure was not exact",
    )
    for source in (BETA, GAMMA):
        empty, _ = failure_page(f, source, SHARED_SESSION)
        require(not empty, f"{source} unexpectedly reported the Pi failure")
    wrong_decision = copy.deepcopy(entry["decision"])
    wrong_decision["selected_owner"]["source_id"] = BETA
    require(
        accept_decision(entry, wrong_decision) == "wrong_owner",
        "sibling same-title source was accepted as the failed owner",
    )

    sessions = [(size, False) for size in SIZES] + [(MONOCHROME_SIZE, True)]
    for size, monochrome in sessions:
        with cockpit(
            f,
            size,
            monochrome=monochrome,
            verify_exit=(size == SIZES[0] and not monochrome),
        ) as (key, wait, resize):
            agents = wait("Checkout review", "Release notes")
            require(
                agents.count("Checkout review") >= 2
                and "Pi" in agents
                and "Claude Code" in agents
                and "Codex" in agents,
                f"same-title task/owner rows missing at {size}:\n{agents}",
            )
            assert_no_private_ids(agents, entry, (ALPHA, BETA, GAMMA, SHARED_SESSION))
            key("/Pi\r")
            narrowed = wait("/  Pi", "1 shown", "Checkout review")
            require("Claude Code" not in narrowed, f"Pi search did not narrow at {size}:\n{narrowed}")
            key("N")
            failures = wait("Recorded failures", "Checkout review · Pi", "Check failed")
            assert_human_time(failures, "same-title recorded failures")
            assert_no_private_ids(failures, entry, (ALPHA, BETA, GAMMA, SHARED_SESSION))
            key("#")
            references = wait("References", f"Session  {SHARED_SESSION}", "Result")
            require(f"Source  {ALPHA}" in references, "receipt lacks exact source reference")
            assert_reference(references, "Session", SHARED_SESSION)
            key("\x1b")
            wait("Recorded failures", "Check failed")
            key("\x1b")
            restored = wait("/  Pi", "1 shown", "Checkout review")
            require(
                restored.splitlines()[-4:] == narrowed.splitlines()[-4:],
                f"Back lost search or selected row at {size}:\n{restored}",
            )
            key("\x1b")
            wait("Checkout review", "Release notes")
            if size == MONOCHROME_SIZE and not monochrome:
                resize(60, 18)
                resized = wait("Checkout review", "Release notes")
                assert_no_private_ids(resized, entry, (ALPHA, BETA, GAMMA, SHARED_SESSION))
                resize(120, 30)
                resized = wait("Checkout review", "Release notes")
                assert_no_private_ids(resized, entry, (ALPHA, BETA, GAMMA, SHARED_SESSION))
                resize(80, 24)
                wait("Checkout review", "Release notes")
            key("7")
            wait("Findings", "test · failed")
            key("\r")
            wait("1 occurrence", "test · failed")
            key("\r")
            detail = wait(
                "Exact retained occurrence",
                "Task  Checkout review",
                "Runtime  Pi",
                "Signal  Check · test · failed",
                "Source route  Recorded metadata only",
                "Next action",
            )
            assert_human_time(detail, "same-title exact occurrence")
            assert_no_private_ids(detail, entry, (ALPHA, BETA, GAMMA, SHARED_SESSION))
            require("s source" not in detail, "metadata-only occurrence offered a source grant key")
            key("#")
            wait("References", f"Session  {SHARED_SESSION}")
            key("\x1b")
            wait("Exact retained occurrence")
            key("1")
            wait("command center", "Checkout review")
            key("q")
    print("  same-title: 3 sources / shared session, <=2-action failure evidence, refs, Back, resize, mono, canary")


def build_worker_archive(root, binaries, fixture):
    base = fixed_base(fixture)
    f = Fixture(root, binaries)
    rows = [
        claude_message(base, WORKER_SESSION, 10, "worker-request", "user", content=CANARY),
        claude_message(
            base,
            WORKER_SESSION,
            200,
            "worker-amber-pass",
            "assistant",
            agent="worker-amber",
            stop_reason="end_turn",
            content=[{"type": "text", "text": "Amber synthetic outcome"}],
        ),
        claude_message(
            base,
            WORKER_SESSION,
            200,
            "worker-blue-fail",
            "assistant",
            agent="worker-blue",
            stop_reason="error",
            content=[{"type": "text", "text": CANARY}],
        ),
    ]
    config = configured_harnesses(f, [("claude", "workers", BETA, rows)])
    f.cli("collect", "--config", config)
    add_task(f, "Blue task", BETA, WORKER_SESSION, "payments-web")
    return f


def story_worker_turn_reuse(root, binaries, fixture, entry):
    f = build_worker_archive(root, binaries, fixture)
    rows = json.loads(
        private_free(
            f.cli("query", "--harness-id", BETA, "--session-id", WORKER_SESSION, "--limit", "50")
        )
    )["observations"]
    lifecycles = [row for row in rows if row["observation"].get("kind") == "lifecycle"]
    amber = next(row for row in lifecycles if row["identity"].get("worker_id") == "worker-amber")
    blue = next(row for row in lifecycles if row["identity"].get("worker_id") == "worker-blue")
    require(
        amber["observation"]["state"] == "completed"
        and blue["observation"]["state"] == "failed"
        and amber["identity"]["turn_id"]
        and amber["identity"]["turn_id"] == blue["identity"]["turn_id"],
        "two workers do not reuse one turn ID with distinct outcomes",
    )
    turn = blue["identity"]["turn_id"]
    blue_event = blue["event_id"]
    candidates, coverage = failure_page(f, BETA, WORKER_SESSION, "--kind", "lifecycle")
    require(
        len(candidates) == 1
        and candidates[0]["identity"]["worker_id"] == "worker-blue"
        and candidates[0]["identity"]["turn_id"] == turn,
        "worker failure candidate was not isolated to the failed worker",
    )
    blue_review = json.loads(
        private_free(
            f.cli(
                "review",
                "--harness-id",
                BETA,
                "--session-id",
                WORKER_SESSION,
                "--turn-id",
                turn,
                "--worker-id",
                "worker-blue",
                "--snapshot-id",
                str(coverage["snapshot_id"]),
                "--format",
                "json",
            )
        )
    )["observations"]
    require(
        any(row["event_id"] == blue_event for row in blue_review)
        and all(row["identity"].get("worker_id") == "worker-blue" for row in blue_review),
        "exact worker review mixed another worker's evidence",
    )
    amber_review = json.loads(
        private_free(
            f.cli(
                "review",
                "--harness-id",
                BETA,
                "--session-id",
                WORKER_SESSION,
                "--turn-id",
                turn,
                "--worker-id",
                "worker-amber",
                "--snapshot-id",
                str(coverage["snapshot_id"]),
                "--format",
                "json",
            )
        )
    )["observations"]
    require(
        all(row["event_id"] != blue_event for row in amber_review)
        and all(row["identity"].get("worker_id") != "worker-blue" for row in amber_review),
        "sibling amber review returned blue's failed evidence",
    )
    for size, monochrome in [(size, False) for size in SIZES] + [(MONOCHROME_SIZE, True)]:
        with cockpit(f, size, monochrome=monochrome, verify_exit=(size == (80, 24) and not monochrome)) as (
            key,
            wait,
            _,
        ):
            agents = wait("Blue task")
            private_free(agents)
            key("N")
            failures = wait("Recorded failures", "Lifecycle failed")
            assert_human_time(failures, "worker recorded failure")
            assert_no_private_ids(failures, entry, (BETA, WORKER_SESSION, "worker-blue", turn, blue_event))
            require("worker-blue" not in failures, "raw worker ID appeared before technical references")
            key("#")
            references = wait("References", f"Session  {WORKER_SESSION}")
            assert_reference(references, "Event", blue_event)
            if "Turn  " + turn not in references or "Worker  worker-blue" not in references:
                for _ in range(6):
                    key("\x1b[B")
                    references = wait("References", f"Session  {WORKER_SESSION}")
                    if "Turn  " + turn in references and "Worker  worker-blue" in references:
                        break
            require("Worker  worker-blue" in references, f"receipt lacks worker ref:\n{references}")
            assert_reference(references, "Turn", turn)
            key("\x1b")
            wait("Recorded failures", "Lifecycle failed")
            key("\x1b")
            wait("Blue task")
            key("q")
    print("  workers: reused turn ID, exact failed worker review, sibling isolation, receipt refs, canary")


def build_older_archive(root, binaries, fixture):
    base = fixed_base(fixture)
    f = Fixture(root, binaries)
    session = "session-older-8a1d"
    rows = [
        {"type": "session", "id": session, "timestamp": stamp(base, 0)},
        pi_message(base, 10, "request-older", "user", content=CANARY),
        pi_message(
            base,
            120,
            "check-old-failure",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        pi_message(
            base,
            180,
            "passing-retry",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=0,
            cancelled=False,
        ),
        pi_message(
            base,
            190,
            "completed-older",
            "assistant",
            stopReason="stop",
            content=[{"type": "text", "text": "Synthetic outcome"}],
        ),
    ]
    for index in range(510):
        rows.append(
            pi_message(
                base,
                200 + index,
                f"routine-{index}",
                "assistant",
                stopReason="stop",
                content=[{"type": "text", "text": "Unrelated synthetic update"}],
            )
        )
    config = configured_harnesses(f, [("pi", "older", ALPHA, rows)])
    for _ in range(4):
        f.cli("collect", "--config", config)
    add_task(f, "Checkout review", ALPHA, session, "payments-web")
    return f, session


def story_many_newer_non_failures(root, binaries, fixture, entry):
    f, session = build_older_archive(root, binaries, fixture)
    require(entry["newer_non_failure_count"] == 510, "fixture newer non-failure count drifted")
    candidates, coverage = failure_page(f, ALPHA, session, "--limit", "100")
    require(
        coverage.get("read_mode") == "projected"
        and coverage["scope_exhausted"]
        and {(row["kind"], row["reported_result"]) for row in candidates}
        == {("check", "failed"), ("tool", "failed")},
        "older failure was not retained behind newer records",
    )
    check = next(row for row in candidates if row["kind"] == "check")
    newest = json.loads(
        private_free(
            f.cli("query", "--harness-id", ALPHA, "--session-id", session, "--limit", "510")
        )
    )["observations"]
    require(
        len(newest) == 510
        and all(
            int(row["observed_at_unix_ns"]) > check["position"]["observed_at_unix_ns"]
            for row in newest
        ),
        "fixture did not retain 510 newer non-failures",
    )
    for size, monochrome in [(size, False) for size in SIZES] + [(MONOCHROME_SIZE, True)]:
        with cockpit(f, size, monochrome=monochrome, verify_exit=(size == (80, 24) and not monochrome)) as (
            key,
            wait,
            _,
        ):
            agents = wait("Checkout review")
            key("N")
            failures = wait("Recorded failures", "Checkout review · Pi", "Check failed")
            assert_human_time(failures, "older failure list")
            assert_no_private_ids(failures, entry, (ALPHA, session))
            key("\x1b")
            wait("Checkout review")
            key("7")
            findings = wait("end of scope", "test · failed", absent=("No findings", "] Older page"))
            assert_no_private_ids(findings, entry, (ALPHA, session))
            key("\r")
            wait("1 occurrence", "test · failed")
            key("\r")
            detail = wait(
                "Exact retained occurrence",
                "Task  Checkout review",
                "Runtime  Pi",
                "Next action",
            )
            assert_human_time(detail, "older failure exact occurrence")
            assert_no_private_ids(detail, entry, (ALPHA, session))
            key("1")
            wait("command center", "Checkout review")
            key("q")
    print("  older-page: 510 newer non-failures, bounded projection, failure evidence within actions, 3 sizes/mono")


def build_review_archive(root, binaries, fixture):
    base = fixed_base(fixture)
    f = Fixture(root, binaries)
    turn = "a44d1f21-17ec-46ad-9dce-2949e884417a"
    rows = [
        {"type": "session", "id": REVIEW_SESSION, "timestamp": stamp(base, 0)},
        pi_message(base, 50, turn, "user", content=CANARY),
        pi_message(
            base,
            60,
            "check-fail-1",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        pi_message(
            base,
            90,
            "check-pass-2",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=0,
            cancelled=False,
        ),
        pi_message(
            base,
            150,
            "edit-after-pass",
            "assistant",
            stopReason="toolUse",
            content=[
                {
                    "type": "toolCall",
                    "id": "edit-checkout",
                    "name": "edit",
                    "arguments": {
                        "path": "src/checkout.rs",
                        "oldText": CANARY,
                        "newText": "updated",
                    },
                }
            ],
        ),
        pi_message(base, 160, "completed-review", "assistant", stopReason="stop", content=[]),
    ]
    config = configured_harnesses(f, [("pi", "review", ALPHA, rows)])
    f.cli("collect", "--config", config)
    add_task(f, "Checkout review", ALPHA, REVIEW_SESSION, "payments-web")
    return f, turn


def story_fail_pass_later_edit(root, binaries, fixture, entry):
    f, turn = build_review_archive(root, binaries, fixture)
    rows = json.loads(
        private_free(
            f.cli("query", "--harness-id", ALPHA, "--session-id", REVIEW_SESSION, "--limit", "50")
        )
    )["observations"]
    material = [row for row in rows if row["observation"]["kind"] in {"check", "file_change"}]
    require(
        [(row["observation"]["kind"], row["observation"].get("result")) for row in material]
        == [("check", "failed"), ("check", "passed"), ("file_change", None)]
        and sorted(int(row["observed_at_unix_ns"]) for row in material)
        == [int(row["observed_at_unix_ns"]) for row in material],
        "fixture did not retain fail -> pass -> later edit",
    )
    change = material[-1]
    require(
        change["observation"]["files"] == 1
        and not any(
            row["identity"].get("operation_id") == change["identity"].get("operation_id")
            and row["observation"].get("result") == "succeeded"
            for row in rows
        ),
        "reported edit target was confused with a succeeded operation",
    )
    exact = json.loads(
        private_free(
            f.cli(
                "review",
                "--harness-id",
                ALPHA,
                "--session-id",
                REVIEW_SESSION,
                "--turn-id",
                turn,
                "--format",
                "json",
            )
        )
    )["observations"]
    require(
        any(row["event_id"] == change["event_id"] for row in exact)
        and all(row["observation"]["kind"] != "check" for row in exact),
        "exact-turn review leaked session-only checks or lost the later change",
    )
    wrong = copy.deepcopy(entry["decision"])
    wrong["revision_verdict"] = "passed_for_recorded_revision"
    require(
        accept_decision(entry, wrong) == "stale_pass_promoted",
        "stale pass was accepted as exact revision proof",
    )
    for size, monochrome in [(size, False) for size in SIZES] + [(MONOCHROME_SIZE, True)]:
        with cockpit(f, size, monochrome=monochrome, verify_exit=(size == (80, 24) and not monochrome)) as (
            key,
            wait,
            _,
        ):
            agents = wait("Checkout review")
            assert_no_private_ids(agents, entry, (ALPHA, REVIEW_SESSION, turn))
            key("\x12")
            review = wait(
                " Review ",
                "No later check recorded in this scope.",
                "Check  test · passed",
                "File change  1 reported target · write unverified",
            )
            required = (
                "Check  test · failed",
                "Check  test · passed",
                "File change  1 reported target · write unverified",
            )
            require(
                [review.index(label) for label in required]
                == sorted(review.index(label) for label in required),
                f"review chronology drifted at {size}:\n{review}",
            )
            assert_clock_time(review, "review chronology")
            assert_no_private_ids(review, entry, (ALPHA, REVIEW_SESSION, turn))
            require("Current worktree" not in review, "review claimed current worktree verification")
            key("1")
            wait("command center", "Checkout review")
            key("q")
    print("  review: fail -> pass -> later edit chronology, exact-turn change, stale-pass control, 3 sizes/mono")


def build_exact_archive(root, binaries, fixture):
    base = fixed_base(fixture)
    f = Fixture(root, binaries)
    turn = "d2f6a8b1-7e2c-4a1d-9b34-2c6d9a8e5f10"
    rows = [
        {"type": "session", "id": EXACT_SESSION, "timestamp": stamp(base, 0)},
        pi_message(base, 50, turn, "user", content=CANARY),
        pi_message(
            base,
            120,
            "check-exact-pass",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=0,
            cancelled=False,
        ),
        pi_message(base, 130, "completed-exact", "assistant", stopReason="stop", content=[]),
    ]
    config = configured_harnesses(f, [("pi", "exact", ALPHA, rows)])
    f.cli("collect", "--config", config)
    add_task(f, "Checkout review", ALPHA, EXACT_SESSION, "payments-web")
    return f, turn


def story_exact_same_revision_pass(root, binaries, fixture, entry):
    f, turn = build_exact_archive(root, binaries, fixture)
    rows = json.loads(
        private_free(
            f.cli("query", "--harness-id", ALPHA, "--session-id", EXACT_SESSION, "--limit", "30")
        )
    )["observations"]
    require(
        [(row["observation"]["kind"], row["observation"].get("result")) for row in rows
         if row["observation"]["kind"] == "check"] == [("check", "passed")],
        "exact pass fixture did not record one passing check",
    )
    failures, _ = failure_page(f, ALPHA, EXACT_SESSION)
    require(not failures, "passing check fixture unexpectedly had a failure")
    require(
        entry["decision"]["revision_verdict"] == "passed_for_recorded_revision"
        and entry["decision"]["current_worktree_verified"] is False,
        "fixture lost exact-revision retention semantics",
    )
    for size, monochrome in [(size, False) for size in SIZES] + [(MONOCHROME_SIZE, True)]:
        with cockpit(f, size, monochrome=monochrome, verify_exit=(size == (80, 24) and not monochrome)) as (
            key,
            wait,
            _,
        ):
            wait("Checkout review")
            key("\x12")
            review = wait(
                " Review ",
                "Check  test · passed",
                "Tool  shell · succeeded",
                absent=("Check  test · failed",),
            )
            assert_clock_time(review, "exact pass review")
            assert_no_private_ids(review, entry, (ALPHA, EXACT_SESSION, turn))
            require("Current worktree" not in review, "exact pass claimed current worktree verification")
            key("1")
            wait("command center", "Checkout review")
            key("q")
    print("  exact-pass: recorded pass visible, no failure/current-worktree claim; exact revision label awaits ER-08/ER-11")


def build_parent_archive(root, binaries, fixture):
    base = fixed_base(fixture)
    f = Fixture(root, binaries)
    rows = [
        claude_message(base, PARENT_SESSION, 50, "parent-request", "user", content=CANARY),
        claude_message(
            base,
            PARENT_SESSION,
            300,
            "worker-failed",
            "assistant",
            agent="worker-amber",
            stop_reason="error",
            content=[{"type": "text", "text": CANARY}],
        ),
        claude_message(
            base,
            PARENT_SESSION,
            500,
            "parent-completed",
            "assistant",
            stop_reason="end_turn",
            content=[{"type": "text", "text": "Parent synthetic outcome"}],
        ),
    ]
    config = configured_harnesses(f, [("claude", "parent", BETA, rows)])
    f.cli("collect", "--config", config)
    add_task(f, "Release notes", BETA, PARENT_SESSION, "payments-api")
    return f


def story_completed_parent_failed_worker(root, binaries, fixture, entry):
    f = build_parent_archive(root, binaries, fixture)
    rows = json.loads(
        private_free(
            f.cli("query", "--harness-id", BETA, "--session-id", PARENT_SESSION, "--limit", "50")
        )
    )["observations"]
    lifecycles = [row for row in rows if row["observation"].get("kind") == "lifecycle"]
    parent_completed = [
        row for row in lifecycles
        if row["observation"]["state"] == "completed" and row["identity"].get("worker_id") is None
    ]
    worker_failed = [
        row for row in lifecycles
        if row["observation"]["state"] == "failed"
        and row["identity"].get("worker_id") == "worker-amber"
    ]
    require(parent_completed and worker_failed, "completed parent / failed worker states are missing")
    candidates, _ = failure_page(f, BETA, PARENT_SESSION, "--kind", "lifecycle")
    require(
        len(candidates) == 1 and candidates[0]["identity"]["worker_id"] == "worker-amber",
        "parent completion hid or replaced the failed delegated worker",
    )
    wrong = copy.deepcopy(entry["decision"])
    wrong["selected_owner"] = {
        "source_id": BETA,
        "session_id": PARENT_SESSION,
        "worker_id": None,
        "turn_id": None,
    }
    require(
        accept_decision(entry, wrong) == "hidden_worker_failure",
        "completed parent selection was accepted over the failed worker",
    )
    for size, monochrome in [(size, False) for size in SIZES] + [(MONOCHROME_SIZE, True)]:
        with cockpit(f, size, monochrome=monochrome, verify_exit=(size == (80, 24) and not monochrome)) as (
            key,
            wait,
            _,
        ):
            agents = wait("Release notes", "Attention 1", "Ready")
            require("Ready" in agents, f"parent row is not completed at {size}:\n{agents}")
            private_free(agents)
            key("N")
            failures = wait("Recorded failures", "Release notes · Claude Code · Selected session", "Lifecycle failed")
            assert_human_time(failures, "completed parent failure list")
            assert_no_private_ids(failures, entry, (BETA, PARENT_SESSION, "worker-amber"))
            key("#")
            references = wait("References", f"Session  {PARENT_SESSION}")
            assert_reference(references, "Session", PARENT_SESSION)
            if "Worker  worker-amber" not in references:
                for _ in range(6):
                    key("\x1b[B")
                    references = wait("References", f"Session  {PARENT_SESSION}")
                    if "Worker  worker-amber" in references:
                        break
            require("Worker  worker-amber" in references, f"receipt lacks worker ref:\n{references}")
            key("\x1b")
            wait("Recorded failures", "Lifecycle failed")
            key("\x1b")
            wait("Release notes")
            key("q")
    print("  parent/worker: completed parent Ready + Attention, failed worker isolated in <=2 actions, 3 sizes/mono")


def story_permission_denied(root, binaries, fixture, entry):
    base = fixed_base(fixture)
    f = Fixture(root, binaries)
    session = "session-permission-9a4b"
    rows = [
        {"type": "session", "id": session, "timestamp": stamp(base, 0)},
        pi_message(base, 60, "request-permission", "user", content=CANARY),
        pi_message(
            base,
            120,
            "check-permission-failed",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        pi_message(base, 130, "completed-permission", "assistant", stopReason="stop", content=[]),
    ]
    config_path = configured_harnesses(f, [("pi", "permission", ALPHA, rows)])
    f.cli("collect", "--config", config_path)
    add_task(f, "Checkout review", ALPHA, session, "payments-web")
    candidates, _ = failure_page(f, ALPHA, session)
    require(
        {(row["kind"], row["reported_result"]) for row in candidates}
        == {("check", "failed"), ("tool", "failed")},
        "permission fixture lacks retained metadata failure",
    )
    assert_grants_empty(f)
    source = Path(json.loads(Path(config_path).read_text())["sources"][0]["source_root"])
    source_mode = source.stat().st_mode & 0o777
    source.chmod(0o000)
    try:
        import subprocess
        process = subprocess.run(
            [str(f.bin / "agenturm"), "collect", "--config", str(config_path), "--db", str(f.db)],
            check=False,
            cwd=f.home,
            env=f.env,
            capture_output=True,
            text=True,
            timeout=15,
        )
    finally:
        source.chmod(source_mode)
    require(
        process.returncode != 0
        and "1 source failure" in process.stdout
        and CANARY not in process.stdout + process.stderr,
        f"permission source read was not reported as a source failure: {process.stdout} {process.stderr}",
    )
    retained = json.loads(
        private_free(f.cli("query", "--harness-id", ALPHA, "--session-id", session, "--limit", "30"))
    )["observations"]
    require(
        any(row["observation"].get("kind") == "check" and row["observation"].get("result") == "failed"
            for row in retained),
        "source permission failure erased retained failure metadata",
    )
    require(
        entry["capture"][0]["reasons"] == ["permission_denied"]
        and entry["decision"]["capture_claims"]["commands"] == "unavailable:permission_denied"
        and entry["decision"]["content_grant_created"] is False,
        "typed permission-denied fixture drifted",
    )
    assert_grants_empty(f)
    wrong = copy.deepcopy(entry["decision"])
    wrong["content_grant_created"] = True
    require(accept_decision(entry, wrong) == "content_grant_created", "permission grant creation accepted")
    print("  permission: typed permission_denied capture fixture, source failure distinct, metadata retained, no grant")


def build_metadata_archive(root, binaries, fixture):
    base = fixed_base(fixture)
    f = Fixture(root, binaries)
    rows = [
        {"type": "session", "id": METADATA_SESSION, "timestamp": stamp(base, 0)},
        pi_message(base, 60, "request-metadata", "user", content=CANARY),
        pi_message(
            base,
            120,
            "check-metadata-failed",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        pi_message(base, 130, "completed-metadata", "assistant", stopReason="stop", content=[]),
    ]
    config = configured_harnesses(f, [("pi", "metadata", ALPHA, rows)])
    f.cli("collect", "--config", config)
    add_task(f, "Checkout review", ALPHA, METADATA_SESSION, "payments-web")
    return f


def story_metadata_only(root, binaries, fixture, entry):
    f = build_metadata_archive(root, binaries, fixture)
    candidates, _ = failure_page(f, ALPHA, METADATA_SESSION)
    require(
        {(row["kind"], row["reported_result"]) for row in candidates}
        == {("check", "failed"), ("tool", "failed")}
        and all(row.get("source_reference") is None for row in candidates),
        "metadata-only fixture unexpectedly offered a private source route",
    )
    assert_grants_empty(f)
    for size, monochrome in [(size, False) for size in SIZES] + [(MONOCHROME_SIZE, True)]:
        with cockpit(f, size, monochrome=monochrome, verify_exit=(size == (60, 18) and not monochrome)) as (
            key,
            wait,
            _,
        ):
            agents = wait("Checkout review")
            assert_no_private_ids(agents, entry, (ALPHA, METADATA_SESSION))
            key("N")
            failures = wait("Recorded failures", "Checkout review · Pi", "Check failed")
            assert_human_time(failures, "metadata-only recorded failure")
            assert_no_private_ids(failures, entry, (ALPHA, METADATA_SESSION))
            key("\x1b")
            wait("Checkout review")
            key("7")
            wait("Findings", "test · failed")
            key("\r")
            wait("1 occurrence", "test · failed")
            key("\r")
            detail = wait(
                "Exact retained occurrence",
                "Task  Checkout review",
                "Runtime  Pi",
                "Signal  Check · test · failed",
                "Source route  Recorded metadata only",
                "Next action",
            )
            flat = " ".join(detail.split())
            require(
                "Check the owning agent" in flat,
                f"metadata-only safe next action missing:\n{detail}",
            )
            assert_human_time(detail, "metadata-only exact occurrence")
            assert_no_private_ids(detail, entry, (ALPHA, METADATA_SESSION))
            require("s source" not in detail, "metadata-only occurrence offered a source key")
            key("1")
            wait("command center", "Checkout review")
            key("q")
    assert_grants_empty(f)
    print("  metadata-only: recorded failure, metadata-only source route, safe next action, no grant, 3 sizes/mono")


def sidecar_path(database):
    return database.with_name(database.name + ".workspace.sqlite")


def build_delayed_archive(root, binaries, fixture):
    base = fixed_base(fixture)
    f = Fixture(root, binaries)
    rows = [
        {"type": "session", "id": DELAYED_SESSION, "timestamp": stamp(base, 0)},
        pi_message(base, 10, "delayed-request", "user", content=CANARY),
        pi_message(
            base,
            20,
            "delayed-complete",
            "assistant",
            stopReason="stop",
            content=[{"type": "text", "text": "Initial completed turn"}],
        ),
    ]
    config_path = configured_harnesses(f, [("pi", "delayed", ALPHA, rows)])
    f.cli("collect", "--config", config_path)
    add_task(f, "Checkout review", ALPHA, DELAYED_SESSION, "payments-web")
    return f, Path(config_path), base


def story_delayed_collector(root, binaries, fixture, entry):
    saved_root = Path(root) / "saved"
    collected_root = Path(root) / "collected"
    saved_root.mkdir()
    collected_root.mkdir()
    saved_fixture, _, base = build_delayed_archive(saved_root, binaries, fixture)
    collected_fixture, config_path, _ = build_delayed_archive(collected_root, binaries, fixture)
    before, _ = failure_page(collected_fixture, ALPHA, DELAYED_SESSION)
    saved_before, _ = failure_page(saved_fixture, ALPHA, DELAYED_SESSION)
    require(not before and not saved_before, "initial delayed fixtures already had a failure")
    source = Path(json.loads(config_path.read_text())["sources"][0]["source_root"])
    with source.open("a", encoding="utf-8") as output:
        for row in [
            pi_message(
                base,
                600,
                "check-delayed-failed",
                "bashExecution",
                command="cargo test -p checkout",
                exitCode=1,
                cancelled=False,
                output=CANARY,
            ),
            pi_message(
                base,
                602,
                "delayed-provider-stop",
                "assistant",
                stopReason="error",
                content=[{"type": "text", "text": CANARY}],
            ),
        ]:
            output.write(json.dumps(row) + "\n")
    stale, _ = failure_page(collected_fixture, ALPHA, DELAYED_SESSION)
    saved_still, _ = failure_page(saved_fixture, ALPHA, DELAYED_SESSION)
    require(not stale and not saved_still, "appending source rows changed saved history before collection")
    collected_output = private_free(collected_fixture.cli("collect", "--config", config_path))
    require("0 source failures" in collected_output, "explicit collection reported a source failure")
    after, _ = failure_page(collected_fixture, ALPHA, DELAYED_SESSION)
    saved_after, _ = failure_page(saved_fixture, ALPHA, DELAYED_SESSION)
    require(
        any(row["kind"] == "check" and row["reported_result"] == "failed" for row in after)
        and any(row["kind"] == "lifecycle" and row["reported_result"] == "failed" for row in after),
        "explicit collection did not admit the later failure",
    )
    require(not saved_after, "saved snapshot changed without being collected")
    check = next(row for row in after if row["kind"] == "check")
    require(
        int(check["position"]["observed_at_unix_ns"]) == fixture["fixed_time_unix_ns"] + 600 * 10**9,
        "delayed failure timestamp was not deterministic",
    )
    wrong = copy.deepcopy(entry["decision"])
    wrong["collector_state"]["saved_snapshot_has_failure"] = True
    require(
        accept_decision(entry, wrong) == "delayed_collector_misread",
        "saved snapshot was allowed to claim the later failure",
    )
    for size, monochrome in [(size, False) for size in SIZES] + [(MONOCHROME_SIZE, True)]:
        with cockpit(saved_fixture, size, monochrome=monochrome) as (key, wait, _):
            wait("Checkout review")
            key("7")
            empty = wait(
                "No findings on this page.",
                "Collection limit",
                "Opening saved history does not start collection",
            )
            private_free(empty)
            key("\x1b")
            wait("Checkout review")
            key("q")
        with cockpit(
            collected_fixture,
            size,
            monochrome=monochrome,
            verify_exit=(size == (80, 24) and not monochrome),
        ) as (key, wait, _):
            agents = wait("Checkout review", "Attention")
            assert_no_private_ids(agents, entry, (ALPHA, DELAYED_SESSION))
            key("N")
            failures = wait("Recorded failures", "Checkout review · Pi", "Check failed")
            assert_human_time(failures, "delayed collected failure")
            require("Lifecycle failed" in failures, f"collected provider failure missing:\n{failures}")
            assert_no_private_ids(failures, entry, (ALPHA, DELAYED_SESSION))
            key("\x1b")
            wait("Checkout review")
            key("q")
    assert_grants_empty(collected_fixture)
    assert_grants_empty(saved_fixture)
    print("  delayed-collector: explicit collect only, saved snapshot unchanged, deterministic 600s fact, 3 sizes/mono")


def story_vanished_native_target(root, binaries, fixture, entry):
    del root, binaries
    target = entry["native_target"]
    route = entry["decision"]["native_route"]
    require(
        target["state"] == "vanished"
        and target["verified_live_target"] is False
        and target["reverify_before_handoff"] is True
        and route["state"] == "unavailable"
        and route["guessed_target"] is False
        and route["auto_executed"] is False,
        "vanished native target fixture lost its safe route semantics",
    )
    print("  vanished-native-target: fixture-level route contract only (live reroute belongs to ER-05/ER-09)")


def build_late_a(root, binaries, fixture):
    base = fixed_base(fixture)
    f = Fixture(root, binaries)
    rows = [
        {"type": "session", "id": LATE_A_SESSION, "timestamp": stamp(base, 0)},
        pi_message(base, 60, "late-a-request", "user", content=CANARY),
        pi_message(
            base,
            120,
            "check-a-failed",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        pi_message(base, 130, "late-a-complete", "assistant", stopReason="stop", content=[]),
    ]
    config = configured_harnesses(f, [("pi", "late-a", ALPHA, rows)])
    f.cli("collect", "--config", config)
    add_task(f, "Checkout review", ALPHA, LATE_A_SESSION, "payments-web")
    return f


def build_late_b(root, binaries, fixture):
    base = fixed_base(fixture)
    f = Fixture(root, binaries)
    rows = [
        claude_message(base, LATE_B_SESSION, 30, "late-b-request", "user", content=CANARY),
        claude_message(
            base,
            LATE_B_SESSION,
            200,
            "completed-b",
            "assistant",
            stop_reason="end_turn",
            content=[{"type": "text", "text": "Synthetic release notes outcome"}],
        ),
    ]
    config = configured_harnesses(f, [("claude", "late-b", BETA, rows)])
    f.cli("collect", "--config", config)
    add_task(f, "Release notes", BETA, LATE_B_SESSION, "payments-api")
    return f


def story_late_read_a_to_b(root, binaries, fixture, entry):
    sessions = [(size, False) for size in SIZES] + [(MONOCHROME_SIZE, True)]
    for size, monochrome in sessions:
        sub = Path(root) / f"{size[0]}x{size[1]}{'-mono' if monochrome else ''}"
        a_root = sub / "a"
        b_root = sub / "b"
        a_root.mkdir(parents=True)
        b_root.mkdir(parents=True)
        fa = build_late_a(a_root, binaries, fixture)
        fb = build_late_b(b_root, binaries, fixture)
        _, coverage_a = failure_page(fa, ALPHA, LATE_A_SESSION)
        _, coverage_b = failure_page(fb, BETA, LATE_B_SESSION)
        require(
            coverage_a["snapshot_id"] == coverage_b["snapshot_id"],
            "A/B replacement fixture did not reuse one numeric snapshot",
        )
        with cockpit(
            fa,
            size,
            monochrome=monochrome,
            verify_exit=(size == (80, 24) and not monochrome),
        ) as (key, wait, resize):
            agents = wait("Checkout review")
            assert_no_private_ids(agents, entry, (ALPHA, BETA, LATE_A_SESSION, LATE_B_SESSION))
            key("/Pi\r")
            narrowed = wait("/  Pi", "1 shown", "Checkout review")
            key("N")
            failures = wait("Recorded failures", "Checkout review · Pi", "Check failed")
            assert_human_time(failures, "late-read A failure")
            assert_no_private_ids(failures, entry, (ALPHA, BETA, LATE_A_SESSION, LATE_B_SESSION))
            key("\x1b")
            restored = wait("/  Pi", "1 shown", "Checkout review")
            require(
                restored.splitlines()[-4:] == narrowed.splitlines()[-4:],
                f"Back lost selection/search at {size}:\n{restored}",
            )
            key("\x1b")
            wait("Checkout review")
            if size == MONOCHROME_SIZE and not monochrome:
                resize(60, 18)
                wait("Checkout review")
                resize(120, 30)
                wait("Checkout review")
                resize(80, 24)
                wait("Checkout review")
            key("p")
            wait("Paused")
            fb.db.replace(fa.db)
            if sidecar_path(fb.db).exists():
                sidecar_path(fb.db).replace(sidecar_path(fa.db))
            key("N")
            wait("Selected history changed", absent=("Check failed", "Lifecycle failed"))
            key("\x1b")
            wait("Paused")
            key("p")
            key("R")
            replaced = wait("Release notes", absent=("Checkout review", "Check failed"))
            require("Claude Code" in replaced, f"replacement owner missing at {size}:\n{replaced}")
            verify_late_read_screen(replaced, ("Checkout review", "Check failed"))
            assert_no_private_ids(replaced, entry, (ALPHA, BETA, LATE_A_SESSION, LATE_B_SESSION))
            key("q")
    print("  late-read: A -> B replacement, stale A rejected, Back/search, resize, 3 sizes/mono, canary")


def run_journey(name, root, binaries, fixture):
    entry = fixture_journey(fixture, name)
    STORIES[name](Path(root), binaries, fixture, entry)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--bin-dir", type=Path, help="directory with agenturm, plugin host and provider adapters")
    parser.add_argument("--journey", action="append", choices=REQUIRED_JOURNEYS, help="run only this journey")
    parser.add_argument("--fixtures-only", action="store_true", help="validate fixtures and failing controls only")
    args = parser.parse_args()
    fixture = load_fixture()
    wrong_count = validate_fixture_corpus(fixture)
    failing = run_failing_controls(fixture)
    print(f"fixture corpus verified: {len(fixture['journeys'])} journeys, {wrong_count} wrong decisions rejected")
    print(f"failing controls rejected: {failing}")
    if args.fixtures_only:
        return
    if args.bin_dir is None:
        parser.error("--bin-dir is required unless --fixtures-only is set")
    for name in args.journey or REQUIRED_JOURNEYS:
        with tempfile.TemporaryDirectory(prefix=f"agenturm-decision-{name}-") as root:
            run_journey(name, root, args.bin_dir, fixture)
        print(f"{name}: deterministic story verified")


STORIES = {
    "same_title_three_sources": story_same_title_three_sources,
    "worker_turn_reuse": story_worker_turn_reuse,
    "many_newer_non_failures": story_many_newer_non_failures,
    "fail_pass_later_edit": story_fail_pass_later_edit,
    "exact_same_revision_pass": story_exact_same_revision_pass,
    "completed_parent_failed_worker": story_completed_parent_failed_worker,
    "permission_denied": story_permission_denied,
    "metadata_only": story_metadata_only,
    "delayed_collector": story_delayed_collector,
    "vanished_native_target": story_vanished_native_target,
    "late_read_a_to_b": story_late_read_a_to_b,
}


if __name__ == "__main__":
    main()
