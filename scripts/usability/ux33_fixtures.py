#!/usr/bin/env python3
"""Shared synthetic fixtures for the focused UX33 review experience.

Every identifier, timestamp, project path, request, reply, tool input and
output is synthetic. No operator history database or personal home directory
is accepted or read. Builders return ``(Fixture, metadata)`` and use the real
configured adapter and content-grant path for OpenCode reply disclosure.

Scenarios cover implementation, review without checks, research, failure or
interruption, contradictory claim versus observed failed check, delegation,
a pending third turn, and an unsupported-provider fallback.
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
OPENCODE_SCHEMA = (
    ROOT / "crates/test-support/fixtures/native_review/opencode-2.2.5.synthetic.json"
)
ASSISTANT_KIND = "opencode.assistant_text"

# Safe synthetic visible text (suitable for before/after frames).
REQUEST_REVIEW = "Review the checkout retry path for dropped refunds."
REPLY_REVIEW = (
    "Reviewed the checkout retry path. Retries drop the refund flag after a "
    "timeout, so failed refunds can be reported as settled.\n\n"
    "Restore the flag before retrying and add a regression test."
)
REQUEST_RESEARCH = "Where is the checkout retry delay configured?"
REPLY_RESEARCH = (
    "The retry delay is configured in src/config.rs as RETRY_DELAY_MS, "
    "defaulting to 250 ms. Changing it only affects new sessions."
)
REQUEST_IMPLEMENT = "Implement the checkout retry guard and run checkout tests."
REPLY_IMPLEMENT = (
    "Implemented the retry guard in src/checkout.rs. The refund flag is "
    "restored before each retry and the checkout tests pass."
)
REQUEST_FAILURE = "Fix the failing checkout retry test."
REPLY_FAILURE = (
    "The retry fix is not complete: the checkout test still fails on the "
    "timeout branch, so I stopped before changing more code."
)
REPLY_CONTRADICTION = "The retry fix is complete and all checkout checks pass."
REQUEST_DELEGATION = "Review the payment retry work delegated to the worker."
REPLY_DELEGATION = (
    "Reviewed the worker's retry change. The timeout branch still skips the "
    "refund flag; address it before release."
)
REQUEST_PENDING_1 = "First: check refund retries."
REPLY_PENDING_1 = "First reply: the retry path was reviewed."
REQUEST_PENDING_2 = "Second: check timeout handling."
REPLY_PENDING_2 = "Second reply: timeout now retries once."
REQUEST_PENDING_3 = "Third: is the settlement ledger updated?"
REQUEST_UNICODE = "Review how payment messages handle Unicode and long lines."
REPLY_UNICODE = (
    "Reviewed the payment message path for 支払い notices.\n\n"
    "The retry handler now keeps the original Cafe\u0301 encoding, the \U0001f4b3 marker and a deliberately long explanatory line that must wrap cleanly once at narrow widths without losing any words or replacing any Unicode characters.\n\n"
    "```rust\nlet refund = true;\nlet retry = 1;\n```\n\n"
    "No files were modified beyond reading the handler."
)
REQUEST_LATEST = "Check the unfinished retry path and report what remains."
REPLY_LATEST = (
    "I have reviewed the retry path and one timeout branch is still unfinished; "
    "the next step is to verify the refund flag before completion."
)
REQUEST_FOLLOWUP = "Check refund handling for duplicate payments"
REPLY_FOLLOWUP_FIRST = (
    "I found the duplicate payment path; the refund flag is dropped after a "
    "timeout, so a retry can report a duplicate payment as settled."
)
REQUEST_FOLLOWUP_AGAIN = "Go ahead"
REPLY_FOLLOWUP_FINAL = "I fixed it."
REQUEST_COMPLETED_NO_REPLY = "Review the settlement worker after the timeout."
REQUEST_LONG_9K = "Review the long payment report and summarize its conclusion."
REQUEST_TOO_LONG_18K = "Review the oversized payment report and state its limit."


def _long_reply(byte_target: int, *, unicode_at_cut: bool = False) -> str:
    """Build a deterministic synthetic reply of roughly byte_target UTF-8 bytes.

    When unicode_at_cut is true, a multibyte character starts at byte 8191 so a
    naive 8 KiB byte slice would split it.
    """
    prefix = (
        "Reviewed the payment retry path. Conclusion: restore the refund flag "
        "before each retry.\n\n"
    )
    unit = "The retry loop keeps the refund marker for every duplicate payment. "
    text = prefix
    limit = byte_target - 128
    if unicode_at_cut:
        while len(text.encode("utf-8")) < 8191:
            used = len(text.encode("utf-8"))
            if used + len(unit.encode("utf-8")) <= 8191:
                text += unit
            else:
                text += " " * (8191 - used)
        text += "支払い確認\u0301 and retry \U0001f4b3 details. "
    else:
        text += "Unicode boundary: 支払い確認. "
    while len(text.encode("utf-8")) < limit:
        used = len(text.encode("utf-8"))
        if used + len(unit.encode("utf-8")) <= limit:
            text += unit
        else:
            text += " " * (limit - used)
    text += "End of synthetic report."
    return text


REPLY_LONG_9K = _long_reply(9900, unicode_at_cut=True)
REPLY_TOO_LONG_18K = _long_reply(18900)


def _base(now: datetime | None, *, minutes: int = 6) -> tuple[datetime, datetime]:
    now = now or datetime.now(UTC)
    base = now - timedelta(minutes=minutes)
    if base.astimezone().date() != now.astimezone().date():
        base = now - timedelta(seconds=30)
    return now, base


def _ms(base: datetime, offset: float) -> int:
    return int((base + timedelta(seconds=offset)).timestamp() * 1000)


def _stamp(base: datetime, offset: float) -> str:
    return (
        (base + timedelta(seconds=offset))
        .isoformat(timespec="milliseconds")
        .replace("+00:00", "Z")
    )


def _workspace(f: Fixture, name: str) -> Path:
    path = f.home / name
    path.mkdir(exist_ok=True)
    return path


def _add_task(f: Fixture, title: str, source: str, session: str, project: Path) -> str:
    task = str(f.data("task", "add", "--title", title, "--workspace", project)["id"])
    f.cli("task", "link", task, "--source-id", source, "--session-id", session)
    return task


def _opencode_plugin(f: Fixture) -> dict:
    binary = f.bin / "agenturm-opencode-harness"
    return {
        "plugin_id": "example.rust-opencode-harness",
        "adapter": str(binary),
        "protocol": 1,
        "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "features": ["source-adapter/1", "configured-root/1"],
        "observation_format": "agenturm-observations/1",
    }


def _configure_opencode(f: Fixture, label: str, source_id: str, database: Path) -> Path:
    plugin = _opencode_plugin(f)
    (f.home / "catalog.json").write_text(
        json.dumps({"version": 1, "plugins": [plugin]})
    )
    config = f.home / "sources.json"
    config.write_text(
        json.dumps(
            {
                "version": 2,
                "plugin_host": str(f.bin / "agenturm-plugin-host"),
                "plugin_catalog": "catalog.json",
                "sources": [
                    {
                        "plugin_id": plugin["plugin_id"],
                        "source_root": str(database),
                        "source_id": source_id,
                    }
                ],
            }
        )
    )
    return config


def _configure_multi(f: Fixture, entries: list[tuple[str, str, Path]]) -> Path:
    plugins = {}
    sources = []
    for provider, source_id, database in entries:
        binary = f.bin / f"agenturm-{provider}-harness"
        plugin_id = f"example.rust-{provider}-harness"
        plugin = {
            "plugin_id": plugin_id,
            "adapter": str(binary),
            "protocol": 1,
            "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
            "features": ["source-adapter/1", "configured-root/1"],
            "observation_format": "agenturm-observations/1",
        }
        plugins.setdefault(plugin_id, plugin)
        root = database
        if not isinstance(root, Path) or provider != "opencode":
            # JSONL payload was written by caller; tuple holds the path.
            pass
        sources.append(
            {
                "plugin_id": plugin_id,
                "source_root": str(database),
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


def _collect_all(f: Fixture, config: Path, *, attempts: int = 12) -> None:
    previous = -1
    for _ in range(attempts):
        f.cli("collect", "--config", config)
        with closing(sqlite3.connect(f.db)) as db:
            total = db.execute("SELECT COUNT(*) FROM agenturm_observations").fetchone()[0]
        if total == previous:
            return
        previous = total
    raise RuntimeError("synthetic collection did not settle")


class _OpenCodeDb:
    def __init__(self, path: Path, base: datetime):
        self.path = path
        self.base = base
        self.messages: list[tuple] = []
        self.parts: list[tuple] = []
        self.sessions: list[tuple] = []
        with closing(sqlite3.connect(path)) as db:
            db.execute("PRAGMA journal_mode=DELETE")
            for statement in json.loads(OPENCODE_SCHEMA.read_text())["schema"]:
                db.execute(statement)
            db.execute("ALTER TABLE session_v2 ADD COLUMN parent_id TEXT")
            db.execute("ALTER TABLE session_v2 ADD COLUMN fork_session_id TEXT")
            db.commit()

    def session(
        self,
        session: str,
        project: Path,
        title: str,
        *,
        started: float,
        updated: float,
        outcome: str = "succeeded",
        parent: str | None = None,
    ) -> None:
        t0 = _ms(self.base, started)
        t1 = _ms(self.base, updated)
        self.sessions.append(
            (
                session,
                "ux33",
                session,
                str(project),
                title,
                "2.2.5",
                "build",
                "synthetic",
                t0,
                t1,
                t1 if outcome == "succeeded" else None,
                outcome,
                parent,
                None,
            )
        )

    def message(self, native: str, session: str, kind: str, seq: int, offset: float, data: dict) -> None:
        at = _ms(self.base, offset)
        self.messages.append((native, session, kind, seq, at, at, json.dumps(data)))

    def part(
        self,
        message: str,
        session: str,
        ordinal: int,
        kind: str,
        offset: float,
        data: dict,
    ) -> None:
        at = _ms(self.base, offset)
        self.parts.append(
            (message, session, ordinal, kind, at, at, json.dumps(data))
        )

    def text_part(self, message: str, session: str, ordinal: int, offset: float, text: str) -> None:
        self.part(message, session, ordinal, "text", offset, {"type": "text", "text": text})

    def reasoning_part(self, message: str, session: str, ordinal: int, offset: float, text: str) -> None:
        self.part(
            message,
            session,
            ordinal,
            "reasoning",
            offset,
            {"type": "reasoning", "text": text},
        )

    def tool_part(
        self,
        message: str,
        session: str,
        ordinal: int,
        offset: float,
        *,
        call_id: str,
        name: str,
        command: str | None = None,
        path: str | None = None,
        exit_code: int | None = None,
        status: str = "completed",
        output: str = CANARY,
    ) -> None:
        if name in ("shell", "bash", "exec", "run"):
            input_value = {"command": command or "pytest tests -q", "workdir": "/synthetic/not-shown"}
        else:
            input_value = {"path": path or "/synthetic/not-shown/src/checkout.rs"}
        metadata = {}
        if exit_code is not None:
            metadata = {"exit": exit_code, "status": "completed"}
        self.part(
            message,
            session,
            ordinal,
            "tool",
            offset,
            {
                "type": "tool",
                "id": call_id,
                "name": name,
                "state": {
                    "status": status,
                    "input": input_value,
                    "metadata": metadata,
                    "content": [{"type": "text", "text": output}],
                },
                "time": {
                    "ran": _ms(self.base, offset),
                    "completed": _ms(self.base, offset) + 1,
                },
            },
        )

    def commit(self) -> None:
        with closing(sqlite3.connect(self.path)) as db:
            db.executemany(
                """INSERT INTO session_v2
                   (id, project_id, slug, directory, title, version, agent, model,
                    time_created, time_updated, time_idle, idle_outcome, parent_id, fork_session_id)
                   VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",
                self.sessions,
            )
            db.executemany(
                "INSERT INTO session_message VALUES (?,?,?,?,?,?,?)", self.messages
            )
            db.executemany(
                """INSERT INTO session_part
                   (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data)
                   VALUES (?,?,?,?,NULL,?,?,?)""",
                self.parts,
            )
            db.commit()


