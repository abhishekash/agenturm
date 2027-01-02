#!/usr/bin/env python3
"""Disposable synthetic fixtures for UX34 candidate validation.

All histories, identifiers, paths, requests, replies, tool inputs and outputs
are synthetic. Only disposable roots passed by the caller are populated; no
operator or personal history database is accepted or read. Every workflow is
labelled synthetic-only in returned metadata.

Workflows:
  branch-cleanup-followup    two-turn completed branch cleanup with follow-up
  completed-implementation   completed edit + passing check
  failed-verification        failed checkout test verification
  code-review-no-edits       completed read-only review
  research-no-checks         completed research without checks
  active-updating            active snapshot with a running operation
  delegated-worker-failure   completed parent + failed delegated worker
  long-reply-conclusion      >=9.8 KiB reply ending in 'Do not deploy'
  ten-agent-review           10-agent multi-session two-minute review fixture
  permission-denied          assistant reply grant absent
  revoked                    assistant reply grant revoked after collection
"""

from __future__ import annotations

import hashlib
import json
import re
import sqlite3
from contextlib import closing
from datetime import UTC, datetime
from pathlib import Path

import ux33_fixtures as ux

CANARY = ux.CANARY
ASSISTANT_KIND = ux.ASSISTANT_KIND
SYNTHETIC_LABEL = "synthetic-only-disposable-fixture"

SCENARIOS = [
    "branch-cleanup-followup",
    "completed-implementation",
    "failed-verification",
    "code-review-no-edits",
    "research-no-checks",
    "active-updating",
    "delegated-worker-failure",
    "long-reply-conclusion",
    "ten-agent-review",
    "permission-denied",
    "revoked",
]

REQUEST_BRANCH = "Clean up all merged local branches in the payments repository."
FOLLOWUP_BRANCH = "Which remote branch did you keep, and why?"
REPLY_BRANCH = (
    "Kept release/2.4 because it has unmerged commits; removed three merged "
    "local branches and pruned stale remote-tracking refs."
)
REQUEST_LONG = "Prepare the release readiness report and state the deployment decision."
REPLY_LONG_SUFFIX = "\n\nConclusion: Do not deploy this release."


def _slug(text: str) -> str:
    cleaned = re.sub(r"[^a-z0-9]+", "", text.lower())
    return cleaned[:24] or "fixture"


def _long_reply() -> str:
    prefix = (
        "Release readiness report for the synthetic payments service.\n\n"
        "Packaging checks completed and the rollback notes were reviewed. "
        "The release candidate still needs a deployment decision at the end "
        "of this report.\n\n"
    )
    minimum = 9800
    text = prefix
    section = 1
    while len(text.encode("utf-8")) + len(REPLY_LONG_SUFFIX.encode("utf-8")) < minimum + 64:
        text += (
            f"Section {section:02d}: the synthetic verification log inspected migrations, "
            "background workers, queue draining, and the rollback path for the payments "
            "service. No real deployment or external system was contacted.\n\n"
        )
        section += 1
    # Keep deterministic readable paragraphs and the important conclusion at the end.
    reply = text.rstrip() + REPLY_LONG_SUFFIX
    assert len(reply.encode("utf-8")) >= minimum
    assert reply.endswith("Do not deploy this release.")
    return reply


REPLY_LONG = _long_reply()


def _base_meta(f, *, scenario: str, title: str, source: str, session: str, project: Path, config: Path, grant: bool, expected: dict) -> dict:
    return {
        "synthetic_only": True,
        "synthetic_label": SYNTHETIC_LABEL,
        "scenario": scenario,
        "source": source,
        "session": session,
        "title": title,
        "project": str(project),
        "config": str(config),
        "assistant_grant": grant,
        "assistant_kind": ASSISTANT_KIND,
        "observations": ux._observations(f),
        "expected": {"scenario": scenario, **expected},
    }


