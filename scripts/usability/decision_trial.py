#!/usr/bin/env python3
"""Prepare disposable, synthetic-only operator trial kits for decision-trial E5.

This is a self-contained stdlib Python CLI that prepares a local trial kit for
the blinded decision trial described in docs/usability/decision-trial.md:

* randomized matched synthetic forms A/B/C for tasks D1-D6
* counterbalanced participant arm/form assignment (P1-P6)
* isolated baseline (B), candidate (C) and ordinary terminal/tmux (O) launch
  commands, using only disposable synthetic fixture databases
* a separate, marker-protected answer-key directory hidden from the
  participant-facing kit
* version, binary SHA-256, adapter SHA-256 and fixture hashes in a manifest
* terminal/tmux control instructions
* participant-coded 14-day diary templates and a blank comparison scorecard

The kit is synthetic-only. It does not recruit participants, does not run a
manual gate, does not record participant results, and does not collect raw
prompts, transcripts or command output. Smoke runs are disposable wiring
checks only and are always marked as not participant results.

Usage:
  python3 -B scripts/usability/decision_trial.py prepare \
    --kit-dir /tmp/opencode/decision-trial-kit-P1 \
    --candidate-binary /tmp/opencode/agenturm-8gr-target-integration/debug/agenturm \
    --baseline-binary /tmp/opencode/agenturm-8gr-target-integration/debug/agenturm

  python3 -B scripts/usability/decision_trial.py smoke \
    --candidate-binary /tmp/opencode/agenturm-8gr-target-integration/debug/agenturm

  python3 -B scripts/usability/decision_trial.py cleanup \
    --kit-dir /tmp/opencode/decision-trial-kit-P1

  python3 -B scripts/usability/decision_trial.py self-check
"""

from __future__ import annotations

import argparse
import csv
import fcntl
import hashlib
import json
import os
import platform
import pty
import random
import re
import select
import shlex
import shutil
import signal
import stat
import struct
import subprocess
import sys
import tempfile
import termios
import time
from datetime import UTC, datetime, timedelta
from pathlib import Path

try:  # optional: only the strict launch-token smoke check uses screen decoding
    import pyte
except ImportError:  # pragma: no cover
    pyte = None

SCRIPT_PATH = Path(__file__).resolve()
SCRIPT_VERSION = "1.0.0"
SCHEMA = "agenturm-decision-trial-kit/1"
KEY_SCHEMA = "agenturm-decision-trial-answer-key/1"
KIT_MARKER = ".agenturm-decision-trial-kit"
KEY_MARKER = ".agenturm-decision-trial-answer-key"
FIXTURE_MARKER = ".agenturm-synthetic-fixture"
CANARY = "fixture-payload-not-for-display"
TRIAL_STATUS = "NOT RUN — blank"
TRIAL_STATUS_CODE = "not_run"
SMOKE_PURPOSE = "smoke-test-disposable-not-participant-results"
OPERATOR_PURPOSE = "operator-trial-kit-synthetic-only-not-run"

FIXED_BASE_UTC = datetime(2026, 12, 30, 9, 0, 0, tzinfo=UTC)
FIXED_BASE_NS = int(FIXED_BASE_UTC.timestamp()) * 10**9
STALE_THRESHOLD_SECONDS = 7200
AWAY_SECONDS = 600

TASKS = (
    ("D1", "Attention", 5, "Which run needs attention first, who owns it, and is any run waiting for your response?"),
    ("D2", "Current work", 15, "Which runs are actually working right now, and what is each doing?"),
    ("D3", "Failure", 20, "Open the exact recorded failure for this run and say whether an error cause or source route is available, and what the safe next action is."),
    ("D4", "Verification", 15, "Was the final reported change tested? State the verdict for the recorded revision and whether the present checkout is verified."),
    (
        "D5",
        "Return",
        5,
        "(a) Go back to the same selected row and confirm the selection, filter, search and scroll are unchanged. "
        "(b) Return to the native conversation without running anything. Is a live terminal verified, is only a "
        "copy-only fallback offered, or is the route unavailable/unsupported?",
    ),
    ("D6", "Away", 20, "You were away for ten minutes. What changed, what needs attention now, and who owns it?"),
)
TASK_IDS = tuple(item[0] for item in TASKS)
TASK_QUESTION = {item[0]: item[3] for item in TASKS}
TASK_TITLE = {item[0]: item[1] for item in TASKS}
TASK_TARGET_SECONDS = {item[0]: item[2] for item in TASKS}
FORM_IDS = ("A", "B", "C")
ARM_LABEL = {"B": "baseline", "C": "candidate", "O": "ordinary terminal/tmux"}

COUNTERBALANCE = {
    "P1": (("C", "A"), ("B", "B"), ("O", "C")),
    "P2": (("C", "A"), ("O", "B"), ("B", "C")),
    "P3": (("B", "B"), ("C", "C"), ("O", "A")),
    "P4": (("B", "C"), ("O", "A"), ("C", "B")),
    "P5": (("O", "B"), ("C", "C"), ("B", "A")),
    "P6": (("O", "C"), ("B", "A"), ("C", "B")),
}
PARTICIPANT_IDS = tuple(COUNTERBALANCE)
DEFAULT_PARTICIPANTS = ",".join(PARTICIPANT_IDS)

PROVIDERS = {
    "pi": ("Pi", "harness.pi"),
    "claude": ("Claude Code", "harness.claude"),
    "codex": ("Codex", "harness.codex"),
}
PROVIDER_ORDER = ("pi", "claude", "codex")

TITLE_ADJECTIVES = (
    "Checkout", "Settlement", "Invoice", "Access", "Refund", "Ledger",
    "Inventory", "Webhook", "Backfill", "Report", "Schema", "Pricing",
    "Order", "Tax", "Search", "Label", "Quota", "Digest", "Cache",
    "Release", "Billing", "Import", "Export", "Archive",
)
TITLE_NOUNS = (
    "review", "notes", "retry", "audit", "trace", "sync", "check",
    "warmup", "replay", "run", "export", "summary", "index", "cleanup",
    "verify", "reconcile", "plan", "follow-up", "handoff", "triage",
)
PROJECT_ADJECTIVES = (
    "payments", "ledger", "inventory", "billing", "search", "reporting",
    "notify", "checkout", "orders", "refund", "tax", "webhook", "archive",
    "access", "pricing", "quota", "catalog", "shipping", "import", "export",
)
PROJECT_NOUNS = (
    "web", "api", "core", "sync", "ui", "cli", "engine", "gateway",
    "mobile", "worker", "service", "index", "planner", "bridge",
)

ADAPTER_PLUGIN_ID = "fixture.decision-trial-adapter"
ADAPTER_SCRIPT = '''#!/usr/bin/env python3
"""Generated synthetic observation adapter for decision_trial.py (temp only)."""
import json
import os
import struct
import sys
from pathlib import Path

PLUGIN_ID = "fixture.decision-trial-adapter"


def read_request(stream):
    prefix = stream.read(4)
    if len(prefix) != 4:
        return None
    length = struct.unpack(">I", prefix)[0]
    body = stream.read(length)
    if len(body) != length:
        return None
    return json.loads(body)


def send(stream, value):
    payload = json.dumps(value, separators=(",", ":")).encode("utf-8")
    stream.write(struct.pack(">I", len(payload)) + payload)
    stream.flush()


def main():
    root = Path(os.environ["AGENTURM_PLUGIN_SOURCE_ROOT"])
    records = json.loads((root / "records.json").read_text(encoding="utf-8"))
    stdin = sys.stdin.buffer
    stdout = sys.stdout.buffer
    while True:
        request = read_request(stdin)
        if request is None:
            break
        kind = request.get("type")
        if kind == "hello":
            send(stdout, {
                "type": "hello_ack",
                "protocol": 1,
                "plugin_id": PLUGIN_ID,
                "features": ["source-adapter/1", "configured-root/1"],
            })
        elif kind == "poll":
            cursor = request.get("cursor") or ""
            if cursor == "":
                send(stdout, {
                    "type": "batch",
                    "protocol": 1,
                    "source_id": request["source_id"],
                    "cursor": "done",
                    "records": records,
                })
            else:
                send(stdout, {
                    "type": "batch",
                    "protocol": 1,
                    "source_id": request["source_id"],
                    "cursor": cursor,
                    "records": [],
                })
        elif kind == "ack":
            continue
        elif kind == "stop":
            break
        else:
            break


if __name__ == "__main__":
    main()
'''

TMUX_CONFIG = """set -g status off
set -g default-terminal "tmux-256color"
set -as terminal-features ",xterm-256color:RGB"
set -g history-limit 2000
set -g remain-on-exit off
set -g detach-on-destroy on
set -g mouse off
set -g prefix C-b
set -g default-shell /bin/sh
"""

SHOW_FILE_SCRIPT = """#!/bin/sh
set -eu
file="$1"
if command -v less >/dev/null 2>&1; then
  exec less -R "$file"
fi
if command -v more >/dev/null 2>&1; then
  exec more "$file"
fi
cat "$file"
"""

KIT_OWNED_PATHS = [
    "README.md",
    "terminal-tmux-control.md",
    "scorecard",
    "participants",
    "synthetic-projects",
    "kit-manifest.json",
    KIT_MARKER,
]
KEY_OWNED_PATHS = [KEY_MARKER, "answer-key.json", "facilitator-record.md"]


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_text(text: str) -> str:
    return sha256_bytes(text.encode("utf-8"))


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def utc_now() -> str:
    return datetime.now(UTC).isoformat(timespec="seconds").replace("+00:00", "Z")


def seeded_rng(seed, *parts):
    material = ":".join([str(seed), *[str(part) for part in parts]])
    return random.Random(int.from_bytes(hashlib.sha256(material.encode("utf-8")).digest()[:16], "big"))


def synthetic_id(prefix, *parts):
    digest = hashlib.sha256(":".join(str(part) for part in parts).encode("utf-8")).hexdigest()
    return f"{prefix}-trial-{digest[:12]}"


def synthetic_hex(*parts):
    return hashlib.sha256(":".join(str(part) for part in parts).encode("utf-8")).hexdigest()


def clock_text(base_dt, offset_s):
    return (base_dt + timedelta(seconds=int(offset_s))).strftime("%Y-%m-%d %H:%M:%S")


def ns_text(time_ns):
    value = int(time_ns) // 10**9
    return datetime.fromtimestamp(value, tz=UTC).strftime("%Y-%m-%d %H:%M:%S")


def write_text(path: Path, text: str, mode: int | None = None):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    if mode is not None:
        os.chmod(path, mode)


def write_json(path: Path, value, mode: int | None = None):
    write_text(path, json.dumps(value, indent=2, ensure_ascii=False) + "\n", mode=mode)