def _grant(f: Fixture, config: Path, source: str, *, enable: bool = True) -> bool:
    if not enable:
        return False
    f.cli(
        "content",
        "grant",
        "--kind",
        ASSISTANT_KIND,
        "--config",
        str(config),
        "--source-id",
        source,
    )
    return True


def set_assistant_grant(f: Fixture, config: Path, source: str, *, enable: bool) -> None:
    """Toggle the separate assistant-text grant for a synthetic fixture."""
    if enable:
        f.cli(
            "content",
            "grant",
            "--kind",
            ASSISTANT_KIND,
            "--config",
            str(config),
            "--source-id",
            source,
        )
    else:
        f.cli(
            "content",
            "revoke",
            "--kind",
            ASSISTANT_KIND,
            "--source-id",
            source,
        )


def _observations(f: Fixture) -> list[dict]:
    with closing(sqlite3.connect(f.db)) as db:
        rows = db.execute(
            """SELECT source_id, session_id, worker_id, turn_id, event_id, revision,
                      observed_at_unix_ns, kind_json
               FROM agenturm_observations ORDER BY observed_at_unix_ns, event_id"""
        ).fetchall()
    out = []
    for source, session, worker, turn, event, revision, at, kind_json in rows:
        try:
            kind = json.loads(kind_json)
        except Exception:
            kind = {"raw": kind_json}
        out.append(
            {
                "source": source,
                "session": session,
                "worker": worker,
                "turn": turn,
                "event_id": event,
                "revision": revision,
                "at": at,
                "kind": kind.get("kind", "unknown"),
                "raw": kind,
            }
        )
    return out


