#!/usr/bin/env python3
"""Shared synthetic fixtures for the UX32 usability follow-up (no real histories).

Built by O and consumed read-only by E (decision/navigation checks) and H
(independent baseline/candidate captures). Every identifier and timestamp is
synthetic. No operator database is accepted.

Builders return ``(Fixture, metadata)``:

- ``build_overview(root, binaries, *, now=None)``: completed delegated review
  with an earlier failed attempt, partial history, no recorded checks and a
  reported edit whose target is not displayed in Overview.
- ``build_overview_failure(root, binaries, *, now=None)``: completed run with a
  known failed shell operation (exact source/session/turn/operation).
- ``build_classic(root, binaries, *, now=None)``: 22 historical failed or
  interrupted runs plus one separate live approval request.
- ``build_work_log(root, binaries, *, now=None)``: OpenCode SQLite history with
  interleaved unsupported-message diagnostics, three repeated successful shell
  operations, a user request, an unresolved started operation and a failure.
"""

from __future__ import annotations

import hashlib
import json
import sqlite3
from contextlib import closing
from datetime import UTC, datetime, timedelta
from pathlib import Path

from fixture import CANARY, Fixture

ROOT = Path(__file__).resolve().parents[2]
# UX34 Review renders the authorized user request as its REQUEST section.
# Keep requests synthetic but non-secret; CANARY stays in tool output, edit
# payloads and diagnostic noise so every canary assertion still guards private
# recorded payloads.
OVERVIEW_REQUEST = "Check the delegated checkout review."
WORKER_REQUEST = "Review the delegated worker task."
OVERVIEW_FAILURE_REQUEST = "Inspect the checkout verification failure."
CLASSIC_REQUEST = "Review the historical checkout run."
WORK_LOG_REQUEST = "Run the checkout tests and build."
OPENCODE_SCHEMA = (
    ROOT / "crates/test-support/fixtures/native_review/opencode-2.2.5.synthetic.json"
)


def _base(now: datetime | None, *, minutes: int = 6) -> tuple[datetime, datetime]:
    now = now or datetime.now(UTC)
    base = now - timedelta(minutes=minutes)
    if base.astimezone().date() != now.astimezone().date():
        base = now - timedelta(seconds=30)
    return now, base


def _stamp(base: datetime, offset: float) -> str:
    return (
        (base + timedelta(seconds=offset))
        .isoformat(timespec="milliseconds")
        .replace("+00:00", "Z")
    )


def _ms(base: datetime, offset: float) -> int:
    return int((base + timedelta(seconds=offset)).timestamp() * 1000)


def _workspace(f: Fixture, name: str) -> Path:
    path = f.home / name
    path.mkdir(exist_ok=True)
    return path


def _add_task(f: Fixture, title: str, source: str, session: str, project: Path) -> str:
    task = str(f.data("task", "add", "--title", title, "--workspace", project)["id"])
    f.cli("task", "link", task, "--source-id", source, "--session-id", session)
    return task


def _plugin(f: Fixture, provider: str) -> dict:
    binary = f.bin / f"agenturm-{provider}-harness"
    return {
        "plugin_id": f"example.rust-{provider}-harness",
        "adapter": str(binary),
        "protocol": 1,
        "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "features": ["source-adapter/1", "configured-root/1"],
        "observation_format": "agenturm-observations/1",
    }


def _configure(f: Fixture, entries: list[tuple[str, str, str, list[dict] | Path]]) -> Path:
    """Write pinned catalog/sources for JSONL rows or an existing SQLite path."""
    plugins: dict[str, dict] = {}
    sources = []
    for provider, label, source_id, payload in entries:
        plugin = _plugin(f, provider)
        plugins.setdefault(plugin["plugin_id"], plugin)
        if isinstance(payload, Path):
            root = payload
        else:
            root = f.home / f"{label}.jsonl"
            root.write_text("".join(json.dumps(row) + "\n" for row in payload))
        sources.append(
            {
                "plugin_id": plugin["plugin_id"],
                "source_root": str(root),
                "source_id": source_id,
            }
        )
    (f.home / "catalog.json").write_text(
        json.dumps({"version": 1, "plugins": list(plugins.values())})
    )
    config = f.home / "sources.json"
    config.write_text(
        json.dumps(
            {
                "version": 2,
                "plugin_host": str(f.bin / "agenturm-plugin-host"),
                "plugin_catalog": "catalog.json",
                "sources": sources,
            }
        )
    )
    return config


def _pi(base: datetime, offset: float, event: str, role: str, **fields) -> dict:
    return {
        "type": "message",
        "id": event,
        "timestamp": _stamp(base, offset),
        "message": {"role": role, **fields},
    }