def _simple(
    root: Path,
    bin_dir: Path,
    *,
    now: datetime | None,
    scenario: str,
    title: str,
    request: str,
    reply: str,
    tools: list[dict] | None = None,
    outcome: str = "succeeded",
    finished: bool = True,
    updated: float = 42,
    grant: bool = True,
    expected: dict | None = None,
) -> tuple[object, dict]:
    f = ux.Fixture(root, bin_dir)
    _, base = ux._base(now, minutes=4)
    slug = _slug(scenario)
    project = ux._workspace(f, f"ux34-{slug}")
    source = f"harness.opencode.ux34.{slug}"
    session = f"ses_ux34_{slug}"
    config = ux._configure_opencode(f, f"ux34-{slug}", source, f.home / "opencode.db")
    ux._single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        title,
        request=request,
        reply=reply,
        tools=tools or [],
        outcome=outcome,
        finished=finished,
        updated=updated,
    )
    meta = ux._finish_opencode_fixture(
        f,
        config,
        source,
        session,
        title,
        project,
        grant=grant,
        expected={
            "request": request,
            "reply": reply,
            "excluded": [CANARY],
            **(expected or {}),
        },
    )
    meta["synthetic_only"] = True
    meta["synthetic_label"] = SYNTHETIC_LABEL
    meta["expected"]["synthetic_only"] = True
    return f, meta


def _add_turn(
    db,
    *,
    session: str,
    tag: str,
    turn: int,
    offset: float,
    request: str,
    reply: str | None = None,
    tools: list[dict] | None = None,
    outcome: str = "succeeded",
) -> None:
    base_seq = turn * 100
    short_session = session.replace("ses_ux34_", "")[:32]
    user_id = f"msg_{short_session}_{tag}_u{turn}"
    assistant_id = f"msg_{short_session}_{tag}_a{turn}"
    idle_id = f"msg_{short_session}_{tag}_idle{turn}"
    db.message(user_id, session, "user", base_seq + 10, offset, {"text": request})
    if reply is not None:
        db.message(
            assistant_id,
            session,
            "assistant",
            base_seq + 20,
            offset + 1,
            {"content": [], "finish": "stop"},
        )
        db.text_part(assistant_id, session, 0, offset + 1, reply)
        ordinal = 1
        for tool in tools or []:
            db.tool_part(
                assistant_id,
                session,
                ordinal,
                offset + 2,
                call_id=f"{tool.get('call_id', 'call')}_{tag}_{turn}",
                name=tool["name"],
                command=tool.get("command"),
                path=tool.get("path"),
                exit_code=tool.get("exit_code"),
                status=tool.get("status", "completed"),
                output=tool.get("output", CANARY + "-tool-output"),
            )
            ordinal += 1
    db.message(idle_id, session, "idle", base_seq + 30, offset + 3, {"outcome": outcome})


def build_branch_cleanup_followup(root: Path, bin_dir: Path, *, now: datetime | None = None):
    f = ux.Fixture(root, bin_dir)
    _, base = ux._base(now, minutes=6)
    project = ux._workspace(f, "ux34-branch-cleanup")
    source = "harness.opencode.ux34.branchcleanup"
    session = "ses_ux34_branchcleanup"
    config = ux._configure_opencode(f, "ux34-branch", source, f.home / "opencode.db")
    db = ux._OpenCodeDb(f.home / "opencode.db", base)
    db.session(
        session,
        project,
        "Branch cleanup follow-up",
        started=0,
        updated=70,
        outcome="succeeded",
    )
    _add_turn(
        db,
        session=session,
        tag="branch",
        turn=1,
        offset=0,
        request=REQUEST_BRANCH,
        reply="Removed three merged local branches and pruned stale remote-tracking refs.",
        tools=[
            {
                "name": "shell",
                "command": "git branch --merged",
                "exit_code": 0,
                "output": CANARY + "-branch-list-output",
            }
        ],
    )
    _add_turn(
        db,
        session=session,
        tag="branch",
        turn=2,
        offset=30,
        request=FOLLOWUP_BRANCH,
        reply=REPLY_BRANCH,
        tools=[
            {
                "name": "read",
                "path": "/synthetic/not-shown/.git/refs/heads/release-2.4",
                "output": CANARY + "-branch-read-output",
            }
        ],
    )
    db.commit()
    ux._collect_all(f, config)
    granted = ux._grant(f, config, source, enable=True)
    task = ux._add_task(f, "Branch cleanup follow-up", source, session, project)
    meta = _base_meta(
        f,
        scenario="branch-cleanup-followup",
        title="Branch cleanup follow-up",
        source=source,
        session=session,
        project=project,
        config=config,
        grant=granted,
        expected={
            "request": REQUEST_BRANCH,
            "follow_up": FOLLOWUP_BRANCH,
            "reply": REPLY_BRANCH,
            "task_id": task,
        },
    )
    return f, meta


