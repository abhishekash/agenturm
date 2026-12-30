#!/usr/bin/env python3
"""Replay failure triage against disposable synthetic archives.

Run one story with --story NAME or all stories by default. The default checks
retained fixture evidence and fixed cockpit paths. Add --baseline to replay
the known dcb8ab46 behavior instead of the corresponding fixed paths.

Stories: recovered (QA-01), older-page (QA-02), owner-match (QA-03/06),
workers (QA-04), metadata-only (QA-05), review (QA-07), mcp-count (QA-09),
collection-diagnostics (QA-05/QA-08), delayed-collector (acceptance).

    uv run --no-project --with pyte==0.8.2 python -B \
      scripts/usability/failure_stories.py --bin-dir target/debug --story recovered --baseline
"""

import argparse
import json
import re
import shutil
import sqlite3
import tempfile
import time
from contextlib import closing, contextmanager
from datetime import UTC, datetime, timedelta
from pathlib import Path

from audit import require, terminal
from fixture import CANARY, CLAUDE, OTLP, PI, SESSION, TITLE, TURN, Fixture, configured_harnesses, seed

RECOVERED_SOURCE = "harness.pi.qa"
RECOVERED_SESSION = "qa-recovered"
PROMPT = "Inspect the synthetic failed checkout check"
NEWER_OWNER = "newer-owner"
NEWER_OBSERVATIONS = 510
SIZES = [(60, 18), (80, 24), (120, 30)]
DIAGNOSTICS_SOURCE = "harness.pi.qa"
DIAGNOSTICS_SESSION = "qa-provider-failed"
BROKEN_SOURCE = "harness.pi.broken"
DELAYED_SOURCE = "harness.pi.qa"
DELAYED_SESSION = "qa-delayed"


def private_free(text):
    require(CANARY not in text, "private fixture canary escaped its source")
    return text


@contextmanager
def cockpit(fixture, size, *, live=False, monochrome=False, verify_exit=False):
    with terminal(fixture, *size, live=live, monochrome=monochrome, classic=True) as send:
        def key(value):
            send("key", key=value)
            if value == "\x1b":
                # Prevent a quick follow-up from turning Esc into an Alt chord.
                private_free(send("wait", present=[], absent=[]))

        def wait(*present, absent=()):
            return private_free(send("wait", present=present, absent=absent))

        def resize(width, height):
            send("resize", width=width, height=height)

        yield key, wait, resize
        if verify_exit:
            send("wait-exit")


def recovered_fixture(root, binaries, *, newer=0, replacement=False):
    f = Fixture(root, binaries)
    start = datetime.now(UTC) - timedelta(minutes=1)

    def stamp(offset):
        return (start + timedelta(milliseconds=offset)).isoformat(timespec="milliseconds")

    def message(offset, event, role, **data):
        return {"type": "message", "id": event, "timestamp": stamp(offset),
                "message": {"role": role, **data}}

    rows = [
        {"type": "session", "id": RECOVERED_SESSION, "timestamp": stamp(0)},
        message(1, "request", "user", content=PROMPT),
        message(2, "failed-test", "bashExecution", command="cargo test -p checkout", exitCode=0 if replacement else 1,
                cancelled=False, output=CANARY),
        message(3, "passing-retry", "bashExecution", command="cargo test -p checkout", exitCode=0,
                cancelled=False),
        message(4, "completed", "assistant", stopReason="error" if replacement else "stop",
                content=[{"type": "text", "text": "Synthetic provider outcome"}]),
    ]
    for i in range(newer):
        rows.append(message(5 + i, f"routine-{i}", "assistant", stopReason="stop",
                            content=[{"type": "text", "text": "Unrelated synthetic update"}]))
    config = configured_harnesses(f, [("pi", "recovered", RECOVERED_SOURCE, rows)])
    # Each poll is bounded. The paging story verifies the minimum retained
    # prefix needed for the replay, without requiring the input to be drained.
    for _ in range(4 if newer else 1):
        f.cli("collect", "--config", config)
    return f


def retained(f, source, session, limit=100):
    query = private_free(f.cli("query", "--harness-id", source, "--session-id", session, "--limit", str(limit)))
    return json.loads(query)["observations"]


def failure_page(f, source, session, *options):
    rows = [
        json.loads(line)
        for line in private_free(
            f.cli("investigate", "failures", "--source-id", source, "--session-id", session, *options)
        ).splitlines()
    ]
    coverage = rows.pop()
    require(coverage["type"] == "coverage" and coverage["matched"] == len(rows), "wrong pagination coverage")
    for row in rows:
        require(
            row["type"] == "failure_candidate"
            and row["source_id"] == row["position"]["harness_id"] == source
            and row["identity"]["session_id"] == session
            and row["position"]["snapshot_id"] == coverage["snapshot_id"],
            "failure candidate escaped its exact source, session or snapshot",
        )
    return rows, coverage


def failed_test(candidates):
    require(
        {(row["kind"], row["category"], row["reported_result"]) for row in candidates}
        == {("check", "test", "failed"), ("tool", "shell", "failed")} and len(candidates) == 2,
        "expected the failed check and shell execution",
    )
    check = next(row for row in candidates if row["kind"] == "check")
    tool = next(row for row in candidates if row["kind"] == "tool")
    check_origin, check_suffix = check["position"]["event_id"].rsplit(":", 1)
    tool_origin, tool_suffix = tool["position"]["event_id"].rsplit(":", 1)
    require(
        check["identity"] == tool["identity"]
        and (check["identity"]["operation_id"] or "").startswith("pi-shell/")
        and check["position"]["observed_at_unix_ns"] == tool["position"]["observed_at_unix_ns"]
        and check_origin == tool_origin and check_origin.startswith("pi:")
        and (check_suffix, tool_suffix) == ("check", "shell"),
        "two failure signals must prove the same Pi shell record",
    )
    return check