def _pi_header(base: datetime, offset: float, session: str, cwd: Path, **fields) -> dict:
    return {
        "type": "session",
        "id": session,
        "timestamp": _stamp(base, offset),
        "cwd": str(cwd),
        **fields,
    }


def _collect_all(f: Fixture, config: Path, *, attempts: int = 12) -> None:
    """Run bounded polls until the configured adapters stop committing rows."""
    previous = -1
    for _ in range(attempts):
        f.cli("collect", "--config", config)
        with closing(sqlite3.connect(f.db)) as db:
            total = db.execute("SELECT COUNT(*) FROM agenturm_observations").fetchone()[0]
        if total == previous:
            return
        previous = total
    raise RuntimeError("synthetic collection did not settle")


def _codex(base: datetime, offset: float, payload: dict) -> dict:
    return {
        "type": "event_msg",
        "timestamp": _stamp(base, offset),
        "payload": payload,
    }


def build_overview(root, binaries, *, now: datetime | None = None):
    """Completed delegated review with one earlier failure and partial history."""
    f = Fixture(root, binaries)
    now, base = _base(now, minutes=5)
    project = _workspace(f, "ux32-overview-web")
    source = "harness.pi.ux32overview"
    session = "ux32-overview-session"
    child_source = "harness.pi.ux32overviewworker"
    child_session = "ux32-overview-worker"

    rows = [_pi_header(base, 0, session, project)]
    # More retained observations than the cockpit page bound (500), all older
    # than the decisive tail. The loaded page is partial; the tail stays intact.
    for index in range(300):
        rows.append(
            _pi(
                base,
                1 + index / 100,
                f"ux32-filler-{index:03d}",
                "assistant",
                stopReason="toolUse",
                content=[],
            )
        )
    rows.extend(
        [
            _pi(base, 60, "ux32-overview-request", "user", content=OVERVIEW_REQUEST),
            _pi(
                base,
                61,
                "ux32-overview-earlier-failure",
                "bashExecution",
                command="./scripts/check-local.sh",
                exitCode=1,
                cancelled=False,
                output=CANARY,
            ),
            _pi(
                base,
                62,
                "ux32-overview-edit",
                "assistant",
                stopReason="toolUse",
                content=[
                    {
                        "type": "toolCall",
                        "id": "ux32-overview-edit-call",
                        "name": "edit",
                        "arguments": {
                            "path": "src/checkout.rs",
                            "oldText": CANARY,
                            "newText": "updated",
                        },
                    }
                ],
            ),
            _pi(
                base,
                63,
                "ux32-overview-edit-result",
                "toolResult",
                toolCallId="ux32-overview-edit-call",
                toolName="edit",
                isError=False,
                content=CANARY,
            ),
            _pi(base, 64, "ux32-overview-complete", "assistant", stopReason="stop", content=[]),
        ]
    )
    child_rows = [
        _pi_header(
            base,
            30,
            child_session,
            project,
            sessionId=child_session,
            parentSessionId=session,
            agentId="review-worker",
        ),
        _pi(base, 31, "ux32-overview-worker-request", "user", content=WORKER_REQUEST),
        _pi(base, 32, "ux32-overview-worker-complete", "assistant", stopReason="stop", content=[]),
    ]
    config = _configure(
        f,
        [
            ("pi", "ux32-overview", source, rows),
            ("pi", "ux32-overview-worker", child_source, child_rows),
        ],
    )
    _collect_all(f, config)
    task = _add_task(f, "Delegated review", source, session, project)
    return f, {
        "source": source,
        "session": session,
        "title": "Delegated review",
        "task_id": task,
        "project": str(project),
        "worker_source": child_source,
        "worker_session": child_session,
        "worker_id": "review-worker",
        "earlier_failure_marker": "ux32-overview-earlier-failure",
        "expected": {
            "outcome": "completed",
            "partial_history": True,
            "checks_absent": True,
            "earlier_failure": True,
            "edit_target_unshown": True,
        },
    }


def build_overview_failure(root, binaries, *, now: datetime | None = None):
    """Completed run with a known failed shell operation for direct navigation."""
    f = Fixture(root, binaries)
    now, base = _base(now, minutes=4)
    project = _workspace(f, "ux32-overview-api")
    source = "harness.pi.ux32overviewfailure"
    session = "ux32-overview-failure-session"
    rows = [
        _pi_header(base, 0, session, project),
        _pi(base, 10, "ux32-failure-request", "user", content=OVERVIEW_FAILURE_REQUEST),
        _pi(
            base,
            20,
            "ux32-failure-call",
            "assistant",
            stopReason="toolUse",
            content=[
                {
                    "type": "toolCall",
                    "id": "ux32-failure-operation",
                    "name": "bash",
                    "arguments": {"command": "./scripts/verify-checkout.sh"},
                }
            ],
        ),
        _pi(
            base,
            25,
            "ux32-failure-result",
            "toolResult",
            toolCallId="ux32-failure-operation",
            toolName="bash",
            isError=True,
            content=CANARY,
        ),
        _pi(base, 30, "ux32-failure-complete", "assistant", stopReason="stop", content=[]),
    ]
    config = _configure(f, [("pi", "ux32-overview-failure", source, rows)])
    _collect_all(f, config)
    task = _add_task(f, "Checkout failure", source, session, project)
    return f, {
        "source": source,
        "session": session,
        "title": "Checkout failure",
        "task_id": task,
        "project": str(project),
        "native_operation": "ux32-failure-operation",
        "expected": {
            "known_failure": True,
            "operation_failed": True,
            "turn_request": "ux32-failure-request",
        },
    }


