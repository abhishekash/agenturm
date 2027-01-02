#!/usr/bin/env python3
"""Replay cockpit filters against private, disposable synthetic archives only."""
import argparse
import json
import tempfile
from datetime import UTC, datetime, timedelta
from pathlib import Path

from wcwidth import wcswidth

from audit import SIZES, require, terminal
from fixture import Fixture, seed


def dated_roster(root, binaries):
    fixture = Fixture(root, binaries)
    now = datetime.now(UTC)
    sources = []
    # Same native session ID across independently registered sources. State,
    # update time and task title all have to come from the correct owner.
    tasks = [
        ("Old worker", 4, None),
        ("Old stop", 3, {"type": "turn_aborted"}),
        ("Old approval", 3, {"type": "approval_request", "request_id": "approval-1"}),
        ("New worker", 0, None),
        ("Ship fix", 0, {"type": "task_complete"}),
        ("Retry bill", 0, {"type": "task_complete", "error": {"message": "fixture failure"}}),
    ]
    for i, (_, age, end) in enumerate(tasks):
        source = f"harness.codex.filter-{i}"
        last = now - timedelta(days=age)
        path = fixture.home / f"{i}.jsonl"
        records = [{"type": "session_meta", "payload": {"id": "shared-session"}}]
        events = [{"type": "task_started"}, *([end] if end else [])]
        for i_event, event in enumerate(events):
            at = (last - timedelta(seconds=len(events)-1-i_event)).isoformat(timespec="milliseconds")
            records.append({"type": "event_msg", "timestamp": at, "payload": {**event, "turn_id": "work"}})
        path.write_text("".join(json.dumps(row) + "\n" for row in records))
        sources.append({"source_id": source, "source_root": str(path), "plugin_id": "example.rust-codex-harness",
                        "adapter": str(fixture.bin / "agenturm-codex-harness")})
    config = fixture.home / "sources.json"
    config.write_text(json.dumps({"version": 1, "plugin_host": str(fixture.bin / "agenturm-plugin-host"),
                                  "sources": sources}))
    fixture.cli("collect", "--config", config)
    for (title, _, _), entry in zip(tasks, sources):
        task = str(fixture.data("task", "add", "--title", title)["id"])
        fixture.cli("task", "link", task, "--source-id", entry["source_id"], "--session-id", "shared-session")
    return fixture


def replay_roster(fixture, size):
    failed_runs = "Failed/interrupted runs"
    counts_all = "3 need attention · 2 working · 1 completed"
    counts_today = "1 needs attention · 1 working · 1 completed"
    counts_failed = "2 need attention · 0 working · 0 completed"
    counts_failed_today = "1 needs attention · 0 working · 0 completed"

    def active_chip(label, count):
        return f"[{label} {count}]" if size[0] >= 80 else f"[{label}]"

    def selected(screen, title):
        return any("›" in row and title in row for row in screen.splitlines())

    with terminal(fixture, *size, classic=True) as send:
        def frame(*tokens, absent=()):
            return send("wait", present=tokens, absent=absent)

        def key(value):
            send("key", key=value)

        def click(screen, label):
            y, line = next((i, row) for i, row in enumerate(screen.splitlines()) if label in row)
            x = wcswidth(line.split(label)[0]) + 1
            key(f"\x1b[<0;{x};{y+1}M\x1b[<0;{x};{y+1}m")

        # Counts and active chips alone aren't sufficient: check actual task
        # labels, the selection marker and the selected-session preview.
        screen = frame(
            "AGENTURM", counts_all, "6 shown", "NEEDS ATTENTION", "New worker", "Old worker",
            absent=["Refreshing…", "Loading run states"],
        )
        require(selected(screen, "New worker"), "initial selection lost")
        key("T")
        today = frame(
            "AGENTURM", counts_today, "3 shown · Today", "Retry bill", "New worker", "Ship fix",
            absent=["Old worker", "Old stop", "Old approval"],
        )
        require(selected(today, "New worker"), "Today filter lost the selected row")
        key("O")
        history = frame(
            "AGENTURM", counts_all, "6 shown", "Old approval", "New worker",
            absent=["Today"],
        )
        # Mouse filter chip selection and All reset.
        click(history, "Needs attention")
        attention_screen = frame(
            "AGENTURM", counts_all, "3 shown", active_chip("Needs attention", 3),
            "Retry bill", "Old stop", "Old approval",
            absent=["New worker", "Old worker", "Ship fix", "Today"],
        )
        click(attention_screen, "All")
        frame(
            "AGENTURM", counts_all, "6 shown", active_chip("All", 6),
            "Retry bill", "Old approval", "New worker",
        )
        # Tab/Shift+Tab cycle the four outcome filters and keep the scope counts.
        expected = [
            ("Needs attention", 3, 3, ["Old stop", "Old approval", "Retry bill"]),
            ("Working", 2, 1, ["New worker"]),
            ("Completed", 1, 1, ["Ship fix"]),
            ("All", 6, 6, []),
        ]
        for label, count, shown, names in expected:
            key("\t")
            frame(
                "AGENTURM", counts_all, f"{shown} shown", active_chip(label, count), *names,
                absent=["Old worker"] if label == "Working" else [],
            )
        key("\x1b[Z")
        frame(
            "AGENTURM", counts_all, "1 shown", active_chip("Completed", 1), "Ship fix",
            absent=["New worker"],
        )
        key("A")
        frame(
            "AGENTURM", counts_all, "6 shown", active_chip("All", 6), "Ship fix",
            absent=["Today", "Failed/interrupted runs"],
        )
        # Failed/interrupted runs toggle combined with Today/History.
        key("E")
        frame(
            "AGENTURM", counts_failed, f"2 shown · {failed_runs}", "Old stop", "Retry bill",
            absent=["Old approval", "New worker", "Old worker", "Ship fix", "Today"],
        )
        key("T")
        narrowed = frame(
            "AGENTURM", counts_failed_today, f"1 shown · Today · {failed_runs}", "Retry bill",
            absent=["Old stop", "Old approval", "New worker", "Old worker", "Ship fix"],
        )
        require(selected(narrowed, "Retry bill"), "wrong highlighted task")
        key("R")
        frame(
            "AGENTURM", counts_failed_today, f"1 shown · Today · {failed_runs}", "Retry bill",
            absent=["Old stop", "Loading session evidence"],
        )
        key("/unmatched-text\r")
        frame("0 shown", "No sessions match", absent=["Retry bill", "Selected task"])
        key("\x1b")
        restored = frame(
            "AGENTURM", counts_failed_today, f"1 shown · Today · {failed_runs}", "Retry bill",
            absent=["Old stop", "No sessions match"],
        )
        require(selected(restored, "Retry bill"), "search clear lost the filtered selection")
        key("O")
        frame("AGENTURM", counts_failed, f"2 shown · {failed_runs}", "Old stop", "Retry bill")
        key("E")
        frame(
            "AGENTURM", counts_all, "6 shown", active_chip("All", 6), "Old stop",
            absent=[failed_runs],
        )
        key("!")
        frame(
            "AGENTURM", counts_all, "3 shown", active_chip("Needs attention", 3),
            "Old approval", "Old stop", "Retry bill",
        )
        if size[0] >= 118:
            key("2")
            frame("Activity", "Action", "Approval requested", "approval")
            key("F")
            frame(
                "Agent requests only", "Approval requested", "approval",
                absent=["Turn started", "Turn interrupted"],
            )
            key("F")
            frame("Approval requested", absent=["Agent requests only"])
        require("3 shown · Today" in today, "Today filter count mismatch")
    print(f"{size[0]}×{size[1]}: Today/History, mouse and Tab outcome filters; failed/interrupted runs, refresh, search, reset")