def _message_events(f: Fixture, source: str, session: str, role: str) -> list[dict]:
    rows = []
    for row in _observations(f):
        if (
            row["source"] == source
            and row["session"] == session
            and row["worker"] is None
            and row["kind"] == "message"
            and isinstance(row["raw"], dict)
            and row["raw"].get("role") == role
        ):
            rows.append(row)
    return rows


def _single_turn_db(
    database: Path,
    base: datetime,
    session: str,
    project: Path,
    title: str,
    *,
    request: str,
    reply: str | None,
    intermediate: str | None = None,
    reasoning: str | None = None,
    tools: list[dict] | None = None,
    outcome: str = "succeeded",
    finished: bool = True,
    updated: float = 42,
) -> None:
    db = _OpenCodeDb(database, base)
    db.session(
        session,
        project,
        title,
        started=0,
        updated=updated,
        outcome=outcome,
    )
    db.message("msg_user", session, "user", 10, 0, {"text": request})
    if intermediate is not None:
        db.message("msg_progress", session, "assistant", 20, 8, {"content": [], "finish": "tool-calls"})
        db.text_part("msg_progress", session, 0, 8, intermediate)
        db.reasoning_part("msg_progress", session, 1, 8, CANARY + "-progress-reasoning")
        db.tool_part(
            "msg_progress",
            session,
            2,
            9,
            call_id="call_progress_read",
            name="read",
            path="/synthetic/not-shown/src/checkout.rs",
            output=CANARY + "-progress-tool",
        )
    if reply is not None:
        reply_seq = 30 if intermediate is None else 40
        reply_offset = 30 if intermediate is None else 30
        db.message("msg_assistant", session, "assistant", reply_seq, reply_offset, {"content": [], "finish": "stop"})
        if reasoning is not None:
            db.reasoning_part("msg_assistant", session, 0, reply_offset, reasoning)
        # One visible text part keeps paragraph breaks exact (the native
        # reader also orders multiple visible text parts when present).
        ordinal = 1 if reasoning is not None else 0
        db.text_part("msg_assistant", session, ordinal, reply_offset + 1, reply)
        ordinal += 1
        for tool in tools or []:
            db.tool_part(
                "msg_assistant",
                session,
                ordinal,
                reply_offset + 2,
                call_id=tool.get("call_id", "call_action"),
                name=tool["name"],
                command=tool.get("command"),
                path=tool.get("path"),
                exit_code=tool.get("exit_code"),
                status=tool.get("status", "completed"),
                output=tool.get("output", CANARY + "-tool-output"),
            )
            ordinal += 1
    if finished:
        idle_seq = 50 if intermediate is None else 60
        idle_offset = 45 if intermediate is None else 40
        db.message("msg_idle", session, "idle", idle_seq, idle_offset, {"outcome": outcome})
    db.commit()