def build_completed_implementation(root: Path, bin_dir: Path, *, now: datetime | None = None):
    f, meta = ux.build_implementation(root, bin_dir, now=now)
    meta["synthetic_only"] = True
    meta["synthetic_label"] = SYNTHETIC_LABEL
    meta["expected"]["synthetic_only"] = True
    meta["expected"]["scenario"] = "completed-implementation"
    return f, meta


def build_failed_verification(root: Path, bin_dir: Path, *, now: datetime | None = None):
    f, meta = ux.build_failure_interruption(root, bin_dir, now=now, outcome="failed")
    meta["synthetic_only"] = True
    meta["synthetic_label"] = SYNTHETIC_LABEL
    meta["expected"]["synthetic_only"] = True
    meta["expected"]["scenario"] = "failed-verification"
    return f, meta


def build_code_review_no_edits(root: Path, bin_dir: Path, *, now: datetime | None = None):
    f, meta = ux.build_review_no_checks(root, bin_dir, now=now)
    meta["synthetic_only"] = True
    meta["synthetic_label"] = SYNTHETIC_LABEL
    meta["expected"]["synthetic_only"] = True
    meta["expected"]["scenario"] = "code-review-no-edits"
    return f, meta


def build_research_no_checks(root: Path, bin_dir: Path, *, now: datetime | None = None):
    f, meta = ux.build_research(root, bin_dir, now=now)
    meta["synthetic_only"] = True
    meta["synthetic_label"] = SYNTHETIC_LABEL
    meta["expected"]["synthetic_only"] = True
    meta["expected"]["scenario"] = "research-no-checks"
    return f, meta


def build_active_updating(root: Path, bin_dir: Path, *, now: datetime | None = None):
    reply = (
        "I have started reviewing the live retry changes; the checkout tests "
        "are still running in the background."
    )
    f, meta = _simple(
        root,
        bin_dir,
        now=now,
        scenario="active-updating",
        title="Active retry migration",
        request="Review the live checkout retry changes while they are still running.",
        reply=reply,
        tools=[
            {
                "name": "shell",
                "command": "pytest tests -q",
                "status": "running",
                "call_id": "call_active_check",
                "output": CANARY + "-active-output",
            }
        ],
        outcome="succeeded",
        finished=False,
        updated=75,
        expected={
            "live_style": "active snapshot with running operation and no completion boundary",
            "completion_boundary": False,
            "reply": reply,
        },
    )
    return f, meta


