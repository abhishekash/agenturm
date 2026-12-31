#!/usr/bin/env python3
"""Synthetic fixtures for the ux31 usability overhaul (no real histories).

- build_six_agents(root, binaries, now=...) -> six agents across four projects
  with a pending approval, a fail/pass/later-edit review gap, a failed check,
  a quiet running session and completed outcomes. Each source has its original
  JSONL transcript so a scripted or human return-to-work check can compare the
  cockpit against reopening the transcripts.
- build_large_archive(root, binaries, prompts=256, unrelated=100_000) -> one
  source with 256 (or N) prompts plus unrelated events in another session, and
  an operations session with a failed command and a reported edit. All source
  files remain in the disposable fixture home so source verification is real.
- build_wait_gap reuse is intentionally not duplicated; H already captured it.

Every timestamp and identifier is synthetic. No operator database is accepted.
"""

from __future__ import annotations

import json
from datetime import UTC, datetime, timedelta
from pathlib import Path

from fixture import CANARY, Fixture, configured_harnesses


def _workspace(fixture: Fixture, name: str) -> Path:
    path = fixture.home / name
    path.mkdir(exist_ok=True)
    return path


def _add_task(fixture: Fixture, title: str, source: str, session: str, project: Path) -> str:
    task = str(
        fixture.data(
            "task",
            "add",
            "--title",
            title,
            "--workspace",
            project,
        )["id"]
    )
    fixture.cli("task", "link", task, "--source-id", source, "--session-id", session)
    return task


def _stamp(base: datetime, offset: int) -> str:
    return (
        (base + timedelta(seconds=offset))
        .isoformat(timespec="milliseconds")
        .replace("+00:00", "Z")
    )


def _pi_message(base: datetime, offset: int, event: str, role: str, **data) -> dict:
    return {
        "type": "message",
        "id": event,
        "timestamp": _stamp(base, offset),
        "message": {"role": role, **data},
    }


def _codex_event(base: datetime, offset: int, payload: dict) -> dict:
    return {
        "type": "event_msg",
        "timestamp": _stamp(base, offset),
        "payload": payload,
    }


def _claude(
    base: datetime, offset: int, session: str, event: str, role: str, **data
) -> dict:
    return {
        "type": role,
        "sessionId": session,
        "uuid": event,
        "timestamp": _stamp(base, offset),
        "message": {**data},
    }


