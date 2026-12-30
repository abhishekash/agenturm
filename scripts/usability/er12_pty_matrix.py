#!/usr/bin/env python3
"""ER-12 PTY qualification matrix for the synthetic decision journeys.

Runs the core synthetic cockpit stories through the real configured adapter
path at 60x18, 80x24 and 120x30 in normal and monochrome modes. Every archive
is synthetic metadata only; no operator database, native transcript, network or
wall-clock sleep is read or used. A monochrome session is verified by the PTY
driver to paint no color.

Usage:
  UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
    scripts/usability/er12_pty_matrix.py --bin-dir <target/debug>
"""

import argparse
import json
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import decision_journeys as dj
from audit import require
from fixture import CANARY

SIZES = [(60, 18), (80, 24), (120, 30)]
MODES = [False, True]


def story_same_title(root, binaries, fixture, size, monochrome):
    entry = dj.fixture_journey(fixture, "same_title_three_sources")
    f = dj.build_same_title_archive(root, binaries, fixture)
    private = (dj.ALPHA, dj.BETA, dj.GAMMA, dj.SHARED_SESSION)
    with dj.cockpit(f, size, monochrome=monochrome) as (key, wait, resize):
        agents = wait("Checkout review", "Release notes")
        dj.assert_no_private_ids(agents, entry, private)
        key("/Pi\r")
        narrowed = wait("/  Pi", "1 shown", "Checkout review")
        dj.assert_no_private_ids(narrowed, entry, private)
        key("N")
        failures = wait("Recorded failures", "Checkout review · Pi", "Check failed")
        dj.assert_human_time(failures, "same-title recorded failures")
        dj.assert_no_private_ids(failures, entry, private)
        key("#")
        references = wait("References", f"Session  {dj.SHARED_SESSION}", "Result")
        dj.assert_reference(references, "Session", dj.SHARED_SESSION)
        key("\x1b")
        wait("Recorded failures", "Check failed")
        key("\x1b")
        restored = wait("/  Pi", "1 shown", "Checkout review")
        dj.assert_no_private_ids(restored, entry, private)
        key("\x1b")
        wait("Checkout review", "Release notes")
        resize(*size)
        resized = wait("Checkout review", "Release notes")
        dj.assert_no_private_ids(resized, entry, private)
        key("q")
    return "same-title 3-source shared-session isolation, refs, Back, resize, canary"


def story_workers_and_parent(root, binaries, fixture, size, monochrome):
    worker_entry = dj.fixture_journey(fixture, "worker_turn_reuse")
    (root / "workers").mkdir()
    (root / "parent").mkdir()
    f = dj.build_worker_archive(root / "workers", binaries, fixture)
    with dj.cockpit(f, size, monochrome=monochrome) as (key, wait, _):
        agents = wait("Blue task")
        dj.private_free(agents)
        key("N")
        failures = wait("Recorded failures", "Lifecycle failed")
        dj.assert_human_time(failures, "worker failure")
        dj.assert_no_private_ids(
            failures, worker_entry, (dj.BETA, dj.WORKER_SESSION, "worker-blue", "worker-blue-fail")
        )
        require("worker-blue" not in failures, "raw worker ID escaped ordinary failures view")
        key("#")
        references = wait("References", f"Session  {dj.WORKER_SESSION}")
        if "Worker  worker-blue" not in references or "Turn  " not in references:
            for _ in range(6):
                key("\x1b[B")
                references = wait("References", f"Session  {dj.WORKER_SESSION}")
                if "Worker  worker-blue" in references and "Turn  " in references:
                    break
        require("Worker  worker-blue" in references, "receipt lacks exact worker reference")
        key("\x1b")
        wait("Recorded failures", "Lifecycle failed")
        key("\x1b")
        wait("Blue task")
        key("q")

    parent_entry = dj.fixture_journey(fixture, "completed_parent_failed_worker")
    p = dj.build_parent_archive(root / "parent", binaries, fixture)
    with dj.cockpit(p, size, monochrome=monochrome) as (key, wait, _):
        agents = wait("Release notes", "Attention 1", "Ready")
        dj.private_free(agents)
        key("N")
        failures = wait("Recorded failures", "Release notes · Claude Code · Selected session", "Lifecycle failed")
        dj.assert_human_time(failures, "parent/worker failure")
        dj.assert_no_private_ids(failures, parent_entry, (dj.BETA, dj.PARENT_SESSION, "worker-amber"))
        key("#")
        references = wait("References", f"Session  {dj.PARENT_SESSION}")
        if "Worker  worker-amber" not in references:
            for _ in range(6):
                key("\x1b[B")
                references = wait("References", f"Session  {dj.PARENT_SESSION}")
                if "Worker  worker-amber" in references:
                    break
        require("Worker  worker-amber" in references, "parent/worker receipt lacks worker ref")
        key("\x1b")
        wait("Recorded failures", "Lifecycle failed")
        key("\x1b")
        wait("Release notes")
        key("q")
    return "worker turn-ID reuse isolation and completed-parent/failed-worker evidence"