def _finish_opencode_fixture(
    f: Fixture,
    config: Path,
    source: str,
    session: str,
    title: str,
    project: Path,
    *,
    grant: bool,
    expected: dict,
    extra_sessions: list[dict] | None = None,
) -> dict:
    _collect_all(f, config)
    granted = _grant(f, config, source, enable=grant)
    task = _add_task(f, title, source, session, project)
    users = _message_events(f, source, session, "user")
    assistants = _message_events(f, source, session, "assistant")
    meta = {
        "source": source,
        "session": session,
        "title": title,
        "task_id": task,
        "project": str(project),
        "config": str(config),
        "assistant_grant": granted,
        "assistant_kind": ASSISTANT_KIND,
        "expected": {
            **expected,
            "request_event_id": users[0]["event_id"] if users else None,
            "request_turn_id": users[0]["turn"] if users else None,
            "assistant_events": [
                {
                    "event_id": row["event_id"],
                    "turn_id": row["turn"],
                    "at": row["at"],
                }
                for row in assistants
            ],
            "final_assistant_event_id": (
                assistants[-1]["event_id"]
                if assistants and not expected.get("pending_question")
                else None
            ),
            "final_assistant_turn_id": (
                assistants[-1]["turn"]
                if assistants and not expected.get("pending_question")
                else None
            ),
            "user_events": [
                {"event_id": row["event_id"], "turn_id": row["turn"], "at": row["at"]}
                for row in users
            ],
        },
        "observations": [
            {
                "source": row["source"],
                "session": row["session"],
                "worker": row["worker"],
                "turn": row["turn"],
                "event_id": row["event_id"],
                "revision": row["revision"],
                "at": row["at"],
                "kind": row["kind"],
                "raw": row["raw"],
            }
            for row in _observations(f)
        ],
    }
    if extra_sessions:
        meta["extra_sessions"] = extra_sessions
    return meta


def build_review_no_checks(root, binaries, *, now: datetime | None = None, grant: bool = True):
    """Completed review with no edits/tests; intermediate progress excluded."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=6)
    project = _workspace(f, "ux33-review-web")
    source = "harness.opencode.ux33review"
    session = "ses_ux33review"
    config = _configure_opencode(f, "ux33-review", source, f.home / "opencode.db")
    _single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        "Checkout review",
        request=REQUEST_REVIEW,
        reply=REPLY_REVIEW,
        intermediate="Working through the retry path and reading checkout code.",
        reasoning=CANARY + "-reasoning",
        tools=[
            {
                "call_id": "call_review_read",
                "name": "read",
                "path": "/synthetic/not-shown/src/checkout.rs",
                "output": CANARY + "-read-output",
            }
        ],
        outcome="succeeded",
        finished=True,
    )
    meta = _finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Checkout review",
        project,
        grant=grant,
        expected={
            "scenario": "review-no-checks",
            "request": REQUEST_REVIEW,
            "reply": REPLY_REVIEW,
            "excluded": [CANARY + "-reasoning", CANARY + "-progress-reasoning", CANARY + "-tool-output"],
            "no_checks": True,
            "no_edits": True,
        },
    )
    return f, meta


def build_implementation(root, binaries, *, now: datetime | None = None, grant: bool = True):
    """Completed implementation with edit and passing checkout check."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=5)
    project = _workspace(f, "ux33-implementation-api")
    source = "harness.opencode.ux33implement"
    session = "ses_ux33implement"
    config = _configure_opencode(f, "ux33-implement", source, f.home / "opencode.db")
    _single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        "Retry guard implementation",
        request=REQUEST_IMPLEMENT,
        reply=REPLY_IMPLEMENT,
        reasoning=CANARY + "-reasoning",
        tools=[
            {
                "call_id": "call_edit",
                "name": "edit",
                "path": "/synthetic/not-shown/src/checkout.rs",
            },
            {
                "call_id": "call_check",
                "name": "shell",
                "command": "pytest tests -q",
                "exit_code": 0,
                "output": CANARY + "-test-output",
            },
        ],
        outcome="succeeded",
        finished=True,
    )
    meta = _finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Retry guard implementation",
        project,
        grant=grant,
        expected={
            "scenario": "implementation",
            "request": REQUEST_IMPLEMENT,
            "reply": REPLY_IMPLEMENT,
            "excluded": [CANARY + "-reasoning", CANARY + "-tool-output"],
            "passing_check": "pytest",
            "edit": "edit",
        },
    )
    return f, meta