def build_delegated_worker_failure(root: Path, bin_dir: Path, *, now: datetime | None = None):
    f = ux.Fixture(root, bin_dir)
    _, base = ux._base(now, minutes=6)
    project = ux._workspace(f, "ux34-delegation-worker")
    parent_source = "harness.opencode.ux34.delegationparent"
    parent_session = "ses_ux34_delegation_parent"
    child_source = "harness.opencode.ux34.delegationchild"
    child_session = "ses_ux34_delegation_child"
    parent_db = f.home / "parent.db"
    child_db = f.home / "child.db"
    ux._single_turn_db(
        parent_db,
        base,
        parent_session,
        project,
        "Delegated failure review",
        request="Review the payment retry work delegated to the worker.",
        reply="Reviewed the worker retry change; a delegated worker failed.",
        outcome="succeeded",
        finished=True,
    )
    ux._single_turn_db(
        child_db,
        base,
        child_session,
        project,
        "Worker retry failure",
        request="Update the payment retry guard and run checkout tests.",
        reply="The payment retry guard update did not complete because the test failed.",
        tools=[
            {
                "call_id": "call_child_fail",
                "name": "shell",
                "command": "pytest tests -q",
                "exit_code": 1,
                "output": CANARY + "-child-fail-output",
            }
        ],
        outcome="failed",
        finished=True,
    )
    with closing(sqlite3.connect(child_db)) as db:
        db.execute(
            "UPDATE session_v2 SET parent_id=? WHERE id=?",
            (parent_session, child_session),
        )
        db.commit()
    config = ux._configure_multi(
        f,
        [
            ("opencode", parent_source, parent_db),
            ("opencode", child_source, child_db),
        ],
    )
    meta = ux._finish_opencode_fixture(
        f,
        config,
        parent_source,
        parent_session,
        "Delegated failure review",
        project,
        grant=True,
        expected={
            "scenario": "delegated-worker-failure",
            "request": "Review the payment retry work delegated to the worker.",
            "reply": "Reviewed the worker retry change; a delegated worker failed.",
            "worker_source": child_source,
            "worker_session": child_session,
            "worker_title": "Worker retry failure",
            "worker_failed_check": "pytest",
            "delegation_parent_completed": True,
        },
        extra_sessions=[
            {
                "source": child_source,
                "session": child_session,
                "title": "Worker retry failure",
                "parent_session": parent_session,
            }
        ],
    )
    ux._grant(f, config, child_source, enable=True)
    child_task = str(
        f.data(
            "task",
            "add",
            "--title",
            "Worker retry failure",
            "--workspace",
            project,
        )["id"]
    )
    f.cli(
        "task",
        "link",
        child_task,
        "--source-id",
        child_source,
        "--session-id",
        child_session,
    )
    meta["synthetic_only"] = True
    meta["synthetic_label"] = SYNTHETIC_LABEL
    meta["expected"]["synthetic_only"] = True
    meta["expected"]["worker_task_id"] = child_task
    return f, meta


def build_long_reply_conclusion(root: Path, bin_dir: Path, *, now: datetime | None = None):
    f, meta = _simple(
        root,
        bin_dir,
        now=now,
        scenario="long-reply-conclusion",
        title="Release readiness report",
        request=REQUEST_LONG,
        reply=REPLY_LONG,
        tools=[
            {
                "name": "read",
                "path": "/synthetic/not-shown/docs/release-checklist.md",
                "call_id": "call_long_read",
                "output": CANARY + "-long-tool-output",
            }
        ],
        expected={
            "reply": REPLY_LONG,
            "reply_bytes": len(REPLY_LONG.encode("utf-8")),
            "final_conclusion": "Do not deploy this release.",
            "min_reply_bytes": 9800,
        },
    )
    meta["expected"]["reply_bytes"] = len(REPLY_LONG.encode("utf-8"))
    assert meta["expected"]["reply_bytes"] >= 9800
    return f, meta


