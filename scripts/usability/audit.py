#!/usr/bin/env python3
"""Exercise the real cockpit and the repo skill on a generated archive (Linux + pyte).

Exit 0: sampled gates clear; 1: reproducible UX findings; 2: invalid/incomplete replay.
--cells includes synthetic terminal text only. This program accepts no operator database.
"""

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path

from fixture import (
    CANARY,
    CLAUDE,
    CLIP,
    OTLP,
    PI,
    SESSION,
    TITLE,
    TRACE,
    TURN,
    empty_archive,
    seed,
)

ROOT = Path(__file__).resolve().parents[2]
DRIVER = ROOT / "crates/applications/agenturm-app/tests/support/cockpit_pty.py"
SKILL = ROOT / ".agents/skills/agenturm-inspect/scripts/evidence.py"
SIZES = [(60, 18), (80, 24), (120, 36)]
PATTERNS = {
    "uuid": r"(?i)[0-9a-f]{8}-[0-9a-f]{4}-",
    "hex-key": r"(?i)(?=[0-9a-f]*[a-f])[0-9a-f]{16,}",
    "temp-label": r"/tmp/pi-clip",
    "epoch": r"\bUnix(?: ns)?\s+\d{10}|\b\d{19}\b",
    "snapshot-key": r"\bSnapshot\s+\d+\b",
}


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


@contextmanager
def terminal(f, width, height, *, live=False, monochrome=False, evidence_inbox=False, classic=False):
    args = [sys.executable, DRIVER, f.bin / "agenturm", f.home, str(width), str(height)]
    if not live:
        args.append(f.db)
    if monochrome:
        args.append("--monochrome")
    if evidence_inbox:
        args.append("--evidence-inbox")
    env = None
    if classic:
        env = dict(os.environ)
        env["AGENTURM_CLASSIC_HOME"] = "1"
    with subprocess.Popen(
        args,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
        env=env,
    ) as driver:

        def reply():
            line = driver.stdout.readline()
            require(line, "PTY driver exited unexpectedly")
            result = json.loads(line)
            require("ok" in result, result.get("error", "invalid PTY reply"))
            return result["ok"]

        def send(op, **fields):
            print(json.dumps({"op": op, **fields}), file=driver.stdin, flush=True)
            return reply()

        try:
            reply()
            yield send
        finally:
            driver.stdin.close()  # EOF makes the driver reap the PTY child even on failure


# Fixed slices have stronger content assertions in CI. A green regression check
# must not be confused with clearing the broader, deliberately red UX gate.
FIXED = {
    "Agents / History": ["Clipboard image"],
    "Agents / Today": [],
    "Session chooser": [],
    "Saved tasks": ["Clipboard image"],
    "Linked runs": [],
    "Handoff draft": [],
    "Handoff after resize": [],
    "Inspector overview": ["Outstanding risk", "Next inspection"],
    "Inspector details": ["Runtime", "Review"],
    "Inspector prompts": ["Enter to read"],
    "Inspector work log": ["User request"],
    "Session usage": ["Checkout review", "whole session"],
    "Workspace overview": ["Recent outcome"],
    "MCP calls": ["search_code"],
    "MCP inventory": ["Records", "Error records"],
    "MCP detail": ["search_code", "github"],
    "Finding occurrences": ["Observed", "Checkout review", "Pi"],
    "Exact occurrence": ["Impact", "Runtime"],
    "Inspector tools": ["File operation", "Shell command", "UTC"],
    "Shell retry detail": ["Shell command", "succeeded"],
    "Shell failure detail": ["Shell command", "failed"],
    "File completion detail": ["File operation", "succeeded"],
    "Operations": ["File operation"],
    "Operation detail": ["Result", "Observed"],
    "Metric catalog": ["checkout.latency"],
    "Metric points": ["17 ms", "13 ms", "UTC"],
    "Metric point detail": ["Value 17 ms"],
    "Metrics from session": ["All authorized metric sources"],
}