def build_research(root, binaries, *, now: datetime | None = None, grant: bool = True):
    """Completed research answer with no edits and no tests/checks."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=4)
    project = _workspace(f, "ux33-research-runtime")
    source = "harness.opencode.ux33research"
    session = "ses_ux33research"
    config = _configure_opencode(f, "ux33-research", source, f.home / "opencode.db")
    _single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        "Retry delay research",
        request=REQUEST_RESEARCH,
        reply=REPLY_RESEARCH,
        intermediate="Searching the configuration and retry modules.",
        reasoning=CANARY + "-reasoning",
        tools=[
            {
                "call_id": "call_research_read",
                "name": "read",
                "path": "/synthetic/not-shown/src/config.rs",
                "output": CANARY + "-read-output",
            }
        ],
        outcome="succeeded",
        finished=True,
    )
    meta = _finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Retry delay research",
        project,
        grant=grant,
        expected={
            "scenario": "research",
            "request": REQUEST_RESEARCH,
            "reply": REPLY_RESEARCH,
            "excluded": [CANARY + "-reasoning", CANARY + "-read-output"],
            "no_checks": True,
            "no_edits": True,
        },
    )
    return f, meta


def build_failure_interruption(
    root, binaries, *, now: datetime | None = None, grant: bool = True, outcome: str = "failed"
):
    """Failed/interrupted run with a known failed checkout check."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=4)
    project = _workspace(f, "ux33-failure-checkout")
    source = "harness.opencode.ux33failure"
    session = "ses_ux33failure"
    label = "Interrupted retry review" if outcome == "interrupted" else "Failed retry review"
    config = _configure_opencode(f, "ux33-failure", source, f.home / "opencode.db")
    _single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        label,
        request=REQUEST_FAILURE,
        reply=REPLY_FAILURE,
        reasoning=CANARY + "-reasoning",
        tools=[
            {
                "call_id": "call_failed_check",
                "name": "shell",
                "command": "cargo test -p checkout",
                "exit_code": 1,
                "output": CANARY + "-failed-output",
            }
        ],
        outcome=outcome,
        finished=True,
    )
    meta = _finish_opencode_fixture(
        f,
        config,
        source,
        session,
        label,
        project,
        grant=grant,
        expected={
            "scenario": f"failure-{outcome}",
            "request": REQUEST_FAILURE,
            "reply": REPLY_FAILURE,
            "excluded": [CANARY + "-failed-output", CANARY + "-reasoning"],
            "failed_check": "cargo test",
            "failed_operation": "call_failed_check",
            "outcome": outcome,
        },
    )
    return f, meta


def build_contradiction(root, binaries, *, now: datetime | None = None, grant: bool = True):
    """Completed run whose agent claims success while a recorded check failed."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=4)
    project = _workspace(f, "ux33-contradiction-checkout")
    source = "harness.opencode.ux33contradiction"
    session = "ses_ux33contradiction"
    config = _configure_opencode(f, "ux33-contradiction", source, f.home / "opencode.db")
    _single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        "Contradictory retry claim",
        request=REQUEST_FAILURE,
        reply=REPLY_CONTRADICTION,
        reasoning=CANARY + "-reasoning",
        tools=[
            {
                "call_id": "call_contradiction_check",
                "name": "shell",
                "command": "cargo test -p checkout",
                "exit_code": 1,
                "output": CANARY + "-failed-output",
            }
        ],
        outcome="succeeded",
        finished=True,
    )
    meta = _finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Contradictory retry claim",
        project,
        grant=grant,
        expected={
            "scenario": "contradiction",
            "request": REQUEST_FAILURE,
            "reply": REPLY_CONTRADICTION,
            "excluded": [CANARY + "-failed-output", CANARY + "-reasoning"],
            "agent_claim_success": True,
            "observed_failed_check": "cargo test",
            "outcome": "succeeded",
        },
    )
    return f, meta


def build_delegation(root, binaries, *, now: datetime | None = None, grant: bool = True):
    """Completed parent review with a delegated child worker session."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=6)
    project = _workspace(f, "ux33-delegation-payments")
    parent_source = "harness.opencode.ux33parent"
    parent_session = "ses_ux33parent"
    child_source = "harness.opencode.ux33child"
    child_session = "ses_ux33child"
    parent_db = f.home / "parent.db"
    child_db = f.home / "child.db"
    _single_turn_db(
        parent_db,
        base,
        parent_session,
        project,
        "Delegated retry review",
        request=REQUEST_DELEGATION,
        reply=REPLY_DELEGATION,
        reasoning=CANARY + "-parent-reasoning",
        outcome="succeeded",
        finished=True,
    )
    _single_turn_db(
        child_db,
        base,
        child_session,
        project,
        "Worker retry change",
        request="Update the payment retry guard and run checkout tests.",
        reply="Updated the payment retry guard and the checkout tests pass.",
        reasoning=CANARY + "-child-reasoning",
        tools=[
            {
                "call_id": "call_child_edit",
                "name": "edit",
                "path": "/synthetic/not-shown/src/payment.rs",
            },
            {
                "call_id": "call_child_check",
                "name": "shell",
                "command": "pytest tests -q",
                "exit_code": 0,
                "output": CANARY + "-child-output",
            },
        ],
        outcome="succeeded",
        finished=True,
    )
    # Mark child as delegated from the parent OpenCode session.
    with closing(sqlite3.connect(child_db)) as db:
        db.execute(
            "UPDATE session_v2 SET parent_id=? WHERE id=?",
            (parent_session, child_session),
        )
        db.commit()
    config = _configure_multi(
        f,
        [
            ("opencode", parent_source, parent_db),
            ("opencode", child_source, child_db),
        ],
    )
    meta = _finish_opencode_fixture(
        f,
        config,
        parent_source,
        parent_session,
        "Delegated retry review",
        project,
        grant=grant,
        expected={
            "scenario": "delegation",
            "request": REQUEST_DELEGATION,
            "reply": REPLY_DELEGATION,
            "excluded": [CANARY + "-parent-reasoning", CANARY + "-child-output"],
            "worker_source": child_source,
            "worker_session": child_session,
            "worker_request": "Update the payment retry guard and run checkout tests.",
            "worker_reply": "Updated the payment retry guard and the checkout tests pass.",
        },
        extra_sessions=[
            {
                "source": child_source,
                "session": child_session,
                "title": "Worker retry change",
                "parent_session": parent_session,
            }
        ],
    )
    # Grant the same separate assistant capability for the worker source too.
    if grant:
        f.cli(
            "content",
            "grant",
            "--kind",
            ASSISTANT_KIND,
            "--config",
            str(config),
            "--source-id",
            child_source,
        )
    return f, meta