def _permission_fixture(
    root: Path,
    bin_dir: Path,
    *,
    now: datetime | None,
    scenario: str,
    title: str,
    revoke: bool = False,
):
    reply = "Restricted synthetic assistant answer. " + CANARY + " Reviewed the retry path."
    f, meta = _simple(
        root,
        bin_dir,
        now=now,
        scenario=scenario,
        title=title,
        request="Review the checkout retry path for dropped refunds.",
        reply=reply,
        tools=[
            {
                "name": "read",
                "path": "/synthetic/not-shown/src/checkout.rs",
                "call_id": "call_permission_read",
                "output": CANARY + "-permission-read-output",
            }
        ],
        grant=revoke,
        expected={
            "reply": reply,
            "permission": "revoked" if revoke else "no-grant",
            "reply_visible_expected": False,
            "hidden_markers": [
                "Agent reply hidden",
                "a Enable replies",
                "Permission required",
                "Reply access",
            ],
        },
    )
    if revoke:
        ux.set_assistant_grant(f, Path(meta["config"]), meta["source"], enable=False)
        meta["assistant_grant"] = False
        meta["expected"]["revoked"] = True
        meta["expected"]["reply_visible_expected"] = False
    else:
        meta["assistant_grant"] = False
        meta["expected"]["no_grant"] = True
        meta["expected"]["reply_visible_expected"] = False
    return f, meta


def build_permission_denied(root: Path, bin_dir: Path, *, now: datetime | None = None):
    return _permission_fixture(
        root,
        bin_dir,
        now=now,
        scenario="permission-denied",
        title="Permission review",
        revoke=False,
    )


def build_revoked(root: Path, bin_dir: Path, *, now: datetime | None = None):
    return _permission_fixture(
        root,
        bin_dir,
        now=now,
        scenario="revoked",
        title="Revoked reply review",
        revoke=True,
    )