def assert_reference(screen, label, value):
    # Technical references can wrap in the compact viewport.
    lines = screen.splitlines()
    expected = f"{label}  {value}"
    for index, row in enumerate(lines):
        if row.strip().startswith(label + "  "):
            reference = [row.strip()]
            if label == "Event":
                for continuation in lines[index + 1:]:
                    if continuation.strip().startswith("Revision  "):
                        break
                    reference.append(continuation.strip())
            if "".join(reference) == expected:
                return
    raise ValueError(f"{label} does not show the expected exact value {value!r}:\n{screen}")


def check_receipt(key, wait, size, check):
    key("\r")
    wait("occurrences · test", "Selected event")
    key("\r")
    top = wait("Exact retained occurrence", f"Source  {check['source_id']}", "Scope  Session")
    reference = check["position"]
    assert_reference(top, "Event", reference["event_id"])
    assert_reference(top, "Snapshot", reference["snapshot_id"])
    if size[1] == 18:
        require(f"Session  {RECOVERED_SESSION}" not in top, "compact receipt already leads with the owner")
        key("jjjjj")
    wait("Exact retained occurrence", f"Session  {RECOVERED_SESSION}", "Result  failed")


def recovered(root, binaries, baseline):
    """QA-01: an open prompt and passing retry do not erase a recorded failure."""
    f = recovered_fixture(root, binaries)
    candidates, coverage = failure_page(f, RECOVERED_SOURCE, RECOVERED_SESSION)
    check = failed_test(candidates)
    require(coverage["scope_exhausted"], "unexpected partial failure scan in the small fixture")
    records = retained(f, RECOVERED_SOURCE, RECOVERED_SESSION)
    checks = [r["observation"]["result"] for r in records if r["observation"]["kind"] == "check"]
    lifecycle = [r["observation"]["state"] for r in records if r["observation"]["kind"] == "lifecycle"]
    require(checks == ["failed", "passed"] and lifecycle[-1] == "completed", "fixture did not recover")
    if baseline:
        for size in SIZES:
            with cockpit(f, size) as (key, wait, _):
                wait("Pi session", "Ready", "saved history")
                key("P")
                wait("Prompt", PROMPT)
                key("\x1b")
                key("\x1b")
                wait("Pi session", "Ready")
                key("E")
                wait("No matching failures", absent=("Pi session",))
                key("E")
                wait("Pi session", "Ready")
                key("7")
                wait("2 groups · 2 occurrences", "test · failed", "shell · failed")
                check_receipt(key, wait, size, check)
        return

    scope = "Pi session · Pi · Selected session"
    for size, monochrome in [(size, False) for size in SIZES] + [((80, 24), True)]:
        with cockpit(f, size, monochrome=monochrome, verify_exit=True) as (key, wait, resize):
            agent = wait("Pi session", "Ready", "saved history", "Prompt history", "Recorded failures")
            actions = "\n".join(agent.splitlines()[-7:])
            require(re.search(r"\bP +Prompt history", actions) and re.search(r"\bN +Recorded failures", actions),
                    f"direct actions missing or clipped at {size}\n{agent}")
            key("E")
            chip = "E Failed/interrupted runs"
            wait(f"[{chip} 0]", "No matching failed/interrupted runs", "E clears the run filter",
                 absent=("Pi session",))
            key("E")
            wait("›   Pi session", "Ready")
            key("P")
            wait("Prompt", PROMPT)
            key("\x1b")
            wait("›   Pi session", "Ready")
            key("/Pi\r")
            narrowed = wait("/  Pi", "1 shown", "›   Pi session", "Esc clear search")

            key("N")
            wait("Recorded failures", scope, "Check failed", "Tool failed", "Esc back",
                 absent=("All authorized sources", "s scope", "Tab mode"))
            key("s\t")
            wait("Recorded failures", scope, "Check failed", "Tool failed", absent=("All authorized sources",))
            if size == (80, 24) and not monochrome:
                resize(60, 18)
                wait("Recorded failures", scope, "Check failed", "Tool failed", "Esc back")
                resize(*size)
                wait("Recorded failures", scope, "Check failed", "Tool failed", "Esc back")
            key("\x1b")
            restored = wait("›   Pi session", "Ready", "1 shown", "Esc clear search",
                            absent=("Investigate retained history",))
            require(restored.splitlines()[-4:] == narrowed.splitlines()[-4:],
                    f"search or roster position changed after Esc at {size}\n{restored}")

            key(":recorded failures")
            wait("Command palette", "› Recorded failures", "N · Search")
            key("\r")
            wait("Recorded failures", scope, "Check failed", "Tool failed", "Esc back")
            key("\x1b")
            wait("›   Pi session", "Ready", "Esc clear search")
            key("q")
    print("recovered: recorded-failure key/palette, pinned scope, Esc, resize, monochrome and PTY exit")
    check_replaced_archive(binaries, overwrite=False)
    check_replaced_archive(binaries, overwrite=True)


def check_replaced_archive(binaries, *, overwrite):
    with tempfile.TemporaryDirectory(prefix="agenturm-failure-replacement-") as root:
        original_dir = Path(root) / "original"
        replacement_dir = Path(root) / "replacement"
        original_dir.mkdir()
        replacement_dir.mkdir()
        original = recovered_fixture(original_dir, binaries)
        original_rows, original_coverage = failure_page(original, RECOVERED_SOURCE, RECOVERED_SESSION)
        failed_test(original_rows)
        replacement = recovered_fixture(replacement_dir, binaries, replacement=True)
        candidates, coverage = failure_page(replacement, RECOVERED_SOURCE, RECOVERED_SESSION)
        require(coverage["snapshot_id"] == original_coverage["snapshot_id"],
                "replacement must reuse the numeric snapshot")
        require([row["kind"] for row in candidates] == ["lifecycle"],
                "replacement must carry a different failure for the same scope")
        with cockpit(original, (80, 24), verify_exit=True) as (key, wait, _):
            wait("›   Pi session", "Ready", "Recorded failures")
            key("p")
            wait("Paused")
            key("N")
            wait("Check failed", "Tool failed")
            key("\x1b")
            wait("Paused", "Ready")
            if overwrite:
                inode = original.db.stat().st_ino
                shutil.copyfile(replacement.db, original.db)
                require(original.db.stat().st_ino == inode, "in-place control must keep the original inode")
            else:
                replacement.db.replace(original.db)
            key("N")
            wait("Selected history changed", absent=("Check failed", "Lifecycle failed"))
            key("\x1b")
            key("p")
            key("R")
            wait("Pi session", "Failed", absent=("Ready", "Paused"))
            key("N")
            wait("Lifecycle failed", absent=("Check failed", "Selected history changed"))
            key("\x1b")
            key("q")
    mode = "in-place" if overwrite else "atomic"
    print(f"recovered: {mode} same-snapshot replacement rejected until roster refresh")