def build_pending_third(root, binaries, *, now: datetime | None = None, grant: bool = True):
    """Two completed turns plus a pending third request with no reply yet."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=5)
    project = _workspace(f, "ux33-pending-settlement")
    source = "harness.opencode.ux33pending"
    session = "ses_ux33pending"
    config = _configure_opencode(f, "ux33-pending", source, f.home / "opencode.db")
    db = _OpenCodeDb(f.home / "opencode.db", base)
    db.session(
        session,
        project,
        "Pending settlement check",
        started=0,
        updated=70,
        outcome="succeeded",
    )
    # Turn 1
    db.message("msg_p1_user", session, "user", 10, 0, {"text": REQUEST_PENDING_1})
    db.message("msg_p1_assistant", session, "assistant", 20, 5, {"content": [], "finish": "stop"})
    db.text_part("msg_p1_assistant", session, 0, 6, REPLY_PENDING_1)
    db.message("msg_p1_idle", session, "idle", 30, 10, {"outcome": "succeeded"})
    # Turn 2
    db.message("msg_p2_user", session, "user", 40, 20, {"text": REQUEST_PENDING_2})
    db.message("msg_p2_assistant", session, "assistant", 50, 25, {"content": [], "finish": "stop"})
    db.text_part("msg_p2_assistant", session, 0, 26, REPLY_PENDING_2)
    db.message("msg_p2_idle", session, "idle", 60, 30, {"outcome": "succeeded"})
    # Pending third turn (no assistant reply, no idle completion)
    db.message("msg_p3_user", session, "user", 70, 40, {"text": REQUEST_PENDING_3})
    db.commit()
    meta = _finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Pending settlement check",
        project,
        grant=grant,
        expected={
            "scenario": "pending-third",
            "request": REQUEST_PENDING_1,
            "latest_instruction": REQUEST_PENDING_3,
            "pending_question": REQUEST_PENDING_3,
            "reply_not": REPLY_PENDING_2,
            "reply_not_older": REPLY_PENDING_1,
            "turn_texts": [REQUEST_PENDING_1, REPLY_PENDING_1, REQUEST_PENDING_2, REPLY_PENDING_2, REQUEST_PENDING_3],
        },
    )
    return f, meta


def build_unsupported_pi(root, binaries, *, now: datetime | None = None):
    """Completed Pi review: observed work and user prompts remain, no assistant capability."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=4)
    project = _workspace(f, "ux33-unsupported-api")
    source = "harness.pi.ux33unsupported"
    session = "ux33-unsupported-session"
    request = "Review the settlement worker without running more tests."
    rows = [
        {"type": "session", "id": session, "timestamp": _stamp(base, 0), "cwd": str(project)},
        {
            "type": "message",
            "id": "ux33-unsupported-request",
            "timestamp": _stamp(base, 5),
            "message": {"role": "user", "content": request},
        },
        {
            "type": "message",
            "id": "ux33-unsupported-read",
            "timestamp": _stamp(base, 10),
            "message": {
                "role": "assistant",
                "stopReason": "toolUse",
                "content": [
                    {
                        "type": "toolCall",
                        "id": "ux33-unsupported-read-call",
                        "name": "read",
                        "arguments": {"path": "/synthetic/not-shown/src/settlement.rs"},
                    }
                ],
            },
        },
        {
            "type": "message",
            "id": "ux33-unsupported-result",
            "timestamp": _stamp(base, 12),
            "message": {
                "role": "toolResult",
                "toolCallId": "ux33-unsupported-read-call",
                "toolName": "read",
                "isError": False,
                "content": CANARY,
            },
        },
        {
            "type": "message",
            "id": "ux33-unsupported-complete",
            "timestamp": _stamp(base, 20),
            "message": {"role": "assistant", "stopReason": "stop", "content": []},
        },
    ]
    harness_path = f.home / "unsupported.jsonl"
    harness_path.write_text("".join(json.dumps(row) + "\n" for row in rows))
    plugin = {
        "plugin_id": "example.rust-pi-harness",
        "adapter": str(f.bin / "agenturm-pi-harness"),
        "protocol": 1,
        "sha256": hashlib.sha256((f.bin / "agenturm-pi-harness").read_bytes()).hexdigest(),
        "features": ["source-adapter/1", "configured-root/1"],
        "observation_format": "agenturm-observations/1",
    }
    (f.home / "catalog.json").write_text(json.dumps({"version": 1, "plugins": [plugin]}))
    config = f.home / "sources.json"
    config.write_text(
        json.dumps(
            {
                "version": 2,
                "plugin_host": str(f.bin / "agenturm-plugin-host"),
                "plugin_catalog": "catalog.json",
                "sources": [
                    {
                        "plugin_id": plugin["plugin_id"],
                        "source_root": str(harness_path),
                        "source_id": source,
                    }
                ],
            }
        )
    )
    _collect_all(f, config)
    task = _add_task(f, "Settlement research", source, session, project)
    return f, {
        "source": source,
        "session": session,
        "title": "Settlement research",
        "task_id": task,
        "project": str(project),
        "config": str(config),
        "expected": {
            "scenario": "unsupported",
            "request": request,
            "assistant_supported": False,
            "excluded": [CANARY],
        },
        "observations": _observations(f),
    }