def story_older_page(root, binaries, fixture, size, monochrome):
    entry = dj.fixture_journey(fixture, "many_newer_non_failures")
    f, session = dj.build_older_archive(root, binaries, fixture)
    with dj.cockpit(f, size, monochrome=monochrome) as (key, wait, _):
        wait("Checkout review")
        key("N")
        failures = wait("Recorded failures", "Checkout review · Pi", "Check failed")
        dj.assert_human_time(failures, "older-page failure")
        dj.assert_no_private_ids(failures, entry, (dj.ALPHA, session))
        key("\x1b")
        wait("Checkout review")
        key("7")
        findings = wait("end of scope", "test · failed", absent=("No findings", "] Older page"))
        dj.assert_no_private_ids(findings, entry, (dj.ALPHA, session))
        key("q")
    return "510 newer non-failures retain older failure reachability"


def story_review_chronology(root, binaries, fixture, size, monochrome):
    entry = dj.fixture_journey(fixture, "fail_pass_later_edit")
    f, turn = dj.build_review_archive(root, binaries, fixture)
    with dj.cockpit(f, size, monochrome=monochrome) as (key, wait, _):
        agents = wait("Checkout review")
        dj.assert_no_private_ids(agents, entry, (dj.ALPHA, dj.REVIEW_SESSION, turn))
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
            "review chronology drifted",
        )
        dj.assert_clock_time(review, "review chronology")
        dj.assert_no_private_ids(review, entry, (dj.ALPHA, dj.REVIEW_SESSION, turn))
        require("Current worktree" not in review, "review claimed current worktree verification")
        key("1")
        wait("command center", "Checkout review")
        key("q")
    return "fail -> pass -> later reported edit chronology without current-worktree claim"


def story_exact_pass(root, binaries, fixture, size, monochrome):
    entry = dj.fixture_journey(fixture, "exact_same_revision_pass")
    f, turn = dj.build_exact_archive(root, binaries, fixture)
    with dj.cockpit(f, size, monochrome=monochrome) as (key, wait, _):
        wait("Checkout review")
        key("\x12")
        review = wait(
            " Review ",
            "Check  test · passed",
            "Tool  shell · succeeded",
            absent=("Check  test · failed",),
        )
        dj.assert_clock_time(review, "exact pass review")
        dj.assert_no_private_ids(review, entry, (dj.ALPHA, dj.EXACT_SESSION, turn))
        require("Current worktree" not in review, "exact pass claimed current worktree verification")
        key("1")
        wait("command center", "Checkout review")
        key("q")
    return "recorded pass visible with no failure or current-worktree claim (exact label in CLI receipt test)"


def story_metadata_only(root, binaries, fixture, size, monochrome):
    entry = dj.fixture_journey(fixture, "metadata_only")
    f = dj.build_metadata_archive(root, binaries, fixture)
    with dj.cockpit(f, size, monochrome=monochrome) as (key, wait, _):
        agents = wait("Checkout review")
        dj.assert_no_private_ids(agents, entry, (dj.ALPHA, dj.METADATA_SESSION))
        key("N")
        failures = wait("Recorded failures", "Checkout review · Pi", "Check failed")
        dj.assert_human_time(failures, "metadata-only failure")
        dj.assert_no_private_ids(failures, entry, (dj.ALPHA, dj.METADATA_SESSION))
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
        dj.assert_human_time(detail, "metadata-only exact occurrence")
        dj.assert_no_private_ids(detail, entry, (dj.ALPHA, dj.METADATA_SESSION))
        require("s source" not in detail, "metadata-only occurrence offered a source grant key")
        key("1")
        wait("command center", "Checkout review")
        key("q")
    return "metadata-only source state with safe next action and no grant key"