def older_page(root, binaries, baseline):
    """QA-02: the failure is retained behind over 500 newer routine observations."""
    f = recovered_fixture(root, binaries, newer=NEWER_OBSERVATIONS)
    options = ["--limit", "100"]
    rows, page = failure_page(f, RECOVERED_SOURCE, RECOVERED_SESSION, *options)
    if baseline:
        require(not rows and not page["scope_exhausted"], "first retained scan did not reproduce the empty batch")
    else:
        require(page.get("read_mode") == "projected" and page["scope_exhausted"],
                "local failure projection did not exhaust the small matching scope")
        failed_test(rows)
    snapshot = page["snapshot_id"]
    for _ in range(10):
        if page["scope_exhausted"]:
            break
        after, page = failure_page(f, RECOVERED_SOURCE, RECOVERED_SESSION, *options, "--cursor", page["next_cursor"])
        require(page["snapshot_id"] == snapshot, "continuation changed the read snapshot")
        rows += after
    require(page["scope_exhausted"], "failure continuation did not exhaust this finite fixture")
    check = failed_test(rows)
    newest = retained(f, RECOVERED_SOURCE, RECOVERED_SESSION, NEWER_OBSERVATIONS)
    require(len(newest) == NEWER_OBSERVATIONS
            and all(int(row["observed_at_unix_ns"]) > check["position"]["observed_at_unix_ns"] for row in newest),
            f"fixture must retain at least {NEWER_OBSERVATIONS} observations newer than the failure")
    if baseline:
        size = (80, 24)
        with cockpit(f, size) as (key, wait, _):
            wait("Pi session")
            key("7")
            wait("0 groups · 0 occurrences · 500 examined on this page", "No findings on this page.",
                 "] Older page", absent=("test · failed",))
            key("]")
            wait("2 groups · 2 occurrences", "test · failed", "shell · failed", absent=("No findings",))
            check_receipt(key, wait, size, check)
    else:
        for size in SIZES:
            with cockpit(f, size) as (key, wait, _):
                wait("Pi session")
                key("7")
                wait("end of scope", "test · failed",
                     absent=("No findings", "] Older page"))
        collector_db = f.home / ".local/state/agenturm-rust/history.sqlite"
        collector_db.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        with closing(sqlite3.connect(f.db)) as archive, closing(sqlite3.connect(collector_db)) as collector:
            archive.backup(collector)
        collector_db.chmod(0o600)
        with cockpit(f, (80, 24), live=True) as (key, wait, _):
            wait("Pi session", "Enable local OpenTelemetry tracing")
            key("\x1b")
            wait("Pi session", absent=("Enable local OpenTelemetry tracing",))
            key("7")
            wait("end of scope", "test · failed", absent=("No findings", "] Older page"))


def is_scoped_pi_result(screen, width, coverage):
    scope = f"{PI} / {SESSION}"
    foreign = ("All authorized sources", "harness.claude.", OTLP, "MCP failed")
    lines = screen.splitlines()
    return (
        scope[:width] in lines
        and f"2 matches / {coverage['observations_examined']} inspected" in lines
        and f"Page 1 · Snapshot {coverage['snapshot_id']} · end of scope" in lines
        and "Tool failed · harness.pi." in screen
        and "Check failed · harness.pi." in screen
        and not any(text in screen for text in foreign)
    )