def build_classic(root, binaries, *, now: datetime | None = None):
    """22 historical failed/interrupted runs plus a separate live request."""
    f = Fixture(root, binaries)
    now, base = _base(now, minutes=30)
    entries = []
    failures = []
    schema = json.loads(OPENCODE_SCHEMA.read_text())["schema"]
    project = _workspace(f, "ux32-historical-opencode")
    # Native recent OpenCode selection covers up to ten sessions per source,
    # so the 22 historical sessions use three synthetic SQLite sources.
    groups = [
        (0, 8, "failed"),
        (8, 8, "failed"),
        (16, 6, "interrupted"),
    ]
    for group_index, (start, count, stopped) in enumerate(groups):
        source = f"harness.opencode.ux32classic{group_index}"
        database = f.home / f"classic-opencode-{group_index}.db"
        with closing(sqlite3.connect(database)) as db:
            db.execute("PRAGMA journal_mode=DELETE")
            for statement in schema:
                db.execute(statement)
            for local in range(count):
                index = start + local
                session = f"ses_ux32hist{index:02d}"
                created = _ms(base, index * 5)
                updated = _ms(base, index * 5 + 2)
                db.execute(
                    """INSERT INTO session_v2
                       (id, project_id, slug, directory, title, version, agent, model,
                        time_created, time_updated, time_busy, time_idle, idle_outcome)
                       VALUES(?, 'ux32', ?, ?, NULL, '2.2.5', 'build', 'synthetic',
                              ?, ?, NULL, NULL, ?)""",
                    (session, session, str(project), created, updated, stopped),
                )
                db.executemany(
                    "INSERT INTO session_message VALUES(?,?,?,?,?,?,?)",
                    [
                        (
                            f"msg_{index:02d}_user",
                            session,
                            "user",
                            10,
                            created,
                            created,
                            json.dumps({"text": CLASSIC_REQUEST}),
                        ),
                        (
                            f"msg_{index:02d}_idle",
                            session,
                            "idle",
                            20,
                            updated,
                            updated,
                            json.dumps({"outcome": stopped}),
                        ),
                    ],
                )
            db.commit()
        entries.append(("opencode", f"ux32-classic-{group_index}", source, database))
        label = "Failed" if stopped == "failed" else "Interrupted"
        for local in range(count):
            index = start + local
            failures.append(
                {
                    "source": source,
                    "session": f"ses_ux32hist{index:02d}",
                    "reason": "error" if stopped == "failed" else "aborted",
                    "title": f"Historical {label.lower()} run {index + 1:02d}",
                }
            )

    live_source = "harness.codex.ux32live"
    live_session = "ux32-live-request-session"
    live_project = _workspace(f, "ux32-live-queue")
    live_rows = [
        {
            "type": "session_meta",
            "timestamp": _stamp(base, 200),
            "payload": {"id": live_session, "cwd": str(live_project)},
        },
        _codex(base, 201, {"type": "task_started", "turn_id": "ux32-live-turn"}),
        _codex(
            base,
            202,
            {
                "type": "approval_request",
                "turn_id": "ux32-live-turn",
                "request_id": "ux32-live-approval",
            },
        ),
    ]
    entries.append(("codex", "ux32-live-request", live_source, live_rows))
    config = _configure(f, entries)
    _collect_all(f, config)

    for item in failures:
        item["task_id"] = _add_task(f, item["title"], item["source"], item["session"], project)
    live_task = _add_task(
        f, "Live approval needed", live_source, live_session, live_project
    )
    return f, {
        "failures": failures,
        "historical_failed": 16,
        "historical_interrupted": 6,
        "historical_total": 22,
        "live": {
            "source": live_source,
            "session": live_session,
            "task_id": live_task,
            "title": "Live approval needed",
            "turn": "ux32-live-turn",
            "project": str(live_project),
        },
        "expected": {
            "total_sessions": 23,
            "failed_interrupted_filter": 22,
            "attention_filter": 23,
            "live_pending_requests": 1,
        },
    }