def replay(f, width, height, save_cells, check_fixed):
    samples = []
    with terminal(f, width, height, classic=True) as send:

        def key(value):
            send("key", key=value)
            if value == "\x1b":
                # A following byte in the same PTY read can mean Alt+key, not Esc then key.
                send("wait", present=[], absent=[])

        def wait(*tokens, absent=(), underlined=None):
            try:
                return send("wait", present=tokens, absent=absent, underlined=underlined)
            except ValueError as error:
                raise ValueError(f"waiting for {tokens}, excluding {absent}: {error}") from error

        def sample(label, keys, *tokens, absent=(), mode="ordinary", tab=None):
            for k in keys:
                key(k)
            try:
                cells = wait(*tokens, absent=absent, underlined=tab)
            except ValueError as error:
                raise ValueError(f"{width}×{height} {label}: {error}") from error
            require(CANARY not in cells, f"{label}: private argument/result canary visible")
            flags = [name for name, pattern in PATTERNS.items() if re.search(pattern, cells)]
            if label == "Inspector overview":
                if "No file edits on this page" in cells:
                    flags.append("missed-file-change")
                if "total 0" in cells:
                    flags.append("null-as-zero")
            if check_fixed and label in FIXED:
                require(not flags, f"{label} regressed: {flags}")
                for fact in FIXED[label]:
                    require(fact in cells, f"{label}: missing human evidence {fact!r}")
                if label == "Inspector overview" and width >= 120:
                    require(
                        "1 reported target" in cells and "write unverified" in cells, "incorrect overview"
                    )
            sample = {"panel": label, "mode": mode, "flags": flags}
            if save_cells:
                sample["cells"] = cells.splitlines()
            samples.append(sample)
            return cells

        def palette(name):
            key(":")
            wait("Command palette")
            key(name)
            wait(name, "match")
            key("\r")

        def roster():
            key("1")
            wait("command center", "Checkout review", absent=("Loading task details",))

        sample(
            "Agents / History",
            [],
            "command center",
            "Checkout review",
            "Ready",
            absent=("Loading task details",),
        )
        sample("Agents / Today", "T", "[T Today", "Checkout review")
        sample("Agents / search", ["O", "/", "absent-checkout-task"], "No sessions match")
        key("\x1b")
        wait(absent=("Enter / Esc keep search",))
        key("a")
        wait("Checkout review", absent=("No sessions match",))
        sample("Help", "?", "Help · Command center")
        key("\x1b")
        palette("Choose agent session")
        sample("Session chooser", [], "Choose agent session", "All sessions", absent=("Command palette",))
        key("\x1b")
        palette("Home")
        sample("Home", [], "No open requests", "For review", "Working")
        sample("Exact-turn review", ["j", "\r"], "Review · exact turn", "Tool")
        roster()
        sample("Workspace work log", "2", "Work log", "Action", "Result")
        sample(
            "Work log entry", "\r", "Selected operation", "All agents"
        )
        key("\x1b")
        sample("MCP calls", "3", "Tool / method", "search_code", "failed")
        inventory = sample(
            "MCP inventory", "i", "Observed", "github", "Counts are records",
            absent=("Tool / method",),
        )
        require(
            re.search(r"github\s+Observed\b.*\s2\s+1$", inventory, re.MULTILINE),
            "MCP inventory must show two page records and one error record",
        )
        key("i")
        wait("Tool / method", "search_code")
        sample("MCP detail", "\r", "Operation detail", "Observed", absent=("Tool / method",))
        if check_fixed:
            key("#")
            wait("Technical references", "search_code")
            key("#")
            wait("Operation detail", "Result", absent=("Technical references",))
        key("\x1b")
        sample("Traces", "4", "Result", "Duration", "error")
        sample("Execution tree", "\r", "Execution tree", "17 ms", absent=("Result",))
        key("\x1b")
        sample("Host archive", "5", "No recorded host samples")
        sample("Metric catalog", "6", "OTLP series", "checkout.latency")
        sample("Metric points", "\r", "Metric points", "17")
        sample("Metric point detail", "\r", "Metric point ", "Value 17", absent=("newest first",))
        sample("Findings", "7", "occurrences", "test · failed")
        sample("Finding occurrences", "\r", "Occurrences", "test · failed", "Observed", "Checkout review", "Pi")
        sample("Exact occurrence", "\r", "Exact retained occurrence", "Impact", "Recorded as", "Evidence")
        sample("Occurrence references", "#", "References", "Revision", mode="explicit-receipt")
        key("\x1b")
        wait("Exact retained occurrence")
        key("\x1b")
        wait("Occurrences", "test · failed", absent=("Exact retained occurrence",))
        key("\x1b")
        wait("test · failed", absent=("Selected event",))
        sample("Evaluation occurrences", ["j", "j", "j", "\r"], "Occurrences", "Evaluation did not pass")
        sample(
            "Evaluation receipt",
            ["\r", "#"],
            "References",
            "Evaluation revision",
            mode="explicit-receipt",
        )
        sample("Operations", "9", "Operations ·", "succeeded")
        sample("Operation detail", "\r", "Operation detail", "Observed", absent=("Tool / method",))
        key("\x1b")
        sample("Usage chart", "U", "Input tokens", "7 UTC days")
        sample("Usage list", "v", "DATE", "120")
        roster()
        # Two providers share this synthetic native session ID. Select the Pi
        # source explicitly so inspector evidence remains deterministic.
        key("/")
        for character in PI:
            key(character)
        wait("1 shown")
        key("\r")
        key("\x1b")
        wait("Checkout review")
        sample("Inspector overview", "\r", "Outstanding risk", "Next inspection", tab="Overview")
        sample("Inspector prompts", "\t", "Enter to read", tab="Prompts",
               absent=("Inspect the checkout", "Triage the checkout"))
        key("\r")
        wait("Inspect the checkout screenshot", absent=("Triage the checkout",), underlined="Prompts")
        sample(
            "Inspector changes",
            "\t",
            "Changes",
            tab="Changes",
        )
        sample(
            "Inspector details",
            ["I", *"details", "\r"],
            "Runtime",
            absent=("Unreported", "Snapshot", "History identity", "Selected session"),
        )
        key("#")
        wait("Source", SESSION, absent=("Runtime",))
        key("#")
        wait("Runtime", absent=(SESSION,))
        sample("Inspector work log", "s", "User request", tab="Activity",
               absent=("session_discovered", "Retained evidence only"))
        sample(
            "Inspector MCP (no foreign calls)",
            ["I", *"mcp", "\r"],
            "No MCP calls recorded on this page.",
            absent=("search_code",),
        )
        sample("Inspector tools", ["I", *"operations", "\r"], "succeeded")
        # Newest first: change started, retry succeeded, check failed, file operation succeeded.
        # Check the selected result in the expanded view, not a different row on the list.
        for name, outcome in [
            ("Shell retry detail", "succeeded"),
            ("Shell failure detail", "failed"),
            ("File completion detail", "succeeded"),
        ]:
            sample(
                name,
                ["j", "\r"],
                "Operation detail",
                "Observed",
                outcome,
                absent=("Tool / method",),
            )
            key("\x1b")
            wait("Tool / method")  # wide layouts also retain a detail preview
        # These Pi executions have no recorded approval.
        sample(
            "Permission timeline",
            ["I", *"permissions", "\r"],
            "Permission history",
            "No permission requests or decisions in this recorded page.",
            absent=("Execution failed", "Execution succeeded"),
        )
        key("\r")
        wait("Permission history", absent=("Permission event",))
        key("\x1b")
        key("\x1b")
        roster()
        sample("Prompt reader", "P", "Inspect the checkout screenshot", mode="source-reader")
        sample(
            "Earlier request",
            "[",
            "Triage the checkout regression",
            absent=("Inspect the checkout",),
            mode="source-reader",
        )
        sample(
            "Latest request",
            "]",
            "Inspect the checkout screenshot",
            absent=("Triage the checkout",),
            mode="source-reader",
        )
        sample(
            "Original prompt layout",
            "z",
            "Prompt · captured text · original layout",
            "Inspect the checkout screenshot",
            mode="source-reader",
        )
        sample(
            "Readable prompt",
            "z",
            "Prompt · readable",
            "Inspect the checkout screenshot",
            mode="source-reader",
        )
        key("\x1b")
        roster()
        sample("Workspace overview", "g", "Workspace overview")
        key("\x1b")
        roster()
        sample("Metrics from session", "K", "OTLP series", "checkout.latency")
        key("\x1b")
        roster()
        sample("Session usage", "u", "Input tokens", "120")
        key("\x1b")
        roster()
        sample("Unlinked session traces", "t", "No trace evidence explicitly linked")
        roster()
        sample("Session review", "\x12", " Review ", "Check")
        sample("Turn chooser", "T", "Turns on this page")
        sample("Turn activity", "\r", "Turn activity", "Turn observed")
        roster()
        palette("Investigate failures")
        sample("Investigation scope", [], "Recorded failures", "No recorded failure on this loaded page")
        sample("Failure search results", "\r", "Tool failed", "Check failed")
        key("\x1b")
        roster()
        sample("Workflow inbox", "w", "Workflow", "No pending requests")
        sample("Workflow incidents", "\t", "Workflow incidents", "Run completed")
        sample("Workflow settings", "S", "Workflow settings", "Desktop alerts")
        key("\x1b")
        key("\x1b")
        key("\x1b")
        roster()
        sample("Saved tasks", "b", "Saved tasks", "Checkout review")
        sample("Linked runs", "r", "Linked sessions and runs")
        key("b")
        wait("Saved tasks", "Checkout review")
        sample("Task brief", "p", "Task brief", "Intent")
        key("\x1b")
        wait("Saved tasks", "Checkout review")
        sample("Task decisions", "v", "Task decisions", "Versions")
        key("\x1b")
        wait("Saved tasks", "Checkout review")
        sample("Handoffs", "o", "No saved handoffs")
        key("b")
        wait("Saved tasks", "Checkout review")
        sample("Handoff draft", "h", "New handoff", "From", "To")
        # Resize a live, focused draft without saving it. The same target must remain selected.
        send("resize", width=100 if width == 120 else 120, height=32)
        sample("Handoff after resize", [], "New handoff", "Checkout review")
    return samples