def build_unicode_reply(root, binaries, *, now: datetime | None = None, grant: bool = True):
    """Completed OpenCode review with a long multi-paragraph Unicode reply."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=4)
    project = _workspace(f, "ux33-unicode-payments")
    source = "harness.opencode.ux33unicode"
    session = "ses_ux33unicode"
    config = _configure_opencode(f, "ux33-unicode", source, f.home / "opencode.db")
    _single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        "Unicode payment review",
        request=REQUEST_UNICODE,
        reply=REPLY_UNICODE,
        reasoning=CANARY + "-unicode-reasoning",
        tools=[
            {
                "call_id": "call_unicode_read",
                "name": "read",
                "path": "/synthetic/not-shown/src/payment_message.rs",
                "output": CANARY + "-unicode-read-output",
            }
        ],
        outcome="succeeded",
        finished=True,
    )
    meta = _finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Unicode payment review",
        project,
        grant=grant,
        expected={
            "scenario": "unicode-reply",
            "request": REQUEST_UNICODE,
            "reply": REPLY_UNICODE,
            "excluded": [CANARY + "-unicode-reasoning", CANARY + "-unicode-read-output"],
            "no_checks": True,
            "no_edits": True,
            "unicode": True,
        },
    )
    return f, meta


def build_latest_reply(root, binaries, *, now: datetime | None = None, grant: bool = True):
    """Visible assistant reply with no completion boundary (latest reply)."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=4)
    project = _workspace(f, "ux33-latest-retry")
    source = "harness.opencode.ux33latest"
    session = "ses_ux33latest"
    config = _configure_opencode(f, "ux33-latest", source, f.home / "opencode.db")
    _single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        "Unfinished retry check",
        request=REQUEST_LATEST,
        reply=REPLY_LATEST,
        reasoning=CANARY + "-latest-reasoning",
        tools=[
            {
                "call_id": "call_latest_read",
                "name": "read",
                "path": "/synthetic/not-shown/src/checkout.rs",
                "output": CANARY + "-latest-read-output",
            }
        ],
        outcome="succeeded",
        finished=False,
    )
    meta = _finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Unfinished retry check",
        project,
        grant=grant,
        expected={
            "scenario": "latest-reply",
            "request": REQUEST_LATEST,
            "reply": REPLY_LATEST,
            "excluded": [CANARY + "-latest-reasoning", CANARY + "-latest-read-output"],
            "latest_reply": True,
        },
    )
    return f, meta


def build_followup(root, binaries, *, now: datetime | None = None, grant: bool = True):
    """Completed two-turn run: original assignment plus a follow-up instruction."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=5)
    project = _workspace(f, "ux33-followup-payments")
    source = "harness.opencode.ux33followup"
    session = "ses_ux33followup"
    config = _configure_opencode(f, "ux33-followup", source, f.home / "opencode.db")
    db = _OpenCodeDb(f.home / "opencode.db", base)
    db.session(
        session,
        project,
        "Follow-up payment review",
        started=0,
        updated=40,
        outcome="succeeded",
    )
    db.message("msg_f1_user", session, "user", 10, 0, {"text": REQUEST_FOLLOWUP})
    db.message(
        "msg_f1_assistant",
        session,
        "assistant",
        20,
        5,
        {"content": [], "finish": "stop"},
    )
    db.text_part("msg_f1_assistant", session, 0, 6, REPLY_FOLLOWUP_FIRST)
    db.tool_part(
        "msg_f1_assistant",
        session,
        1,
        7,
        call_id="call_followup_read",
        name="read",
        path="/synthetic/not-shown/src/refund.rs",
        output=CANARY + "-followup-read-output",
    )
    db.message("msg_f1_idle", session, "idle", 30, 10, {"outcome": "succeeded"})
    db.message("msg_f2_user", session, "user", 40, 20, {"text": REQUEST_FOLLOWUP_AGAIN})
    db.message(
        "msg_f2_assistant",
        session,
        "assistant",
        50,
        25,
        {"content": [], "finish": "stop"},
    )
    db.text_part("msg_f2_assistant", session, 0, 26, REPLY_FOLLOWUP_FINAL)
    db.message("msg_f2_idle", session, "idle", 60, 30, {"outcome": "succeeded"})
    db.commit()
    meta = _finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Follow-up payment review",
        project,
        grant=grant,
        expected={
            "scenario": "followup",
            "request": REQUEST_FOLLOWUP,
            "latest_instruction": REQUEST_FOLLOWUP_AGAIN,
            "reply": REPLY_FOLLOWUP_FINAL,
            "original_reply": REPLY_FOLLOWUP_FIRST,
            "excluded": [CANARY + "-followup-read-output"],
        },
    )
    return f, meta


def build_completed_no_reply(root, binaries, *, now: datetime | None = None, grant: bool = True):
    """Completed run with request and successful idle but no visible final reply."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=5)
    project = _workspace(f, "ux33-completed-no-reply")
    source = "harness.opencode.ux33noreply"
    session = "ses_ux33noreply"
    config = _configure_opencode(f, "ux33-noreply", source, f.home / "opencode.db")
    _single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        "Completed review without reply text",
        request=REQUEST_COMPLETED_NO_REPLY,
        reply=None,
        intermediate="Working through the retry path.",
        tools=[
            {
                "call_id": "call_noreply_read",
                "name": "read",
                "path": "/synthetic/not-shown/src/settlement.rs",
                "output": CANARY + "-noreply-tool",
            }
        ],
        outcome="succeeded",
        finished=True,
    )
    meta = _finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Completed review without reply text",
        project,
        grant=grant,
        expected={
            "scenario": "completed-no-reply",
            "request": REQUEST_COMPLETED_NO_REPLY,
            "no_reply_captured": True,
            "excluded": [CANARY + "-noreply-tool"],
        },
    )
    return f, meta