def replay_evidence(fixture):
    # Keep the read scope and draft/cancel behavior distinct from Agents' live search.
    with terminal(fixture, 120, 36, classic=True) as send:
        def key(value):
            send("key", key=value)

        def wait(*tokens, absent=()):
            return send("wait", present=tokens, absent=absent)

        wait("AGENTURM", "Checkout review")
        key("2")
        wait("Activity", "User request", "Action", "Result")
        key("F")
        wait(
            "Agent requests only", "No recorded work on this page.",
            "No matching row selected.", absent=["User request"],
        )
        key("F")
        wait("User request", absent=["Agent requests only"])
        key("/no-match-fixture\r")
        wait("No recorded work on this page.", "No matching row selected.", absent=["User request"])
        key("\x1b")
        wait("User request", absent=["No matching row selected."])
        key("3")
        wait("search_code", "All servers")
        key("f")
        wait("f github", "search_code")
        key("f")
        wait("All servers")
        key("/nonexistent-tool\r")
        wait("No matching retained calls", absent=["search_code"])
        key("\x1b")
        wait("search_code")
        key("4")
        wait("Execution tree", "Root span")
        key("/no-match-fixture\r")
        wait("No loaded row matches these filters.", absent=["Root span"])
        key("\x1b")
        wait("Execution tree", "Root span")
        key("6")
        wait("OTLP series", "checkout.latency")
        key("/nonexistent-series\r")
        wait("No matching retained metric series", absent=["checkout.latency"])
        key("\x1b")
        wait("checkout.latency")
        key("7")
        wait("test · failed")
        key("/no-match-fixture\r")
        wait("No matching findings", absent=["test · failed"])
        key("\x1b")
        wait("test · failed")
        key("9")
        wait("Operations ·", "succeeded")
        key("/shell failed\r")
        wait("Shell command", "failed", absent=["File operation", "succeeded"])
        key("\x1b")
        wait("succeeded")
        key("U")
        wait("Input tokens", "7 UTC days")
        key("s")
        wait("Native usage reports")
        key("t")
        wait("Output tokens")
        key("1")
        wait("AGENTURM", "Checkout review")
        key("b")
        wait("Saved tasks", "Checkout review")
        key("/no-match-fixture\r")
        wait("No task on this page matches", absent=["Checkout review"])
        key("\x1b")
        wait("Checkout review")
        key("\x1b")
        wait("AGENTURM", "Checkout review")
        key(":")
        wait("Command palette")
        key("Investigate failures")
        key("\r")
        wait("Recorded failures", "No recorded failure", absent=["All authorized sources"])
        key("s")
        wait("All authorized sources")
        key("\t")
        wait("Literal instruction phrase", "Press Enter to search.", absent=["All authorized sources"])
        key("\x1b")
        wait("AGENTURM", "Checkout review")
        key("w")
        wait("Workflow")
        key("\t")
        wait("Workflow incidents", "Run completed", "Completed ·", absent=["h older"])
    print("120×36: Activity, MCP, Traces, Metrics, Findings, Operations, Usage, Saved tasks, investigation scope and incident age")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="agenturm-roster-filters-") as folder:
        fixture = dated_roster(folder, args.bin_dir)
        for size in SIZES:
            replay_roster(fixture, size)
    with tempfile.TemporaryDirectory(prefix="agenturm-evidence-filters-") as folder:
        replay_evidence(seed(folder, args.bin_dir))


if __name__ == "__main__":
    main()