def empty_screens(f, width, height):
    paths = [
        ("", "No sessions collected yet"),
        ("2", "No recorded work on this page"),
        ("3", "No MCP calls recorded"),
        ("4", "No trace evidence on this page"),
        ("5", "No recorded host samples"),
        ("6", "No retained OTLP metric series"),
        ("7", "No findings on this page"),
        ("9", "No recorded operations"),
        ("U", "No input tokens reported"),
    ]
    with terminal(f, width, height, classic=True) as send:
        for key, marker in paths:
            if key:
                send("key", key=key)
            send("wait", present=[marker], absent=[])
        for key, marker in [
            ("1", "No sessions collected yet"),
            (":", "Command palette"),
            ("Home", "Home▏"),
            ("\r", "No sessions discovered"),
        ]:
            send("key", key=key)
            send("wait", present=[marker], absent=[])
    return len(paths) + 1


def machine(f):
    def skill(*args):
        raw = subprocess.check_output(
            [sys.executable, SKILL, "--binary", f.bin / "agenturm", "--db", f.db, *args],
            env=f.env,
            cwd=f.home,
            timeout=25,
            text=True,
        )
        require(CANARY not in raw and CLIP not in raw, "skill leaked payload or artifact path")
        return json.loads(raw)

    roster = skill("roster")
    collisions = {s["harness_id"] for s in roster["sessions"] if s["session_id"] == SESSION}
    require(collisions == {PI, CLAUDE, OTLP}, "source collision fixture missing")
    require(skill("roster", "--limit", "1")["has_more"], "bounded roster lost coverage")
    snapshot = roster["snapshot_id"]

    def evidence(src, size, *cursor, session=SESSION):
        return skill(
            "evidence",
            "--source",
            src,
            "--session",
            session,
            "--snapshot",
            snapshot,
            "--limit",
            str(size),
            *cursor,
        )

    candidates = f.data("task", "list", "--search", TITLE, "--all", "--limit", "32")["items"]
    require(len(candidates) == 2, "same-name task fixture missing")
    chosen = [task for task in candidates if Path(task["workspace_directory"]).name == "payments-web"]
    require(
        len(chosen) == 1
        and (chosen[0]["anchor"]["source_id"], chosen[0]["anchor"]["session_id"]) == (PI, SESSION),
        "title + workspace did not resolve the exact task",
    )
    full = evidence(PI, 100)
    page, seen, pages = evidence(PI, 4), [], 0
    while True:
        pages += 1
        seen = page["events"] + seen
        if not page["has_more"]:
            break
        require(pages < 20, "cursor failed to advance")
        page = evidence(PI, 4, "--before", json.dumps(page["next_before"]))
    require(seen == full["events"], "paged facts differ from pinned full page")
    cursor = evidence(PI, 1)["next_before"]
    copy = f.home / "second-history.sqlite"
    f.cli("backup", "--output", copy)
    for db, src, session, pin in [
        (f.db, CLAUDE, SESSION, snapshot),
        (f.db, PI, "other-session", snapshot),
        (f.db, PI, SESSION, str(int(snapshot) + 1)),
        (copy, PI, SESSION, snapshot),
    ]:
        mismatch = subprocess.run(
            [
                sys.executable,
                SKILL,
                "--binary",
                f.bin / "agenturm",
                "--db",
                db,
                "evidence",
                "--source",
                src,
                "--session",
                session,
                "--snapshot",
                pin,
                "--before",
                json.dumps(cursor),
            ],
            check=False,
            capture_output=True,
            env=f.env,
            cwd=f.home,
            timeout=25,
        )
        require(mismatch.returncode and not mismatch.stdout, "foreign cursor produced evidence")
    require(not evidence(PI, 4, session="absent-session")["events"], "foreign empty scope")
    pii = [e["fact"] for e in seen]
    require(
        any(
            p.get("category") == "file"
            and p.get("result") == "succeeded"
            and p["tool"] is None
            and p["target"] is None
            for p in pii
        ),
        "file operation was invented or dropped",
    )
    calls = [e["fact"] for e in evidence(CLAUDE, 100)["events"] if e["fact"]["kind"] == "mcp_call"]
    require(
        [(c["server"], c["tool"], c["result"]) for c in calls]
        == [("github", "search_code", "started"), ("github", "search_code", "failed")],
        "wrong MCP outcome",
    )
    require(not any(p.get("tool") == "search_code" for p in pii), "same-ID session contamination")
    review = f.data(
        "review",
        "--harness-id",
        PI,
        "--session-id",
        SESSION,
        "--turn-id",
        TURN,
        "--format",
        "json",
        "--snapshot-id",
        snapshot,
    )
    require(
        review["format"] == "agenturm-review-receipt/1"
        and all(
            o["identity"]["turn_id"] == TURN and o["observation"]["kind"] != "check"
            for o in review["observations"]
        ),
        "session-only shell check attributed to model turn",
    )
    require(review["observations"], "empty review")
    require(not f.data("attention", "status")["pending"], "fixture should have no pending request")
    failures = [
        json.loads(line)
        for line in f.cli(
            "investigate", "failures", "--source-id", PI, "--session-id", SESSION, "--limit", "64"
        ).splitlines()
    ]
    require(failures[-1]["matched"] == 2 and failures[-1]["scope_exhausted"], "failure coverage mismatch")
    eval_result = f.data("evals", "--source-id", OTLP, "--trace-id", TRACE, "--json")
    require(
        eval_result["outcome"]["passed"] is False and eval_result["outcome"]["trace_id"] == TRACE,
        "wrong evaluation scope",
    )
    telemetry = f.data("query", "--harness-id", OTLP, "--snapshot-id", snapshot, "--limit", "32")
    points = [
        row["observation"]
        for row in telemetry["observations"]
        if row["observation"]["kind"] == "metric_point"
    ]
    require(
        [(p["series"]["unit"], p["data"]["value"]["value"]) for p in points] == [("ms", 13), ("ms", 17)],
        "metric values or units lost",
    )
    require(not f.data("host", "history", "--limit", "8")["samples"], "unexpected host measurements")
    handoff = f.data("task", "handoff", str(chosen[0]["id"]), "--format", "json")
    require(
        handoff["task"]["title"] == TITLE
        and handoff["brief"]["next_action"] == "Check the final edit before release"
        and handoff["links"][0]["source_id"] == PI,
        "wrong saved handoff",
    )
    return {
        "sessions": len(roster["sessions"]),
        "sources_with_same_id": len(collisions),
        "pi_events": len(seen),
        "pi_pages_at_limit_4": pages,
        "claude_mcp_records": len(calls),
        "failure_signals": failures[-1]["matched"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--bin-dir", type=Path, required=True, help="directory with Agenturm, host, Pi and Claude adapters"
    )
    parser.add_argument("--cells", action="store_true", help="include synthetic screen cells in JSON")
    parser.add_argument(
        "--check-fixed",
        action="store_true",
        help="CI: assert repaired surfaces and skill behavior; still report all open findings",
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="agenturm-ux-") as root:
        f = seed(root, args.bin_dir)
        result = {"machine": machine(f), "viewports": {}}
        for w, h in SIZES:
            result["viewports"][f"{w}x{h}"] = replay(f, w, h, args.cells, args.check_fixed)
    with tempfile.TemporaryDirectory(prefix="agenturm-ux-empty-") as root:
        empty = empty_archive(root, args.bin_dir)
        empty_roster = subprocess.check_output(
            [sys.executable, SKILL, "--binary", empty.bin / "agenturm", "--db", empty.db, "roster"],
            env=empty.env,
            cwd=empty.home,
            text=True,
            timeout=25,
        )
        require(not json.loads(empty_roster)["sessions"], "empty skill roster is not empty")
        result["empty_archive_routes"] = {f"{w}x{h}": empty_screens(empty, w, h) for w, h in SIZES}
    findings = sum(
        bool(s["flags"])
        for samples in result["viewports"].values()
        for s in samples
        if s["mode"] == "ordinary"
    )
    result["ordinary_samples_with_flags"] = findings
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0 if args.check_fixed else int(bool(findings))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        print(f"Incomplete usability replay: {error}", file=sys.stderr)
        sys.exit(2)