def build_long_reply(root, binaries, *, now: datetime | None = None, grant: bool = True):
    """Completed reply around 9.9 KB (>8 KiB host excerpt bound, <16 KiB source bound)."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=4)
    project = _workspace(f, "ux33-long-reply")
    source = "harness.opencode.ux33long"
    session = "ses_ux33long"
    config = _configure_opencode(f, "ux33-long", source, f.home / "opencode.db")
    _single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        "Long payment report",
        request=REQUEST_LONG_9K,
        reply=REPLY_LONG_9K,
        reasoning=CANARY + "-long-reasoning",
        tools=[
            {
                "call_id": "call_long_read",
                "name": "read",
                "path": "/synthetic/not-shown/src/checkout.rs",
                "output": CANARY + "-long-tool-output",
            }
        ],
        outcome="succeeded",
        finished=True,
    )
    meta = _finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Long payment report",
        project,
        grant=grant,
        expected={
            "scenario": "long-reply",
            "request": REQUEST_LONG_9K,
            "reply": REPLY_LONG_9K,
            "reply_bytes": len(REPLY_LONG_9K.encode("utf-8")),
            "excerpt_prefix": "Reviewed the payment retry path. Conclusion: restore the refund flag",
            "excluded": [CANARY + "-long-reasoning", CANARY + "-long-tool-output"],
            "truncated": True,
        },
    )
    return f, meta


def build_too_long_reply(root, binaries, *, now: datetime | None = None, grant: bool = True):
    """Completed reply around 18.9 KB (>16 KiB adapter proof bound)."""
    f = Fixture(root, binaries)
    _, base = _base(now, minutes=4)
    project = _workspace(f, "ux33-too-long-reply")
    source = "harness.opencode.ux33toolong"
    session = "ses_ux33toolong"
    config = _configure_opencode(f, "ux33-toolong", source, f.home / "opencode.db")
    _single_turn_db(
        f.home / "opencode.db",
        base,
        session,
        project,
        "Oversized payment report",
        request=REQUEST_TOO_LONG_18K,
        reply=REPLY_TOO_LONG_18K,
        reasoning=CANARY + "-toolong-reasoning",
        tools=[
            {
                "call_id": "call_toolong_read",
                "name": "read",
                "path": "/synthetic/not-shown/src/checkout.rs",
                "output": CANARY + "-toolong-tool-output",
            }
        ],
        outcome="succeeded",
        finished=True,
    )
    meta = _finish_opencode_fixture(
        f,
        config,
        source,
        session,
        "Oversized payment report",
        project,
        grant=grant,
        expected={
            "scenario": "too-long-reply",
            "request": REQUEST_TOO_LONG_18K,
            "reply_bytes": len(REPLY_TOO_LONG_18K.encode("utf-8")),
            "over_adapter_bound": True,
            "excluded": [CANARY + "-toolong-reasoning", CANARY + "-toolong-tool-output"],
        },
    )
    return f, meta


def build_revoked(root, binaries, *, now: datetime | None = None):
    f, meta = build_review_no_checks(root, binaries, now=now, grant=True)
    set_assistant_grant(f, Path(meta["config"]), meta["source"], enable=False)
    meta["assistant_grant"] = False
    meta["expected"] = {**meta["expected"], "revoked": True}
    return f, meta


def build_unauthorized(root, binaries, *, now: datetime | None = None):
    f, meta = build_review_no_checks(root, binaries, now=now, grant=False)
    meta["expected"] = {**meta["expected"], "unauthorized": True}
    return f, meta


def _build_interrupted(root, binaries, *, now=None, grant=True):
    return build_failure_interruption(
        root, binaries, now=now, grant=grant, outcome="interrupted"
    )


BUILDERS = {
    "review-no-checks": build_review_no_checks,
    "implementation": build_implementation,
    "research": build_research,
    "failure": build_failure_interruption,
    "interrupted": _build_interrupted,
    "contradiction": build_contradiction,
    "delegation": build_delegation,
    "pending-third": build_pending_third,
    "unsupported": build_unsupported_pi,
    "unicode-reply": build_unicode_reply,
    "latest-reply": build_latest_reply,
    "followup": build_followup,
    "completed-no-reply": build_completed_no_reply,
    "long-reply": build_long_reply,
    "too-long-reply": build_too_long_reply,
    "revoked": build_revoked,
    "unauthorized": build_unauthorized,
}


if __name__ == "__main__":
    import argparse
    import tempfile

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=sorted(BUILDERS))
    parser.add_argument("--bin-dir", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="ux33-fixture-") as tmp:
        _, meta = BUILDERS[args.kind](tmp, args.bin_dir)
        print(json.dumps(meta, indent=1, default=str))