def owner_match(root, binaries, baseline):
    """QA-03/06: an exact older owner wins over a newer prefix collision."""
    foreign_owner = NEWER_OWNER if baseline else f"{SESSION}-suffix"
    f = seed(root, binaries, newer_log_owner=foreign_owner)
    anchors = f.data("task", "list", "--search", TITLE, "--all", "--limit", "10")["items"]
    require(
        {(t["anchor"]["source_id"], t["anchor"]["session_id"], Path(t["workspace_directory"]).name)
         for t in anchors}
        == {(PI, SESSION, "payments-web"), (CLAUDE, SESSION, "payments-api")},
        "same-title linked tasks lost exact native owners",
    )

    def log_for(session):
        rows, _ = failure_page(f, OTLP, session, "--kind", "log")
        error_logs = [row for row in rows if row["position"]["event_id"].startswith("otlp-error-log:")]
        require(len(error_logs) == 1, f"expected one error log for {session}")
        return error_logs[0]["position"]

    intended = log_for(SESSION)
    other = log_for(foreign_owner)
    require(
        intended["observed_at_unix_ns"] < other["observed_at_unix_ns"]
        and intended["event_id"] != other["event_id"],
        "expected older intended and newer foreign receipts from the same source",
    )
    pi_candidates, coverage = failure_page(f, PI, SESSION)
    failed_test(pi_candidates)
    require(coverage["scope_exhausted"], "selected Pi scope must fit on one page")
    if baseline:
        for size in SIZES[:2]:
            with cockpit(f, size) as (key, wait, resize):
                wait("Checkout review")
                key("7")
                wait("Recorded error log")
                key(f"/{SESSION} error log\r")
                wait("Filter page:", "Recorded error log", absent=("Reported span error",))
                key("\r")
                first = wait("2 occurrences · Recorded error log", "Selected event", NEWER_OWNER)
                require(any("›" in line and NEWER_OWNER in line for line in first.splitlines()),
                        "the initial selection no longer points at the newer nonmatching owner")
                for position, session in [(other, NEWER_OWNER), (intended, SESSION)]:
                    key("\r")
                    screen = wait("Exact retained occurrence", f"Source  {OTLP}")
                    assert_reference(screen, "Event", position["event_id"])
                    assert_reference(screen, "Snapshot", position["snapshot_id"])
                    if size[1] == 18:
                        key("jjjjj")
                    wait(f"Session  {session}")
                    key("\x1b")
                    wait("Selected event")
                    if session == NEWER_OWNER:
                        key("j")
                key("\x1b")
                wait("Filter page:", "Recorded error log")
                key("1")
                wait("Checkout review")
                key(f"/{PI}\r")
                wait("1 shown")
                key(":")
                wait("Command palette")
                key("Investigate failures\r")
                wait("Investigate retained history", PI, "Press Enter to search")
                key("\r")
                screen = wait("matches /", "Snapshot", absent=("Checkout review", "payments-web"))
                require(is_scoped_pi_result(screen, size[0], coverage),
                        f"expected exactly two results in the pinned Pi session:\n{screen}")

                # The same two Pi labels also appear on an all-source page.
                # Prove the scoped assertion rejects that actual mixed result.
                key("s")
                wait("All authorized sources", "Press Enter to search")
                key("\r")
                mixed = wait("All authorized sources", "4 matches /", "MCP failed · harness.claude.",
                             "Tool failed · harness.pi.", "Check failed · harness.pi.")
                require(not is_scoped_pi_result(mixed, size[0], coverage),
                        "the selected-owner assertion accepted an all-source result")

                # The narrow header and rows clip the owner and technical
                # references. Restore the selected search and widen its result.
                key("s")
                wait(PI, "Press Enter to search", absent=("All authorized sources",))
                key("\r")
                wait("2 matches /", "Snapshot")
                wide_size = (120, 30)
                resize(*wide_size)
                references = [row["position"] for row in pi_candidates]
                event_labels = [f"{ref['event_id']} · rev {ref['revision']}" for ref in references]
                wide = wait(f"{PI} / {SESSION}", *event_labels)
                require(is_scoped_pi_result(wide, wide_size[0], coverage),
                        f"the widened result lost its pinned scope:\n{wide}")
                key("\x1b")
                wait("1 shown", "Checkout review")
        return

    for size in SIZES[:2]:
        with cockpit(f, size) as (key, wait, _):
            wait(TITLE)
            key("7")
            wait("Recorded error log")
            key(f"/{SESSION} error log\r")
            wait("Filter page:", "Recorded error log", absent=("Reported span error",))
            key("\r")
            wait("1 matching / 2", "Observed", "o show others", absent=(SESSION, foreign_owner))
            key("\r")
            top = wait("Exact retained occurrence", "Runtime  OTLP", "Observed",
                       "Signal  Error log · Recorded error log", "Action / target  Not reported",
                       absent=(TITLE, intended["event_id"], other["event_id"]))
            require(re.search(r"Observed\s+\d{4}-\d\d-\d\d \d\d:\d\d:\d\d", top),
                    f"error log lacks readable observed time:\n{top}")
            key("#")
            screen = wait("References", f"Source  {OTLP}", "Revision  0")
            assert_reference(screen, "Event", intended["event_id"])
            assert_reference(screen, "Snapshot", intended["snapshot_id"])
            wait(f"Session  {SESSION}", absent=(foreign_owner,))
            key("\x1b")
            wait("Exact retained occurrence")
            key("\x1b")
            wait("1 matching / 2", "o show others")
            key("o")
            wait("All 2 occurrences", "outside filter", "o matches only")
            key("k")
            key("\r")
            wait("Exact retained occurrence")
            key("#")
            screen = wait("References", f"Session  {foreign_owner}")
            assert_reference(screen, "Event", other["event_id"])
            for _ in range(3):
                key("\x1b")
            wait("Filter page:", "Recorded error log")

            key("1")
            wait(TITLE)
            key(f"/{PI}\r")
            wait("1 shown", TITLE, "Pi", "Ready")
            key(":")
            wait("Command palette")
            key("Investigate failures\r")
            wait("Investigate retained history", f"{TITLE} · Pi", "Selected session",
                 "Press Enter to search", absent=("payments-web", "payments-api"))
            key("\r")
            screen = wait(TITLE, "Check failed · test", "Tool failed · shell",
                          absent=("Claude Code", "All authorized sources", SESSION, PI))
            require("2 matches /" in screen or "2 recorded matches" in screen,
                    f"expected two results in the exact Pi scope:\n{screen}")
            require(re.search(r"Pi · \d{4}-\d\d-\d\d \d\d:\d\d:\d\d", screen),
                    f"Pi result lacks readable observed time:\n{screen}")
            key("#")
            screen = wait("References", f"Source  {PI}", f"Session  {SESSION}")
            assert_reference(screen, "Event", pi_candidates[0]["position"]["event_id"])
            assert_reference(screen, "Snapshot", coverage["snapshot_id"])
            key("\x1b")
            wait("Check failed · test", f"{TITLE} · Pi")
            key("s")
            wait("All authorized sources", "Press Enter to search")
            key("\r")
            wait("All authorized sources", f"{TITLE} · Pi", f"{TITLE} · Claude Code",
                 absent=(SESSION, CLAUDE))
            key("\x1b[B" * 3)
            wait("MCP failed · github / search_code", absent=(SESSION, CLAUDE))
            claude_calls, _ = failure_page(f, CLAUDE, SESSION, "--kind", "mcp")
            key("#")
            receipt = wait("References", f"Source  {CLAUDE}", f"Session  {SESSION}")
            assert_reference(receipt, "Event", claude_calls[0]["position"]["event_id"])
            key("\x1b")
            wait("MCP failed · github / search_code")
            key("\x1b")
            wait("1 shown", TITLE, "Pi", "Ready")