def build_ten_agent_review(root: Path, bin_dir: Path, *, now: datetime | None = None):
    """Ten synthetic agents in one source for the two-minute review goal."""
    f = ux.Fixture(root, bin_dir)
    _, base = ux._base(now, minutes=10)
    project = ux._workspace(f, "ux34-ten-agents")
    source = "harness.opencode.ux34.tenagents"
    config = ux._configure_opencode(f, "ux34-ten", source, f.home / "opencode.db")
    db = ux._OpenCodeDb(f.home / "opencode.db", base)

    sessions = [
        ("Branch cleanup follow-up", "completed"),
        ("Retry guard implementation", "completed"),
        ("Checkout verification failure", "failed"),
        ("Payment code review", "completed"),
        ("Retry configuration research", "completed"),
        ("Active retry migration", "active"),
        ("Delegated retry review", "completed"),
        ("Worker retry failure", "failed"),
        ("Release readiness report", "completed"),
        ("Release cleanup failure", "failed"),
    ]
    session_ids = [f"ses_ux34_ten{index:02d}" for index in range(1, 11)]
    parent_session = session_ids[6]
    for index, (title, state) in enumerate(sessions):
        session = session_ids[index]
        updated = 160 - index * 12
        outcome = "failed" if state == "failed" else "succeeded"
        parent = parent_session if index == 7 else None
        db.session(
            session,
            project,
            title,
            started=max(0.0, updated - 40),
            updated=updated,
            outcome=outcome,
            parent=parent,
        )

    _add_turn(
        db,
        session=session_ids[0],
        tag="ten",
        turn=1,
        offset=0,
        request=REQUEST_BRANCH,
        reply="Removed three merged local branches and pruned stale refs.",
        tools=[{"name": "shell", "command": "git branch --merged", "exit_code": 0}],
    )
    _add_turn(
        db,
        session=session_ids[0],
        tag="ten",
        turn=2,
        offset=30,
        request=FOLLOWUP_BRANCH,
        reply=REPLY_BRANCH,
        tools=[{"name": "read", "path": "/synthetic/not-shown/.git/refs/heads/release-2.4"}],
    )
    _add_turn(
        db,
        session=session_ids[1],
        tag="ten",
        turn=1,
        offset=10,
        request="Implement the checkout retry guard and run checkout tests.",
        reply="Implemented the retry guard in src/checkout.rs and the checkout tests pass.",
        tools=[
            {"name": "edit", "path": "/synthetic/not-shown/src/checkout.rs"},
            {
                "name": "shell",
                "command": "pytest tests -q",
                "exit_code": 0,
            },
        ],
    )
    _add_turn(
        db,
        session=session_ids[2],
        tag="ten",
        turn=1,
        offset=20,
        request="Fix the failing checkout retry test.",
        reply="The retry fix is not complete: the checkout test still fails on the timeout branch.",
        tools=[
            {
                "name": "shell",
                "command": "cargo test -p checkout",
                "exit_code": 1,
            }
        ],
        outcome="failed",
    )
    _add_turn(
        db,
        session=session_ids[3],
        tag="ten",
        turn=1,
        offset=30,
        request="Review the checkout retry path for dropped refunds.",
        reply="Reviewed the checkout retry path; retries can drop the refund flag after timeout.",
        tools=[{"name": "read", "path": "/synthetic/not-shown/src/checkout.rs"}],
    )
    _add_turn(
        db,
        session=session_ids[4],
        tag="ten",
        turn=1,
        offset=40,
        request="Where is the checkout retry delay configured?",
        reply="The retry delay is configured in src/config.rs as RETRY_DELAY_MS, defaulting to 250 ms.",
        tools=[{"name": "read", "path": "/synthetic/not-shown/src/config.rs"}],
    )
    # Active session: no idle boundary and a running operation.
    db.message("msg_ten05_active_u", session_ids[5], "user", 10, 50, {
        "text": "Review the active checkout retry migration."
    })
    db.message("msg_ten05_active_a", session_ids[5], "assistant", 20, 51, {
        "content": [], "finish": "stop"
    })
    db.text_part(
        "msg_ten05_active_a",
        session_ids[5],
        0,
        51,
        "I am still checking the active migration and the checkout tests are running.",
    )
    db.tool_part(
        "msg_ten05_active_a",
        session_ids[5],
        1,
        52,
        call_id="call_ten_active",
        name="shell",
        command="pytest tests -q",
        status="running",
        output=CANARY + "-ten-active-output",
    )
    _add_turn(
        db,
        session=session_ids[6],
        tag="ten",
        turn=1,
        offset=60,
        request="Review the payment retry work delegated to the worker.",
        reply="Reviewed the worker retry change; a delegated worker failed.",
    )
    _add_turn(
        db,
        session=session_ids[7],
        tag="ten",
        turn=1,
        offset=70,
        request="Update the payment retry guard and run checkout tests.",
        reply="The payment retry guard update did not complete because the test failed.",
        tools=[
            {
                "name": "shell",
                "command": "pytest tests -q",
                "exit_code": 1,
            }
        ],
        outcome="failed",
    )
    _add_turn(
        db,
        session=session_ids[8],
        tag="ten",
        turn=1,
        offset=80,
        request=REQUEST_LONG,
        reply=REPLY_LONG,
        tools=[{"name": "read", "path": "/synthetic/not-shown/docs/release-checklist.md"}],
    )
    _add_turn(
        db,
        session=session_ids[9],
        tag="ten",
        turn=1,
        offset=90,
        request="Clean up merged branches after the failed verification.",
        reply="The branch cleanup stopped before deleting anything because verification failed.",
        tools=[
            {
                "name": "shell",
                "command": "git branch -d old-branch",
                "exit_code": 1,
            }
        ],
        outcome="failed",
    )
    db.commit()
    ux._collect_all(f, config)
    granted = ux._grant(f, config, source, enable=True)
    task_ids = {}
    for index, (title, _state) in enumerate(sessions):
        task_ids[title] = ux._add_task(f, title, source, session_ids[index], project)
    meta = _base_meta(
        f,
        scenario="ten-agent-review",
        title="Ten-agent review",
        source=source,
        session=session_ids[0],
        project=project,
        config=config,
        grant=granted,
        expected={
            "agent_count": 10,
            "titles": [title for title, _ in sessions],
            "session_ids": session_ids,
            "task_ids": task_ids,
            "attention_titles": [
                "Checkout verification failure",
                "Worker retry failure",
                "Release cleanup failure",
            ],
            "working_titles": ["Active retry migration"],
            "completed_titles": [
                "Branch cleanup follow-up",
                "Retry guard implementation",
                "Payment code review",
                "Retry configuration research",
                "Delegated retry review",
                "Release readiness report",
            ],
            "worker_parent_title": "Delegated retry review",
            "worker_title": "Worker retry failure",
        },
    )
    return f, meta


