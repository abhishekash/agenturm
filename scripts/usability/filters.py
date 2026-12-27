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
    failed_runs = "E Failed/interrupted" if size[0] < 100 else "E Failed/interrupted runs"
    with terminal(fixture, *size) as send:
        def frame(*tokens, absent=()):
            return send("wait", present=tokens, absent=absent)

        def key(value):
            send("key", key=value)

        def click(screen, label):
            y, line = next((i, row) for i, row in enumerate(screen.splitlines()) if label in row)
            x = wcswidth(line.split(label)[0]) + 1
            key(f"\x1b[<0;{x};{y+1}M\x1b[<0;{x};{y+1}m")

        # Counts and selected chips alone aren't sufficient: check actual
        # task labels, the selection marker and (when present) the detail pane.
        screen = frame("[O History 6]", "T Today 3", "6 shown", "Ship fix")
        click(screen, "T Today")
        today = frame("[T Today 3]", "3 shown", "New worker", "Ship fix", "Retry bill",
                      absent=["Old worker", "Old stop", "Old approval"])
        key("O")
        frame("[O History 6]", "6 shown")
        key("T")
        frame("[T Today 3]", "3 shown", absent=["Old worker", "Old stop"])
        if "Ready 1" in today:
            click(today, "Ready 1")
            ready = frame("[Ready 1]", "Ship fix", absent=["New worker", "Retry bill"])
            click(ready, "All 3")
        else:
            click(today, "Tab filter")
            frame("[Attention 1]", "Retry bill", absent=["New worker", "Ship fix"])
            key("\x1b[Z")
        frame("[All 3]", "3 shown")
        expected = [("Attention", 1), ("Working", 1), ("Ready", 1), ("Inactive", 0), ("To review", 2), ("All", 3)]
        for label, n in expected:
            key("\t")
            frame(f"[{label} {n}]", f"{n} shown")
        key("\x1b[Z")
        frame("[To review 2]", "Ship fix", "Retry bill", absent=["New worker", "Old stop"])
        key("a")
        history = frame("[All 6]", "[O History 6]")
        click(history, failed_runs)
        narrowed = frame(f"[{failed_runs} 2]", "T Today 1", "[O History 2]", "Old stop", "Retry bill",
                         absent=["Ship fix", "New worker", "Old worker"])
        click(narrowed, "T Today")
        only = frame("[T Today 1]", f"[{failed_runs} 1]", "1 shown", "Retry bill", absent=["Old stop"])
        require(any("›" in row and "Retry bill" in row for row in only.splitlines()), "wrong highlighted task")
        if size[0] >= 118:
            require(only.count("Retry bill") == 2 and "Selected task" in only, "stale selected task")
        key("R")
        frame("[T Today 1]", f"[{failed_runs} 1]", "Retry bill", absent=["Old stop", "Loading session evidence"])
        key("/unmatched-text\r")
        frame("0 shown", "No sessions match", absent=["Retry bill", "Selected task"])
        key("\x1b")
        frame("1 shown", f"[{failed_runs} 1]", "Retry bill")
        key("a")
        frame("[O History 6]", "[All 6]", "6 shown")
        key("!")
        frame("[Attention 3]", "Old approval", "Old stop", "Retry bill")
        if size[0] >= 118:
            key("2")
            frame("Action")
            key("F")
            frame(
                "Agent requests only", "Approval requested", "approval",
                absent=["Turn started", "Turn interrupted"],
            )
        require("[All 3]" in today, "time chip did not change the All count")
    print(f"{size[0]}×{size[1]}: Today/History by click and key; all six state filters; failed/interrupted runs, refresh, search, reset")


def replay_evidence(fixture):
    # Keep the read scope and draft/cancel behavior distinct from Agents' live search.
    with terminal(fixture, 120, 36) as send:
        def key(value):
            send("key", key=value)

        def wait(*tokens, absent=()):
            return send("wait", present=tokens, absent=absent)

        wait("Checkout review")
        key("2")
        wait("session_discovered", "Action")
        key("F")
        wait("Agent requests only", "No loaded row matches", "No matching row selected.",
             absent=["session_discovered", "Revision "])
        key("F")
        wait("session_discovered")
        key("/no-match-fixture\r")
        wait("Filter page:  no-match-fixture", "No matching row selected.", absent=["session_discovered"])
        key("\x1b")
        wait("session_discovered", absent=["Filter page:"])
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
        wait("Root result")
        key("/no-match-fixture\r")
        wait("No matching row selected.", absent=["checkout.verify"])
        key("\x1b")
        wait("Root result")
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
        wait("Checkout review")
        key("b")
        wait("Saved tasks", "Checkout review")
        key("/no-match-fixture\r")
        wait("No task on this page matches", absent=["Checkout review"])
        key("\x1b")
        wait("Checkout review")
        key("\x1b")
        wait("Agenturm command center")
        key(":")
        wait("Command palette")
        key("Investigate failures\r")
        wait("Reported lifecycle", "Press Enter to search", absent=["All authorized sources"])
        key("s")
        wait("All authorized sources")
        key("\t")
        wait("Literal instruction phrase", absent=["All authorized sources"])
        key("\x1b")
        wait("Agenturm command center")
        key("w")
        wait("Workflow")
        key("\t")
        wait("Workflow incidents", "Run completed", "h older")
        key("h")
        wait("h hide older", "Run completed")
        key("h")
        wait("h older", absent=["h hide older"])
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