def workers(root, binaries, baseline):
    """QA-04: same source, same session and turn, distinct worker failures."""
    f = Fixture(root, binaries)
    source, session = "harness.claude.qa", "worker-session"
    now = datetime.now(UTC) - timedelta(minutes=1)
    rows = []

    def message(event, role, **data):
        at = (now + timedelta(seconds=len(rows))).isoformat(timespec="milliseconds")
        return {"type": role, "sessionId": session, "uuid": event, "timestamp": at,
                "message": {"role": role, **data}}

    rows.append(message("reused-turn", "user", content="Inspect two independent worker failures"))
    owners = ["worker-amber", "worker-blue"]
    for worker in owners:
        rows.append({
            **message(worker + "-result", "assistant", stop_reason="error",
                      content=[{"type": "text", "text": CANARY}]),
            "agentId": worker,
        })
    worker_session = "worker-pty-session"

    def worker_rows(worker, turn):
        def stamp(seconds):
            return (now + timedelta(seconds=10 + seconds)).isoformat(timespec="milliseconds")

        return [
            {"type": "session", "id": worker + "-origin", "sessionId": worker_session,
             "agentId": worker, "parentSessionId": "worker-pty-parent",
             "timestamp": stamp(0), "cwd": "/work/worker"},
            {"type": "message", "id": turn, "timestamp": stamp(1),
             "message": {"role": "user", "content": "Inspect independent worker failure"}},
            {"type": "message", "id": turn + "-result", "timestamp": stamp(2),
             "message": {"role": "assistant", "stopReason": "error",
                         "content": [{"type": "text", "text": CANARY}]}},
        ]

    amber_source, blue_source = "harness.pi.qa-worker-amber", "harness.pi.qa-worker-blue"
    inputs = [("claude", "workers", source, rows)]
    if not baseline:
        inputs.extend([
            ("pi", "worker-amber", amber_source, worker_rows("worker-amber", "amber-recorded-turn")),
            ("pi", "worker-blue", blue_source, worker_rows("worker-blue", "blue-sibling-turn")),
        ])
    f.cli("collect", "--config", configured_harnesses(f, inputs))
    if not baseline:
        for title, worker_source in [("Amber worker task", amber_source), ("Blue worker task", blue_source)]:
            task = str(f.data("task", "add", "--title", title)["id"])
            f.cli("task", "link", task, "--source-id", worker_source, "--session-id", worker_session)
    candidates, coverage = failure_page(f, source, session, "--kind", "lifecycle")
    turns = {row["identity"]["turn_id"] for row in candidates}
    require(len(turns) == 1 and None not in turns, "workers did not retain the same turn ID")
    turn = turns.pop()
    require(
        sorted(row["identity"]["worker_id"] for row in candidates) == owners
        and all(row["reported_result"] == "failed" for row in candidates),
        "expected the failed lifecycle of each independent worker",
    )
    for row in candidates:
        worker = row["identity"]["worker_id"]
        review = json.loads(private_free(f.cli(
            "review", "--harness-id", source, "--session-id", session, "--turn-id", turn, "--worker-id", worker,
            "--snapshot-id", str(coverage["snapshot_id"]), "--format", "json",
        )))
        observations = review["observations"]
        require(
            any(o["event_id"] == row["position"]["event_id"] for o in observations)
            and all(o["harness_id"] == source and o["identity"]["session_id"] == session
                    and o["identity"]["turn_id"] == turn and o["identity"]["worker_id"] == worker
                    for o in observations),
            "exact-turn review returned a different worker's evidence",
        )
    if baseline:
        # The roster represents the parent; Findings exposes both exact worker
        # receipts. This replay is not the worker-only palette rejection path.
        with cockpit(f, (80, 24)) as (key, wait, _):
            wait("Claude Code session")
            key("7")
            wait("2 occurrences", "claude_error")
            key("\r")
            wait("2 occurrences", *owners)
            key("\r")
            screen = wait("Exact retained occurrence", f"Worker  {owners[1]}")
            assert_reference(screen, "Event", candidates[0]["position"]["event_id"])
    else:
        # Worker-only Agents rows route to an exact-worker turn chooser instead
        # of rejecting the worker anchor or widening to the session.
        scope = "Amber worker task · Pi · worker · Selected worker"
        missing_turn = "Worker records without a turn are outside this search."
        for size in SIZES[:2]:
            with cockpit(f, size) as (key, wait, _):
                wait("Amber worker task", "Blue worker task")
                key("/Amber\r")
                selected = wait("Amber worker task", "1 shown", "Esc clear search")
                for path in ("recorded", "ctrl-f"):
                    if path == "ctrl-f":
                        key("\x06")
                        action = "Failures"
                    else:
                        key("N")
                        action = "Recorded failures"
                    chooser = wait("Choose a recorded turn", "Worker: worker-amber",
                                   "amber-recorded-turn", action, "Esc back",
                                   absent=("blue-sibling-turn", "worker-blue",
                                           "All authorized sources", "s scope"))
                    flat = " ".join(chooser.split())
                    require(scope in flat, f"worker scope missing from chooser:\n{chooser}")
                    require(missing_turn in flat,
                            f"worker without a turn was not explained:\n{chooser}")
                    key("s")
                    wait("Choose a recorded turn", "Worker: worker-amber", "amber-recorded-turn",
                         absent=("All authorized sources", "s scope"))
                    if path == "recorded":
                        key("\r")
                        wait("Recorded failures", "Lifecycle failed", "1 recorded matches",
                             absent=("All authorized sources", "s scope"))
                        key("s")
                        wait("Recorded failures", "Lifecycle failed", "1 recorded matches",
                             absent=("All authorized sources", "s scope"))
                    key("\x1b")
                    restored = wait("Amber worker task", "1 shown", "Esc clear search",
                                    absent=("Choose a recorded turn",))
                    require(restored.splitlines()[-4:] == selected.splitlines()[-4:],
                            f"worker selection changed after Esc at {size}:\n{restored}")
                key("q")