def story_delayed_collector(root, binaries, fixture, size, monochrome):
    entry = dj.fixture_journey(fixture, "delayed_collector")
    saved_root = root / "saved"
    collected_root = root / "collected"
    saved_root.mkdir(parents=True)
    collected_root.mkdir(parents=True)
    saved_fixture, _, _ = dj.build_delayed_archive(saved_root, binaries, fixture)
    collected_fixture, config_path, base = dj.build_delayed_archive(collected_root, binaries, fixture)
    before, _ = dj.failure_page(collected_fixture, dj.ALPHA, dj.DELAYED_SESSION)
    saved_before, _ = dj.failure_page(saved_fixture, dj.ALPHA, dj.DELAYED_SESSION)
    require(not before and not saved_before, "initial delayed fixture already had a failure")
    source = Path(json.loads(config_path.read_text())["sources"][0]["source_root"])
    with source.open("a", encoding="utf-8") as output:
        for row in [
            dj.pi_message(
                base,
                600,
                "check-delayed-failed",
                "bashExecution",
                command="cargo test -p checkout",
                exitCode=1,
                cancelled=False,
                output=CANARY,
            ),
            dj.pi_message(
                base,
                602,
                "delayed-provider-stop",
                "assistant",
                stopReason="error",
                content=[{"type": "text", "text": CANARY}],
            ),
        ]:
            output.write(json.dumps(row) + "\n")
    stale, _ = dj.failure_page(collected_fixture, dj.ALPHA, dj.DELAYED_SESSION)
    saved_still, _ = dj.failure_page(saved_fixture, dj.ALPHA, dj.DELAYED_SESSION)
    require(not stale and not saved_still, "appending source rows changed saved history before collection")
    collected_output = dj.private_free(collected_fixture.cli("collect", "--config", config_path))
    require("0 source failures" in collected_output, "explicit collection reported a source failure")
    after, _ = dj.failure_page(collected_fixture, dj.ALPHA, dj.DELAYED_SESSION)
    saved_after, _ = dj.failure_page(saved_fixture, dj.ALPHA, dj.DELAYED_SESSION)
    require(
        any(row["kind"] == "check" and row["reported_result"] == "failed" for row in after)
        and any(row["kind"] == "lifecycle" and row["reported_result"] == "failed" for row in after),
        "explicit collection did not admit the later failure",
    )
    require(not saved_after, "saved snapshot changed without being collected")
    with dj.cockpit(saved_fixture, size, monochrome=monochrome) as (key, wait, _):
        wait("Checkout review")
        key("7")
        empty = wait(
            "No findings on this page.",
            "Collection limit",
            "Opening saved history does not start collection",
        )
        dj.private_free(empty)
        key("\x1b")
        wait("Checkout review")
        key("q")
    with dj.cockpit(collected_fixture, size, monochrome=monochrome) as (key, wait, _):
        agents = wait("Checkout review", "Attention")
        dj.assert_no_private_ids(agents, entry, (dj.ALPHA, dj.DELAYED_SESSION))
        key("N")
        failures = wait("Recorded failures", "Checkout review · Pi", "Check failed")
        dj.assert_human_time(failures, "delayed collected failure")
        require("Lifecycle failed" in failures, "collected provider failure missing")
        dj.assert_no_private_ids(failures, entry, (dj.ALPHA, dj.DELAYED_SESSION))
        key("\x1b")
        wait("Checkout review")
        key("q")
    return "saved snapshot unchanged before explicit collection; later failure admitted after"


def story_late_read(root, binaries, fixture, size, monochrome):
    entry = dj.fixture_journey(fixture, "late_read_a_to_b")
    a_root = root / "a"
    b_root = root / "b"
    a_root.mkdir(parents=True)
    b_root.mkdir(parents=True)
    fa = dj.build_late_a(a_root, binaries, fixture)
    fb = dj.build_late_b(b_root, binaries, fixture)
    _, coverage_a = dj.failure_page(fa, dj.ALPHA, dj.LATE_A_SESSION)
    _, coverage_b = dj.failure_page(fb, dj.BETA, dj.LATE_B_SESSION)
    require(coverage_a["snapshot_id"] == coverage_b["snapshot_id"], "A/B fixture did not reuse snapshot")
    with dj.cockpit(fa, size, monochrome=monochrome) as (key, wait, resize):
        agents = wait("Checkout review")
        dj.assert_no_private_ids(agents, entry, (dj.ALPHA, dj.BETA, dj.LATE_A_SESSION, dj.LATE_B_SESSION))
        key("/Pi\r")
        narrowed = wait("/  Pi", "1 shown", "Checkout review")
        key("N")
        failures = wait("Recorded failures", "Checkout review · Pi", "Check failed")
        dj.assert_human_time(failures, "late-read A failure")
        dj.assert_no_private_ids(failures, entry, (dj.ALPHA, dj.BETA, dj.LATE_A_SESSION, dj.LATE_B_SESSION))
        key("\x1b")
        restored = wait("/  Pi", "1 shown", "Checkout review")
        require(
            restored.splitlines()[-4:] == narrowed.splitlines()[-4:],
            "Back lost selection/search before replacement",
        )
        key("\x1b")
        wait("Checkout review")
        resize(*size)
        wait("Checkout review")
        key("p")
        wait("Paused")
        fb.db.replace(fa.db)
        if dj.sidecar_path(fb.db).exists():
            dj.sidecar_path(fb.db).replace(dj.sidecar_path(fa.db))
        key("N")
        wait("Selected history changed", absent=("Check failed", "Lifecycle failed"))
        key("\x1b")
        wait("Paused")
        key("p")
        key("R")
        replaced = wait("Release notes", absent=("Checkout review", "Check failed"))
        require("Claude Code" in replaced, "replacement owner missing")
        dj.verify_late_read_screen(replaced, ("Checkout review", "Check failed"))
        dj.assert_no_private_ids(replaced, entry, (dj.ALPHA, dj.BETA, dj.LATE_A_SESSION, dj.LATE_B_SESSION))
        key("q")
    return "A -> B replacement rejects stale A and preserves Back/search"