def _opencode_database(path: Path, base: datetime, session: str, project: Path) -> None:
    schema = json.loads(OPENCODE_SCHEMA.read_text())["schema"]
    t0 = _ms(base, 0)
    with closing(sqlite3.connect(path)) as db:
        db.execute("PRAGMA journal_mode=DELETE")
        for statement in schema:
            db.execute(statement)
        db.execute(
            """INSERT INTO session_v2
               (id, project_id, slug, directory, title, version, agent, model,
                time_created, time_updated, time_busy, time_idle, idle_outcome)
               VALUES(?, 'ux32', 'ux32-work-log', ?, 'Work log fixture', '2.2.5',
                      'build', 'synthetic', ?, ?, NULL, NULL, 'succeeded')""",
            (session, str(project), t0, _ms(base, 260)),
        )
        messages = []

        def message(native, kind, seq, offset, data):
            messages.append(
                (
                    native,
                    session,
                    kind,
                    seq,
                    _ms(base, offset),
                    _ms(base, offset),
                    json.dumps(data),
                )
            )

        message("msg_ux32_user", "user", 10, 0, {"text": WORK_LOG_REQUEST})
        message("msg_ux32_noise_1", "system", 11, 10, {"private": CANARY})
        for index, (seq, offset) in enumerate([(20, 20), (30, 30), (40, 40)], start=1):
            message(
                f"msg_ux32_success_{index}",
                "assistant",
                seq,
                offset,
                {
                    "content": [
                        {
                            "type": "tool",
                            "id": f"call-ux32-success-{index}",
                            "name": "shell",
                            "state": {
                                "status": "completed",
                                "input": {"command": "pytest tests/test_checkout.py"},
                                "metadata": {"exit": 0, "status": "completed"},
                            },
                        }
                    ]
                },
            )
            message(
                f"msg_ux32_noise_{index + 1}",
                "compaction",
                seq + 1,
                offset + 1,
                {"private": CANARY},
            )
        message("msg_ux32_noise_5", "system", 45, 45, {"private": CANARY})
        message(
            "msg_ux32_started",
            "assistant",
            50,
            50,
            {
                "content": [
                    {
                        "type": "tool",
                        "id": "call-ux32-started",
                        "name": "shell",
                        "state": {
                            "status": "running",
                            "input": {"command": "cargo build --workspace"},
                            "metadata": {},
                        },
                    }
                ]
            },
        )
        message(
            "msg_ux32_failed",
            "assistant",
            60,
            60,
            {
                "content": [
                    {
                        "type": "tool",
                        "id": "call-ux32-failed",
                        "name": "shell",
                        "state": {
                            "status": "completed",
                            "input": {"command": "cargo test -p checkout"},
                            "metadata": {"exit": 1, "status": "completed"},
                        },
                    }
                ]
            },
        )
        message("msg_ux32_idle", "idle", 70, 70, {"outcome": "succeeded"})
        db.executemany(
            "INSERT INTO session_message VALUES(?,?,?,?,?,?,?)", messages
        )
        db.commit()


def build_work_log(root, binaries, *, now: datetime | None = None):
    """OpenCode work-log fixture with diagnostics, repeats, start and failure."""
    f = Fixture(root, binaries)
    now, base = _base(now, minutes=3)
    project = _workspace(f, "ux32-worklog")
    source = "harness.opencode.ux32worklog"
    session = "ses_ux32worklog"
    database = f.home / "opencode.db"
    _opencode_database(database, base, session, project)
    config = _configure(f, [("opencode", "ux32-worklog", source, database)])
    _collect_all(f, config)
    task = _add_task(f, "Checkout work log", str(source), session, project)
    return f, {
        "source": source,
        "session": session,
        "title": "Checkout work log",
        "task_id": task,
        "project": str(project),
        "expected": {
            "unsupported_diagnostics": 5,
            "repeated_shell_successes": 3,
            "repeated_shell_command": "pytest tests/test_checkout.py",
            "unresolved_start_command": "cargo build --workspace",
            "failed_command": "cargo test -p checkout",
            "user_requests": 1,
        },
    }


if __name__ == "__main__":
    import argparse
    import tempfile

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "kind",
        choices=["overview", "overview-failure", "classic", "work-log"],
    )
    parser.add_argument("--bin-dir", type=Path, required=True)
    args = parser.parse_args()
    builders = {
        "overview": build_overview,
        "overview-failure": build_overview_failure,
        "classic": build_classic,
        "work-log": build_work_log,
    }
    with tempfile.TemporaryDirectory(prefix="ux32-fixture-") as tmp:
        _, meta = builders[args.kind](tmp, args.bin_dir)
        print(json.dumps(meta, indent=1, default=str))