def diagnostics_fixture(root, binaries):
    """Agent failure, metadata-only check, separate source read error and saved history."""
    f = Fixture(root, binaries)
    start = datetime.now(UTC) - timedelta(minutes=1)

    def stamp(offset):
        return (start + timedelta(milliseconds=offset)).isoformat(timespec="milliseconds")

    def message(offset, event, role, **data):
        return {"type": "message", "id": event, "timestamp": stamp(offset),
                "message": {"role": role, **data}}

    rows = [
        {"type": "session", "id": DIAGNOSTICS_SESSION, "timestamp": stamp(0)},
        message(1, "diagnostics-request", "user", content="Inspect the provider failure fixture"),
        message(2, "diagnostics-failed-check", "bashExecution", command="cargo test -p checkout",
                exitCode=1, cancelled=False, output=CANARY),
        message(3, "diagnostics-provider-stop", "assistant", stopReason="error",
                content=[{"type": "text", "text": CANARY}]),
    ]
    config = configured_harnesses(f, [("pi", "diagnostics", DIAGNOSTICS_SOURCE, rows)])
    f.cli("collect", "--config", config)
    workspace = f.home / "payments-web"
    workspace.mkdir()
    task = str(f.data("task", "add", "--title", "Provider failure fixture",
                      "--workspace", workspace)["id"])
    f.cli("task", "link", task, "--source-id", DIAGNOSTICS_SOURCE, "--session-id", DIAGNOSTICS_SESSION)
    broken = f.home / "broken.jsonl"
    broken.write_text(json.dumps({
        "type": "message", "id": "not-a-session-header", "timestamp": stamp(0),
        "message": {"role": "user", "content": CANARY},
    }) + "\n")
    live = json.loads(Path(config).read_text())
    live["plugin_catalog"] = str((f.home / "catalog.json").resolve())
    live["sources"].append({
        "plugin_id": "example.rust-pi-harness",
        "source_root": str(broken.resolve()),
        "source_id": BROKEN_SOURCE,
    })
    state = f.home / ".local" / "state" / "agenturm-rust"
    state.mkdir(mode=0o700, parents=True, exist_ok=True)
    (state / "live-sources.json").write_text(json.dumps(live))
    with closing(sqlite3.connect(f.db)) as archive, closing(sqlite3.connect(state / "history.sqlite")) as collector:
        archive.backup(collector)
    (state / "history.sqlite").chmod(0o600)
    return f


def delayed_fixture(root, binaries):
    """Saved completed session plus a live collector that has not yet ingested its failure."""
    f = Fixture(root, binaries)
    start = datetime.now(UTC) - timedelta(minutes=1)

    def stamp(offset):
        return (start + timedelta(milliseconds=offset)).isoformat(timespec="milliseconds")

    def message(offset, event, role, **data):
        return {"type": "message", "id": event, "timestamp": stamp(offset),
                "message": {"role": role, **data}}

    rows = [
        {"type": "session", "id": DELAYED_SESSION, "timestamp": stamp(0)},
        message(1, "delayed-request", "user", content="Inspect the delayed failure fixture"),
        message(2, "delayed-complete", "assistant", stopReason="stop",
                content=[{"type": "text", "text": "Initial completed turn"}]),
    ]
    config = configured_harnesses(f, [("pi", "delayed", DELAYED_SOURCE, rows)])
    f.cli("collect", "--config", config)
    live = json.loads(Path(config).read_text())
    live["plugin_catalog"] = str((f.home / "catalog.json").resolve())
    state = f.home / ".local" / "state" / "agenturm-rust"
    state.mkdir(mode=0o700, parents=True, exist_ok=True)
    (state / "live-sources.json").write_text(json.dumps(live))
    with closing(sqlite3.connect(f.db)) as archive, closing(sqlite3.connect(state / "history.sqlite")) as collector:
        archive.backup(collector)
    (state / "history.sqlite").chmod(0o600)
    return f, f.home / "delayed.jsonl", state / "history.sqlite"


def append_delayed_failure(source):
    now = datetime.now(UTC)

    def stamp(offset):
        return (now + timedelta(milliseconds=offset)).isoformat(timespec="milliseconds")

    rows = [
        {"type": "message", "id": "delayed-failed-check", "timestamp": stamp(1),
         "message": {"role": "bashExecution", "command": "cargo test -p checkout",
                     "exitCode": 1, "cancelled": False, "output": CANARY}},
        {"type": "message", "id": "delayed-provider-stop", "timestamp": stamp(2),
         "message": {"role": "assistant", "stopReason": "error",
                     "content": [{"type": "text", "text": CANARY}]}},
    ]
    with source.open("a", encoding="utf-8") as out:
        for row in rows:
            out.write(json.dumps(row) + "\n")


def wait_for_collected_failure(database, source_id):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        try:
            with closing(sqlite3.connect(f"file:{database}?mode=ro", uri=True, timeout=1)) as db:
                count = db.execute(
                    "SELECT COUNT(*) FROM agenturm_observations WHERE source_id=? "
                    "AND json_extract(kind_json,'$.kind')='lifecycle' "
                    "AND json_extract(kind_json,'$.state')='failed'",
                    (source_id,),
                ).fetchone()[0]
            if count:
                return
        except sqlite3.Error:
            pass
        time.sleep(0.2)
    raise ValueError("delayed collector did not commit the new failure before deadline")