def story_review_inbox(root, binaries, fixture, size, monochrome):
    entry = dj.fixture_journey(fixture, "same_title_three_sources")
    f = dj.build_same_title_archive(root, binaries, fixture)
    private = (dj.ALPHA, dj.BETA, dj.GAMMA, dj.SHARED_SESSION)
    with dj.cockpit(f, size, monochrome=monochrome, evidence_inbox=True) as (key, wait, _):
        inbox = wait(
            "Agenturm · Review",
            "Needs you",
            "Review",
            "Working",
            "Capture",
            "Checkout review",
        )
        dj.assert_no_private_ids(inbox, entry, private)
        require("Queue ·" not in inbox, "inbox still uses the old evidence queue layout")
        key("2")
        review = wait("Checkout review", "Release notes", "Review")
        dj.assert_no_private_ids(review, entry, private)
        key("\r")
        detail = wait("Run detail · Review", "Next action", "Review the work")
        dj.assert_no_private_ids(detail, entry, private)
        key("\x1b")
        wait("Agenturm · Review", "Runs ·")
        key("\x1b")
        wait("Checkout review", absent=("Agenturm · Review",))
        key("q")
    return "direct opt-in launch, one human queue, Review filter, inspector action, Back to Agents"


STORIES = [
    ("same_title", story_same_title),
    ("review_inbox", story_review_inbox),
    ("workers_and_parent", story_workers_and_parent),
    ("older_page", story_older_page),
    ("review_chronology", story_review_chronology),
    ("exact_pass", story_exact_pass),
    ("metadata_only", story_metadata_only),
    ("delayed_collector", story_delayed_collector),
    ("late_read", story_late_read),
]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--bin-dir", required=True, type=Path)
    parser.add_argument("--size", action="append", help="limit to WxH, e.g. 80x24")
    parser.add_argument("--mode", choices=["normal", "monochrome"], action="append")
    parser.add_argument("--story", action="append", choices=[name for name, _ in STORIES])
    args = parser.parse_args()
    binaries = args.bin_dir.resolve()
    fixture = dj.load_fixture()
    wrong = dj.validate_fixture_corpus(fixture)
    failing = dj.run_failing_controls(fixture)
    print(f"fixture corpus verified: {len(fixture['journeys'])} journeys, {wrong} wrong decisions rejected")
    print(f"failing controls rejected: {failing}")
    sizes = SIZES
    if args.size:
        sizes = [tuple(int(value) for value in item.split("x")) for item in args.size]
    modes = [False, True]
    if args.mode:
        modes = [item == "monochrome" for item in args.mode]
    stories = STORIES
    if args.story:
        stories = [(name, fn) for name, fn in STORIES if name in args.story]
    sessions = 0
    for width, height in sizes:
        for monochrome in modes:
            label = f"{width}x{height}{' monochrome' if monochrome else ''}"
            for name, story in stories:
                with tempfile.TemporaryDirectory(prefix=f"agenturm-er12-{name}-") as scratch:
                    root = Path(scratch)
                    summary = story(root, binaries, fixture, (width, height), monochrome)
                    sessions += 1
                    print(f"  PASS {label} · {name}: {summary}")
            print(f"{label}: {len(stories)} stories verified")
    print(f"ER-12 PTY matrix complete: {sessions} sessions, {len(stories)} stories, {len(sizes)} sizes, {len(modes)} modes")


if __name__ == "__main__":
    main()