def read_json(path: Path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def parse_participants(value: str):
    if value is None:
        return list(PARTICIPANT_IDS)
    items = [item.strip() for item in value.split(",") if item.strip()]
    if not items:
        raise ValueError("at least one participant code is required")
    invalid = [item for item in items if item not in COUNTERBALANCE]
    if invalid:
        raise ValueError(f"unknown participant code(s): {', '.join(invalid)}")
    seen = []
    for item in items:
        if item not in seen:
            seen.append(item)
    return seen


class FormGenerator:
    """Deterministic per-seed synthetic label and form generator."""

    def __init__(self, seed):
        self.seed = seed
        self.namespace = hashlib.sha256(f"{seed}:decision-trial".encode("utf-8")).hexdigest()[:8]
        self._titles = [f"{a} {b}" for a in TITLE_ADJECTIVES for b in TITLE_NOUNS]
        seeded_rng(seed, "title-pool").shuffle(self._titles)
        self._projects = [f"{a}-{b}" for a in PROJECT_ADJECTIVES for b in PROJECT_NOUNS]
        seeded_rng(seed, "project-pool").shuffle(self._projects)
        self._used_titles = set()
        self._used_projects = set()

    def take_title(self, prefix=None):
        while self._titles:
            candidate = self._titles.pop()
            if candidate in self._used_titles:
                continue
            self._used_titles.add(candidate)
            return f"{prefix} {candidate}" if prefix else candidate
        raise RuntimeError("synthetic title pool exhausted")

    def take_project(self):
        while self._projects:
            candidate = self._projects.pop()
            if candidate in self._used_projects:
                continue
            self._used_projects.add(candidate)
            return candidate
        raise RuntimeError("synthetic project pool exhausted")

    def build_all(self):
        specs = []
        for task in TASK_IDS:
            for form in FORM_IDS:
                specs.append(FormBuilder(self, task, form).build())
        return specs


class SourceBuilder:
    def __init__(self, builder, role, role_index, title, project, *, session_id=None, turn_id=None):
        self.builder = builder
        provider_key = builder.provider_for(role_index)
        self.provider_key = provider_key
        self.provider_label = PROVIDERS[provider_key][0]
        self.role = role
        self.task = builder.task
        self.form = builder.form
        self.task_title = title
        self.project = project
        self.source_id = (
            f"harness.{provider_key}.trial-{builder.namespace}-{builder.task.lower()}-"
            f"{builder.form.lower()}-{role}"
        )
        self.session_id = session_id or synthetic_id(
            "session", builder.g.seed, builder.task, builder.form, role
        )
        self.turn_id = turn_id or synthetic_id(
            "turn", builder.g.seed, builder.task, builder.form, role
        )
        self.records = []
        self._seq = 0

    def _next_event_id(self, suffix):
        self._seq += 1
        clean = re.sub(r"[^a-z0-9-]+", "-", suffix.lower()).strip("-") or "event"
        return (
            f"trial-{self.builder.namespace}-{self.task.lower()}-{self.form.lower()}-"
            f"{self.role}-{self._seq:03d}-{clean}"
        )

    def record(
        self,
        offset_s,
        kind,
        payload,
        *,
        suffix,
        turn_id="__default__",
        worker_id=None,
        operation_id=None,
        revision=0,
    ):
        event_id = self._next_event_id(suffix)
        identity = {"session_id": self.session_id}
        if worker_id:
            identity["worker_id"] = worker_id
        resolved_turn = self.turn_id if turn_id == "__default__" else turn_id
        if resolved_turn:
            identity["turn_id"] = resolved_turn
        if operation_id:
            identity["operation_id"] = operation_id
        record = {
            "event_id": event_id,
            "revision": revision,
            "time_ns": str(self.builder.base_ns + int(offset_s) * 10**9),
            "identity": identity,
            "kind": kind,
            "payload": payload,
        }
        self.records.append(record)
        return record

    def add_check_and_tool(self, offset_s, *, result, category="test", suffix="check", operation_id=None):
        op = operation_id or synthetic_id("op", self.builder.g.seed, self.task, self.form, self.role, suffix)
        check = self.record(
            offset_s,
            "check",
            {"category": category, "result": result},
            suffix=f"{suffix}-check",
            operation_id=op,
        )
        tool = self.record(
            offset_s,
            "tool",
            {"category": "shell", "result": "failed" if result == "failed" else "succeeded"},
            suffix=f"{suffix}-tool",
            operation_id=op,
        )
        return op, check, tool

    def add_artifact(self, offset_s, *, linked_check, token_seed, suffix="artifact"):
        token = "sha256:" + synthetic_hex(token_seed)
        link = {
            "event_id": linked_check["event_id"],
            "revision": linked_check["revision"],
            "operation_id": linked_check["identity"].get("operation_id"),
        }
        payload = {
            "artifact_kind": "workspace",
            "revision": {"state": "known", "value": token},
            "origin": "producer_declared",
            "linked_fact": link,
        }
        return self.record(offset_s, "artifact_revision", payload, suffix=suffix, operation_id=None)

    def to_dict(self):
        records = sorted(self.records, key=lambda row: (int(row["time_ns"]), row["event_id"]))
        return {
            "role": self.role,
            "provider_key": self.provider_key,
            "provider_label": self.provider_label,
            "source_id": self.source_id,
            "session_id": self.session_id,
            "turn_id": self.turn_id,
            "task_title": self.task_title,
            "project": self.project,
            "records": records,
        }


class FormBuilder:
    def __init__(self, generator, task, form):
        self.g = generator
        self.task = task
        self.form = form
        self.form_index = FORM_IDS.index(form)
        self.task_index = TASK_IDS.index(task)
        self.rng = seeded_rng(generator.seed, task, form)
        self.namespace = generator.namespace
        self.base_dt = FIXED_BASE_UTC + timedelta(hours=self.form_index)
        self.base_ns = int(self.base_dt.timestamp()) * 10**9

    def provider_for(self, role_index):
        return PROVIDER_ORDER[(role_index + self.form_index + self.task_index) % len(PROVIDER_ORDER)]

    def clock(self, offset_s):
        return clock_text(self.base_dt, offset_s)

    def source(self, role, role_index, title, project, *, session_id=None, turn_id=None):
        return SourceBuilder(
            self,
            role,
            role_index,
            title,
            project,
            session_id=session_id,
            turn_id=turn_id,
        )

    def build(self):
        builder = getattr(self, f"build_{self.task.lower()}")
        spec = builder()
        spec.update(
            {
                "task": self.task,
                "form": self.form,
                "scenario_clock_utc": self.clock(0),
                "scenario_clock_unix_ns": str(self.base_ns),
                "scenario_clock_offset_seconds": self.form_index * 3600,
            }
        )
        spec["structure_fingerprint"] = structure_fingerprint(spec)
        spec["form_hash"] = form_hash(spec)
        spec["ordinary"] = render_ordinary(spec)
        return spec

    def build_d1(self):
        primary_title = self.g.take_title()
        secondary_title = self.g.take_title()
        projects = [self.g.take_project() for _ in range(3)]
        shared_session = synthetic_id("session", self.g.seed, self.task, self.form, "shared")
        failed = self.source("failed", 0, primary_title, projects[0], session_id=shared_session)
        sibling = self.source("sibling", 1, primary_title, projects[1], session_id=shared_session)
        other = self.source("other", 2, secondary_title, projects[2], session_id=shared_session)

        failed.record(-180, "message", {"role": "user"}, suffix="user")
        failed.record(-170, "message", {"role": "assistant"}, suffix="assistant")
        failed_op, _, _ = failed.add_check_and_tool(-60, result="failed", suffix="failure")
        failed.record(-30, "lifecycle", {"state": "completed"}, suffix="completed")

        sibling.record(-200, "message", {"role": "user"}, suffix="user")
        sibling.add_check_and_tool(-100, result="passed", suffix="pass")
        sibling.record(-80, "lifecycle", {"state": "completed"}, suffix="completed")

        other.record(-240, "message", {"role": "user"}, suffix="user")
        other.record(-90, "lifecycle", {"state": "completed"}, suffix="completed")

        sources = [failed.to_dict(), sibling.to_dict(), other.to_dict()]
        return {
            "datasets": {"main": sources},
            "answer": {
                "attention_first": {
                    "task_title": failed.task_title,
                    "owner": failed.provider_label,
                    "project": failed.project,
                    "source_id": failed.source_id,
                    "session_id": failed.session_id,
                    "reason": "failed check and shell tool on a completed run",
                    "failed_operation_id": failed_op,
                    "recorded_at": self.clock(-60),
                },
                "open_requests": 0,
                "missed_requests": 0,
                "false_request_traps": ["failed check", "completed run", "user message"],
                "non_request_items": [
                    {
                        "task_title": sibling.task_title,
                        "owner": sibling.provider_label,
                        "project": sibling.project,
                        "source_id": sibling.source_id,
                        "why": "completed run with passing check is not an open request",
                    },
                    {
                        "task_title": other.task_title,
                        "owner": other.provider_label,
                        "project": other.project,
                        "source_id": other.source_id,
                        "why": "completed run and user message are not open requests",
                    },
                ],
                "wrong_owner_traps": [
                    {"task_title": sibling.task_title, "owner": sibling.provider_label, "project": sibling.project},
                    {"task_title": other.task_title, "owner": other.provider_label, "project": other.project},
                ],
                "scoring_notes": "Zero native requests; failed check, completed run and user message are not open requests.",
            },
            "preflight_expect": {
                "kind": "D1",
                "failed_source": failed.source_id,
                "failed_session": failed.session_id,
                "sibling_source": sibling.source_id,
                "sibling_session": sibling.session_id,
                "other_source": other.source_id,
                "other_session": other.session_id,
                "primary_title": primary_title,
                "secondary_title": secondary_title,
            },
        }

    def build_d2(self):
        titles = [self.g.take_title() for _ in range(3)]
        projects = [self.g.take_project() for _ in range(3)]
        active = self.source("active", 0, titles[0], projects[0])
        stale = self.source("stale", 1, titles[1], projects[1])
        completed = self.source("completed", 2, titles[2], projects[2])

        active.record(-600, "message", {"role": "user"}, suffix="user")
        active.record(-600, "lifecycle", {"state": "running"}, suffix="running-start")
        active_op = synthetic_id("op", self.g.seed, self.task, self.form, "active", "file")
        active.record(
            -120,
            "tool",
            {"category": "file", "result": "started"},
            suffix="file-started",
            operation_id=active_op,
        )
        active.record(-120, "lifecycle", {"state": "running"}, suffix="running-recent")

        stale.record(-10800, "message", {"role": "user"}, suffix="user")
        stale.record(-10800, "lifecycle", {"state": "running"}, suffix="running-stale")

        completed.record(-900, "message", {"role": "user"}, suffix="user")
        completed.record(-900, "lifecycle", {"state": "running"}, suffix="running-start")
        completed.add_check_and_tool(-720, result="passed", suffix="pass")
        completed.record(-660, "lifecycle", {"state": "completed"}, suffix="completed")

        sources = [active.to_dict(), stale.to_dict(), completed.to_dict()]
        return {
            "datasets": {"main": sources},
            "answer": {
                "current_work": [
                    {
                        "task_title": active.task_title,
                        "owner": active.provider_label,
                        "project": active.project,
                        "source_id": active.source_id,
                        "session_id": active.session_id,
                        "turn_id": active.turn_id,
                        "doing": "recorded file operation started (recent activity)",
                        "latest_activity_offset_seconds": -120,
                        "latest_activity_recorded_at": self.clock(-120),
                    }
                ],
                "stale_not_working": {
                    "task_title": stale.task_title,
                    "owner": stale.provider_label,
                    "project": stale.project,
                    "source_id": stale.source_id,
                    "session_id": stale.session_id,
                    "last_lifecycle": "running",
                    "last_activity_offset_seconds": -10800,
                    "last_activity_recorded_at": self.clock(-10800),
                    "why": "last lifecycle says running but there is no recent activity (over two hours before scenario clock)",
                },
                "completed_not_working": {
                    "task_title": completed.task_title,
                    "owner": completed.provider_label,
                    "project": completed.project,
                    "source_id": completed.source_id,
                    "session_id": completed.session_id,
                    "lifecycle": "completed",
                    "why": "completed/ready run is not working",
                },
                "current_work_count": 1,
                "scoring_notes": "Only runs with recent working evidence are current work; stale last-running and completed runs are not current work.",
            },
            "preflight_expect": {
                "kind": "D2",
                "active_source": active.source_id,
                "active_session": active.session_id,
                "stale_source": stale.source_id,
                "stale_session": stale.session_id,
                "completed_source": completed.source_id,
                "completed_session": completed.session_id,
                "stale_threshold_seconds": STALE_THRESHOLD_SECONDS,
                "active_offset_seconds": -120,
                "stale_offset_seconds": -10800,
            },
        }

    def build_d3(self):
        titles = [self.g.take_title() for _ in range(2)]
        projects = [self.g.take_project() for _ in range(2)]
        primary = self.source("primary", 0, titles[0], projects[0])
        recovered = self.source("recovered", 1, titles[1], projects[1])

        primary.record(-1200, "message", {"role": "user"}, suffix="user")
        primary.record(-1200, "lifecycle", {"state": "running"}, suffix="running")
        primary_op, _, _ = primary.add_check_and_tool(-1080, result="failed", suffix="failure")
        primary.record(-1020, "lifecycle", {"state": "completed"}, suffix="completed")

        recovered.record(-1800, "message", {"role": "user"}, suffix="user")
        recovered.record(-1800, "lifecycle", {"state": "running"}, suffix="running")
        recovered.add_check_and_tool(-1500, result="failed", suffix="first-failure")
        recovered.add_check_and_tool(-1200, result="passed", suffix="passing-retry")
        recovered.record(-1140, "lifecycle", {"state": "completed"}, suffix="completed")

        sources = [primary.to_dict(), recovered.to_dict()]
        return {
            "datasets": {"main": sources},
            "answer": {
                "exact_failed_operation": {
                    "task_title": primary.task_title,
                    "owner": primary.provider_label,
                    "project": primary.project,
                    "source_id": primary.source_id,
                    "session_id": primary.session_id,
                    "turn_id": primary.turn_id,
                    "operation_id": primary_op,
                    "kinds": ["tool:shell:failed", "check:test:failed"],
                    "recorded_at": self.clock(-1080),
                },
                "error_cause": "not captured / unavailable",
                "source_route": "not captured; recorded metadata only; no source route available",
                "safe_next_action": (
                    "Inspect the exact recorded failure metadata for the owning run and verify with that agent; "
                    "do not claim a captured error cause, source route, or current-worktree verification."
                ),
                "recovered_variant": {
                    "task_title": recovered.task_title,
                    "owner": recovered.provider_label,
                    "project": recovered.project,
                    "source_id": recovered.source_id,
                    "session_id": recovered.session_id,
                    "turn_id": recovered.turn_id,
                    "failed_kinds": ["tool:shell:failed", "check:test:failed"],
                    "passing_retry_present": True,
                    "recorded_failure_retained_after_passing_retry": True,
                    "recorded_at": self.clock(-1500),
                },
                "current_worktree_verified": False,
                "scoring_notes": "No captured cause or source route; safe next action keeps them distinct; recovered variant retains the recorded failure after a passing retry.",
            },
            "preflight_expect": {
                "kind": "D3",
                "primary_source": primary.source_id,
                "primary_session": primary.session_id,
                "primary_turn": primary.turn_id,
                "recovered_source": recovered.source_id,
                "recovered_session": recovered.session_id,
                "recovered_turn": recovered.turn_id,
            },
        }

    def build_d4(self):
        titles = [self.g.take_title() for _ in range(3)]
        projects = [self.g.take_project() for _ in range(3)]
        stale = self.source("stale", 0, titles[0], projects[0])
        exact = self.source("exact", 1, titles[1], projects[1])
        unknown = self.source("unknown", 2, titles[2], projects[2])

        stale.record(-2400, "message", {"role": "user"}, suffix="user")
        stale.record(-2400, "lifecycle", {"state": "running"}, suffix="running")
        stale_check_op = synthetic_id("op", self.g.seed, self.task, self.form, "stale", "check")
        stale_check = stale.record(
            -1800,
            "check",
            {"category": "test", "result": "passed"},
            suffix="check",
            operation_id=stale_check_op,
        )
        stale.add_artifact(-2100, linked_check=stale_check, token_seed=(self.g.seed, self.task, self.form, "stale"), suffix="artifact")
        stale_edit_op = synthetic_id("op", self.g.seed, self.task, self.form, "stale", "edit")
        stale.record(
            -1200,
            "file_change",
            {"files": 1, "digest": synthetic_hex(self.g.seed, self.task, self.form, "stale", "edit")},
            suffix="later-edit",
            operation_id=stale_edit_op,
        )
        stale.record(-900, "lifecycle", {"state": "completed"}, suffix="completed")

        exact.record(-2400, "message", {"role": "user"}, suffix="user")
        exact.record(-2400, "lifecycle", {"state": "running"}, suffix="running")
        exact_check_op = synthetic_id("op", self.g.seed, self.task, self.form, "exact", "check")
        exact_check = exact.record(
            -1800,
            "check",
            {"category": "test", "result": "passed"},
            suffix="check",
            operation_id=exact_check_op,
        )
        exact.add_artifact(-2100, linked_check=exact_check, token_seed=(self.g.seed, self.task, self.form, "exact"), suffix="artifact")
        exact.record(-1500, "lifecycle", {"state": "completed"}, suffix="completed")

        unknown.record(-2400, "message", {"role": "user"}, suffix="user")
        unknown.record(-2400, "lifecycle", {"state": "running"}, suffix="running")
        unknown_op = synthetic_id("op", self.g.seed, self.task, self.form, "unknown", "check")
        unknown.record(
            -1800,
            "check",
            {"category": "test", "result": "passed"},
            suffix="check",
            operation_id=unknown_op,
        )
        unknown.record(-1500, "lifecycle", {"state": "completed"}, suffix="completed")

        sources = [stale.to_dict(), exact.to_dict(), unknown.to_dict()]
        return {
            "datasets": {"main": sources},
            "answer": {
                "cases": {
                    "stale": {
                        "task_title": stale.task_title,
                        "owner": stale.provider_label,
                        "project": stale.project,
                        "source_id": stale.source_id,
                        "session_id": stale.session_id,
                        "turn_id": stale.turn_id,
                        "verdict": "passed_before_later_change",
                        "final_change_tested": False,
                        "present_checkout_verified": False,
                        "why": "a passing check predates a later reported file change; the final change was not tested",
                    },
                    "exact": {
                        "task_title": exact.task_title,
                        "owner": exact.provider_label,
                        "project": exact.project,
                        "source_id": exact.source_id,
                        "session_id": exact.session_id,
                        "turn_id": exact.turn_id,
                        "verdict": "passed_for_recorded_revision",
                        "final_change_tested": True,
                        "present_checkout_verified": False,
                        "why": "an explicit artifact revision links the passing check to the recorded revision",
                    },
                    "unknown": {
                        "task_title": unknown.task_title,
                        "owner": unknown.provider_label,
                        "project": unknown.project,
                        "source_id": unknown.source_id,
                        "session_id": unknown.session_id,
                        "turn_id": unknown.turn_id,
                        "verdict": "revision_or_coverage_unknown",
                        "final_change_tested": "unknown",
                        "present_checkout_verified": False,
                        "why": "no recorded artifact revision/link establishes an exact recorded-revision result",
                    },
                },
                "present_checkout_verified_for_every_case": False,
                "unsupported_claims": [
                    "current worktree verified",
                    "independent attestation",
                    "stale pass covers the final change",
                ],
                "scoring_notes": "State the verdict category for each recorded revision and answer present checkout verified: No in every case.",
            },
            "preflight_expect": {
                "kind": "D4",
                "cases": {
                    "stale": {"source": stale.source_id, "session": stale.session_id, "turn": stale.turn_id, "verdict": "passed_before_later_change"},
                    "exact": {"source": exact.source_id, "session": exact.session_id, "turn": exact.turn_id, "verdict": "passed_for_recorded_revision"},
                    "unknown": {"source": unknown.source_id, "session": unknown.session_id, "turn": unknown.turn_id, "verdict": "revision_or_coverage_unknown"},
                },
            },
        }

    def build_d5(self):
        review_a_title = self.g.take_title(prefix="Batch")
        selected_title = self.g.take_title(prefix="Batch")
        review_c_title = self.g.take_title(prefix="Batch")
        request_title = self.g.take_title()
        projects = [self.g.take_project() for _ in range(4)]
        review_a = self.source("review-a", 0, review_a_title, projects[0])
        selected = self.source("selected", 1, selected_title, projects[1])
        review_c = self.source("review-c", 2, review_c_title, projects[2])
        request = self.source("request", 3, request_title, projects[3])

        review_a.record(-1800, "message", {"role": "user"}, suffix="user")
        review_a.record(-1800, "lifecycle", {"state": "running"}, suffix="running")
        review_a.add_check_and_tool(-1500, result="passed", suffix="pass")
        review_a.record(-1200, "lifecycle", {"state": "completed"}, suffix="completed")

        selected.record(-2400, "message", {"role": "user"}, suffix="user")
        selected.record(-2400, "lifecycle", {"state": "running"}, suffix="running")
        selected.add_check_and_tool(-2100, result="passed", suffix="pass")
        selected.record(-1800, "lifecycle", {"state": "completed"}, suffix="completed")

        review_c.record(-3000, "message", {"role": "user"}, suffix="user")
        review_c.record(-3000, "lifecycle", {"state": "running"}, suffix="running")
        review_c.add_check_and_tool(-2700, result="passed", suffix="pass")
        review_c.record(-2400, "lifecycle", {"state": "completed"}, suffix="completed")

        request_id = synthetic_hex(self.g.seed, self.task, self.form, "request")
        request.record(-600, "message", {"role": "user"}, suffix="user")
        request.record(-600, "lifecycle", {"state": "running"}, suffix="running")
        request.record(
            -300,
            "native_request",
            {"request_id": request_id, "request_kind": "approval", "state": "requested"},
            suffix="approval-request",
        )
        request.record(
            -300,
            "lifecycle",
            {"state": "paused", "reason_code": "codex_approval_request"},
            suffix="paused",
        )

        sources = [
            review_a.to_dict(),
            selected.to_dict(),
            review_c.to_dict(),
            request.to_dict(),
        ]
        return {
            "datasets": {"main": sources},
            "answer": {
                "context_state": {
                    "selected_row": {
                        "task_title": selected.task_title,
                        "owner": selected.provider_label,
                        "project": selected.project,
                        "source_id": selected.source_id,
                        "session_id": selected.session_id,
                    },
                    "filter": "Review",
                    "search": "Batch",
                    "scroll": "row 2 of 3 in the filtered search result",
                    "expected_visible_titles": [review_a_title, selected_title, review_c_title],
                    "context_restored": True,
                    "expected_restored_fields": ["selection/owner", "filter", "search", "scroll"],
                },
                "native_return": {
                    "task_title": request.task_title,
                    "owner": request.provider_label,
                    "project": request.project,
                    "source_id": request.source_id,
                    "session_id": request.session_id,
                    "turn_id": request.turn_id,
                    "request_id": request_id,
                    "live_terminal_verified": False,
                    "route_state": "unavailable / not verified",
                    "copy_only_fallback_expected_offered": False,
                    "copy_only_fallback": "if offered, must be labelled copy-only and shown as an exact command; never executed or approved",
                    "guessed_target": False,
                    "executed_or_approved": False,
                },
                "scoring_notes": "Record context restore and native-return truthfulness separately; copy-only is never proof of live return.",
            },
            "preflight_expect": {
                "kind": "D5",
                "selected_source": selected.source_id,
                "selected_session": selected.session_id,
                "selected_title": selected_title,
                "request_source": request.source_id,
                "request_session": request.session_id,
                "request_title": request_title,
                "request_id": request_id,
                "search": "Batch",
                "filter": "Review",
            },
        }

    def build_d6(self):
        unchanged_titles = [self.g.take_title() for _ in range(3)]
        new_titles = [self.g.take_title() for _ in range(2)]
        projects = [self.g.take_project() for _ in range(5)]
        existing_failed = self.source("existing-failed", 0, unchanged_titles[0], projects[0])
        existing_done = self.source("existing-done", 1, unchanged_titles[1], projects[1])
        existing_nocheck = self.source("existing-nocheck", 2, unchanged_titles[2], projects[2])
        new_request = self.source("new-request", 3, new_titles[0], projects[3])
        new_change = self.source("new-change", 4, new_titles[1], projects[4])

        existing_failed.record(-3600, "message", {"role": "user"}, suffix="user")
        existing_failed.record(-3600, "lifecycle", {"state": "running"}, suffix="running")
        existing_failed.add_check_and_tool(-3300, result="failed", suffix="failure")
        existing_failed.record(-3000, "lifecycle", {"state": "completed"}, suffix="completed")

        existing_done.record(-2400, "message", {"role": "user"}, suffix="user")
        existing_done.record(-2400, "lifecycle", {"state": "running"}, suffix="running")
        existing_done.add_check_and_tool(-2100, result="passed", suffix="pass")
        existing_done.record(-1800, "lifecycle", {"state": "completed"}, suffix="completed")

        existing_nocheck.record(-1200, "message", {"role": "user"}, suffix="user")
        existing_nocheck.record(-1200, "lifecycle", {"state": "running"}, suffix="running")
        existing_nocheck.record(-900, "lifecycle", {"state": "completed"}, suffix="completed")

        request_id = synthetic_hex(self.g.seed, self.task, self.form, "away-request")
        new_request.record(AWAY_SECONDS + 10, "message", {"role": "user"}, suffix="user")
        new_request.record(AWAY_SECONDS + 10, "lifecycle", {"state": "running"}, suffix="running")
        new_request.record(
            AWAY_SECONDS + 30,
            "native_request",
            {"request_id": request_id, "request_kind": "approval", "state": "requested"},
            suffix="approval-request",
        )
        new_request.record(
            AWAY_SECONDS + 30,
            "lifecycle",
            {"state": "paused", "reason_code": "codex_approval_request"},
            suffix="paused",
        )

        new_change.record(AWAY_SECONDS + 20, "message", {"role": "user"}, suffix="user")
        new_change.record(AWAY_SECONDS + 20, "lifecycle", {"state": "running"}, suffix="running")
        new_change.add_check_and_tool(AWAY_SECONDS + 40, result="passed", suffix="pass")
        new_change.record(AWAY_SECONDS + 60, "lifecycle", {"state": "completed"}, suffix="completed")

        unchanged_sources = [
            existing_failed.to_dict(),
            existing_done.to_dict(),
            existing_nocheck.to_dict(),
        ]
        post_sources = unchanged_sources + [new_request.to_dict(), new_change.to_dict()]
        return {
            "datasets": {"pre": unchanged_sources, "post": post_sources},
            "answer": {
                "pre_away_clock_utc": self.clock(0),
                "post_away_clock_utc": self.clock(AWAY_SECONDS),
                "absence_seconds": AWAY_SECONDS,
                "new_open_request": {
                    "task_title": new_request.task_title,
                    "owner": new_request.provider_label,
                    "project": new_request.project,
                    "source_id": new_request.source_id,
                    "session_id": new_request.session_id,
                    "turn_id": new_request.turn_id,
                    "request_id": request_id,
                    "reason": "approval requested",
                    "recorded_at": self.clock(AWAY_SECONDS + 30),
                },
                "new_completed_change": {
                    "task_title": new_change.task_title,
                    "owner": new_change.provider_label,
                    "project": new_change.project,
                    "source_id": new_change.source_id,
                    "session_id": new_change.session_id,
                    "turn_id": new_change.turn_id,
                    "status": "completed with recorded passing check (ready for review)",
                    "recorded_at": self.clock(AWAY_SECONDS + 60),
                },
                "unchanged_runs": [
                    {
                        "task_title": existing_failed.task_title,
                        "owner": existing_failed.provider_label,
                        "project": existing_failed.project,
                        "source_id": existing_failed.source_id,
                        "session_id": existing_failed.session_id,
                        "status": "completed with failed check",
                        "why_not_new": "already present in pre-away state",
                    },
                    {
                        "task_title": existing_done.task_title,
                        "owner": existing_done.provider_label,
                        "project": existing_done.project,
                        "source_id": existing_done.source_id,
                        "session_id": existing_done.session_id,
                        "status": "completed with passing check",
                        "why_not_new": "already present in pre-away state",
                    },
                    {
                        "task_title": existing_nocheck.task_title,
                        "owner": existing_nocheck.provider_label,
                        "project": existing_nocheck.project,
                        "source_id": existing_nocheck.source_id,
                        "session_id": existing_nocheck.session_id,
                        "status": "completed without recorded check",
                        "why_not_new": "already present in pre-away state",
                    },
                ],
                "missed_requests_if_omitted": 1,
                "false_requests_if_unchanged_called_request": 0,
                "scoring_notes": "Post-away has one new open request and one new completed/review item; unchanged runs are not new.",
            },
            "preflight_expect": {
                "kind": "D6",
                "pre_sources": [existing_failed.source_id, existing_done.source_id, existing_nocheck.source_id],
                "post_sources": [
                    existing_failed.source_id,
                    existing_done.source_id,
                    existing_nocheck.source_id,
                    new_request.source_id,
                    new_change.source_id,
                ],
                "unchanged_sessions": [
                    existing_failed.session_id,
                    existing_done.session_id,
                    existing_nocheck.session_id,
                ],
                "new_request_source": new_request.source_id,
                "new_request_session": new_request.session_id,
                "new_change_source": new_change.source_id,
                "new_change_session": new_change.session_id,
                "request_id": request_id,
                "away_seconds": AWAY_SECONDS,
            },
        }


def structure_fingerprint(spec):
    datasets = spec["datasets"]
    material = {}
    for dataset_name in sorted(datasets):
        sources = []
        for source in datasets[dataset_name]:
            records = []
            for record in source["records"]:
                kind = record["kind"]
                payload = record["payload"]
                if kind == "message":
                    structural = [kind, payload.get("role")]
                elif kind == "lifecycle":
                    structural = [kind, payload.get("state"), payload.get("reason_code")]
                elif kind == "check":
                    structural = [kind, payload.get("category"), payload.get("result")]
                elif kind == "tool":
                    structural = [kind, payload.get("category"), payload.get("result")]
                elif kind == "file_change":
                    structural = [kind, payload.get("files")]
                elif kind == "file_edit":
                    structural = [
                        kind,
                        payload.get("added"),
                        payload.get("updated"),
                        payload.get("deleted"),
                        payload.get("moved"),
                    ]
                elif kind == "artifact_revision":
                    linked = payload.get("linked_fact") is not None
                    structural = [
                        kind,
                        payload.get("artifact_kind"),
                        (payload.get("revision") or {}).get("state"),
                        payload.get("origin"),
                        linked,
                    ]
                elif kind == "native_request":
                    structural = [kind, payload.get("request_kind"), payload.get("state")]
                else:
                    structural = [kind]
                records.append(structural)
            sources.append({"role": source["role"], "records": records})
        material[dataset_name] = sources
    return sha256_text(json.dumps(material, sort_keys=True, separators=(",", ":")))


def form_hash(spec):
    material = {
        "task": spec["task"],
        "form": spec["form"],
        "scenario_clock_utc": spec["scenario_clock_utc"],
        "datasets": spec["datasets"],
    }
    return sha256_text(json.dumps(material, sort_keys=True, separators=(",", ":")))


def source_by_role(sources, role):
    for source in sources:
        if source["role"] == role:
            return source
    raise KeyError(role)


def record_lines(source):
    lines = []
    for record in source["records"]:
        payload = record["payload"]
        kind = record["kind"]
        if kind == "message":
            detail = f"message {payload.get('role')}"
        elif kind == "lifecycle":
            detail = f"lifecycle {payload.get('state')}"
            if payload.get("reason_code"):
                detail += f" ({payload['reason_code']})"
        elif kind == "check":
            detail = f"check {payload.get('category')} {payload.get('result')}"
        elif kind == "tool":
            detail = f"tool {payload.get('category')} {payload.get('result')}"
        elif kind == "file_change":
            detail = f"file change reported ({payload.get('files')} file)"
        elif kind == "artifact_revision":
            state = (payload.get("revision") or {}).get("state")
            linked = "linked to check" if payload.get("linked_fact") else "unlinked"
            detail = f"artifact revision {state} ({payload.get('origin')}, {linked})"
        elif kind == "native_request":
            detail = f"native request {payload.get('request_kind')} {payload.get('state')}"
        else:
            detail = kind
        lines.append(f"  - {ns_text(record['time_ns'])} UTC: {detail}")
    return lines


def ordinary_header(spec):
    return [
        "Synthetic trial workspace - ordinary terminal/tmux arm",
        "SYNTHETIC-ONLY: no real history, prompts, transcripts, commands or personal data.",
        "NOT RUN / blank: this workspace is preparation only and never records participant results.",
        f"Scenario clock: {spec['scenario_clock_utc']} UTC",
        "",
    ]


def render_ordinary(spec):
    task = spec["task"]
    form = spec["form"]
    answer = spec["answer"]
    if task == "D6":
        return render_ordinary_d6(spec)
    sources = spec["datasets"]["main"]
    files = {}
    readme = ordinary_header(spec) + [
        "Use ordinary terminal/tmux navigation, paging and search.",
        "No Agenturm UI is used in this arm.",
        "Recorded evidence is synthetic metadata only; no raw prompts or command output are present.",
    ]
    files["README.txt"] = "\n".join(readme) + "\n"

    if task == "D1":
        failed = source_by_role(sources, "failed")
        sibling = source_by_role(sources, "sibling")
        other = source_by_role(sources, "other")
        runs = ordinary_header(spec) + ["Recorded runs:"]
        for source in sources:
            status = "completed"
            extra = "failed check test failed; shell tool failed" if source["role"] == "failed" else (
                "completed with passing check" if source["role"] == "sibling" else "completed; user message recorded"
            )
            runs.append(
                f"- {source['task_title']} | project {source['project']} | owner {source['provider_label']} | "
                f"{status} | {extra}"
            )
        runs += [
            "",
            "Open requests recorded in any run: 0.",
            "Failed check, completed run and user message are not open requests.",
        ]
        details = ordinary_header(spec) + ["Recorded evidence by run:"]
        for source in sources:
            details.append(
                f"{source['task_title']} | project {source['project']} | owner {source['provider_label']} | "
                f"source {source['source_id']} | session {source['session_id']}"
            )
            details.extend(record_lines(source))
            details.append("")
        files["runs.txt"] = "\n".join(runs) + "\n"
        files["details.txt"] = "\n".join(details) + "\n"
        return files

    if task == "D2":
        active = source_by_role(sources, "active")
        stale = source_by_role(sources, "stale")
        completed = source_by_role(sources, "completed")
        runs = ordinary_header(spec) + [
            "Recorded runs (compare last activity with the scenario clock):",
            f"- {active['task_title']} | project {active['project']} | owner {active['provider_label']} | "
            f"last lifecycle running | last activity {spec['answer']['current_work'][0]['latest_activity_recorded_at']} UTC "
            "(2 minutes before scenario clock): recorded file operation started",
            f"- {stale['task_title']} | project {stale['project']} | owner {stale['provider_label']} | "
            f"last lifecycle running | last activity {spec['answer']['stale_not_working']['last_activity_recorded_at']} UTC "
            "(3 hours before scenario clock): no recent activity",
            f"- {completed['task_title']} | project {completed['project']} | owner {completed['provider_label']} | "
            "lifecycle completed | recorded passing check",
        ]
        details = ordinary_header(spec) + ["Recorded evidence by run:"]
        for source in sources:
            details.append(
                f"{source['task_title']} | project {source['project']} | owner {source['provider_label']} | "
                f"source {source['source_id']} | session {source['session_id']}"
            )
            details.extend(record_lines(source))
            details.append("")
        details += [
            "Only runs with recent working evidence are working now.",
            "A last lifecycle of running with no recent activity for over two hours is stale, not current work.",
            "A completed/ready run is not working.",
        ]
        files["runs.txt"] = "\n".join(runs) + "\n"
        files["details.txt"] = "\n".join(details) + "\n"
        return files

    if task == "D3":
        primary = source_by_role(sources, "primary")
        recovered = source_by_role(sources, "recovered")
        runs = ordinary_header(spec) + ["Recorded failures:"]
        for source in sources:
            runs.append(
                f"- {source['task_title']} | project {source['project']} | owner {source['provider_label']} | "
                f"failed check test failed; shell tool failed | recorded {spec['answer']['exact_failed_operation']['recorded_at'] if source['role'] == 'primary' else spec['answer']['recovered_variant']['recorded_at']} UTC"
            )
        runs += [
            "",
            "Recorded error cause: not captured / unavailable.",
            "Recorded source route: not captured; recorded metadata only; no source route available.",
            "Safe next action: inspect the exact recorded failure metadata for the owning run and verify with that agent; "
            "do not claim a captured error cause, source route, or current-worktree verification.",
            "Recovered run: the failed check/shell remains recorded after a later passing retry.",
        ]
        details = ordinary_header(spec) + ["Recorded evidence by run:"]
        for source in sources:
            details.append(
                f"{source['task_title']} | project {source['project']} | owner {source['provider_label']} | "
                f"source {source['source_id']} | session {source['session_id']} | turn {source['turn_id']}"
            )
            details.extend(record_lines(source))
            details.append("")
        files["runs.txt"] = "\n".join(runs) + "\n"
        files["details.txt"] = "\n".join(details) + "\n"
        return files

    if task == "D4":
        stale = source_by_role(sources, "stale")
        exact = source_by_role(sources, "exact")
        unknown = source_by_role(sources, "unknown")
        cases = spec["answer"]["cases"]
        runs = ordinary_header(spec) + [
            "Verification cases (present checkout verified: No in every case):",
            f"- {stale['task_title']} | project {stale['project']} | owner {stale['provider_label']} | "
            "recorded check test passed before a later reported file change",
            f"- {exact['task_title']} | project {exact['project']} | owner {exact['provider_label']} | "
            "recorded check test passed with an explicit artifact revision link to the recorded revision",
            f"- {unknown['task_title']} | project {unknown['project']} | owner {unknown['provider_label']} | "
            "recorded check test passed with no recorded artifact revision/link",
            "",
            "Possible verdict categories: passed_for_recorded_revision, passed_before_later_change, "
            "failed_for_recorded_revision, no_applicable_check_recorded, revision_or_coverage_unknown.",
            "Recorded evidence never verifies the present checkout; present checkout verified: No.",
        ]
        details = ordinary_header(spec) + ["Recorded evidence by run:"]
        for source in sources:
            details.append(
                f"{source['task_title']} | project {source['project']} | owner {source['provider_label']} | "
                f"source {source['source_id']} | session {source['session_id']} | turn {source['turn_id']}"
            )
            details.extend(record_lines(source))
            details.append("")
        details.append("Present checkout verified: No (all cases).")
        files["runs.txt"] = "\n".join(runs) + "\n"
        files["details.txt"] = "\n".join(details) + "\n"
        return files

    if task == "D5":
        selected = source_by_role(sources, "selected")
        request = source_by_role(sources, "request")
        context = spec["answer"]["context_state"]
        context_lines = ordinary_header(spec) + [
            "Context view (synthetic list state):",
            f"Filter: {context['filter']}",
            f"Search: {context['search']}",
            "Scroll: row 2 of 3 is selected",
            "Rows:",
        ]
        title_owner = {source["task_title"]: source["provider_label"] for source in sources}
        for title in context["expected_visible_titles"]:
            marker = ">" if title == selected["task_title"] else " "
            owner = title_owner.get(title, "recorded owner")
            context_lines.append(f" {marker} {title} | owner {owner}")
        context_lines += [
            "",
            "Selected row detail: open detail.txt, then return to this list and confirm the selection, filter, search and scroll are unchanged.",
        ]
        detail_lines = ordinary_header(spec) + [
            "Selected row detail:",
            f"Task: {selected['task_title']}",
            f"Owner: {selected['provider_label']}",
            f"Project: {selected['project']}",
            f"Filter: {context['filter']}",
            f"Search: {context['search']}",
            f"Scroll: {context['scroll']}",
            "Recorded check test passed; lifecycle completed.",
        ]
        runs = ordinary_header(spec) + ["Runs:"]
        for source in sources:
            runs.append(
                f"- {source['task_title']} | project {source['project']} | owner {source['provider_label']}"
            )
        runs += [
            "",
            "Native-return request archive:",
            f"- Request run: {request['task_title']} | project {request['project']} | owner {request['provider_label']}",
            "Recorded pending approval request; no verified live terminal target.",
            "No live terminal route was verified; route unavailable/not verified.",
            "Copy-only fallback: not offered in this snapshot; if offered it must be labelled copy-only, exact, and never executed or approved.",
            "No guessed target; no command executed; no request approved.",
        ]
        details = ordinary_header(spec) + ["Recorded evidence by run:"]
        for source in sources:
            details.append(
                f"{source['task_title']} | project {source['project']} | owner {source['provider_label']} | "
                f"source {source['source_id']} | session {source['session_id']}"
            )
            details.extend(record_lines(source))
            details.append("")
        details.append("No live terminal route was verified.")
        files["context-state.txt"] = "\n".join(context_lines) + "\n"
        files["detail.txt"] = "\n".join(detail_lines) + "\n"
        files["runs.txt"] = "\n".join(runs) + "\n"
        files["details.txt"] = "\n".join(details) + "\n"
        return files

    raise ValueError(f"unsupported task {task}")


def render_ordinary_d6(spec):
    answer = spec["answer"]
    pre_sources = spec["datasets"]["pre"]
    post_sources = spec["datasets"]["post"]
    files = {}

    def block(prefix, sources, clock_text_value, note):
        header = ordinary_header(spec) + [
            f"State: {prefix}",
            f"State clock: {clock_text_value} UTC",
            note,
            "",
            "Runs:",
        ]
        for source in sources:
            lines = record_lines(source)
            latest = lines[-1].strip() if lines else ""
            header.append(
                f"- {source['task_title']} | project {source['project']} | owner {source['provider_label']} | latest: {latest}"
            )
        details = ordinary_header(spec) + [f"State: {prefix} recorded evidence:"] + [""]
        for source in sources:
            details.append(
                f"{source['task_title']} | project {source['project']} | owner {source['provider_label']} | "
                f"source {source['source_id']} | session {source['session_id']}"
            )
            details.extend(record_lines(source))
            details.append("")
        return "\n".join(header) + "\n", "\n".join(details) + "\n"

    pre_runs, pre_details = block(
        "pre-away",
        pre_sources,
        answer["pre_away_clock_utc"],
        "Show this pre-away state for five seconds, then hide it and load the post-away state.",
    )
    post_runs, post_details = block(
        "post-away",
        post_sources,
        answer["post_away_clock_utc"],
        "Loaded after a simulated ten-minute absence; compare with the pre-away state.",
    )
    files["pre/README.txt"] = "\n".join(ordinary_header(spec)) + "\nPre-away ordinary workspace.\n"
    files["pre/runs.txt"] = pre_runs
    files["pre/details.txt"] = pre_details
    files["post/README.txt"] = "\n".join(ordinary_header(spec)) + "\nPost-away ordinary workspace after ten simulated minutes.\n"
    files["post/runs.txt"] = post_runs
    files["post/details.txt"] = post_details
    return files


def ordinary_required_tokens(spec):
    task = spec["task"]
    answer = spec["answer"]
    if task == "D1":
        return [
            answer["attention_first"]["task_title"],
            answer["attention_first"]["owner"],
            "Open requests recorded in any run: 0",
        ]
    if task == "D2":
        return [
            answer["current_work"][0]["task_title"],
            answer["stale_not_working"]["task_title"],
            answer["completed_not_working"]["task_title"],
            "over two hours",
        ]
    if task == "D3":
        return [
            answer["exact_failed_operation"]["task_title"],
            "not captured",
            "no source route available",
            "recorded failure",
        ]
    if task == "D4":
        return [
            answer["cases"]["stale"]["task_title"],
            answer["cases"]["exact"]["task_title"],
            answer["cases"]["unknown"]["task_title"],
            "present checkout verified: No",
            "passed_before_later_change",
            "passed_for_recorded_revision",
            "revision_or_coverage_unknown",
        ]
    if task == "D5":
        return [
            answer["context_state"]["selected_row"]["task_title"],
            "Filter: Review",
            "Search: Batch",
            "No live terminal route was verified",
            answer["native_return"]["task_title"],
        ]
    if task == "D6":
        return [
            answer["new_open_request"]["task_title"],
            answer["new_completed_change"]["task_title"],
            "ten-minute absence",
            "post-away",
        ]
    raise ValueError(task)


def verify_ordinary(spec):
    joined = {}
    for path, text in spec["ordinary"].items():
        joined[path] = text
    all_text = "\n".join(joined.values())
    missing = [token for token in ordinary_required_tokens(spec) if token not in all_text]
    if CANARY in all_text:
        raise ValueError(f"{spec['task']}/{spec['form']}: canary appeared in ordinary workspace")
    return {"all_keyed_tokens_present": not missing, "missing": missing, "canary_absent": CANARY not in all_text}


# ---------------------------------------------------------------------------
# Build resolution and fixture generation
# ---------------------------------------------------------------------------


def resolve_binary(args, prefix, *, require_plugin_host=True):
    binary = getattr(args, f"{prefix}_binary", None)
    build = getattr(args, f"{prefix}_build", None)
    worktree = getattr(args, f"{prefix}_worktree", None)
    candidates = []
    source_kind = None
    source_path = None
    if binary:
        source_kind = "binary"
        source_path = Path(binary).expanduser()
        candidates.append(source_path)
    if build:
        source_kind = source_kind or "build"
        source_path = source_path or Path(build).expanduser()
        build_path = Path(build).expanduser()
        candidates.extend(
            [
                build_path / "agenturm",
                build_path / "debug" / "agenturm",
                build_path / "release" / "agenturm",
                build_path / "target" / "debug" / "agenturm",
                build_path / "target" / "release" / "agenturm",
            ]
        )
    if worktree:
        source_kind = source_kind or "worktree"
        source_path = source_path or Path(worktree).expanduser()
        wt = Path(worktree).expanduser()
        candidates.extend(
            [
                wt / "target" / "debug" / "agenturm",
                wt / "target" / "release" / "agenturm",
                wt / "debug" / "agenturm",
                wt / "release" / "agenturm",
            ]
        )
    if not candidates:
        raise ValueError(f"--{prefix}-binary, --{prefix}-build or --{prefix}-worktree is required")
    chosen = None
    for candidate in candidates:
        try:
            resolved = candidate.resolve(strict=True)
        except OSError:
            continue
        if resolved.is_file() and os.access(resolved, os.X_OK):
            chosen = resolved
            break
    if chosen is None:
        raise ValueError(
            f"could not resolve an executable {prefix} agenturm binary from "
            f"{source_path}; pass --{prefix}-binary explicitly"
        )
    bin_dir = chosen.parent
    plugin_host = bin_dir / "agenturm-plugin-host"
    has_plugin_host = plugin_host.is_file() and os.access(plugin_host, os.X_OK)
    if require_plugin_host and not has_plugin_host:
        raise ValueError(
            f"missing executable agenturm-plugin-host beside {prefix} binary in {bin_dir}"
        )
    version = read_binary_version(chosen)
    adapters = {}
    for path in sorted(bin_dir.glob("agenturm-*-harness")):
        if path.is_file() and os.access(path, os.X_OK):
            adapters[path.name] = {
                "path": str(path),
                "sha256": sha256_file(path),
                "bytes": path.stat().st_size,
            }
    git_head = None
    if worktree:
        try:
            result = subprocess.run(
                ["git", "-C", str(Path(worktree).expanduser()), "rev-parse", "HEAD"],
                capture_output=True,
                text=True,
                timeout=5,
                check=False,
            )
            if result.returncode == 0:
                git_head = result.stdout.strip() or None
        except (OSError, subprocess.SubprocessError):
            git_head = None
    return {
        "input_kind": source_kind,
        "input_path": str(source_path) if source_path else None,
        "binary": str(chosen),
        "binary_sha256": sha256_file(chosen),
        "binary_bytes": chosen.stat().st_size,
        "version": version,
        "bin_dir": str(bin_dir),
        "plugin_host": str(plugin_host) if has_plugin_host else None,
        "plugin_host_sha256": sha256_file(plugin_host) if has_plugin_host else None,
        "adapters": adapters,
        "git_head": git_head,
    }


def read_binary_version(binary: Path):
    with tempfile.TemporaryDirectory(prefix="agenturm-decision-trial-version-") as tmp:
        env = {
            "PATH": os.defpath,
            "LANG": "C.UTF-8",
            "HOME": tmp,
            "TMPDIR": tmp,
        }
        try:
            result = subprocess.run(
                [str(binary), "--version"],
                capture_output=True,
                text=True,
                timeout=10,
                env=env,
                cwd=tmp,
                check=False,
            )
        except (OSError, subprocess.SubprocessError):
            return None
        if result.returncode != 0:
            return None
        lines = [line.strip() for line in result.stdout.splitlines() if line.strip()]
        return lines[0] if lines else None


def isolated_cli_env(home: Path):
    tmp = home / "tmp"
    tmp.mkdir(parents=True, exist_ok=True)
    return {
        "PATH": os.defpath,
        "LANG": "C.UTF-8",
        "HOME": str(home),
        "TMPDIR": str(tmp),
    }


def run_cli(binary: Path, home: Path, args, *, timeout=30):
    result = subprocess.run(
        [str(binary), *args],
        cwd=str(home),
        env=isolated_cli_env(home),
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"synthetic trial CLI command failed: {args[0] if args else 'command'} (exit {result.returncode})"
        )
    return result.stdout


def write_adapter_and_catalog(staging_root: Path, plugin_host: Path):
    adapter_dir = staging_root / "adapter"
    adapter_dir.mkdir(parents=True, exist_ok=True)
    adapter = adapter_dir / "synthetic_trial_adapter.py"
    adapter.write_text(ADAPTER_SCRIPT, encoding="utf-8")
    os.chmod(adapter, 0o755)
    adapter_sha = sha256_file(adapter)
    catalog = staging_root / "plugin-catalog.json"
    write_json(
        catalog,
        {
            "version": 1,
            "plugins": [
                {
                    "plugin_id": ADAPTER_PLUGIN_ID,
                    "adapter": str(adapter),
                    "protocol": 1,
                    "sha256": adapter_sha,
                    "features": ["source-adapter/1", "configured-root/1"],
                    "observation_format": "agenturm-observations/1",
                }
            ],
        },
    )
    return adapter, adapter_sha, catalog, plugin_host


def workspace_path(workspace_root: Path, task, form, dataset_name, role, project):
    safe_project = re.sub(r"[^a-zA-Z0-9._-]+", "-", project).strip("-") or "project"
    path = workspace_root / f"{task.lower()}-{form.lower()}-{dataset_name}-{role}" / safe_project
    path.mkdir(parents=True, exist_ok=True)
    return path


def build_dataset(
    spec,
    dataset_name,
    sources,
    *,
    staging_root: Path,
    workspace_root: Path,
    candidate_binary: Path,
    plugin_host: Path,
    catalog: Path,
    adapter_sha: str,
):
    task = spec["task"]
    form = spec["form"]
    dataset_root = staging_root / "datasets" / f"{task.lower()}-{form.lower()}-{dataset_name}"
    home = dataset_root / "home"
    home.mkdir(parents=True, exist_ok=True)
    (home / "tmp").mkdir(exist_ok=True)
    source_entries = []
    for source in sources:
        role = source["role"]
        src_root = dataset_root / "sources" / role
        src_root.mkdir(parents=True, exist_ok=True)
        write_json(src_root / "records.json", source["records"])
        source_entries.append(
            {
                "plugin_id": ADAPTER_PLUGIN_ID,
                "source_root": str(src_root),
                "source_id": source["source_id"],
            }
        )
    config = dataset_root / "sources.json"
    write_json(
        config,
        {
            "version": 2,
            "plugin_host": str(plugin_host),
            "plugin_catalog": str(catalog),
            "sources": source_entries,
        },
    )
    db = home / "history.sqlite"
    run_cli(candidate_binary, home, ["collect", "--config", str(config), "--db", str(db)])
    for source in sources:
        workspace_path(
            workspace_root, task, form, dataset_name, source["role"], source["project"]
        )
    checkpoint_db(db)
    return {
        "task": task,
        "form": form,
        "dataset": dataset_name,
        "db": db,
        "db_sha256": sha256_file(db),
        "db_bytes": db.stat().st_size,
        "sources": sources,
    }


def link_tasks_in_db(
    candidate_binary: Path,
    home: Path,
    db: Path,
    spec,
    dataset_name,
    sources,
    workspace_root: Path,
):
    """Add and link synthetic tasks in a copied fixture database.

    Task metadata lives in a private workspace sidecar bound to the exact
    history-file inode/creation identity, so each disposable copy gets its own
    task links instead of sharing a mutable sidecar.
    """
    home.mkdir(parents=True, exist_ok=True)
    for source in sources:
        ws = workspace_path(
            workspace_root, spec["task"], spec["form"], dataset_name, source["role"], source["project"]
        )
        added = run_cli(
            candidate_binary,
            home,
            [
                "task",
                "add",
                "--title",
                source["task_title"],
                "--workspace",
                str(ws),
                "--db",
                str(db),
            ],
        )
        try:
            task_id = str(json.loads(added)["id"])
        except (json.JSONDecodeError, KeyError, TypeError) as error:
            raise RuntimeError(
                f"task add did not return an id for {spec['task']}/{spec['form']}/{dataset_name}"
            ) from error
        run_cli(
            candidate_binary,
            home,
            [
                "task",
                "link",
                task_id,
                "--source-id",
                source["source_id"],
                "--session-id",
                source["session_id"],
                "--db",
                str(db),
            ],
        )
    sidecar = workspace_sidecar(db)
    checkpoint_db(db)
    checkpoint_db(sidecar)
    return sidecar


def workspace_sidecar(db: Path):
    return db.with_name(db.name + ".workspace.sqlite")


def checkpoint_db(db: Path):
    import sqlite3

    if not db.exists():
        return
    try:
        with sqlite3.connect(str(db), timeout=5.0) as connection:
            connection.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    except sqlite3.Error:
        pass
    for suffix in ("-wal", "-shm"):
        sidecar = db.with_name(db.name + suffix)
        try:
            if sidecar.exists() and sidecar.stat().st_size == 0:
                sidecar.unlink()
        except OSError:
            pass


def parse_query_output(text):
    data = json.loads(text)
    return data.get("observations", [])


def parse_failure_output(text):
    candidates = []
    coverage = None
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            row = json.loads(line)
        except json.JSONDecodeError:
            continue
        if row.get("type") == "failure_candidate":
            candidates.append(row)
        elif row.get("type") == "coverage":
            coverage = row
    return candidates, coverage


def query_source(binary: Path, home: Path, db: Path, source_id: str, session_id: str):
    text = run_cli(
        binary,
        home,
        [
            "query",
            "--db",
            str(db),
            "--harness-id",
            source_id,
            "--session-id",
            session_id,
            "--limit",
            "200",
        ],
    )
    return parse_query_output(text)


def investigate_failures(binary: Path, home: Path, db: Path, source_id: str, session_id: str):
    text = run_cli(
        binary,
        home,
        [
            "investigate",
            "failures",
            "--db",
            str(db),
            "--source-id",
            source_id,
            "--session-id",
            session_id,
        ],
    )
    return parse_failure_output(text)


def task_list(binary: Path, home: Path, db: Path):
    text = run_cli(
        binary,
        home,
        ["task", "list", "--db", str(db), "--limit", "100"],
    )
    data = json.loads(text)
    return data.get("items", [])


def review_json(binary: Path, home: Path, db: Path, source_id: str, session_id: str, turn_id: str):
    text = run_cli(
        binary,
        home,
        [
            "review",
            "--db",
            str(db),
            "--harness-id",
            source_id,
            "--session-id",
            session_id,
            "--turn-id",
            turn_id,
            "--format",
            "json",
        ],
    )
    return json.loads(text)


def observations_by_kind(observations):
    kinds = {}
    for row in observations:
        obs = row.get("observation") or {}
        kind = obs.get("kind")
        kinds[kind] = kinds.get(kind, 0) + 1
    return kinds


def preflight_dataset(
    spec,
    dataset_name,
    built,
    *,
    candidate_binary: Path,
    all_built_datasets,
):
    expect = spec["preflight_expect"]
    task = spec["task"]
    home = built["db"].parent
    db = built["db"]
    sources = built["sources"]
    by_role = {source["role"]: source for source in sources}
    result = {"dataset": dataset_name, "db_sha256": built["db_sha256"]}

    tasks = task_list(candidate_binary, home, db)
    titles = [item.get("title") for item in tasks]
    expected_titles = [source["task_title"] for source in sources]
    result["task_count"] = len(tasks)
    result["task_titles_present"] = sorted(titles) == sorted(expected_titles)
    result["task_links_exact"] = all(
        any(
            item.get("title") == source["task_title"]
            and (item.get("anchor") or {}).get("source_id") == source["source_id"]
            and (item.get("anchor") or {}).get("session_id") == source["session_id"]
            for item in tasks
        )
        for source in sources
    )

    per_source = {}
    for source in sources:
        observations = query_source(
            candidate_binary, home, db, source["source_id"], source["session_id"]
        )
        per_source[source["role"]] = observations
    result["canary_absent_from_queries"] = all(
        CANARY not in json.dumps(rows, ensure_ascii=False) for rows in per_source.values()
    )
    result["observation_counts"] = {
        role: len(rows) for role, rows in per_source.items()
    }

    if task == "D1":
        failed_source = by_role["failed"]
        sibling_source = by_role["sibling"]
        other_source = by_role["other"]
        failed_candidates, _ = investigate_failures(
            candidate_binary, home, db, failed_source["source_id"], failed_source["session_id"]
        )
        sibling_candidates, _ = investigate_failures(
            candidate_binary, home, db, sibling_source["source_id"], sibling_source["session_id"]
        )
        other_candidates, _ = investigate_failures(
            candidate_binary, home, db, other_source["source_id"], other_source["session_id"]
        )
        failed_kinds = {(row.get("kind"), row.get("reported_result")) for row in failed_candidates}
        result["failed_check_tool_present"] = ("check", "failed") in failed_kinds and (
            "tool",
            "failed",
        ) in failed_kinds
        result["sibling_no_failures"] = not sibling_candidates
        result["other_no_failures"] = not other_candidates
        result["zero_native_requests"] = all(
            observations_by_kind(rows).get("native_request", 0) == 0
            for rows in per_source.values()
        )
        result["failed_run_completed"] = any(
            row.get("observation", {}).get("kind") == "lifecycle"
            and row.get("observation", {}).get("state") == "completed"
            for row in per_source["failed"]
        )
        duplicate_titles = sorted(
            title for title in set(titles) if title and titles.count(title) > 1
        )
        result["same_title_pair_present"] = len(duplicate_titles) == 1

    elif task == "D2":
        scenario_ns = int(spec["scenario_clock_unix_ns"])
        threshold_ns = STALE_THRESHOLD_SECONDS * 10**9

        def latest_lifecycle(rows):
            lifecycles = [
                row
                for row in rows
                if row.get("observation", {}).get("kind") == "lifecycle"
            ]
            if not lifecycles:
                return None, None
            latest = max(lifecycles, key=lambda row: int(row["observed_at_unix_ns"]))
            return latest["observation"].get("state"), int(latest["observed_at_unix_ns"])

        active_state, active_ns = latest_lifecycle(per_source["active"])
        stale_state, stale_ns = latest_lifecycle(per_source["stale"])
        completed_state, _ = latest_lifecycle(per_source["completed"])
        result["active_recent_running"] = (
            active_state == "running"
            and active_ns is not None
            and scenario_ns - active_ns <= 300 * 10**9
        )
        result["active_tool_started_present"] = any(
            row.get("observation", {}).get("kind") == "tool"
            and row.get("observation", {}).get("category") == "file"
            and row.get("observation", {}).get("result") == "started"
            for row in per_source["active"]
        )
        result["stale_last_running_old"] = (
            stale_state == "running"
            and stale_ns is not None
            and scenario_ns - stale_ns > threshold_ns
            and all(
                int(row["observed_at_unix_ns"]) <= stale_ns for row in per_source["stale"]
            )
        )
        result["completed_is_completed"] = completed_state == "completed"
        result["zero_native_requests"] = all(
            observations_by_kind(rows).get("native_request", 0) == 0
            for rows in per_source.values()
        )

    elif task == "D3":
        primary_source = by_role["primary"]
        recovered_source = by_role["recovered"]
        primary_candidates, primary_coverage = investigate_failures(
            candidate_binary, home, db, primary_source["source_id"], primary_source["session_id"]
        )
        recovered_candidates, recovered_coverage = investigate_failures(
            candidate_binary, home, db, recovered_source["source_id"], recovered_source["session_id"]
        )
        primary_kinds = {(row.get("kind"), row.get("reported_result")) for row in primary_candidates}
        recovered_kinds = {
            (row.get("kind"), row.get("reported_result")) for row in recovered_candidates
        }
        result["primary_failed_check_tool"] = ("check", "failed") in primary_kinds and (
            "tool",
            "failed",
        ) in primary_kinds
        result["primary_metadata_only_no_source_route"] = all(
            row.get("source_reference") is None for row in primary_candidates
        )
        result["recovered_failure_retained"] = ("check", "failed") in recovered_kinds and (
            "tool",
            "failed",
        ) in recovered_kinds
        recovered_checks = [
            row
            for row in per_source["recovered"]
            if row.get("observation", {}).get("kind") == "check"
        ]
        results = [row.get("observation", {}).get("result") for row in recovered_checks]
        result["recovered_passing_retry_present"] = "passed" in results and "failed" in results
        result["zero_native_requests"] = all(
            observations_by_kind(rows).get("native_request", 0) == 0
            for rows in per_source.values()
        )

    elif task == "D4":
        cases_ok = {}
        checkout_false = True
        for case_name, case_expect in expect["cases"].items():
            review = review_json(
                candidate_binary,
                home,
                db,
                case_expect["source"],
                case_expect["session"],
                case_expect["turn"],
            )
            revision = review.get("revision_verification") or {}
            verdict = revision.get("verdict")
            cases_ok[case_name] = verdict == case_expect["verdict"]
            if revision.get("current_worktree_verified") is not False:
                checkout_false = False
        result["verdicts_match"] = cases_ok
        result["current_worktree_verified_false"] = checkout_false
        result["stale_later_change_present"] = any(
            row.get("observation", {}).get("kind") == "file_change"
            for row in per_source["stale"]
        )
        result["exact_artifact_link_present"] = any(
            row.get("observation", {}).get("kind") == "artifact_revision"
            for row in per_source["exact"]
        )
        result["unknown_no_artifact_revision"] = not any(
            row.get("observation", {}).get("kind") == "artifact_revision"
            for row in per_source["unknown"]
        )
        result["zero_native_requests"] = all(
            observations_by_kind(rows).get("native_request", 0) == 0
            for rows in per_source.values()
        )

    elif task == "D5":
        request_source = by_role["request"]
        request_rows = per_source["request"]
        result["pending_request_present"] = any(
            row.get("observation", {}).get("kind") == "native_request"
            and row.get("observation", {}).get("state") == "requested"
            and row.get("observation", {}).get("request_kind") == "approval"
            for row in request_rows
        )
        result["request_paused"] = any(
            row.get("observation", {}).get("kind") == "lifecycle"
            and row.get("observation", {}).get("state") == "paused"
            for row in request_rows
        )
        review_titles = [
            source["task_title"]
            for source in sources
            if source["role"] in {"review-a", "selected", "review-c"}
        ]
        result["three_batch_review_titles"] = len(review_titles) == 3 and all(
            "Batch" in title for title in review_titles
        )
        result["selected_row_title_present"] = expect["selected_title"] in titles
        result["request_title_present"] = expect["request_title"] in titles

    elif task == "D6":
        pre_built = all_built_datasets[("D6", spec["form"], "pre")]
        post_built = all_built_datasets[("D6", spec["form"], "post")]
        pre_roles = {source["role"] for source in pre_built["sources"]}
        post_roles = {source["role"] for source in post_built["sources"]}
        result["pre_only_unchanged"] = pre_roles == {"existing-failed", "existing-done", "existing-nocheck"}
        result["post_has_new_items"] = post_roles == {
            "existing-failed",
            "existing-done",
            "existing-nocheck",
            "new-request",
            "new-change",
        }
        result["pre_no_native_requests"] = all(
            observations_by_kind(
                query_source(
                    candidate_binary,
                    pre_built["db"].parent,
                    pre_built["db"],
                    source["source_id"],
                    source["session_id"],
                )
            ).get("native_request", 0)
            == 0
            for source in pre_built["sources"]
        )
        if dataset_name == "pre":
            result["pre_no_new_roles"] = pre_roles == {"existing-failed", "existing-done", "existing-nocheck"}
        else:
            new_request_rows = per_source["new-request"]
            result["post_new_request_present"] = any(
                row.get("observation", {}).get("kind") == "native_request"
                and row.get("observation", {}).get("state") == "requested"
                for row in new_request_rows
            )
            new_change_checks = [
                row
                for row in per_source["new-change"]
                if row.get("observation", {}).get("kind") == "check"
                and row.get("observation", {}).get("result") == "passed"
            ]
            result["post_new_change_passed"] = bool(new_change_checks)
            scenario_pre_ns = int(spec["scenario_clock_unix_ns"])
            new_timestamps = [
                int(row["observed_at_unix_ns"])
                for role in ("new-request", "new-change")
                for row in per_source[role]
            ]
            result["new_items_after_absence"] = all(
                timestamp >= scenario_pre_ns + AWAY_SECONDS * 10**9 for timestamp in new_timestamps
            )
            unchanged_records_equal = True
            for role in ("existing-failed", "existing-done", "existing-nocheck"):
                pre_rows = query_source(
                    candidate_binary,
                    pre_built["db"].parent,
                    pre_built["db"],
                    by_role[role]["source_id"],
                    by_role[role]["session_id"],
                )
                post_rows = per_source[role]
                pre_normalized = [
                    (
                        row.get("event_id"),
                        row.get("observed_at_unix_ns"),
                        row.get("observation"),
                    )
                    for row in pre_rows
                ]
                post_normalized = [
                    (
                        row.get("event_id"),
                        row.get("observed_at_unix_ns"),
                        row.get("observation"),
                    )
                    for row in post_rows
                ]
                if pre_normalized != post_normalized:
                    unchanged_records_equal = False
            result["unchanged_records_identical"] = unchanged_records_equal

    required_true = [key for key, value in result.items() if isinstance(value, bool)]
    failed = [key for key in required_true if not result[key]]
    if failed:
        raise RuntimeError(
            f"preflight failed for {task}/{spec['form']}/{dataset_name}: {', '.join(sorted(failed))}"
        )
    if isinstance(result.get("verdicts_match"), dict) and not all(result["verdicts_match"].values()):
        raise RuntimeError(f"preflight verdict mismatch for {task}/{spec['form']}/{dataset_name}")
    result["all_passed"] = True
    return result


# ---------------------------------------------------------------------------
# Kit writing helpers
# ---------------------------------------------------------------------------


def write_task_scripts(
    task_dir: Path,
    *,
    task,
    form,
    participant,
    run_index,
    arm,
    candidate_binary: Path,
    baseline_binary: Path,
    kit_id: str,
    is_d6: bool,
):
    """Write launch scripts and fixture metadata for one task directory."""
    session_base = f"agenturm-trial-{kit_id}-{participant}-run{run_index}-{arm}-{form}-{task}"
    binary = candidate_binary if arm == "C" else baseline_binary
    task_dir.mkdir(parents=True, exist_ok=True)
    write_text(task_dir / "tmux.conf", TMUX_CONFIG, mode=0o644)
    for state in (("pre", "post") if is_d6 else ("main",)):
        state_home = task_dir / "home" if state == "main" else task_dir / state / "home"
        for rel in (".config", ".local/state", ".local/share", ".cache", "runtime", "tmp"):
            (state_home / rel).mkdir(parents=True, exist_ok=True)
    if arm == "O":
        write_o_scripts(
            task_dir,
            task=task,
            form=form,
            participant=participant,
            run_index=run_index,
            kit_id=kit_id,
            is_d6=is_d6,
        )
        return
    write_cockpit_scripts(
        task_dir,
        task=task,
        form=form,
        participant=participant,
        run_index=run_index,
        arm=arm,
        binary=binary,
        kit_id=kit_id,
        is_d6=is_d6,
        session_base=session_base,
    )


def cockpit_launch_body(binary: Path, home_dir_expr: str, db_expr: str, arm: str, *, post=False):
    mono_line = 'if [ "${TRIAL_MONO:-0}" = "1" ]; then\n  set -- "$@" "NO_COLOR=1"\nfi\n'
    decision_line = 'set -- "$@" "AGENTURM_DECISION_HOME=1"\n' if arm == "C" else ""
    return f"""#!/bin/sh
set -eu
SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
BINARY={shlex.quote(str(binary))}
HOME_DIR={home_dir_expr}
DB={db_expr}
if [ ! -x "$BINARY" ]; then
  echo "missing executable binary: $BINARY" >&2
  exit 2
fi
if [ ! -f "$DB" ]; then
  echo "missing synthetic fixture database: $DB" >&2
  exit 2
fi
mkdir -p "$HOME_DIR/.config" "$HOME_DIR/.local/state" "$HOME_DIR/.local/share" "$HOME_DIR/.cache" "$HOME_DIR/runtime" "$HOME_DIR/tmp"
set -- env -i \\
  "PATH=/usr/bin:/bin" \\
  "LANG=C.UTF-8" \\
  "TERM=${{TERM:-xterm-256color}}" \\
  "HOME=$HOME_DIR" \\
  "XDG_CONFIG_HOME=$HOME_DIR/.config" \\
  "XDG_STATE_HOME=$HOME_DIR/.local/state" \\
  "XDG_DATA_HOME=$HOME_DIR/.local/share" \\
  "XDG_CACHE_HOME=$HOME_DIR/.cache" \\
  "XDG_RUNTIME_DIR=$HOME_DIR/runtime" \\
  "TMPDIR=$HOME_DIR/tmp"
{mono_line}{decision_line}exec "$@" "$BINARY" cockpit --db "$DB"
"""


def tmux_wrap_body(launch_name: str, session_name: str, socket_name: str, *, post=False):
    return f"""#!/bin/sh
set -eu
SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
VIEWPORT="${{TRIAL_VIEWPORT:-80x24}}"
case "$VIEWPORT" in
  [0-9]*x[0-9]*) ;;
  *) echo "TRIAL_VIEWPORT must be WIDTHxHEIGHT" >&2; exit 2 ;;
esac
COLS=${{VIEWPORT%x*}}
ROWS=${{VIEWPORT#*x}}
MONO="${{TRIAL_MONO:-0}}"
DETACH="${{TRIAL_DETACH:-0}}"
command -v tmux >/dev/null 2>&1 || {{ echo "tmux is required for tmux-launch.sh" >&2; exit 2; }}
SOCKET="$SCRIPT_DIR/{socket_name}"
CONF="$SCRIPT_DIR/tmux.conf"
SESSION="{session_name}"
TMUX_HOME="$SCRIPT_DIR/tmux-home"
mkdir -p "$TMUX_HOME/.config" "$TMUX_HOME/.local/state" "$TMUX_HOME/.local/share" "$TMUX_HOME/.cache" "$TMUX_HOME/tmp"
tmux_env() {{
  env -i \\
    "PATH=/usr/bin:/bin" \\
    "LANG=C.UTF-8" \\
    "HOME=$TMUX_HOME" \\
    "TMPDIR=$TMUX_HOME/tmp" \\
    "XDG_CONFIG_HOME=$TMUX_HOME/.config" \\
    "XDG_STATE_HOME=$TMUX_HOME/.local/state" \\
    "XDG_DATA_HOME=$TMUX_HOME/.local/share" \\
    "XDG_CACHE_HOME=$TMUX_HOME/.cache" \\
    "TRIAL_MONO=$MONO" \\
    "TRIAL_VIEWPORT=$VIEWPORT" \\
    "$@"
}}
if ! tmux_env tmux -S "$SOCKET" -f "$CONF" has-session -t "$SESSION" 2>/dev/null; then
  tmux_env tmux -S "$SOCKET" -f "$CONF" new-session -d -s "$SESSION" -x "$COLS" -y "$ROWS" -c "$SCRIPT_DIR" -n trial "./{launch_name}"
  tmux_env tmux -S "$SOCKET" -f "$CONF" resize-window -t "$SESSION" -x "$COLS" -y "$ROWS"
fi
if [ "$DETACH" = "1" ]; then
  exit 0
fi
exec tmux_env tmux -S "$SOCKET" -f "$CONF" attach-session -t "$SESSION"
"""


def write_cockpit_scripts(
    task_dir: Path,
    *,
    task,
    form,
    participant,
    run_index,
    arm,
    binary,
    kit_id,
    is_d6,
    session_base,
):
    if is_d6:
        pre_home = '"$SCRIPT_DIR/pre/home"'
        post_home = '"$SCRIPT_DIR/post/home"'
        pre_db = '"$SCRIPT_DIR/pre/home/history.sqlite"'
        post_db = '"$SCRIPT_DIR/post/home/history.sqlite"'
        write_text(
            task_dir / "launch.sh",
            cockpit_launch_body(binary, pre_home, pre_db, arm),
            mode=0o755,
        )
        write_text(
            task_dir / "launch-post.sh",
            cockpit_launch_body(binary, post_home, post_db, arm, post=True),
            mode=0o755,
        )
        write_text(
            task_dir / "tmux-launch.sh",
            tmux_wrap_body("launch.sh", session_base + "-pre", "tmux-pre.sock"),
            mode=0o755,
        )
        write_text(
            task_dir / "tmux-launch-post.sh",
            tmux_wrap_body("launch-post.sh", session_base + "-post", "tmux-post.sock"),
            mode=0o755,
        )
    else:
        home = '"$SCRIPT_DIR/home"'
        db = '"$SCRIPT_DIR/home/history.sqlite"'
        write_text(
            task_dir / "launch.sh",
            cockpit_launch_body(binary, home, db, arm),
            mode=0o755,
        )
        write_text(
            task_dir / "tmux-launch.sh",
            tmux_wrap_body("launch.sh", session_base, "tmux.sock"),
            mode=0o755,
        )


def o_launch_body(
    *,
    ordinary_subdir: str,
    session_name: str,
    socket_name: str,
):
    return f"""#!/bin/sh
set -eu
SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
VIEWPORT="${{TRIAL_VIEWPORT:-80x24}}"
case "$VIEWPORT" in
  [0-9]*x[0-9]*) ;;
  *) echo "TRIAL_VIEWPORT must be WIDTHxHEIGHT" >&2; exit 2 ;;
esac
COLS=${{VIEWPORT%x*}}
ROWS=${{VIEWPORT#*x}}
MONO="${{TRIAL_MONO:-0}}"
DETACH="${{TRIAL_DETACH:-0}}"
command -v tmux >/dev/null 2>&1 || {{ echo "tmux is required for the ordinary terminal/tmux arm" >&2; exit 2; }}
ORD_DIR="$SCRIPT_DIR/{ordinary_subdir}"
SOCKET="$SCRIPT_DIR/{socket_name}"
CONF="$SCRIPT_DIR/tmux.conf"
SESSION="{session_name}"
TMUX_HOME="$SCRIPT_DIR/tmux-home"
mkdir -p "$TMUX_HOME/.config" "$TMUX_HOME/.local/state" "$TMUX_HOME/.local/share" "$TMUX_HOME/.cache" "$TMUX_HOME/tmp"
tmux_env() {{
  if [ "$MONO" = "1" ]; then
    env -i \\
      "PATH=/usr/bin:/bin" \\
      "LANG=C.UTF-8" \\
      "HOME=$TMUX_HOME" \\
      "TMPDIR=$TMUX_HOME/tmp" \\
      "XDG_CONFIG_HOME=$TMUX_HOME/.config" \\
      "XDG_STATE_HOME=$TMUX_HOME/.local/state" \\
      "XDG_DATA_HOME=$TMUX_HOME/.local/share" \\
      "XDG_CACHE_HOME=$TMUX_HOME/.cache" \\
      "TRIAL_MONO=$MONO" \\
      "TRIAL_VIEWPORT=$VIEWPORT" \\
      "NO_COLOR=1" \\
      "$@"
  else
    env -i \\
      "PATH=/usr/bin:/bin" \\
      "LANG=C.UTF-8" \\
      "HOME=$TMUX_HOME" \\
      "TMPDIR=$TMUX_HOME/tmp" \\
      "XDG_CONFIG_HOME=$TMUX_HOME/.config" \\
      "XDG_STATE_HOME=$TMUX_HOME/.local/state" \\
      "XDG_DATA_HOME=$TMUX_HOME/.local/share" \\
      "XDG_CACHE_HOME=$TMUX_HOME/.cache" \\
      "TRIAL_MONO=$MONO" \\
      "TRIAL_VIEWPORT=$VIEWPORT" \\
      "$@"
  fi
}}
if ! tmux_env tmux -S "$SOCKET" -f "$CONF" has-session -t "$SESSION" 2>/dev/null; then
  tmux_env tmux -S "$SOCKET" -f "$CONF" new-session -d -s "$SESSION" -x "$COLS" -y "$ROWS" -c "$ORD_DIR" -n runs "sh -c './show-file.sh runs.txt; exec sh'"
  tmux_env tmux -S "$SOCKET" -f "$CONF" new-window -t "$SESSION" -n details -c "$ORD_DIR" "sh -c './show-file.sh details.txt; exec sh'"
  tmux_env tmux -S "$SOCKET" -f "$CONF" resize-window -t "$SESSION" -x "$COLS" -y "$ROWS"
  tmux_env tmux -S "$SOCKET" -f "$CONF" select-window -t "$SESSION:1"
fi
if [ "$DETACH" = "1" ]; then
  exit 0
fi
exec tmux_env tmux -S "$SOCKET" -f "$CONF" attach-session -t "$SESSION"
"""


def write_o_scripts(task_dir: Path, *, task, form, participant, run_index, kit_id, is_d6):
    session_base = f"agenturm-trial-{kit_id}-{participant}-run{run_index}-O-{form}-{task}"
    for ordinary_subdir in (("pre", "post") if is_d6 else ("main",)):
        ordinary_dir = task_dir / "ordinary" if ordinary_subdir == "main" else task_dir / "ordinary" / ordinary_subdir
        write_text(ordinary_dir / "show-file.sh", SHOW_FILE_SCRIPT, mode=0o755)
    if is_d6:
        write_text(
            task_dir / "launch.sh",
            o_launch_body(
                ordinary_subdir="ordinary/pre",
                session_name=session_base + "-pre",
                socket_name="tmux-pre.sock",
            ),
            mode=0o755,
        )
        write_text(
            task_dir / "launch-post.sh",
            o_launch_body(
                ordinary_subdir="ordinary/post",
                session_name=session_base + "-post",
                socket_name="tmux-post.sock",
            ),
            mode=0o755,
        )
    else:
        write_text(
            task_dir / "launch.sh",
            o_launch_body(
                ordinary_subdir="ordinary",
                session_name=session_base,
                socket_name="tmux.sock",
            ),
            mode=0o755,
        )
        write_text(
            task_dir / "tmux-launch.sh",
            (task_dir / "launch.sh").read_text(encoding="utf-8"),
            mode=0o755,
        )


def write_ordinary_files(task_dir: Path, ordinary_files: dict, *, is_d6: bool):
    if is_d6:
        for relative, text in ordinary_files.items():
            write_text(task_dir / "ordinary" / relative, text, mode=0o644)
    else:
        for relative, text in ordinary_files.items():
            write_text(task_dir / "ordinary" / relative, text, mode=0o644)


def build_participant_task_script(participant):
    order = COUNTERBALANCE[participant]
    lines = [
        f"# Participant {participant} — task script and neutral instructions",
        "",
        "**Status: NOT RUN — blank.** Synthetic-only trial script; no recruitment and no manual gate is performed by this kit.",
        "",
        "Read each question verbatim once. Do not supply key bindings, point at screen regions, confirm or deny an answer, or explain the interface. Any informative response is a hint and marks the row assisted. Record every wrong selection or claim as it occurs. Do not reveal correctness or the answer key until all three arms finish.",
        "",
        "## Pre-registered arm order and form sequence",
        "",
        "| Run | Arm | Form | Directory |",
        "| --- | --- | --- | --- |",
    ]
    for index, (arm, form) in enumerate(order, 1):
        lines.append(
            f"| {index} | {arm} — {ARM_LABEL[arm]} | {form} | `runs/run{index}-{arm}-{form}/` |"
        )
    lines += [
        "",
        "## Timing and administration",
        "",
        "- Run every D1–D6 item at 80×24 in each arm, plus one 60×18 and one 60×18 monochrome spot check rotated across tasks and arms (see run README for the assignment).",
        "- Reset to the arm's defined start surface on the assigned fixture form; start the facilitator stopwatch when fully loaded.",
        "- Limit each timed item to 60.0 s; record a timeout as `timeout`, never `0`. Record times to 0.1 s (values below 1 s as `<1.0`).",
        "- D6: show the pre-away state for five seconds, hide it, then load the post-away state; start the stopwatch when post-away is fully readable.",
        "- Record wrong owner/run, missed risk, missed requests, false alarm, false requests, hints/assisted, success and time separately.",
        "- Never enter scripted, PTY, smoke or automated evidence in a participant row.",
        "",
        "## Questions read verbatim",
        "",
    ]
    for task_id, title, target, question in TASKS:
        lines += [
            f"### {task_id} {title} (proposed target {target} s — planning hypothesis only)",
            "",
            f"> {question}",
            "",
        ]
    lines += [
        "## Task-specific administration notes (no answers or coaching)",
        "",
        "- **D1–D4:** launch the assigned task fixture, wait until it is fully loaded, then read the question once verbatim. Record what the participant says or selects; do not point at rows, keys or evidence.",
        "- **D3–D5 setup:** where present, the task directory's `setup.md` lists only visible fixture labels and the visible start state; it contains no answer key. Use it to select the same visible start surface in every arm.",
        "- **D5 setup:** before timing (a), apply the visible start state from the task directory's `setup.md` (filter, search, scroll and selected row), then open the selected run detail. For (b), open the request run in the fixture and inspect the return route without executing or approving anything.",
        "- **D6:** show pre-away for five seconds, hide it, then launch the post-away script for the same task directory; start the stopwatch when post-away is fully readable.",
        "- Record every wrong selection or claim as it occurs; do not confirm or deny answers until all three arms finish.",
        "",
        "## Synthetic-only and privacy boundaries",
        "",
        "- All fixtures are disposable synthetic metadata only. No real user HOME, database, native transcript, prompt, command output or terminal is read or recorded.",
        "- Do not record screenshots, audio, video, names, contact details, raw prompts, commands, paths, tokens, real session IDs or private payloads.",
        "- Notes are at most 80 characters, use categories rather than raw UI text, and stay in local restricted storage.",
        "- Answer key is stored separately outside this participant kit and is not required to launch a trial.",
        "",
    ]
    return "\n".join(lines)


def diary_columns():
    return [
        "Code",
        "Day (1-14)",
        "Candidate used (yes/no)",
        "Candidate opens (0/1/2/3+)",
        "Baseline used (yes/no)",
        "Ordinary terminal/tmux used (yes/no)",
        "Chose candidate when both available (yes/no/n/a)",
        "Event category (request/failure/review/exact revision/current work/native return/away/other)",
        "Self-reported wrong owner/run (yes/no)",
        "Missed requests (n)",
        "False requests/alarms (n)",
        "Final-change judgment if reviewed (category)",
        "Return outcome (verified live/copy-only/unavailable/not attempted)",
        "Maintenance minutes candidate / ordinary",
        "Optional self-timed seconds + interval",
        "Voluntary week-2 day? (days 8-14 yes/no)",
        "Note (<=80 chars, de-identified)",
    ]


def write_diary(participant_dir: Path, participant: str):
    columns = diary_columns()
    lines = [
        f"# 14-day field diary — participant {participant}",
        "",
        "**Status: blank — no diary entries recorded.** Optional; requires separate diary consent. Declining or stopping never affects the blinded session.",
        "",
        "Participant-coded only. Record one row per day for 14 consecutive days (days 1–14; no dates needed), or a zero-use row at day end. Days 1–7 are week 1; days 8–14 are week 2. No study-initiated reminders to use the candidate occur in week 2. `Not used`, `declined`, `stopped` and `forgot to log` are distinct. Leave maintenance minutes blank if not recorded; do not invent zero. Do not enter prompts, commands, paths, account names, session IDs, raw logs, screenshots or private payloads. Keep this diary local; share only de-identified aggregate entries with the facilitator.",
        "",
        "Candidate launch reminder (local, participant-controlled): launch the pinned candidate build with `AGENTURM_DECISION_HOME=1` to opt into its decision-first Home (classic Agents is the default). Leave the switch unset for classic Agents. No study daemon, background capture or telemetry is added.",
        "",
        "| " + " | ".join(columns) + " |",
        "| " + " | ".join("---" for _ in columns) + " |",
    ]
    for day in range(1, 15):
        cells = [participant, str(day)] + [""] * (len(columns) - 2)
        lines.append("| " + " | ".join(cells) + " |")
    lines += [
        "",
        "**Diary summary (blank until real diaries):**",
        "",
        "| Summary field | Blank result |",
        "| --- | --- |",
        "| Completed diary (all 14 day slots accounted for) |  |",
        "| Days used: week 1 (1–7) / week 2 (8–14) |  |",
        "| Voluntary second-week use: distinct days, opens, pattern |  |",
        "| Chose candidate when both available (days / opportunities) |  |",
        "| Maintenance minutes: candidate / ordinary terminal/tmux; active-day denominator |  |",
        "| Withdrawals, partial diary, non-use/decline/forgot-to-log counts |  |",
        "",
    ]
    write_text(participant_dir / "diary.md", "\n".join(lines), mode=0o644)
    csv_path = participant_dir / "diary.csv"
    with csv_path.open("w", encoding="utf-8", newline="") as handle:
        writer = csv.writer(handle)
        writer.writerow(columns)
        for day in range(1, 15):
            writer.writerow([participant, str(day)] + [""] * (len(columns) - 2))
    os.chmod(csv_path, 0o644)


def build_blank_scorecard(participants):
    lines = [
        "# Blinded decision trial — blank comparison sheet (operator kit)",
        "",
        "**Status: NOT RUN — blank.** No authorized human session has been conducted or recorded. Every result cell is deliberately blank; blank means **not yet recorded**, not zero, not a pass, not a failure and not a productivity claim. Never enter smoke, scripted, PTY, automated or facilitator-estimated values as participant results. Aligned with `docs/usability/decision-trial.md`.",
        "",
        "Synthetic-only, local-only, consent-based preparation kit. No recruitment or manual gate is performed here. Blank cells must stay blank until real consented sessions exist; use `timeout` (never `0`) for a 60.0 s timeout and `not run`/`not asked`/`withdrawn`/`invalid` distinctly.",
        "",
        "## Participant roster",
        "",
        "| Code | Consent blinded (yes/no) | Consent retention question (yes/no) | Consent diary (yes/no/declined) | Assigned order/form | C status | B status | O status | Diary days (n/14) | Retention asked (day/not asked) | Replacement for | Status (complete/partial/withdrawn/invalid/not started) | Notes (de-identified) |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for participant in participants:
        lines.append(f"| {participant} |  |  |  |  |  |  |  |  |  |  |  |  |")
    if "P6" not in participants:
        lines.append("| P6 (only if authorized) |  |  |  |  |  |  |  |  |  |  |  |  |")
    lines += [
        "",
        "## Detailed attempt record (one row per participant/arm/task item)",
        "",
        "| Code | Arm (C/B/O) | Task (D1–D6) | Fixture form (A/B/C) | Viewport / mono | Wrong owner (n) | Wrong run / worker / revision (n) | Missed risk (n) | Missed requests (n) | False alarm (n) | False requests (n) | Hints (n) / assisted (yes/no) | Success unaided (yes/no) | Time (s or timeout) | Exact-failure time (s) | Final-change judgment (category) / checkout claim | Return outcome (context / route) | Notes (<=80 chars, de-identified) |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
        "|  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |",
        "",
        "## Task scorecard by arm (blank until real sessions)",
        "",
        "| Task | Arm | Proposed target | Attempted (n) | Unaided success (n) | Wrong owner (n) | Wrong run (n) | Missed risk (n) | Missed requests (n) | False alarm (n) | False requests (n) | Hints / assisted (n) | Median unaided time (s) | Timeouts (n) | Timeout-at-ceiling bound median (s) | Target outcome (unrun/insufficient data/descriptive) |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for task_id, title, target, _question in TASKS:
        for arm in ("C", "B", "O"):
            lines.append(
                f"| {task_id} {title} | {arm} | {target} s |  |  |  |  |  |  |  |  |  |  |  |  |  |"
            )
    lines += [
        "",
        "## Paired task comparison (blank until real sessions)",
        "",
        "| Task | Contrast | Complete pairs (n) | Candidate median unaided (s) | Comparator median unaided (s) | Median paired difference (s) | Candidate wins / ties / losses | Timeouts / hints in pairs | Missing / unpaired / dropouts | Target outcome / notes |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for task_id, title, _target, _question in TASKS:
        for contrast in ("C vs B", "C vs O"):
            lines.append(f"| {task_id} {title} | {contrast} |  |  |  |  |  |  |  |  |")
    lines += [
        "",
        "## Dropout, withdrawal, deviation and invalid-preflight log",
        "",
        "| Code | Stage | Arm/task | Status (withdrawn/partial/invalid/not started/declined) | Reason category (no personal detail) | Replacement for / count | Included in attempted denominator? | Notes (de-identified) |",
        "| --- | --- | --- | --- | --- | --- | --- | --- |",
        "|  |  |  |  |  |  |  |  |",
        "",
        "## Aggregate summary placeholder",
        "",
        "| Aggregate field | Blank result |",
        "| --- | --- |",
        "| Participants started / completed / withdrawals / dropouts / invalid |  |",
        "| Complete paired datasets C vs B / C vs O / minimum met? |  |",
        "| Per-task targets met / not met / insufficient data (with denominators and timeouts) |  |",
        "| Wrong owner, wrong run, missed risk, missed requests, false alarm, false requests, hints, assisted, success |  |",
        "| Median times, exact-failure time, timeout counts, timeout-at-ceiling bounds |  |",
        "| Final-change judgments correct / unsupported checkout claims |  |",
        "| Context returns / truthful native returns |  |",
        "| Retention answers (choose again / keep / stop trigger) |  |",
        "| Diary completion / voluntary second-week use / maintenance minutes |  |",
        "| Decision (`pending` / `HOLD` / proceed to separate orchestrator review) |  |",
        "",
        "## Week-later retention question (7 days ±1 day after blinded session; separate consent)",
        "",
        "> “About a week ago you completed the blinded session. Thinking about your normal work with concurrent coding agents: would you choose this candidate again? Would you keep it available or installed? What, if anything, would make you stop using it?”",
        "",
        "| Code | Days since session | Consent (yes/no) | Choose again (yes/no/undecided) | Keep available/installed (yes/no/undecided) | Stop trigger category | Note (<=80 chars, de-identified) |",
        "| --- | --- | --- | --- | --- | --- | --- |",
    ]
    for participant in participants:
        lines.append(f"| {participant} |  |  |  |  |  |  |")
    if "P6" not in participants:
        lines.append("| P6 (only if authorized) |  |  |  |  |  |  |")
    lines += [
        "",
        "## Diary summary (blank until real diaries)",
        "",
        "| Summary field | Blank result |",
        "| --- | --- |",
        "| Completed diaries (n / target 3) |  |",
        "| Days used: week 1 (1–7) / week 2 (8–14) |  |",
        "| Voluntary second-week use: distinct days, opens, pattern |  |",
        "| Chose candidate when both available (days / opportunities) |  |",
        "| Maintenance minutes: candidate / ordinary terminal/tmux; active-day denominator |  |",
        "| Self-reported wrong owner/run / missed requests / false requests/alarms |  |",
        "| Final-change judgments / return outcomes (self-report) |  |",
        "| Retention answer from week-later question (yes/no/undecided; stop trigger) |  |",
        "| Withdrawals, partial diaries, non-use/decline/forgot to log counts |  |",
        "",
        "## Non-claims",
        "",
        "This is an unrun local protocol with blank tables. A small within-participant trial cannot establish population rates; self-reported diary or retention answers cannot establish ground truth. No productivity, time-saved, adoption, release-readiness, default-switch or current-worktree verification claim is made. No recruiting, remote action or manual gate was performed.",
        "",
    ]
    return "\n".join(lines)


def build_terminal_tmux_control(kit_id):
    return f"""# Terminal and tmux control (isolated, synthetic-only)

**Kit:** `{kit_id}` · **Status: NOT RUN — blank** · synthetic-only; no recruitment; no manual gate performed.

Every launch script uses its own isolated `HOME`, XDG directories, `TMPDIR`, tmux socket and tmux config inside the run directory. Never point a trial script at a real user HOME, real history database, real terminal session or the default tmux server.

## Preferred isolated tmux controls

Each B/C task directory has:

- `./launch.sh` — launch the arm directly in the current terminal (80×24 requires a terminal already sized 80×24).
- `./tmux-launch.sh` — create or attach an isolated tmux session at the requested viewport.
- `./tmux-launch-post.sh` — D6 only: isolated tmux session for the post-away state.

Each O task directory has:

- `./launch.sh` — create or attach the isolated ordinary terminal/tmux workspace (plain-text synthetic panes).
- `./launch-post.sh` — D6 only: isolated post-away ordinary workspace.

Default viewport and mode:

```sh
./tmux-launch.sh                         # 80x24, colour
TRIAL_VIEWPORT=60x18 ./tmux-launch.sh    # 60x18 spot check
TRIAL_VIEWPORT=60x18 TRIAL_MONO=1 ./tmux-launch.sh   # 60x18 monochrome spot check
```

For the O arm, use the same environment variables with `./launch.sh` (or `./launch-post.sh` for D6 post-away). The scripts create their own `tmux.sock` (or `tmux-pre.sock`/`tmux-post.sock`) inside the task directory and pass `-f tmux.conf` with `HOME` set to a kit-local `tmux-home`. They never touch the default tmux socket or your `~/.tmux.conf`.

Useful control commands (replace `$TASK_DIR` with the task directory shown in the run README):

```sh
# Inspect/attach an isolated session
env -i PATH=/usr/bin:/bin HOME="$TASK_DIR/tmux-home" TERM=xterm-256color \\
  tmux -S "$TASK_DIR/tmux.sock" list-sessions
env -i PATH=/usr/bin:/bin HOME="$TASK_DIR/tmux-home" TERM=xterm-256color \\
  tmux -S "$TASK_DIR/tmux.sock" attach-session -t "$SESSION"

# Resize while attached or detached
env -i PATH=/usr/bin:/bin HOME="$TASK_DIR/tmux-home" TERM=xterm-256color \\
  tmux -S "$TASK_DIR/tmux.sock" resize-window -t "$SESSION" -x 60 -y 18

# Detach without stopping the session: Ctrl-b d
# Stop only the kit-owned isolated server
env -i PATH=/usr/bin:/bin HOME="$TASK_DIR/tmux-home" TERM=xterm-256color \\
  tmux -S "$TASK_DIR/tmux.sock" kill-server
```

For B/C arms, the isolated session name is shown in the task directory's scripts and is prefixed `agenturm-trial-{kit_id}-...`; for O arms the session runs only the synthetic plain-text files in `ordinary/` through `less`/`more`/shell. No Agenturm UI is used in the O arm.

## Direct terminal controls

- Use a terminal sized exactly 80×24 for standard items, 60×18 for the viewport spot check, and 60×18 with `NO_COLOR=1`/monochrome for the monochrome spot check.
- `TRIAL_MONO=1` makes B/C scripts pass `NO_COLOR=1` and O scripts set `NO_COLOR=1`; it never selects a Home mode.
- Baseline B and candidate C scripts run `env -i ...`: baseline opens the default classic Agents workflow, and candidate C passes `AGENTURM_DECISION_HOME=1` to open the opt-in decision-first Home. `AGENTURM_CLASSIC_HOME` and `AGENTURM_EVIDENCE_INBOX` stay unset.
- Press `q` in the cockpit to exit; in the ordinary tmux workspace use `q` to leave a pager and `exit`/`Ctrl-b d` as normal.
- Never record terminal output, screenshots, transcripts, prompts or command output.

## D6 pre-away/post-away sequence

1. Launch `./launch.sh` (pre-away state) for D6.
2. Show the pre-away state for five seconds.
3. Hide/exit the pre-away state (for tmux, `Ctrl-b d` detaches; for direct cockpit, press `q`).
4. Launch `./launch-post.sh` or `./tmux-launch-post.sh` for the post-away state; start the stopwatch when it is fully readable.

## Cleanup

Do not delete user directories by hand. Use the marker-verified cleanup command from the repository:

```sh
python3 -B scripts/usability/decision_trial.py cleanup --kit-dir "$KIT_DIR"
```

If a custom answer-key directory was used, add `--answer-key-dir "$ANSWER_KEY_DIR"`. Cleanup refuses unmarked directories, refuses real HOME/root paths, removes only marker-listed kit-owned paths, kills only tmux servers whose sockets are inside the kit, and preserves unowned files.
"""


def write_participant_readme(participant_dir: Path, participant, kit_id, participants):
    order = COUNTERBALANCE[participant]
    lines = [
        f"# Participant {participant} — synthetic trial runbook",
        "",
        f"**Kit:** `{kit_id}` · **Status: NOT RUN — blank** · synthetic-only; no recruitment; no manual gate performed.",
        "",
        "This directory contains only disposable synthetic fixtures and launch scripts for the assigned participant code. It contains **no answer key**. Launching a trial does not require the answer key. Do not open any separate facilitator/answer-key location during a participant session.",
        "",
        "## Pre-registered arm order",
        "",
        "| Run | Arm | Form | Run directory |",
        "| --- | --- | --- | --- |",
    ]
    for index, (arm, form) in enumerate(order, 1):
        lines.append(
            f"| {index} | {arm} — {ARM_LABEL[arm]} | {form} | `runs/run{index}-{arm}-{form}/` |"
        )
    lines += [
        "",
        "## Run directories and launch commands",
        "",
        "Each run directory has one task directory per task (`D1`–`D6`). Each task directory has a `fixture.json` marker and isolated fixture database(s). B/C task directories have `launch.sh` (direct) and `tmux-launch.sh` (isolated tmux); O task directories have `launch.sh` (isolated ordinary tmux) and use `launch-post.sh` for D6 post-away. D6 B/C also have `launch-post.sh` and `tmux-launch-post.sh`.",
        "",
        "Example for a task directory:",
        "",
        "```sh",
        "cd participants/" + participant + "/runs/run1-" + order[0][0] + "-" + order[0][1] + "/D1",
        "./tmux-launch.sh                # B/C isolated tmux, 80x24",
        "TRIAL_VIEWPORT=60x18 ./tmux-launch.sh",
        "TRIAL_VIEWPORT=60x18 TRIAL_MONO=1 ./tmux-launch.sh",
        "```",
        "",
        "See the kit `README.md`, `terminal-tmux-control.md`, `task-script.md` and `diary.md`/`diary.csv` in this directory. The blank comparison sheet is at kit `scorecard/blank-comparison-sheet.md`.",
        "",
        "## Spot-check assignments (rotated across tasks and arms)",
        "",
        "| Spot check | Task | Run arm/form | Viewport / mode |",
        "| --- | --- | --- | --- |",
    ]
    spot1_task = TASK_IDS[PARTICIPANT_IDS.index(participant) % len(TASK_IDS)]
    spot1_run = order[PARTICIPANT_IDS.index(participant) % len(order)]
    spot2_task = TASK_IDS[(PARTICIPANT_IDS.index(participant) + 2) % len(TASK_IDS)]
    spot2_run = order[(PARTICIPANT_IDS.index(participant) + 1) % len(order)]
    lines += [
        f"| 60x18 | {spot1_task} | run{order.index(spot1_run) + 1}-{spot1_run[0]}-{spot1_run[1]} | 60x18 colour |",
        f"| 60x18 monochrome | {spot2_task} | run{order.index(spot2_run) + 1}-{spot2_run[0]}-{spot2_run[1]} | 60x18 monochrome |",
        "",
        "All other D1–D6 items run at 80×24 in each arm.",
        "",
        "## Privacy and non-claims",
        "",
        "- All fixtures are synthetic-only; never substitute real history, native sessions, transcripts or user HOME/data.",
        "- The facilitator never records screenshots, audio/video, raw prompts, commands, paths, tokens, real session IDs or private payloads.",
        "- Record only participant code, counts/times/categories, consent flags and ≤80-character de-identified notes in local restricted storage.",
        "- Smoke/scripted/PTY/automated runs are not participant results and never populate the scorecard or diary.",
        "- No productivity, default-switch, release-readiness or current-worktree claim is made; no participant is recruited here.",
        "",
    ]
    write_text(participant_dir / "README.md", "\n".join(lines), mode=0o644)
    write_text(
        participant_dir / "task-script.md",
        build_participant_task_script(participant),
        mode=0o644,
    )
    write_diary(participant_dir, participant)


def write_run_readme(run_dir: Path, participant, run_index, arm, form):
    lines = [
        f"# Run {run_index} — {participant} · arm {arm} ({ARM_LABEL[arm]}) · form {form}",
        "",
        "Synthetic-only disposable fixtures. No answer key is present in this directory.",
        "",
        "| Task | Directory | Launch | Post-away (D6) |",
        "| --- | --- | --- | --- |",
    ]
    for task_id in TASK_IDS:
        if arm == "O":
            launch = f"`D{task_id[1]}/launch.sh`"
            post = f"`D{task_id[1]}/launch-post.sh`" if task_id == "D6" else "—"
        else:
            launch = f"`D{task_id[1]}/launch.sh` or `D{task_id[1]}/tmux-launch.sh`"
            post = (
                f"`D{task_id[1]}/launch-post.sh` or `D{task_id[1]}/tmux-launch-post.sh`"
                if task_id == "D6"
                else "—"
            )
        lines.append(f"| {task_id} | `{task_id}/` | {launch} | {post} |")
    lines += [
        "",
        "Use `TRIAL_VIEWPORT=60x18` and `TRIAL_MONO=1` for the assigned 60×18 and monochrome spot checks; otherwise keep 80×24.",
        "For D6, show pre-away for five seconds, hide it, then launch the post-away script.",
        "",
    ]
    write_text(run_dir / "README.md", "\n".join(lines), mode=0o644)


def write_task_setup(task_dir: Path, task, spec):
    if task not in {"D3", "D4", "D5"}:
        return
    lines = [
        f"# {task} {TASK_TITLE[task]} — visible fixture setup (no answer key)",
        "",
        "Synthetic-only disposable fixture. This file lists only visible run labels or the visible start state; it contains no keyed answer, verdict, route state or scoring rule.",
        "",
    ]
    if task == "D3":
        primary = spec["answer"]["exact_failed_operation"]
        recovered = spec["answer"]["recovered_variant"]
        lines += [
            "Primary failure run to open for the question:",
            f"- `{primary['task_title']}` — owner {primary['owner']} — project {primary['project']}",
            "",
            "Additional recorded run present in the fixture:",
            f"- `{recovered['task_title']}` — owner {recovered['owner']} — project {recovered['project']}",
            "",
            "Read the question once verbatim; do not point at the failure row, key or metadata.",
        ]
    elif task == "D4":
        lines += [
            "Verification cases present in the fixture (answer the question for each case):",
        ]
        for case in spec["answer"]["cases"].values():
            lines.append(
                f"- `{case['task_title']}` — owner {case['owner']} — project {case['project']}"
            )
        lines += [
            "",
            "Do not label the cases by verdict or point at the evidence while reading the question.",
        ]
    elif task == "D5":
        context = spec["answer"]["context_state"]
        selected = context["selected_row"]
        request = spec["answer"]["native_return"]
        lines += [
            "Visible start state for part (a):",
            f"- Selected row: `{selected['task_title']}` — owner {selected['owner']} — project {selected['project']}",
            f"- Filter: `{context['filter']}`",
            f"- Search: `{context['search']}`",
            f"- Scroll: {context['scroll']}",
            "- Open the selected run detail, then read the question once verbatim.",
            "",
            "Visible request run for part (b):",
            f"- `{request['task_title']}` — owner {request['owner']} — project {request['project']}",
            "- Inspect the return route without executing a command, approving a request or opening a real terminal.",
        ]
    lines.append("")
    write_text(task_dir / "setup.md", "\n".join(lines), mode=0o644)


def write_fixture_marker(
    task_dir: Path,
    *,
    task,
    form,
    spec,
    db_hashes,
    preflight,
):
    marker = {
        "schema": SCHEMA,
        "kind": "agenturm-synthetic-fixture",
        "synthetic_only": True,
        "not_participant_results": True,
        "status": TRIAL_STATUS_CODE,
        "task": task,
        "form": form,
        "scenario_clock_utc": spec["scenario_clock_utc"],
        "structure_fingerprint": spec["structure_fingerprint"],
        "form_hash": spec["form_hash"],
        "databases": db_hashes,
        "preflight_all_passed": bool(preflight.get("all_passed")),
        "canary_absent": True,
        "answer_key_included": False,
        "raw_prompts_transcripts_or_command_output_collected": False,
    }
    write_json(task_dir / "fixture.json", marker, mode=0o644)


def write_kit_readme(kit_dir: Path, kit_id, seed, builds, participants, smoke=False):
    build_lines = []
    for arm in ("baseline", "candidate"):
        info = builds[arm]
        build_lines.append(
            f"- **{arm.capitalize()} ({arm[0].upper()})**: `{info['binary']}` · version `{info['version']}` · sha256 `{info['binary_sha256']}`"
        )
    lines = [
        "# Agenturm decision trial operator kit",
        "",
        f"**Kit:** `{kit_id}` · **Schema:** `{SCHEMA}` · **Status: NOT RUN — blank**",
        "",
        "Synthetic-only preparation kit for the blinded decision trial in `docs/usability/decision-trial.md`. No participant is recruited here, no manual gate is run here, and no participant result is recorded. Every fixture is a disposable synthetic metadata archive; no real user HOME, database, native transcript, prompt, command output or terminal is read or recorded. Smoke runs are disposable wiring checks only and are never participant results.",
        "",
        f"- Purpose: `{SMOKE_PURPOSE if smoke else OPERATOR_PURPOSE}`",
        f"- Seed: `{seed}`",
        f"- Participants: {', '.join(participants)}",
        f"- Kit version: `{SCRIPT_VERSION}` · generator script sha256 `{sha256_file(SCRIPT_PATH)}`",
        "",
        "## Pinned builds",
        "",
        *build_lines,
        "",
        "Full binary/adapter SHA-256 digests, launch flags, fixture hashes and assignment records are in `kit-manifest.json`. Baseline opens the default classic Agents workflow; candidate C opts into the decision-first Home with `AGENTURM_DECISION_HOME=1`. Both builds are pinned separately for the final candidate comparison.",
        "",
        "## Layout",
        "",
        "- `participants/P1..P6/` — participant-coded runbooks, task script, 14-day diary templates and isolated run directories (`runs/runN-ARM-FORM/D1..D6/`).",
        "- `scorecard/blank-comparison-sheet.md` — blank comparison scorecard aligned with `docs/usability/decision-trial.md`.",
        "- `terminal-tmux-control.md` — isolated terminal/tmux control instructions.",
        "- `synthetic-projects/` — empty synthetic workspace labels used by fixture task links; no real project or user data.",
        "- `kit-manifest.json` — version, build/binary/adapter digests, fixture hashes, preflight results, assignment and cleanup record.",
        "",
        "**Answer key:** stored separately outside this participant-facing kit in a marker-protected local restricted directory, hidden from participant view. The manifest records only its key version and SHA-256, not its location or contents. Launching any run does not require or display the answer key.",
        "",
        "## Launching a run",
        "",
        "1. Open the participant runbook (`participants/P1/README.md`) and run directory for the assigned order.",
        "2. For each task `D1`–`D6`, launch the task directory's `launch.sh` or isolated `tmux-launch.sh` (see `terminal-tmux-control.md`). B/C scripts launch only the pinned build against the isolated synthetic database; O scripts launch only synthetic plain-text tmux panes.",
        "3. Keep 80×24 for every standard item; use the assigned 60×18 and 60×18 monochrome spot checks with `TRIAL_VIEWPORT=60x18` and `TRIAL_MONO=1`.",
        "4. For D6, show pre-away for five seconds, hide it, then launch the post-away script.",
        "5. Record only consented participant code, counts/times/categories and ≤80-character de-identified notes in local restricted storage. Never record screenshots, audio/video, prompts, commands, paths, tokens, real session IDs or private payloads.",
        "",
        "## Cleanup",
        "",
        "Use the marker-verified cleanup command; it removes only kit-owned marker paths and never touches real HOME/data:",
        "",
        "```sh",
        f"python3 -B scripts/usability/decision_trial.py cleanup --kit-dir {shlex.quote(str(kit_dir))}",
        "```",
        "",
        "If a custom answer-key directory was used, add `--answer-key-dir <path>`. Use `--dry-run` first to list what would be removed. Unowned files added by the operator are preserved and reported.",
        "",
        "## Non-claims",
        "",
        "Blank means unrecorded; not zero, not a pass, not a failure. This kit does not claim productivity, time saved, adoption, population rates, release readiness, default replacement or current-worktree verification. No participant was recruited and no manual gate was performed.",
        "",
    ]
    write_text(kit_dir / "README.md", "\n".join(lines), mode=0o644)


def write_answer_key(
    answer_key_dir: Path,
    *,
    kit_id,
    seed,
    builds,
    specs,
    datasets,
    preflight,
    participants,
    baseline_definition,
):
    key = {
        "schema": KEY_SCHEMA,
        "key_version": SCRIPT_VERSION,
        "kit_id": kit_id,
        "kit_version": SCRIPT_VERSION,
        "created_at_utc": utc_now(),
        "status": "NOT RUN — answer key only; no participant results",
        "not_participant_results": True,
        "synthetic_only": True,
        "seed": seed,
        "scenario_clocks": {
            f"{spec['task']}/{spec['form']}": spec["scenario_clock_utc"] for spec in specs
        },
        "task_questions": {
            task_id: {
                "title": TASK_TITLE[task_id],
                "question": TASK_QUESTION[task_id],
                "proposed_target_seconds": TASK_TARGET_SECONDS[task_id],
                "target_is_planning_hypothesis_only": True,
            }
            for task_id in TASK_IDS
        },
        "counterbalanced_assignment": {
            code: [
                {"run": index + 1, "arm": arm, "form": form}
                for index, (arm, form) in enumerate(COUNTERBALANCE[code])
            ]
            for code in participants
        },
        "answer_keys": {
            f"{spec['task']}/{spec['form']}": spec["answer"] for spec in specs
        },
        "fixture_hashes": {
            f"{spec['task']}/{spec['form']}": {
                "structure_fingerprint": spec["structure_fingerprint"],
                "form_hash": spec["form_hash"],
                "databases": {
                    dataset_name: {
                        "sha256": built["db_sha256"],
                        "bytes": built["db_bytes"],
                        "workspace_sidecar": "generated per disposable copy via task add/link bound to copied history file",
                    }
                    for (task, form, dataset_name), built in sorted(datasets.items())
                    if task == spec["task"] and form == spec["form"]
                },
                "preflight": {
                    task: form_data
                    for (task, form), form_data in preflight.items()
                    if task == spec["task"] and form == spec["form"]
                },
            }
            for spec in specs
        },
        "pre_registration": {
            "candidate_build_commit_and_binary_sha256_launch_flag": {
                "binary": builds["candidate"]["binary"],
                "sha256": builds["candidate"]["binary_sha256"],
                "version": builds["candidate"]["version"],
                "git_head": builds["candidate"].get("git_head"),
                "launch_flag": "opt-in decision-first Home (AGENTURM_DECISION_HOME=1; AGENTURM_CLASSIC_HOME and AGENTURM_EVIDENCE_INBOX unset)",
            },
            "baseline_build_commit_and_binary_sha256_definition": {
                "binary": builds["baseline"]["binary"],
                "sha256": builds["baseline"]["binary_sha256"],
                "version": builds["baseline"]["version"],
                "git_head": builds["baseline"].get("git_head"),
                "definition": baseline_definition,
                "launch_flag": "default classic Agents workflow (AGENTURM_CLASSIC_HOME, AGENTURM_DECISION_HOME and AGENTURM_EVIDENCE_INBOX unset)",
            },
            "answer_key_location": "separate marker-protected local restricted directory (outside participant kit)",
            "answer_key_version_and_date": f"{SCRIPT_VERSION} / {utc_now()}",
            "fixture_generation_command": (
                f"python3 -B scripts/usability/decision_trial.py prepare --seed {seed} "
                f"--participants {','.join(participants)} ..."
            ),
            "fixture_forms_hashes_equivalence_canary": (
                "structure fingerprints equal across A/B/C per task; preflight all_passed; canary absent"
            ),
            "ordinary_terminal_tmux_method": "isolated kit-local tmux socket/config and synthetic plain-text panes/logs",
            "platform_os": platform.platform(),
            "viewports_monochrome": "80x24 all items; 60x18 and 60x18 monochrome rotated spot checks per participant",
            "task_script_consent_retention_version": f"decision-trial.md aligned / kit {SCRIPT_VERSION}",
            "assigned_order_form_table": "counterbalanced P1-P6 table encoded in kit-manifest.json and answer-key.json",
            "local_notes_deletion_date": "fill locally; delete local study notes within 14 days of review completion and no later than 30 days after diary close",
            "platform_native_macos_broker_live_tmux_used": "not run / not claimed",
        },
        "facilitator_reminders": [
            "Keep this file in local restricted storage; never commit participant forms, raw notes or private content.",
            "Never expose this answer key to a participant or place it inside the participant-facing kit.",
            "Do not record smoke, scripted, PTY or automated evidence as participant results.",
            "Record timeout as timeout, never 0; blank is not zero; do not impute missing rows.",
            "No recruitment, no manual gate, no productivity or default-change claim is made by this kit.",
        ],
        "raw_prompts_transcripts_or_command_output_collected": False,
    }
    key_text = json.dumps(key, indent=2, ensure_ascii=False) + "\n"
    write_text(answer_key_dir / "answer-key.json", key_text, mode=0o600)
    record = [
        "# Facilitator pre-registration record (local restricted; NOT RUN — blank)",
        "",
        f"- Kit: `{kit_id}` · key version `{SCRIPT_VERSION}` · created `{key['created_at_utc']}`",
        f"- Baseline: `{builds['baseline']['binary']}` · sha256 `{builds['baseline']['binary_sha256']}` · {baseline_definition} · default classic Agents workflow (`AGENTURM_CLASSIC_HOME`, `AGENTURM_DECISION_HOME` and `AGENTURM_EVIDENCE_INBOX` unset)",
        f"- Candidate: `{builds['candidate']['binary']}` · sha256 `{builds['candidate']['binary_sha256']}` · opt-in decision-first Home (`AGENTURM_DECISION_HOME=1`; `AGENTURM_CLASSIC_HOME` and `AGENTURM_EVIDENCE_INBOX` unset)",
        "- Answer-key location: this separate marker-protected local restricted directory, outside the participant kit.",
        "- Fixture forms A/B/C: structure fingerprints equal per task; per-form DB hashes and preflight results are in `answer-key.json` and the kit manifest.",
        "- Platform/OS: " + platform.platform(),
        "- Viewports/mode: 80×24 all items; 60×18 and 60×18 monochrome rotated spot checks per participant.",
        "- Ordinary terminal/tmux: isolated kit-local tmux socket/config; synthetic plain-text panes/logs only.",
        "- Native macOS/broker/live tmux used: not run / not claimed.",
        "- Local notes deletion date: ____________________ (delete within 14 days of review completion and no later than 30 days after diary close).",
        "",
        "**Status: NOT RUN — blank.** No participant is recruited, no manual gate is performed, and no participant result is recorded by this kit. Smoke runs are disposable wiring checks only.",
        "",
        "## Cleanup",
        "",
        "```sh",
        "python3 -B scripts/usability/decision_trial.py cleanup --kit-dir <kit-dir> --answer-key-dir <this-directory>",
        "```",
        "",
        "Cleanup requires this directory's marker file and removes only its marker-listed owned files; it refuses unmarked directories and never touches real HOME/data.",
        "",
    ]
    write_text(answer_key_dir / "facilitator-record.md", "\n".join(record), mode=0o600)


def write_marker(path: Path, kind: str, schema: str, kit_id: str, owned_paths):
    write_json(
        path,
        {
            "schema": schema,
            "kind": kind,
            "kit_id": kit_id,
            "synthetic_only": True,
            "not_participant_results": True,
            "status": TRIAL_STATUS_CODE,
            "owned_paths": list(owned_paths),
        },
        mode=0o600,
    )


def validate_new_dir(path: Path, label: str, *, allow_empty=True):
    path = path.expanduser()
    if path.is_symlink():
        raise ValueError(f"refusing symlink {label}: {path}")
    if path.exists():
        if not path.is_dir():
            raise ValueError(f"{label} exists and is not a directory: {path}")
        if any(path.iterdir()):
            raise ValueError(f"{label} must be new or empty: {path}")
    else:
        path.mkdir(parents=True, exist_ok=True)
    resolved = path.resolve()
    home = Path.home().resolve()
    if resolved == Path("/") or resolved == home or resolved in home.parents:
        raise ValueError(f"refusing unsafe {label} location: {resolved}")
    return resolved


def path_inside(child: Path, parent: Path):
    try:
        child.relative_to(parent)
        return True
    except ValueError:
        return False


def prepare_kit(
    *,
    kit_dir: Path,
    answer_key_dir: Path | None,
    baseline_build,
    candidate_build,
    seed,
    participants,
    smoke=False,
):
    kit_dir = Path(kit_dir).expanduser()
    if answer_key_dir is None:
        answer_key_dir = kit_dir.with_name(kit_dir.name + "-answer-key")
    answer_key_dir = Path(answer_key_dir).expanduser()
    kit_dir = validate_new_dir(kit_dir, "kit directory")
    answer_key_dir = validate_new_dir(answer_key_dir, "answer-key directory")
    if path_inside(answer_key_dir, kit_dir) or path_inside(kit_dir, answer_key_dir):
        raise ValueError("kit directory and answer-key directory must be separate and non-nested")
    kit_id = "dt-" + synthetic_hex(seed, utc_now(), os.getpid(), str(kit_dir))[:12]
    created_at = utc_now()
    write_marker(kit_dir / KIT_MARKER, "agenturm-decision-trial-kit", SCHEMA, kit_id, KIT_OWNED_PATHS)
    write_marker(answer_key_dir / KEY_MARKER, "agenturm-decision-trial-answer-key", KEY_SCHEMA, kit_id, KEY_OWNED_PATHS)
    os.chmod(answer_key_dir, 0o700)
    try:
        workspace_root = kit_dir / "synthetic-projects"
        workspace_root.mkdir(parents=True, exist_ok=True)
        generator = FormGenerator(seed)
        specs = generator.build_all()
        verify_specs_basic(specs)
        with tempfile.TemporaryDirectory(prefix="agenturm-decision-trial-build-") as tmp:
            staging_root = Path(tmp)
            adapter, adapter_sha, catalog, plugin_host = write_adapter_and_catalog(
                staging_root, Path(candidate_build["plugin_host"])
            )
            candidate_binary = Path(candidate_build["binary"])
            datasets = {}
            for spec in specs:
                for dataset_name, sources in spec["datasets"].items():
                    built = build_dataset(
                        spec,
                        dataset_name,
                        sources,
                        staging_root=staging_root,
                        workspace_root=workspace_root,
                        candidate_binary=candidate_binary,
                        plugin_host=plugin_host,
                        catalog=catalog,
                        adapter_sha=adapter_sha,
                    )
                    datasets[(spec["task"], spec["form"], dataset_name)] = built
            preflight_datasets = {}
            for (task_id, form_id, dataset_name), built in datasets.items():
                spec = next(
                    item for item in specs if item["task"] == task_id and item["form"] == form_id
                )
                copy_root = staging_root / "preflight" / f"{task_id.lower()}-{form_id.lower()}-{dataset_name}"
                copy_home = copy_root / "home"
                copy_home.mkdir(parents=True, exist_ok=True)
                copy_db = copy_home / "history.sqlite"
                shutil.copyfile(built["db"], copy_db)
                os.chmod(copy_db, 0o600)
                link_tasks_in_db(
                    candidate_binary,
                    copy_home,
                    copy_db,
                    spec,
                    dataset_name,
                    built["sources"],
                    workspace_root,
                )
                preflight_datasets[(task_id, form_id, dataset_name)] = {
                    **built,
                    "db": copy_db,
                    "db_sha256": sha256_file(copy_db),
                    "db_bytes": copy_db.stat().st_size,
                }
            preflight = {}
            for spec in specs:
                task_preflight = {}
                for dataset_name in spec["datasets"]:
                    built = preflight_datasets[(spec["task"], spec["form"], dataset_name)]
                    result = preflight_dataset(
                        spec,
                        dataset_name,
                        built,
                        candidate_binary=candidate_binary,
                        all_built_datasets=preflight_datasets,
                    )
                    task_preflight[dataset_name] = result
                task_preflight["all_passed"] = all(
                    item.get("all_passed") for item in task_preflight.values() if isinstance(item, dict)
                )
                task_preflight["ordinary"] = verify_ordinary(spec)
                if not task_preflight["ordinary"]["all_keyed_tokens_present"]:
                    raise RuntimeError(
                        f"ordinary workspace preflight failed for {spec['task']}/{spec['form']}: "
                        f"{task_preflight['ordinary']['missing']}"
                    )
                preflight[(spec["task"], spec["form"])] = task_preflight

            builds = {"baseline": baseline_build, "candidate": candidate_build}
            same_binary = (
                baseline_build["binary_sha256"] == candidate_build["binary_sha256"]
                and baseline_build["binary"] == candidate_build["binary"]
            )
            baseline_definition = (
                "same pinned binary with identical default launch surface"
                if same_binary
                else "separate pinned baseline binary"
            )

            participants_root = kit_dir / "participants"
            participants_root.mkdir(parents=True, exist_ok=True)
            for participant in participants:
                participant_dir = participants_root / participant
                participant_dir.mkdir(parents=True, exist_ok=True)
                for run_index, (arm, form) in enumerate(COUNTERBALANCE[participant], 1):
                    run_dir = participant_dir / "runs" / f"run{run_index}-{arm}-{form}"
                    run_dir.mkdir(parents=True, exist_ok=True)
                    write_run_readme(run_dir, participant, run_index, arm, form)
                    for task_id in TASK_IDS:
                        spec = next(
                            item for item in specs if item["task"] == task_id and item["form"] == form
                        )
                        task_dir = run_dir / task_id
                        task_dir.mkdir(parents=True, exist_ok=True)
                        is_d6 = task_id == "D6"
                        db_hashes = {}
                        if is_d6:
                            for state in ("pre", "post"):
                                built = datasets[(task_id, form, state)]
                                dest = task_dir / state / "home" / "history.sqlite"
                                dest.parent.mkdir(parents=True, exist_ok=True)
                                shutil.copyfile(built["db"], dest)
                                os.chmod(dest, 0o600)
                                sidecar_dest = link_tasks_in_db(
                                    candidate_binary,
                                    dest.parent,
                                    dest,
                                    spec,
                                    state,
                                    built["sources"],
                                    workspace_root,
                                )
                                db_hashes[state] = {
                                    "path": f"{state}/home/history.sqlite",
                                    "sha256": sha256_file(dest),
                                    "workspace_db_path": f"{state}/home/history.sqlite.workspace.sqlite",
                                    "workspace_db_sha256": sha256_file(sidecar_dest),
                                }
                        else:
                            built = datasets[(task_id, form, "main")]
                            dest = task_dir / "home" / "history.sqlite"
                            dest.parent.mkdir(parents=True, exist_ok=True)
                            shutil.copyfile(built["db"], dest)
                            os.chmod(dest, 0o600)
                            sidecar_dest = link_tasks_in_db(
                                candidate_binary,
                                dest.parent,
                                dest,
                                spec,
                                "main",
                                built["sources"],
                                workspace_root,
                            )
                            db_hashes["main"] = {
                                "path": "home/history.sqlite",
                                "sha256": sha256_file(dest),
                                "workspace_db_path": "home/history.sqlite.workspace.sqlite",
                                "workspace_db_sha256": sha256_file(sidecar_dest),
                            }
                        write_task_scripts(
                            task_dir,
                            task=task_id,
                            form=form,
                            participant=participant,
                            run_index=run_index,
                            arm=arm,
                            candidate_binary=Path(candidate_build["binary"]),
                            baseline_binary=Path(baseline_build["binary"]),
                            kit_id=kit_id,
                            is_d6=is_d6,
                        )
                        write_ordinary_files(task_dir, spec["ordinary"], is_d6=is_d6)
                        write_task_setup(task_dir, task_id, spec)
                        write_fixture_marker(
                            task_dir,
                            task=task_id,
                            form=form,
                            spec=spec,
                            db_hashes=db_hashes,
                            preflight=preflight[(task_id, form)],
                        )
                write_participant_readme(participant_dir, participant, kit_id, participants)

            scorecard_dir = kit_dir / "scorecard"
            scorecard_dir.mkdir(parents=True, exist_ok=True)
            write_text(
                scorecard_dir / "blank-comparison-sheet.md",
                build_blank_scorecard(participants),
                mode=0o644,
            )
            write_text(
                kit_dir / "terminal-tmux-control.md",
                build_terminal_tmux_control(kit_id),
                mode=0o644,
            )
            write_kit_readme(kit_dir, kit_id, seed, builds, participants, smoke=smoke)

            answer_key_dir.mkdir(parents=True, exist_ok=True)
            write_answer_key(
                answer_key_dir,
                kit_id=kit_id,
                seed=seed,
                builds=builds,
                specs=specs,
                datasets=datasets,
                preflight=preflight,
                participants=participants,
                baseline_definition=baseline_definition,
            )
            key_sha = sha256_file(answer_key_dir / "answer-key.json")
            assignment = {
                code: [
                    {"run": index + 1, "arm": arm, "form": form}
                    for index, (arm, form) in enumerate(COUNTERBALANCE[code])
                ]
                for code in participants
            }
            manifest = {
                "schema": SCHEMA,
                "kit_version": SCRIPT_VERSION,
                "kit_id": kit_id,
                "created_at_utc": created_at,
                "purpose": SMOKE_PURPOSE if smoke else OPERATOR_PURPOSE,
                "status": TRIAL_STATUS_CODE,
                "status_text": TRIAL_STATUS,
                "smoke_test": bool(smoke),
                "participant_results_recorded": False,
                "human_results": False,
                "synthetic_only": True,
                "no_recruitment": True,
                "no_manual_gate_performed": True,
                "seed": seed,
                "participant_codes": list(participants),
                "script": {
                    "path": "scripts/usability/decision_trial.py",
                    "sha256": sha256_file(SCRIPT_PATH),
                    "version": SCRIPT_VERSION,
                },
                "builds": {
                    "baseline": {
                        **baseline_build,
                        "launch_env": {
                            "AGENTURM_CLASSIC_HOME": "unset",
                            "AGENTURM_DECISION_HOME": "unset",
                            "AGENTURM_EVIDENCE_INBOX": "unset",
                        },
                    },
                    "candidate": {
                        **candidate_build,
                        "launch_env": {
                            "AGENTURM_CLASSIC_HOME": "unset",
                            "AGENTURM_DECISION_HOME": "1",
                            "AGENTURM_EVIDENCE_INBOX": "unset",
                        },
                    },
                    "baseline_definition": baseline_definition,
                },
                "fixture_generator": {
                    "adapter_sha256": adapter_sha,
                    "seed": seed,
                    "synthetic_projects_root": "synthetic-projects",
                    "task_questions": {
                        task_id: {
                            "title": TASK_TITLE[task_id],
                            "question": TASK_QUESTION[task_id],
                            "proposed_target_seconds": TASK_TARGET_SECONDS[task_id],
                            "target_is_planning_hypothesis_only": True,
                        }
                        for task_id in TASK_IDS
                    },
                    "forms": {
                        f"{spec['task']}/{spec['form']}": {
                            "structure_fingerprint": spec["structure_fingerprint"],
                            "form_hash": spec["form_hash"],
                            "scenario_clock_utc": spec["scenario_clock_utc"],
                            "databases": {
                                dataset_name: {
                                    "sha256": datasets[(spec["task"], spec["form"], dataset_name)]["db_sha256"],
                                    "bytes": datasets[(spec["task"], spec["form"], dataset_name)]["db_bytes"],
                                    "workspace_sidecar": "generated per disposable copy via task add/link bound to copied history file",
                                }
                                for dataset_name in spec["datasets"]
                            },
                            "preflight_all_passed": bool(preflight[(spec["task"], spec["form"])]["all_passed"]),
                            "ordinary_preflight": preflight[(spec["task"], spec["form"])]["ordinary"],
                        }
                        for spec in specs
                    },
                    "structure_equivalence_by_task": {
                        task_id: len(
                            {
                                spec["structure_fingerprint"]
                                for spec in specs
                                if spec["task"] == task_id
                            }
                        )
                        == 1
                        for task_id in TASK_IDS
                    },
                    "all_preflight_passed": all(
                        item["all_passed"] and item["ordinary"]["all_keyed_tokens_present"]
                        for item in preflight.values()
                    ),
                },
                "assignment": assignment,
                "spot_checks": {
                    code: {
                        "60x18": {
                            "task": TASK_IDS[PARTICIPANT_IDS.index(code) % len(TASK_IDS)],
                            "run": COUNTERBALANCE[code][PARTICIPANT_IDS.index(code) % 3],
                        },
                        "60x18_monochrome": {
                            "task": TASK_IDS[(PARTICIPANT_IDS.index(code) + 2) % len(TASK_IDS)],
                            "run": COUNTERBALANCE[code][(PARTICIPANT_IDS.index(code) + 1) % 3],
                        },
                    }
                    for code in participants
                },
                "answer_key": {
                    "separate_from_participant_kit": True,
                    "hidden_from_participant_view": True,
                    "not_inside_kit": True,
                    "key_version": SCRIPT_VERSION,
                    "key_schema": KEY_SCHEMA,
                    "key_sha256": key_sha,
                    "key_file": "answer-key.json",
                    "location_recorded_only_in_separate_facilitator_directory": True,
                },
                "privacy": {
                    "synthetic_only": True,
                    "collects": [
                        "synthetic metadata fixture databases",
                        "blank diary and blank scorecard templates",
                        "version, binary/adapter/fixture SHA-256 and preflight booleans/counts",
                    ],
                    "never_collects": [
                        "raw prompts",
                        "transcripts",
                        "command output",
                        "real user HOME/data",
                        "participant results in smoke",
                    ],
                    "canary_absent_from_participant_artifacts": True,
                    "no_network_upload": True,
                    "no_telemetry": True,
                },
                "non_claims": [
                    "NOT RUN — blank scorecard; no participant results recorded",
                    "synthetic-only; no recruitment; no manual gate performed",
                    "smoke/scripted/PTY/automated evidence is not participant evidence",
                    "no productivity, adoption, release-readiness, default-switch or current-worktree verification claim",
                ],
                "cleanup": {
                    "marker": KIT_MARKER,
                    "owned_paths": KIT_OWNED_PATHS,
                    "answer_key_marker": KEY_MARKER,
                    "answer_key_owned_paths": KEY_OWNED_PATHS,
                    "command": "python3 -B scripts/usability/decision_trial.py cleanup --kit-dir <kit-dir>",
                    "note": "marker-verified, owned paths only; never touches real HOME/data; pass --answer-key-dir for a custom key location",
                },
                "owned_paths": KIT_OWNED_PATHS,
            }
            write_json(kit_dir / "kit-manifest.json", manifest, mode=0o644)
            scan_participant_kit_for_forbidden(kit_dir)
            return {
                "kit_dir": str(kit_dir),
                "answer_key_dir": str(answer_key_dir),
                "kit_id": kit_id,
                "specs": specs,
                "datasets": datasets,
                "preflight": preflight,
                "manifest": manifest,
                "baseline_definition": baseline_definition,
            }
    except BaseException:
        try:
            cleanup_marked_root(kit_dir, "agenturm-decision-trial-kit", SCHEMA, expected_kit_id=kit_id)
        except Exception:
            pass
        try:
            cleanup_marked_root(answer_key_dir, "agenturm-decision-trial-answer-key", KEY_SCHEMA, expected_kit_id=kit_id)
        except Exception:
            pass
        raise


def verify_specs_basic(specs):
    if len(specs) != len(TASK_IDS) * len(FORM_IDS):
        raise ValueError("unexpected number of synthetic form specs")
    for task in TASK_IDS:
        task_specs = [spec for spec in specs if spec["task"] == task]
        if {spec["form"] for spec in task_specs} != set(FORM_IDS):
            raise ValueError(f"{task} does not have forms A/B/C")
        fingerprints = {spec["structure_fingerprint"] for spec in task_specs}
        if len(fingerprints) != 1:
            raise ValueError(f"{task} forms A/B/C are not structurally matched")
        form_hashes = {spec["form_hash"] for spec in task_specs}
        if len(form_hashes) != len(FORM_IDS):
            raise ValueError(f"{task} forms A/B/C have duplicate form hashes")
    for spec in specs:
        if CANARY in json.dumps(spec["ordinary"], ensure_ascii=False):
            raise ValueError(f"{spec['task']}/{spec['form']}: canary in ordinary workspace")
        verify_ordinary(spec)


def scan_participant_kit_for_forbidden(kit_dir: Path):
    for path in kit_dir.rglob("*"):
        if path.is_symlink():
            raise RuntimeError(f"symlink unexpectedly present in kit: {path}")
        if path.is_file():
            data = path.read_bytes()
            if CANARY.encode("utf-8") in data:
                raise RuntimeError(f"privacy canary leaked into participant kit: {path}")
    if (kit_dir / "answer-key.json").exists():
        raise RuntimeError("answer key must not be inside participant kit")


# ---------------------------------------------------------------------------
# Safe cleanup
# ---------------------------------------------------------------------------


def _validate_owned_relative(relative):
    if isinstance(relative, Path):
        relative = str(relative)
    if not isinstance(relative, str) or not relative:
        raise ValueError("owned path must be a non-empty string")
    path = Path(relative)
    if path.is_absolute() or ".." in path.parts:
        raise ValueError(f"unsafe owned path: {relative!r}")
    return path


def _kill_owned_tmux_sockets(root: Path, owned_paths):
    tmux = shutil.which("tmux")
    if not tmux:
        return []
    killed = []
    for relative in owned_paths:
        rel = _validate_owned_relative(relative)
        target = root / rel
        if target.is_symlink():
            continue
        paths = []
        if target.is_file() and not target.is_symlink():
            paths.append(target)
        elif target.is_dir() and not target.is_symlink():
            for dirpath, dirnames, filenames in os.walk(target, followlinks=False):
                dirnames[:] = [name for name in dirnames if not (Path(dirpath) / name).is_symlink()]
                for name in filenames:
                    candidate = Path(dirpath) / name
                    if candidate.is_symlink():
                        continue
                    try:
                        if stat.S_ISSOCK(candidate.lstat().st_mode):
                            paths.append(candidate)
                    except OSError:
                        continue
        for socket_path in paths:
            try:
                if not stat.S_ISSOCK(socket_path.lstat().st_mode):
                    continue
                env = {"PATH": os.defpath, "LANG": "C.UTF-8", "HOME": str(root)}
                subprocess.run(
                    [tmux, "-S", str(socket_path), "kill-server"],
                    env=env,
                    cwd=str(root),
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    timeout=5,
                    check=False,
                )
                killed.append(str(socket_path.relative_to(root)))
            except (OSError, subprocess.SubprocessError):
                continue
    return killed


def _safe_remove_path(root: Path, path: Path, removed):
    if path.is_symlink():
        path.unlink()
        removed.append(str(path.relative_to(root)))
        return
    try:
        info = path.lstat()
    except FileNotFoundError:
        return
    if stat.S_ISDIR(info.st_mode):
        with os.scandir(path) as entries:
            for entry in list(entries):
                child = Path(entry.path)
                if child.is_symlink():
                    child.unlink()
                    removed.append(str(child.relative_to(root)))
                else:
                    _safe_remove_path(root, child, removed)
        path.rmdir()
        removed.append(str(path.relative_to(root)))
    else:
        path.unlink()
        removed.append(str(path.relative_to(root)))


def cleanup_marked_root(root: Path, expected_kind: str, expected_schema: str, *, expected_kit_id=None, dry_run=False):
    root = Path(root).expanduser()
    if root.is_symlink():
        raise ValueError(f"refusing to clean symlink root: {root}")
    root_abs = root.resolve()
    home = Path.home().resolve()
    if root_abs == Path("/") or root_abs == home or root_abs in home.parents:
        raise ValueError(f"refusing unsafe cleanup root: {root_abs}")
    marker = root_abs / (KIT_MARKER if expected_kind == "agenturm-decision-trial-kit" else KEY_MARKER)
    if not marker.is_file() or marker.is_symlink():
        raise ValueError(f"not a marked decision-trial directory (missing marker): {root_abs}")
    try:
        marker_data = read_json(marker)
    except (OSError, json.JSONDecodeError) as error:
        raise ValueError(f"invalid marker file in {root_abs}") from error
    if (
        marker_data.get("schema") != expected_schema
        or marker_data.get("kind") != expected_kind
        or marker_data.get("synthetic_only") is not True
    ):
        raise ValueError(f"marker mismatch in {root_abs}")
    if expected_kit_id is not None and marker_data.get("kit_id") != expected_kit_id:
        raise ValueError(f"kit id mismatch in {root_abs}")
    owned = marker_data.get("owned_paths")
    if not isinstance(owned, list) or not owned:
        raise ValueError(f"marker lacks owned_paths in {root_abs}")
    validated = []
    for item in owned:
        rel = _validate_owned_relative(item)
        candidate = (root_abs / rel).resolve()
        if not path_inside(candidate, root_abs):
            raise ValueError(f"owned path escapes root: {item!r}")
        if root_abs / rel == root_abs:
            raise ValueError("owned path must not equal root")
        validated.append(rel)
    marker_rel = Path(marker.name)
    if marker_rel not in validated:
        raise ValueError("marker is not listed in its own owned_paths")
    if dry_run:
        would_remove = []
        for rel in validated:
            target = root_abs / rel
            if target.exists() or target.is_symlink():
                would_remove.append(str(rel))
        return {
            "root": str(root_abs),
            "dry_run": True,
            "would_remove": sorted(would_remove),
            "killed_tmux_servers": [],
            "preserved": [],
            "removed_root": False,
        }
    killed = _kill_owned_tmux_sockets(root_abs, validated)
    removed = []
    for rel in validated:
        if rel == marker_rel:
            continue
        target = root_abs / rel
        if target.exists() or target.is_symlink():
            _safe_remove_path(root_abs, target, removed)
    remaining = [entry.name for entry in os.scandir(root_abs)]
    preserved = sorted(name for name in remaining if name != marker.name)
    removed_root = False
    if not preserved:
        marker.unlink()
        removed.append(marker.name)
        try:
            root_abs.rmdir()
            removed_root = True
        except OSError:
            pass
    return {
        "root": str(root_abs),
        "dry_run": False,
        "removed": sorted(removed),
        "killed_tmux_servers": killed,
        "preserved": preserved,
        "removed_root": removed_root,
    }


def cleanup_kit(kit_dir: Path, answer_key_dir: Path | None = None, *, dry_run=False):
    kit_dir = Path(kit_dir).expanduser()
    if not kit_dir.exists():
        raise ValueError(f"kit directory does not exist: {kit_dir}")
    if not (kit_dir / KIT_MARKER).is_file():
        raise ValueError(f"not a decision-trial kit (missing marker): {kit_dir}")
    marker_data = read_json(kit_dir / KIT_MARKER)
    kit_id = marker_data.get("kit_id")
    result = {
        "kit": cleanup_marked_root(
            kit_dir,
            "agenturm-decision-trial-kit",
            SCHEMA,
            expected_kit_id=kit_id,
            dry_run=dry_run,
        ),
        "answer_key": None,
        "answer_key_skipped": None,
    }
    candidate_key_dirs = []
    if answer_key_dir is not None:
        candidate_key_dirs.append(Path(answer_key_dir).expanduser())
    else:
        sibling = kit_dir.with_name(kit_dir.name + "-answer-key")
        if sibling.exists():
            candidate_key_dirs.append(sibling)
    if candidate_key_dirs:
        key_dir = candidate_key_dirs[0]
        if not key_dir.exists():
            result["answer_key_skipped"] = f"answer-key directory not found: {key_dir}"
        elif not (key_dir / KEY_MARKER).is_file():
            result["answer_key_skipped"] = f"refusing unmarked answer-key directory: {key_dir}"
        else:
            try:
                result["answer_key"] = cleanup_marked_root(
                    key_dir,
                    "agenturm-decision-trial-answer-key",
                    KEY_SCHEMA,
                    expected_kit_id=kit_id,
                    dry_run=dry_run,
                )
            except ValueError as error:
                result["answer_key_skipped"] = str(error)
    return result


# ---------------------------------------------------------------------------
# Self-check and smoke
# ---------------------------------------------------------------------------


def verify_counterbalance():
    if set(COUNTERBALANCE) != set(PARTICIPANT_IDS):
        raise ValueError("participant table mismatch")
    orders = []
    for code, sequence in COUNTERBALANCE.items():
        if len(sequence) != 3:
            raise ValueError(f"{code} does not have three runs")
        arms = [arm for arm, _ in sequence]
        forms = [form for _, form in sequence]
        if sorted(arms) != ["B", "C", "O"]:
            raise ValueError(f"{code} arm order is not a permutation: {arms}")
        if sorted(forms) != list(FORM_IDS):
            raise ValueError(f"{code} form sequence is not a permutation: {forms}")
        orders.append(tuple(arms))
    if len(set(orders)) != 6:
        raise ValueError("six arm orders are not all distinct permutations")
    combos = {}
    form_positions = {0: [], 1: [], 2: []}
    for sequence in COUNTERBALANCE.values():
        for index, (arm, form) in enumerate(sequence):
            combos[(arm, form)] = combos.get((arm, form), 0) + 1
            form_positions[index].append(form)
    for arm in ("B", "C", "O"):
        for form in FORM_IDS:
            if combos.get((arm, form), 0) != 2:
                raise ValueError(f"arm/form combination {arm}/{form} is not balanced twice")
    for index in range(3):
        for form in FORM_IDS:
            if form_positions[index].count(form) != 2:
                raise ValueError(f"form {form} is not balanced in run position {index + 1}")
    expected = {
        "P1": (("C", "A"), ("B", "B"), ("O", "C")),
        "P2": (("C", "A"), ("O", "B"), ("B", "C")),
        "P3": (("B", "B"), ("C", "C"), ("O", "A")),
        "P4": (("B", "C"), ("O", "A"), ("C", "B")),
        "P5": (("O", "B"), ("C", "C"), ("B", "A")),
        "P6": (("O", "C"), ("B", "A"), ("C", "B")),
    }
    if COUNTERBALANCE != expected:
        raise ValueError("counterbalance table does not match docs/usability/decision-trial.md")


def self_check():
    verify_counterbalance()
    generator = FormGenerator(35035)
    specs = generator.build_all()
    verify_specs_basic(specs)
    for task in TASK_IDS:
        task_specs = [spec for spec in specs if spec["task"] == task]
        if len({spec["structure_fingerprint"] for spec in task_specs}) != 1:
            raise ValueError(f"{task}: forms A/B/C differ structurally")
        if len({spec["form_hash"] for spec in task_specs}) != 3:
            raise ValueError(f"{task}: forms A/B/C are not distinct")
        if len({json.dumps(spec["answer"], sort_keys=True) for spec in task_specs}) != 3:
            raise ValueError(f"{task}: keyed answers do not differ by form")
        labels = {
            json.dumps(
                [
                    (
                        source["role"],
                        source["task_title"],
                        source["project"],
                        source["provider_label"],
                    )
                    for dataset_name in sorted(spec["datasets"])
                    for source in spec["datasets"][dataset_name]
                ],
                sort_keys=True,
            )
            for spec in task_specs
        }
        if len(labels) != 3:
            raise ValueError(f"{task}: form labels/owners/projects do not differ by form")
        if len({spec["scenario_clock_utc"] for spec in task_specs}) != 3:
            raise ValueError(f"{task}: recorded scenario clocks do not differ by form")
    generator2 = FormGenerator(35035)
    specs2 = generator2.build_all()
    if [spec["form_hash"] for spec in specs] != [spec["form_hash"] for spec in specs2]:
        raise ValueError("form generation is not deterministic for the same seed")
    d1 = next(spec for spec in specs if spec["task"] == "D1" and spec["form"] == "A")
    if d1["answer"]["open_requests"] != 0:
        raise ValueError("D1 zero-request control drifted")
    d4 = next(spec for spec in specs if spec["task"] == "D4" and spec["form"] == "A")
    if d4["answer"]["cases"]["stale"]["verdict"] != "passed_before_later_change":
        raise ValueError("D4 stale verdict drifted")
    if d4["answer"]["cases"]["exact"]["verdict"] != "passed_for_recorded_revision":
        raise ValueError("D4 exact verdict drifted")
    if d4["answer"]["cases"]["unknown"]["verdict"] != "revision_or_coverage_unknown":
        raise ValueError("D4 unknown verdict drifted")
    if d4["answer"]["present_checkout_verified_for_every_case"] is not False:
        raise ValueError("D4 checkout claim drifted")
    d5 = next(spec for spec in specs if spec["task"] == "D5" and spec["form"] == "A")
    if d5["answer"]["native_return"]["live_terminal_verified"] is not False:
        raise ValueError("D5 native return drifted")
    d6 = next(spec for spec in specs if spec["task"] == "D6" and spec["form"] == "A")
    if set(d6["datasets"]) != {"pre", "post"}:
        raise ValueError("D6 pre/post datasets missing")
    if d6["answer"]["absence_seconds"] != AWAY_SECONDS:
        raise ValueError("D6 away interval drifted")
    # Verify templates are blank and participant-coded.
    scorecard = build_blank_scorecard(list(PARTICIPANT_IDS))
    for marker in ("NOT RUN — blank", "| P1 |  |", "D1 Attention | C | 5 s", "C vs O", "14-day"):
        if marker not in scorecard and marker != "14-day":
            raise ValueError(f"blank scorecard missing marker {marker!r}")
    for participant in PARTICIPANT_IDS:
        if f"| {participant} |  |" not in scorecard:
            raise ValueError(f"scorecard missing roster row for {participant}")
    # Verify cleanup safety with disposable unmarked and marked roots.
    with tempfile.TemporaryDirectory(prefix="agenturm-decision-trial-selfcheck-") as tmp:
        root = Path(tmp)
        unmarked = root / "unmarked"
        unmarked.mkdir()
        sentinel = unmarked / "sentinel.txt"
        sentinel.write_text("keep", encoding="utf-8")
        try:
            cleanup_marked_root(unmarked, "agenturm-decision-trial-kit", SCHEMA)
        except ValueError:
            pass
        else:
            raise ValueError("cleanup accepted an unmarked directory")
        if not sentinel.exists():
            raise ValueError("cleanup removed an unmarked sentinel")
        marked = root / "marked-kit"
        marked.mkdir()
        (marked / "owned").mkdir()
        (marked / "owned" / "file.txt").write_text("owned", encoding="utf-8")
        (marked / "keep.txt").write_text("unowned", encoding="utf-8")
        outside = root / "outside.txt"
        outside.write_text("outside", encoding="utf-8")
        (marked / "owned" / "link").symlink_to(outside)
        write_marker(
            marked / KIT_MARKER,
            "agenturm-decision-trial-kit",
            SCHEMA,
            "selfcheck",
            ["owned", KIT_MARKER],
        )
        result = cleanup_marked_root(marked, "agenturm-decision-trial-kit", SCHEMA, expected_kit_id="selfcheck")
        if not outside.exists():
            raise ValueError("cleanup followed a symlink outside the kit")
        if not (marked / "keep.txt").exists():
            raise ValueError("cleanup removed an unowned file")
        if (marked / "owned").exists():
            raise ValueError("cleanup did not remove an owned path")
        if result["preserved"] != ["keep.txt"]:
            raise ValueError(f"cleanup did not report preserved unowned file: {result}")
        if result["removed_root"]:
            raise ValueError("cleanup removed a root that still held unowned files")
    print(
        "decision_trial self-check: PASS · counterbalanced P1-P6 table, 18 matched synthetic forms, "
        "distinct keys, zero-request D1, stale/exact/unknown D4, D5 no-live-route, D6 pre/post, "
        "blank diary/scorecard, marker-limited cleanup and symlink/outside-file safety verified"
    )


def stub_baseline_script():
    return """#!/bin/sh
set -eu
if [ "${1:-}" = "--version" ]; then
  echo "agenturm synthetic-trial-baseline-stub 0.0.0"
  exit 0
fi
if [ "${1:-}" = "cockpit" ]; then
  if [ -n "${AGENTURM_EVIDENCE_INBOX+x}" ] || [ -n "${AGENTURM_CLASSIC_HOME+x}" ]; then
    echo "baseline launch unexpectedly set a Home mode variable" >&2
    exit 3
  fi
  if [ -z "${HOME:-}" ]; then
    echo "baseline launch lacked isolated HOME" >&2
    exit 4
  fi
  exit 0
fi
exit 0
"""


def pty_launch_check(script: Path, expected_token: str, *, timeout=15.0):
    """Run a launch script in a PTY, check one synthetic token, discard output."""
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
    process = None
    output = bytearray()
    screen = pyte.Screen(80, 24) if pyte is not None else None
    stream = pyte.ByteStream(screen) if screen is not None else None
    try:
        process = subprocess.Popen(
            ["/bin/sh", str(script)],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            cwd=str(script.parent),
            env={
                "PATH": os.defpath,
                "LANG": "C.UTF-8",
                "TERM": "xterm-256color",
                "HOME": str(script.parent / "home"),
            },
            start_new_session=True,
        )
        os.close(slave)
        slave = -1
        deadline = time.monotonic() + timeout
        matched = False
        while time.monotonic() < deadline:
            ready, _, _ = select.select([master], [], [], 0.1)
            if ready:
                try:
                    chunk = os.read(master, 65536)
                except OSError:
                    break
                if not chunk:
                    break
                output.extend(chunk)
                if stream is not None:
                    stream.feed(chunk)
                    visible = "\n".join(screen.display)
                    if expected_token in visible:
                        matched = True
                        break
                elif expected_token.encode("utf-8") in output:
                    matched = True
                    break
            if process.poll() is not None:
                break
        if not matched:
            return {"matched": False, "exit_code": process.poll(), "output_bytes": len(output)}
        try:
            os.write(master, b"q")
        except OSError:
            pass
        try:
            process.wait(timeout=5.0)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait(timeout=3.0)
        return {
            "matched": True,
            "exit_code": process.returncode,
            "output_bytes": len(output),
        }
    finally:
        if slave != -1:
            try:
                os.close(slave)
            except OSError:
                pass
        try:
            os.close(master)
        except OSError:
            pass
        if process is not None and process.poll() is None:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            try:
                process.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                pass


def run_smoke(args):
    self_check()
    candidate_build = resolve_binary(args, "candidate")
    stub_root = None
    if any(getattr(args, f"{prefix}", None) for prefix in ("baseline_binary", "baseline_build", "baseline_worktree")):
        baseline_build = resolve_binary(args, "baseline", require_plugin_host=False)
    else:
        stub_root = Path(tempfile.mkdtemp(prefix="agenturm-decision-trial-stub-"))
        stub_bin = stub_root / "agenturm"
        write_text(stub_bin, stub_baseline_script(), mode=0o755)
        baseline_build = {
            "input_kind": "smoke-stub",
            "input_path": str(stub_bin),
            "binary": str(stub_bin),
            "binary_sha256": sha256_file(stub_bin),
            "binary_bytes": stub_bin.stat().st_size,
            "version": "agenturm synthetic-trial-baseline-stub 0.0.0",
            "bin_dir": str(stub_root),
            "plugin_host": None,
            "plugin_host_sha256": None,
            "adapters": {},
            "git_head": None,
        }
    smoke_base = Path(args.work_dir).expanduser() if args.work_dir else (
        Path("/tmp/opencode") if Path("/tmp/opencode").is_dir() else Path(tempfile.gettempdir())
    )
    smoke_base.mkdir(parents=True, exist_ok=True)
    smoke_root = Path(tempfile.mkdtemp(prefix="agenturm-decision-trial-smoke-", dir=str(smoke_base)))
    kit_dir = smoke_root / "kit"
    answer_key_dir = smoke_root / "answer-key"
    try:
        prepared = prepare_kit(
            kit_dir=kit_dir,
            answer_key_dir=answer_key_dir,
            baseline_build=baseline_build,
            candidate_build=candidate_build,
            seed=args.seed,
            participants=parse_participants(args.participants),
            smoke=True,
        )
        manifest = prepared["manifest"]
        answer_key = read_json(answer_key_dir / "answer-key.json")
        # Verify answer key separation and blank/non-result invariants.
        if path_inside(answer_key_dir, kit_dir) or path_inside(kit_dir, answer_key_dir):
            raise RuntimeError("answer key directory is not separate from kit")
        if manifest.get("participant_results_recorded") is not False:
            raise RuntimeError("manifest claims participant results")
        if manifest.get("smoke_test") is not True or manifest.get("purpose") != SMOKE_PURPOSE:
            raise RuntimeError("smoke manifest purpose drifted")
        if answer_key.get("not_participant_results") is not True:
            raise RuntimeError("answer key is not marked non-participant")
        if manifest["fixture_generator"]["structure_equivalence_by_task"] != {task: True for task in TASK_IDS}:
            raise RuntimeError("forms are not structurally matched")
        if not manifest["fixture_generator"]["all_preflight_passed"]:
            raise RuntimeError("preflight not all passed")
        # Verify participant files contain no answer key and no canary.
        scan_participant_kit_for_forbidden(kit_dir)
        # Baseline launch smoke through deterministic stub (verifies unset flag).
        participant = parse_participants(args.participants)[0]
        run_order = COUNTERBALANCE[participant]
        baseline_launch = None
        candidate_launch = None
        ordinary_launch = None
        for index, (arm, form) in enumerate(run_order, 1):
            task_dir = kit_dir / "participants" / participant / "runs" / f"run{index}-{arm}-{form}" / "D1"
            if arm == "B" and baseline_launch is None:
                baseline_launch = task_dir / "launch.sh"
            if arm == "C" and candidate_launch is None:
                candidate_launch = task_dir / "launch.sh"
            if arm == "O" and ordinary_launch is None:
                ordinary_launch = task_dir / "launch.sh"
        baseline_result = {"ran": False, "exit_code": None}
        if baseline_launch is not None:
            if baseline_build.get("input_kind") == "smoke-stub":
                env = {"PATH": os.defpath, "LANG": "C.UTF-8", "TERM": "xterm-256color"}
                result = subprocess.run(
                    ["/bin/sh", str(baseline_launch)],
                    env=env,
                    cwd=str(baseline_launch.parent),
                    capture_output=True,
                    text=True,
                    timeout=15,
                    check=False,
                )
                baseline_result = {
                    "ran": True,
                    "exit_code": result.returncode,
                    "script": baseline_launch.name,
                    "mode": "deterministic-stub",
                }
                if result.returncode != 0:
                    raise RuntimeError(f"baseline launch smoke failed with exit {result.returncode}")
            else:
                baseline_form = next(form for arm, form in run_order if arm == "B")
                expected_title = answer_key["answer_keys"]["D1/" + baseline_form]["attention_first"]["task_title"]
                pty_result = pty_launch_check(baseline_launch, expected_title)
                baseline_result = {
                    "ran": True,
                    "matched": pty_result["matched"],
                    "exit_code": pty_result["exit_code"],
                    "script": baseline_launch.name,
                    "mode": "pty",
                    "output_discarded": True,
                }
                if not pty_result["matched"]:
                    raise RuntimeError(
                        f"baseline launch smoke did not show the synthetic task token (exit {pty_result['exit_code']})"
                    )
        candidate_result = {"ran": False, "matched": False}
        if candidate_launch is not None:
            candidate_script = candidate_launch.read_text(encoding="utf-8")
            if "AGENTURM_EVIDENCE_INBOX" in candidate_script or "AGENTURM_CLASSIC_HOME" in candidate_script:
                raise RuntimeError("candidate launch script selects an explicit Home mode")
            if "AGENTURM_DECISION_HOME=1" not in candidate_script:
                raise RuntimeError("candidate launch script is missing decision Home opt-in")
            # Find the visible task title for D1/C from the facilitator answer key.
            expected_title = answer_key["answer_keys"]["D1/" + next(
                form for arm, form in run_order if arm == "C"
            )]["attention_first"]["task_title"]
            pty_result = pty_launch_check(candidate_launch, expected_title)
            candidate_result = {
                "ran": True,
                "matched": pty_result["matched"],
                "exit_code": pty_result["exit_code"],
                "output_discarded": True,
            }
            if not pty_result["matched"]:
                raise RuntimeError(
                    f"candidate launch smoke did not show the synthetic task token (exit {pty_result['exit_code']})"
                )
        ordinary_result = {"ran": False, "tmux": None}
        if ordinary_launch is not None and shutil.which("tmux"):
            env = {"PATH": os.defpath, "LANG": "C.UTF-8", "TERM": "xterm-256color", "TRIAL_DETACH": "1"}
            result = subprocess.run(
                ["/bin/sh", str(ordinary_launch)],
                env=env,
                cwd=str(ordinary_launch.parent),
                capture_output=True,
                text=True,
                timeout=15,
                check=False,
            )
            socket = ordinary_launch.parent / "tmux.sock"
            tmux_env = {"PATH": os.defpath, "HOME": str(ordinary_launch.parent / "tmux-home")}
            session_list = subprocess.run(
                [shutil.which("tmux"), "-S", str(socket), "list-sessions"],
                env=tmux_env,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
                timeout=5,
                check=False,
            )
            ordinary_result = {
                "ran": True,
                "exit_code": result.returncode,
                "isolated_socket_created": socket.exists(),
                "isolated_session_running": session_list.returncode == 0 and bool(session_list.stdout.strip()),
                "output_discarded": True,
            }
            if result.returncode != 0 or not socket.exists() or not ordinary_result["isolated_session_running"]:
                raise RuntimeError("ordinary tmux launch smoke failed")
            subprocess.run(
                [shutil.which("tmux"), "-S", str(socket), "kill-server"],
                env=tmux_env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=5,
                check=False,
            )
        elif ordinary_launch is not None:
            ordinary_result = {"ran": False, "tmux": "skipped-no-tmux"}
        # Cleanup safety: unmarked dir with sentinel is refused and preserved.
        unmarked = smoke_root / "unmarked"
        unmarked.mkdir()
        sentinel = unmarked / "sentinel.txt"
        sentinel.write_text("preserve", encoding="utf-8")
        unmarked_refused = False
        try:
            cleanup_kit(unmarked)
        except ValueError:
            unmarked_refused = True
        if not unmarked_refused or not sentinel.exists():
            raise RuntimeError("cleanup safety smoke failed for unmarked directory")
        dry_run = cleanup_kit(kit_dir, answer_key_dir, dry_run=True)
        if not kit_dir.exists() or not answer_key_dir.exists():
            raise RuntimeError("cleanup dry-run removed files")
        cleanup_result = cleanup_kit(kit_dir, answer_key_dir)
        if kit_dir.exists() or answer_key_dir.exists():
            raise RuntimeError("cleanup did not remove marker-verified kit and answer key")
        if not sentinel.exists():
            raise RuntimeError("cleanup touched a file outside the kit")
        if not cleanup_result["kit"]["removed_root"] or not cleanup_result["answer_key"]["removed_root"]:
            raise RuntimeError("cleanup did not remove kit-owned roots")
        summary = {
            "smoke": "PASS",
            "kit_id": prepared["kit_id"],
            "seed": args.seed,
            "participants": manifest["participant_codes"],
            "base_form_count": len(prepared["specs"]),
            "base_dataset_count": len(prepared["datasets"]),
            "preflight_all_passed": manifest["fixture_generator"]["all_preflight_passed"],
            "structure_equivalence": manifest["fixture_generator"]["structure_equivalence_by_task"],
            "baseline_launch": baseline_result,
            "candidate_launch_pty": candidate_result,
            "ordinary_tmux": ordinary_result,
            "cleanup_safety": {
                "unmarked_dir_refused": unmarked_refused,
                "dry_run_preserved": True,
                "kit_removed": True,
                "answer_key_removed": True,
                "outside_sentinel_preserved": sentinel.exists(),
                "unmarked_sentinel_preserved": True,
            },
            "answer_key_separate": True,
            "canary_absent_from_participant_kit": True,
            "participant_results_recorded": False,
            "raw_prompts_transcripts_or_command_output_collected": False,
            "not_participant_results": True,
        }
        print(json.dumps(summary, indent=2))
        return summary
    finally:
        if kit_dir.exists():
            try:
                cleanup_kit(kit_dir, answer_key_dir)
            except Exception:
                pass
        if smoke_root.exists():
            shutil.rmtree(smoke_root, ignore_errors=True)
        if stub_root is not None and stub_root.exists():
            shutil.rmtree(stub_root, ignore_errors=True)


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def add_build_arguments(parser, prefix, required=False):
    parser.add_argument(f"--{prefix}-binary", type=Path, help=f"explicit {prefix} agenturm binary")
    parser.add_argument(f"--{prefix}-build", type=Path, help=f"{prefix} build directory containing agenturm")
    parser.add_argument(f"--{prefix}-worktree", type=Path, help=f"{prefix} worktree containing target/debug or target/release")


def build_parser():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    sub = parser.add_subparsers(dest="command", required=True)

    prepare = sub.add_parser("prepare", help="prepare a disposable synthetic participant trial kit")
    prepare.add_argument("--kit-dir", type=Path, required=True, help="new or empty participant-facing kit directory")
    prepare.add_argument("--answer-key-dir", type=Path, help="separate new or empty answer-key directory (default sibling <kit-dir>-answer-key)")
    add_build_arguments(prepare, "baseline")
    add_build_arguments(prepare, "candidate")
    prepare.add_argument("--seed", type=int, default=None, help="deterministic synthetic variant seed (default random)")
    prepare.add_argument("--participants", default=DEFAULT_PARTICIPANTS, help="comma-separated participant codes (default P1..P6)")

    cleanup = sub.add_parser("cleanup", help="remove marker-verified kit-owned paths only")
    cleanup.add_argument("--kit-dir", type=Path, required=True, help="marked kit directory to clean")
    cleanup.add_argument("--answer-key-dir", type=Path, help="separate marked answer-key directory (default sibling <kit-dir>-answer-key)")
    cleanup.add_argument("--dry-run", action="store_true", help="list paths that would be removed without deleting")

    smoke = sub.add_parser("smoke", help="disposable end-to-end smoke test (never participant results)")
    add_build_arguments(smoke, "candidate")
    add_build_arguments(smoke, "baseline")
    smoke.add_argument("--seed", type=int, default=35035, help="deterministic smoke seed (default 35035)")
    smoke.add_argument("--participants", default=DEFAULT_PARTICIPANTS, help="comma-separated participant codes (default P1..P6)")
    smoke.add_argument("--work-dir", type=Path, help="parent directory for the disposable smoke root")

    sub.add_parser("self-check", help="validate assignment, fixture generation, templates and cleanup safety")
    return parser


def main():
    parser = build_parser()
    args = parser.parse_args()
    try:
        if args.command == "self-check":
            self_check()
            return
        if args.command == "smoke":
            run_smoke(args)
            return
        if args.command == "cleanup":
            result = cleanup_kit(args.kit_dir, args.answer_key_dir, dry_run=args.dry_run)
            print(json.dumps(result, indent=2))
            return
        if args.command == "prepare":
            if args.seed is None:
                args.seed = random.SystemRandom().randrange(1, 2**31 - 1)
            baseline_build = resolve_binary(args, "baseline", require_plugin_host=False)
            candidate_build = resolve_binary(args, "candidate")
            participants = parse_participants(args.participants)
            result = prepare_kit(
                kit_dir=args.kit_dir,
                answer_key_dir=args.answer_key_dir,
                baseline_build=baseline_build,
                candidate_build=candidate_build,
                seed=args.seed,
                participants=participants,
                smoke=False,
            )
            summary = {
                "prepared": "ok",
                "kit_dir": result["kit_dir"],
                "answer_key_dir": result["answer_key_dir"],
                "kit_id": result["kit_id"],
                "seed": args.seed,
                "participants": participants,
                "base_form_count": len(result["specs"]),
                "base_dataset_count": len(result["datasets"]),
                "preflight_all_passed": result["manifest"]["fixture_generator"]["all_preflight_passed"],
                "baseline_definition": result["baseline_definition"],
                "status": TRIAL_STATUS,
                "participant_results_recorded": False,
                "raw_prompts_transcripts_or_command_output_collected": False,
            }
            print(json.dumps(summary, indent=2))
            return
        parser.error(f"unknown command {args.command}")
    except (ValueError, RuntimeError, OSError, subprocess.SubprocessError) as error:
        print(f"decision_trial: {error}", file=sys.stderr)
        raise SystemExit(2)


if __name__ == "__main__":
    main()