def delayed_collector(root, binaries, baseline):
    """Saved history starts without the failure; the later-collected failure appears distinctly."""
    if baseline:
        return
    for size in [(80, 24), (60, 18)]:
        sub = Path(root) / f"{size[0]}x{size[1]}"
        sub.mkdir()
        f, source, state_db = delayed_fixture(sub, binaries)
        with cockpit(f, size, live=True) as (key, wait, _):
            initial = wait("Enable local OpenTelemetry tracing")
            private_free(initial)
            require("source failure(s)" not in initial, "delayed fixture unexpectedly had a source error")
            key("\x1b")
            wait("Pi session", "Ready", absent=("Enable local OpenTelemetry tracing",))
            key("7")
            empty = wait("No findings on this page.", "Collection limit",
                         "Opening saved history does not start collection")
            private_free(empty)
            key("\x1b")
            wait("Pi session", "Ready")
            append_delayed_failure(source)
            wait_for_collected_failure(state_db, DELAYED_SOURCE)
            key("R")
            wait("Pi session", "Failed")
            key("N")
            failure = wait("Recorded failures", "Check failed", "Tool failed", "Esc back")
            private_free(failure)
            key("\x1b")
            wait("Pi session", "Failed")
            key("d")
            if size[1] == 18:
                top = wait("Collection diagnostics", "COLLECTION STATUS", "Freshness",
                           "Coverage", "Opening saved history does not start collection",
                           absent=("source failure(s)",))
                private_free(top)
                key("\x1b[6~")
                diagnostics = wait("RECORDED AGENT FAILURES", "Pi session · Pi · failed",
                                   "Recorded findings are separate from collection health",
                                   absent=("source failure(s)",))
            else:
                diagnostics = wait("Collection diagnostics", "COLLECTION STATUS", "Freshness",
                                   "Coverage", "Opening saved history does not start collection",
                                   "RECORDED AGENT FAILURES", "Pi session · Pi · failed",
                                   "Recorded findings are separate from collection health",
                                   absent=("source failure(s)",))
            private_free(diagnostics)
            key("\x1b")
            key("q")


def metadata_only(root, binaries, baseline):
    """QA-05: error metadata is retained independently of private payload text."""
    f = recovered_fixture(root, binaries)
    candidates, _ = failure_page(f, RECOVERED_SOURCE, RECOVERED_SESSION)
    failed_test(candidates)
    require(all(row.get("source_reference") is None for row in candidates),
            "the fixture unexpectedly has a private evidence route")
    if baseline:
        with cockpit(f, (80, 24)) as (key, wait, _):
            wait("Pi session")
            key("P")
            wait("Prompt", PROMPT)
            key("\x1b")
            key("\x1b")
            wait("Pi session")
            key("7")
            wait("test · failed")
            key("\r\r")
            wait("Exact retained occurrence", "Source route", "Unavailable for this occurrence",
                 "no private source is retained", absent=("s source",))
        return
    for size in [(80, 24), (60, 18)]:
        with cockpit(f, size) as (key, wait, _):
            wait("Pi session")
            key("7")
            wait("test · failed")
            key("\r\r")
            screen = wait("Exact retained occurrence", "Source route", "Recorded metadata only",
                          absent=("s source",))
            private_free(screen)
            if size[1] == 18:
                key("jjjjj")
            wait("Next action", "Check the owning agent")
            require("Unavailable for this occurrence" not in screen,
                    "metadata-only finding fell back to the generic unavailable state")
    with closing(sqlite3.connect(f.db)) as database:
        grants = database.execute("SELECT COUNT(*) FROM agenturm_content_grants").fetchone()[0]
    require(grants == 0, "opening a metadata-only finding created a content grant")


def collection_diagnostics(root, binaries, baseline):
    """QA-08: source read errors stay separate from a recorded agent failure."""
    f = diagnostics_fixture(root, binaries)
    records = retained(f, DIAGNOSTICS_SOURCE, DIAGNOSTICS_SESSION)
    kinds = {(row["observation"]["kind"], row["observation"].get("state"), row["observation"].get("result"))
             for row in records}
    require(("lifecycle", "failed", None) in kinds, "fixture lacks a provider lifecycle failure")
    require(("check", None, "failed") in kinds, "fixture lacks metadata-only failed check evidence")
    if baseline:
        return
    for size in [(80, 24), (60, 18)]:
        with cockpit(f, size, live=True) as (key, wait, _):
            wait("source failure(s)", "showing saved history", "Enable local OpenTelemetry tracing")
            key("\x1b")
            first = wait("Pi session", "Failed", "source failure(s)", "showing saved history",
                         absent=("Enable local OpenTelemetry tracing",))
            private_free(first)
            key("d")
            if size[1] == 18:
                top = wait("Collection diagnostics", "COLLECTION STATUS", BROKEN_SOURCE,
                           "source failure(s)", "showing saved history", "Freshness")
                private_free(top)
                require("Source errors are separate from recorded agent failures" in top,
                        f"source errors and agent failures are not separated:\n{top}")
                key("\x1b[6~")
                diagnostics = wait("RECORDED AGENT FAILURES", "Pi session · Pi · failed",
                                   "Opening saved history does not start collection",
                                   "Recorded findings are separate from collection health")
            else:
                diagnostics = wait("Collection diagnostics", "COLLECTION STATUS",
                                   "RECORDED AGENT FAILURES", "Pi session · Pi · failed",
                                   BROKEN_SOURCE, "source failure(s)", "showing saved history",
                                   "Freshness", "Coverage",
                                   "Opening saved history does not start collection",
                                   "Recorded findings are separate from collection health")
                require("Source errors are separate from recorded agent failures" in diagnostics,
                        f"source errors and agent failures are not separated:\n{diagnostics}")
            private_free(diagnostics)
            require("latest 10 sessions" in diagnostics.replace("\n", " ")
                    or (size[1] == 18 and "latest 10 sessions" in top.replace("\n", " ")),
                    f"backfill limit is not explained:\n{diagnostics}")
            detail = diagnostics
            key("\x1b")
            wait("Pi session", "Failed", "source failure(s)", "showing saved history")
            key("7")
            findings = wait("test · failed", "pi_stop_error")
            private_free(findings)
            key("\r\r")
            receipt = wait("Exact retained occurrence", "Source route", "Recorded metadata only",
                           "Next action", absent=("s source",))
            private_free(receipt)
            key("\x1b")
            key("\x1b")
            key("\x1b")
            wait("Pi session", "Failed", "source failure(s)", "showing saved history")
    state = f.home / ".local" / "state" / "agenturm-rust" / "history.sqlite"
    for database_path in [f.db, state]:
        with closing(sqlite3.connect(database_path)) as database:
            grants = database.execute("SELECT COUNT(*) FROM agenturm_content_grants").fetchone()[0]
        require(grants == 0, f"diagnostics story created a content grant in {database_path.name}")