BUILDERS = {
    "branch-cleanup-followup": build_branch_cleanup_followup,
    "completed-implementation": build_completed_implementation,
    "failed-verification": build_failed_verification,
    "code-review-no-edits": build_code_review_no_edits,
    "research-no-checks": build_research_no_checks,
    "active-updating": build_active_updating,
    "delegated-worker-failure": build_delegated_worker_failure,
    "long-reply-conclusion": build_long_reply_conclusion,
    "ten-agent-review": build_ten_agent_review,
    "permission-denied": build_permission_denied,
    "revoked": build_revoked,
}


def build_fixture(scenario: str, root: Path, bin_dir: Path, now: datetime):
    builder = BUILDERS[scenario]
    root.mkdir(parents=True, exist_ok=True)
    f, meta = builder(root, bin_dir, now=now)
    meta["synthetic_only"] = True
    meta["synthetic_label"] = SYNTHETIC_LABEL
    return f, meta, f"ux34_validate_fixtures.{builder.__name__}"


def summarize_meta(scenario: str, builder_name: str, meta: dict, root: Path, fixture_db: Path) -> dict:
    keep = [
        "synthetic_only",
        "synthetic_label",
        "scenario",
        "source",
        "session",
        "title",
        "task_id",
        "project",
        "config",
        "assistant_grant",
        "assistant_kind",
        "worker_source",
        "worker_session",
        "worker_id",
        "extra_sessions",
    ]
    summary = {key: meta.get(key) for key in keep if key in meta}
    expected = meta.get("expected") or {}
    expected_summary = {}
    for key, value in expected.items():
        if key in {"assistant_events", "reply"} and isinstance(value, (list, str)):
            if isinstance(value, list):
                expected_summary["assistant_event_count"] = len(value)
            else:
                preview = value[:140]
                if CANARY in preview:
                    preview = preview.replace(CANARY, "[synthetic-canary]")
                expected_summary["reply_preview"] = preview
                expected_summary["reply_bytes"] = len(value.encode("utf-8"))
        elif isinstance(value, str) and len(value) > 220:
            expected_summary[key] = {"preview": value[:120], "bytes": len(value.encode("utf-8"))}
        elif isinstance(value, list):
            expected_summary[key] = value if len(value) <= 24 else {"count": len(value)}
        elif isinstance(value, dict):
            expected_summary[key] = {"keys": sorted(value)}
        else:
            expected_summary[key] = value
    summary.update(
        {
            "scenario": scenario,
            "fixture_builder": builder_name,
            "fixture_root": str(root),
            "fixture_db": str(fixture_db),
            "observation_count": len(meta.get("observations") or []),
            "expected_summary": expected_summary,
            "meta_sha256": hashlib.sha256(
                json.dumps(meta, sort_keys=True, default=str).encode()
            ).hexdigest(),
        }
    )
    return summary


if __name__ == "__main__":
    import argparse
    import tempfile

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scenario", choices=SCENARIOS)
    parser.add_argument("--bin-dir", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="ux34-validate-fixture-") as tmp:
        _, meta, _ = build_fixture(args.scenario, Path(tmp), args.bin_dir.resolve(), datetime.now(UTC))
        summary = summarize_meta(args.scenario, "", meta, Path(tmp), Path(tmp) / "history.sqlite")
        print(json.dumps(summary, indent=2))