def build_six_agents(root, binaries, *, now: datetime | None = None):
    """Six synthetic agents across four projects; returns fixture and metadata."""
    f = Fixture(root, binaries)
    now = now or datetime.now(UTC)
    base = now - timedelta(minutes=6)
    if base.astimezone().date() != now.astimezone().date():
        base = now - timedelta(seconds=120)

    web = _workspace(f, "payments-web")
    api = _workspace(f, "payments-api")
    receipts = _workspace(f, "receipts")
    mobile = _workspace(f, "mobile-checkout")
    projects = [web, api, receipts, mobile]

    pi_a = "harness.pi.six-a"
    pi_b = "harness.pi.six-b"
    pi_c = "harness.pi.six-c"
    pi_d = "harness.pi.six-d"
    codex_a = "harness.codex.six-e"
    codex_b = "harness.codex.six-f"
    session_a = "six-session-pi-a"
    session_b = "six-session-pi-b"
    session_c = "six-session-pi-c"
    session_d = "six-session-pi-d"
    session_e = "six-session-codex-e"
    session_f = "six-session-codex-f"

    rows_a = [
        {"type": "session", "id": session_a, "timestamp": _stamp(base, 0), "cwd": str(web)},
        _pi_message(base, 10, "six-a-request", "user", content=CANARY),
        _pi_message(
            base,
            30,
            "six-a-fail",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        _pi_message(
            base,
            45,
            "six-a-pass",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=0,
            cancelled=False,
        ),
        _pi_message(
            base,
            70,
            "six-a-later-edit",
            "assistant",
            stopReason="toolUse",
            content=[
                {
                    "type": "toolCall",
                    "id": "six-a-edit-call",
                    "name": "edit",
                    "arguments": {
                        "path": "src/checkout.rs",
                        "oldText": "original",
                        "newText": "updated",
                    },
                }
            ],
        ),
        _pi_message(base, 80, "six-a-stop", "assistant", stopReason="stop", content=[]),
    ]
    rows_b = [
        {"type": "session", "id": session_b, "timestamp": _stamp(base, 0), "cwd": str(receipts)},
        _pi_message(base, 20, "six-b-request", "user", content=CANARY),
        _pi_message(
            base,
            40,
            "six-b-fail",
            "bashExecution",
            command="cargo test -p receipts",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        _pi_message(
            base,
            55,
            "six-b-pass",
            "bashExecution",
            command="cargo test -p exports",
            exitCode=0,
            cancelled=False,
        ),
        _pi_message(base, 70, "six-b-stop", "assistant", stopReason="stop", content=[]),
    ]
    rows_c = [
        {"type": "session", "id": session_c, "timestamp": _stamp(base, 0), "cwd": str(api)},
        _pi_message(base, 15, "six-c-request", "user", content="Checkout review"),
        _pi_message(
            base,
            35,
            "six-c-pass",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=0,
            cancelled=False,
        ),
        _pi_message(base, 50, "six-c-stop", "assistant", stopReason="stop", content=[]),
    ]
    rows_d = [
        {"type": "session", "id": session_d, "timestamp": _stamp(base, 0), "cwd": str(mobile)},
        _pi_message(base, 20, "six-d-request", "user", content="Fix mobile crash"),
        _pi_message(
            base,
            45,
            "six-d-tool",
            "assistant",
            stopReason="toolUse",
            content=[
                {
                    "type": "toolCall",
                    "id": "six-d-read",
                    "name": "read",
                    "arguments": {"path": "src/app.rs"},
                }
            ],
        ),
    ]
    rows_e = [
        {"type": "session_meta", "payload": {"id": session_e, "cwd": str(api)}},
        _codex_event(base, 10, {"type": "task_started", "turn_id": "six-turn-e"}),
        _codex_event(
            base,
            35,
            {
                "type": "approval_request",
                "turn_id": "six-turn-e",
                "request_id": "six-raw-request-e",
            },
        ),
    ]
    rows_f = [
        {"type": "session_meta", "payload": {"id": session_f, "cwd": str(receipts)}},
        _codex_event(base, 10, {"type": "task_started", "turn_id": "six-turn-f"}),
        _codex_event(base, 25, {"type": "task_complete", "turn_id": "six-turn-f"}),
    ]

    config = configured_harnesses(
        f,
        [
            ("pi", "six-web-gap", pi_a, rows_a),
            ("pi", "six-receipts-fail", pi_b, rows_b),
            ("pi", "six-api", pi_c, rows_c),
            ("pi", "six-mobile", pi_d, rows_d),
            ("codex", "six-refund", codex_a, rows_e),
            ("codex", "six-archive", codex_b, rows_f),
        ],
    )
    f.cli("collect", "--config", config)

    tasks = {}
    tasks["gap"] = _add_task(f, "Checkout review", pi_a, session_a, web)
    tasks["failed"] = _add_task(f, "Receipt exporter", pi_b, session_b, receipts)
    tasks["api"] = _add_task(f, "Checkout review", pi_c, session_c, api)
    tasks["working"] = _add_task(f, "Fix mobile crash", pi_d, session_d, mobile)
    tasks["pending"] = _add_task(f, "Approve refund", codex_a, session_e, api)
    tasks["done"] = _add_task(f, "Archive cleanup", codex_b, session_f, receipts)

    transcripts = {
        "gap": f.home / "six-web-gap.jsonl",
        "failed": f.home / "six-receipts-fail.jsonl",
        "api": f.home / "six-api.jsonl",
        "working": f.home / "six-mobile.jsonl",
        "pending": f.home / "six-refund.jsonl",
        "done": f.home / "six-archive.jsonl",
    }
    return f, {
        "base": base,
        "projects": [str(p) for p in projects],
        "tasks": tasks,
        "transcripts": transcripts,
        "expected": {
            "pending": {"source": codex_a, "session": session_e, "task": "Approve refund"},
            "review_gap": {
                "source": pi_a,
                "session": session_a,
                "task": "Checkout review",
                "project": "payments-web",
                "latest_edit": "src/checkout.rs",
            },
            "failed": {"source": pi_b, "session": session_b, "task": "Receipt exporter"},
            "working": {"source": pi_d, "session": session_d, "task": "Fix mobile crash"},
            "agents": 6,
            "projects": 4,
        },
    }


def build_large_archive(
    root,
    binaries,
    *,
    prompts: int = 256,
    unrelated: int = 100_000,
    now: datetime | None = None,
):
    """Build a synthetic archive with N prompts and many unrelated events."""
    if prompts < 1:
        raise ValueError("prompts must be positive")
    if unrelated < 0:
        raise ValueError("unrelated must be non-negative")
    f = Fixture(root, binaries)
    now = now or datetime.now(UTC)
    base = now - timedelta(hours=3)
    if base.astimezone().date() != now.astimezone().date():
        base = now - timedelta(minutes=30)

    timing_source = "harness.pi.timing-a"
    ops_source = "harness.pi.timing-ops"
    volume_source = "harness.pi.timing-b"
    session = "timing-session"
    volume_session = "timing-unrelated"
    ops_session = "timing-operations"
    project = _workspace(f, "payments-web")

    timing_rows = [
        {"type": "session", "id": session, "timestamp": _stamp(base, 0), "cwd": str(project)}
    ]
    for i in range(prompts):
        timing_rows.append(
            _pi_message(
                base,
                10 + i,
                f"timing-prompt-{i:04d}",
                "user",
                content=f"Synthetic request {i + 1:03d}",
            )
        )
    # Failure and edit evidence live in the measured session after the prompts,
    # so failures and changes screens have real adapter-backed rows to open.
    timing_rows.append(
        _pi_message(
            base,
            20 + prompts,
            "timing-check-failed",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        )
    )
    timing_rows.append(
        _pi_message(
            base,
            30 + prompts,
            "timing-edit-later",
            "assistant",
            stopReason="toolUse",
            content=[
                {
                    "type": "toolCall",
                    "id": "timing-session-edit-call",
                    "name": "edit",
                    "arguments": {
                        "path": "src/checkout.rs",
                        "oldText": "old",
                        "newText": "new",
                    },
                }
            ],
        )
    )
    # An operations session keeps failure and edit evidence available in the
    # same archive without adding prompt rows to the measured session.
    ops_rows = [
        {"type": "session", "id": ops_session, "timestamp": _stamp(base, 5), "cwd": str(project)},
        _pi_message(base, 15, "timing-ops-request", "user", content=CANARY),
        _pi_message(
            base,
            30,
            "timing-ops-fail",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        _pi_message(
            base,
            45,
            "timing-ops-edit",
            "assistant",
            stopReason="toolUse",
            content=[
                {
                    "type": "toolCall",
                    "id": "timing-edit-call",
                    "name": "edit",
                    "arguments": {
                        "path": "src/checkout.rs",
                        "oldText": "old",
                        "newText": "new",
                    },
                }
            ],
        ),
    ]

    # The unrelated scale events are written directly as observation rows
    # after the adapter-backed seed; the configured volume source and its
    # transcript remain real, and the measured prompt source is collected
    # through its configured adapter with source verification intact.
    volume_rows = [
        {
            "type": "session",
            "id": volume_session,
            "timestamp": _stamp(base, -7200),
            "cwd": str(project),
        }
    ]
    config = configured_harnesses(
        f,
        [
            ("pi", "timing-prompts", timing_source, timing_rows),
            ("pi", "timing-ops", ops_source, ops_rows),
            ("pi", "timing-volume", volume_source, volume_rows),
        ],
    )
    import sqlite3

    previous = -1
    for _ in range(5):
        f.cli("collect", "--config", config)
        with sqlite3.connect(f.db) as db:
            total = db.execute(
                "SELECT COUNT(*) FROM agenturm_observations WHERE source_id = ?",
                (timing_source,),
            ).fetchone()[0]
        if total == previous:
            break
        previous = total
    if unrelated:
        import hashlib

        with sqlite3.connect(f.db) as db:
            row = db.execute(
                "SELECT request_id FROM agenturm_ingest_receipts WHERE source_id = ? LIMIT 1",
                (volume_source,),
            ).fetchone()
            if row is None:
                request_id = hashlib.sha256(b"ux31-unrelated-volume").hexdigest()
                db.execute(
                    "INSERT OR IGNORE INTO agenturm_ingest_receipts(request_id, source_id, batch_digest, event_count) VALUES(?, ?, ?, ?)",
                    (request_id, volume_source, hashlib.sha256(b"ux31-volume-batch").hexdigest(), unrelated),
                )
            else:
                request_id = row[0]
            first_ns = int((base - timedelta(hours=2)).timestamp() * 1_000_000_000)
            rows = (
                (
                    volume_source,
                    f"volume-event-{i:06d}",
                    0,
                    request_id,
                    hashlib.sha256(f"volume-event-{i:06d}".encode()).hexdigest(),
                    "session",
                    volume_session,
                    None,
                    None,
                    None,
                    first_ns + i,
                    '{"kind":"message","role":"assistant"}',
                )
                for i in range(unrelated)
            )
            db.executemany(
                "INSERT OR IGNORE INTO agenturm_observations "
                "(source_id, event_id, revision, request_id, event_digest, scope, session_id, worker_id, turn_id, operation_id, observed_at_unix_ns, kind_json) "
                "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                rows,
            )
            db.commit()
    _add_task(f, "Timing checkout review", timing_source, session, project)
    return f, {
        "base": base,
        "session": session,
        "source": timing_source,
        "volume_source": volume_source,
        "ops_source": ops_source,
        "ops_session": ops_session,
        "prompts": prompts,
        "unrelated": unrelated,
        "project": str(project),
        "first_marker": "Synthetic request 001",
        "latest_marker": f"Synthetic request {prompts:03d}",
        "transcript": f.home / "timing-prompts.jsonl",
    }


if __name__ == "__main__":
    import argparse
    import tempfile

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=["six", "large"])
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--prompts", type=int, default=256)
    parser.add_argument("--unrelated", type=int, default=100_000)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="ux31-fixture-") as root:
        if args.kind == "six":
            _, meta = build_six_agents(root, args.bin_dir)
        else:
            _, meta = build_large_archive(
                root, args.bin_dir, prompts=args.prompts, unrelated=args.unrelated
            )
        print(json.dumps({k: str(v) if isinstance(v, Path) else v for k, v in meta.items() if k != "transcripts"}, indent=1, default=str))