def review(root, binaries, baseline):
    """QA-07: replay chronological Session Review and confirm exact-turn isolation."""
    f = seed(root, binaries)
    rows = retained(f, PI, SESSION)
    material = [row for row in rows if row["observation"]["kind"] in {"check", "file_change"}]
    require(
        [(row["observation"]["kind"], row["observation"].get("result")) for row in material]
        == [("check", "failed"), ("check", "passed"), ("file_change", None)]
        and sorted({int(row["observed_at_unix_ns"]) for row in material})
        == [int(row["observed_at_unix_ns"]) for row in material],
        "expected fail → pass → later reported change",
    )
    change = material[-1]
    edit_operation = change["identity"]["operation_id"]
    require(
        change["observation"]["files"] == 1 and edit_operation
        and not any(row["identity"]["operation_id"] == edit_operation
                    and row["observation"].get("result") == "succeeded" for row in rows),
        "reported file target was confused with a successful operation",
    )
    exact = json.loads(private_free(f.cli(
        "review", "--harness-id", PI, "--session-id", SESSION, "--turn-id", TURN, "--format", "json",
    )))["observations"]
    require(
        all(row["harness_id"] == PI and row["identity"]["turn_id"] == TURN
            and row["observation"]["kind"] != "check" for row in exact)
        and any(row["event_id"] == change["event_id"] for row in exact),
        "session-only checks entered the exact-turn review or the change was lost",
    )
    if baseline:
        with cockpit(f, (80, 24)) as (key, wait, _):
            wait("Checkout review")
            key(f"/{PI}\r")
            wait("1 shown")
            key("\x12")
            screen = wait(" Review ", "File change  1 files", "Check  test · failed", "Check  test · passed")
            require(screen.index("File change  1 files") < screen.index("Check  test · failed")
                    < screen.index("Check  test · passed"), "review no longer groups the change before the checks")
    else:
        for size in [(80, 24), (60, 18)]:
            with cockpit(f, size) as (key, wait, _):
                wait("Checkout review")
                key(f"/{PI}\r")
                wait("1 shown")
                key("\x12")
                expected = ("Check  test · failed", "Check  test · passed",
                            "File change  1 reported target · write unverified")
                screen = wait(" Review ", "No later check recorded in this scope.", *expected)
                require([screen.index(label) for label in expected]
                        == sorted(screen.index(label) for label in expected),
                        f"review is not chronological at {size}:\n{screen}")
                key("T")
                chooser = wait("Turns on this page", "completed", "Pi · Checkout review")
                require(TURN not in chooser, f"turn chooser still exposes opaque turn key:\n{chooser}")
                require(re.search(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\dZ · completed", chooser),
                        f"turn chooser lacks readable time:\n{chooser}")
                key("\r")
                wait("Turn activity")
                key("\x12")
                wait("Review · exact turn", "No check recorded in this scope.", "1 reported target",
                     absent=("test · failed", "test · passed"))


def mcp_count(root, binaries, baseline):
    """QA-09: start and failure are two records for one MCP invocation."""
    f = seed(root, binaries)
    calls = [row for row in retained(f, CLAUDE, SESSION) if row["observation"]["kind"] == "mcp_call"]
    require(
        [(row["observation"]["server"], row["observation"]["tool"], row["observation"]["result"]) for row in calls]
        == [("github", "search_code", "started"), ("github", "search_code", "failed")]
        and calls[0]["identity"] == calls[1]["identity"] and calls[0]["identity"]["operation_id"]
        and calls[0]["event_id"] != calls[1]["event_id"],
        "fixture does not prove two MCP records for the same exact invocation",
    )
    if baseline:
        with cockpit(f, (80, 24)) as (key, wait, _):
            wait("Checkout review")
            key("3")
            wait("MCP · 2 on page", "search_code", "started", "failed")
            key("i")
            screen = wait("MCP servers", "Page calls", "Errors", "Counts cover loaded calls")
            require(re.search(r"github\s+Observed\b.*\s2\s+1$", screen, re.MULTILINE),
                    "expected two page calls and one error for the single invocation")
        return
    for size in SIZES[:2]:
        with cockpit(f, size) as (key, wait, _):
            wait(TITLE)
            key("3")
            wait("MCP · 2 records on page", "search_code", "started", "failed")
            key("i")
            screen = wait("MCP servers", "Records", "Error records", "one invocation can have several",
                          absent=("Page calls",))
            require(re.search(r"github\s+Observed\b.*\s2\s+1$", screen, re.MULTILINE),
                    f"expected two page records and one error record for the single invocation:\n{screen}")
            key("7")
            wait("test · failed", "signals", absent=("shell · failed",))
            key("/test\r")
            wait("Filter page:", "test · failed")
            key("\r")
            wait("1 occurrence · test · failed", "2 signals", TITLE, "Pi")
            key("\r")
            wait("Exact retained occurrence", "Signals  2 for this operation", "Also recorded  Tool · shell · failed")


STORIES = {
    "recovered": recovered,
    "older-page": older_page,
    "owner-match": owner_match,
    "workers": workers,
    "metadata-only": metadata_only,
    "review": review,
    "mcp-count": mcp_count,
    "collection-diagnostics": collection_diagnostics,
    "delayed-collector": delayed_collector,
}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--bin-dir", required=True, type=Path, help="directory with Agenturm, host, Pi and Claude adapters")
    parser.add_argument("--story", action="append", choices=STORIES, help="run only this story (repeatable)")
    parser.add_argument("--baseline", action="store_true", help="assert the known dcb8ab46 PTY behavior")
    args = parser.parse_args()
    for name in args.story or STORIES:
        with tempfile.TemporaryDirectory(prefix=f"agenturm-failure-{name}-") as root:
            STORIES[name](root, args.bin_dir, args.baseline)
        print(f"{name}: retained evidence verified{' and baseline reproduced' if args.baseline else ''}")


if __name__ == "__main__":
    main()
