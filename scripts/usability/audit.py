#!/usr/bin/env python3
"""Exercise the real cockpit and the repo skill on a generated archive (Linux + pyte).

Exit 0: sampled gates clear; 1: reproducible UX findings; 2: invalid/incomplete replay.
--cells includes synthetic terminal text only. This program accepts no operator database.
--self-test runs the synthetic decision/destination/prohibited-repetition negative
controls without a binary. --ux32-only runs the shared UX32 fixture journeys.
"""

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import time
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


UNKNOWN_RECOVERY_COPY = "An earlier operation failed. Recovery unknown."
BOX_BORDER = re.compile(r"[│╭╮╰╯─┼├┤┬┴]")
DIAGNOSTIC_CODE = re.compile(r"\b(?:[a-z][a-z0-9]*_[a-z0-9_]+|[A-Z][A-Z0-9]*_[A-Z0-9_]+)\b")
EXPLANATION_WORDS = re.compile(
    r"\b(?:fail\w*|error\w*|recover\w*|unknown|unconfirmed|unverified|check\w*|edit\w*|"
    r"target\w*|partial\w*|missing|unavailable|recorded|evidence|operation\w*|coverage|"
    r"stale|verify\w*|verification|completed?|done|diagnostic\w*|unsupported|warning|"
    r"unresolved|without completion)\b",
    re.IGNORECASE,
)
MISSING_FACT_WORDS = re.compile(
    r"\b(?:none recorded|no recorded|not recorded|not captured|unknown|unavailable|"
    r"not verified|unverified|partial|missing|no applicable|no later recorded|"
    r"without a recorded|coverage is|unconfirmed)\b",
    re.IGNORECASE,
)
FAILURE_WORDS = re.compile(
    r"\b(?:fail(?:ed|ure|s|ing)?|error(?:ed)?|interrupted|did not (?:pass|complete|succeed)|"
    r"unsuccessful|without completion|unresolved|cancelled|denied|exit(?:ed)? 1)\b",
    re.IGNORECASE,
)
COMPLETED_WORDS = re.compile(r"\b(?:completed?|done|finished|succeeded)\b", re.IGNORECASE)
NEXT_ACTION_WORDS = re.compile(
    r"\b(?:re-?run|record|choose|open|review|inspect|check|retry|verify|confirm|select|"
    r"inspect failure|open failure|view failure)\b",
    re.IGNORECASE,
)


def _screen_lines(screen):
    """Visible cells without box borders or a leading selection marker."""
    lines = []
    for raw in str(screen).splitlines():
        line = BOX_BORDER.sub(" ", raw)
        collapsed = re.sub(r"\s+", " ", line).strip().lstrip("›> ").strip()
        if collapsed:
            lines.append(collapsed)
    return lines


def _compact(screen):
    """Whitespace-insensitive screen text for wrapped exact identifiers."""
    return re.sub(r"\s+", "", BOX_BORDER.sub("", str(screen)))


def _canonical_explanation(text):
    text = text.lower()
    for pattern, replacement in [
        (r"\b(?:earlier|previous|prior|past)\b", " earlier "),
        (r"\b(?:failed|failure|fails|failing|did not (?:pass|succeed|complete)|unsuccessful|errored)\b", " failed "),
        (r"\b(?:unknown|not known|unclear|not determined|not established)\b", " unknown "),
        (r"\b(?:recovery|recover|recovered)\b", " recovery "),
        (r"\b(?:recorded check|check result|checks?)\b", " check "),
        (r"\b(?:none recorded|no recorded|not recorded|missing|absent|none|no applicable)\b", " missing "),
        (r"\b(?:partial(?:ly)?|incomplete|truncated)\b", " partial "),
        (r"\b(?:retained evidence|recorded evidence)\b", " evidence "),
        (r"\b(?:operation|command|action|step)\b", " operation "),
        (r"\b(?:unconfirmed|unverified|not verified)\b", " unverified "),
        (r"\b(?:write unverified|unverified write)\b", " unverified "),
    ]:
        text = re.sub(pattern, replacement, text)
    text = re.sub(r"[^a-z0-9 ]+", " ", text)
    stop = {"the", "a", "an", "this", "that", "is", "was", "of", "to", "for", "on", "in", "with", "and", "or", "still", "remains", "remain"}
    return " ".join(word for word in text.split() if word not in stop)


def _explanation_fragments(screen, markers=()):
    fragments = []
    marker_texts = [str(marker).lower() for marker in markers if str(marker).strip()]
    for raw in str(screen).splitlines():
        cleaned = BOX_BORDER.sub(" ", raw).strip()
        if not cleaned:
            continue
        # Split table cells, row labels/values and clauses; keep duplicate
        # occurrences intentionally so repeated explanations are detectable.
        parts = re.split(r"\s{2,}|[·;|]", cleaned)
        expanded = []
        for part in parts:
            part = part.strip(" -—>›").strip()
            expanded.extend(re.split(r"(?<=[.!?])\s+", part))
        for fragment in expanded:
            fragment = fragment.strip(" -—>›.:").strip()
            if not fragment:
                continue
            # Strip a leading "Label:" prefix while keeping the value clause.
            if ":" in fragment:
                head, tail = fragment.split(":", 1)
                if len(head.split()) <= 4 and len(tail.split()) >= 3:
                    fragment = tail.strip()
            words = fragment.split()
            if len(words) < 3:
                continue
            if not EXPLANATION_WORDS.search(fragment) and not any(
                marker in fragment.lower() for marker in marker_texts
            ):
                continue
            canonical = _canonical_explanation(fragment)
            if len(canonical.split()) >= 3:
                fragments.append((fragment, canonical))
    return fragments


def assert_no_duplicate_explanations(screen, *, markers=()):
    """Reject repeated or paraphrased explanations of the same fact."""
    seen = {}
    for fragment, canonical in _explanation_fragments(screen, markers=markers):
        if canonical in seen:
            raise ValueError(
                f"duplicate explanation: {fragment!r} repeats {seen[canonical]!r}"
            )
        seen[canonical] = fragment


def assert_no_diagnostic_codes(screen, *, prohibited=(), allowed=()):
    """Reject raw diagnostic/error codes on human-facing screens."""
    text = str(screen)
    lower = text.lower()
    for code in prohibited:
        if str(code).strip() and str(code).lower() in lower:
            raise ValueError(f"leaked diagnostic code: {code}")
    allowed_tokens = {str(token).lower() for token in allowed if str(token).strip()}
    for match in DIAGNOSTIC_CODE.finditer(text):
        token = match.group(0)
        if token.lower() in allowed_tokens:
            continue
        # Do not treat a permitted operation label containing an underscore as
        # a leaked diagnostic code.
        if any(token in str(item) for item in allowed):
            continue
        raise ValueError(f"leaked diagnostic code: {token}")


def _missing_fact_fragments(screen):
    fragments = []
    for raw in str(screen).splitlines():
        cleaned = BOX_BORDER.sub(" ", raw).strip()
        for part in re.split(r"\s{2,}|[·;]|(?<=[.!?])\s+", cleaned):
            part = part.strip(" -—>›.:").strip()
            if part == UNKNOWN_RECOVERY_COPY:
                continue
            if len(part.split()) >= 3 and MISSING_FACT_WORDS.search(part):
                fragments.append(part)
    return fragments


def check_overview_decision(
    screen,
    *,
    outcome=None,
    failure="none",
    operation=None,
    expected_next_action=True,
    markers=(),
    allowed_codes=(),
):
    """Decision checks for Overview without requiring fixed risk headings."""
    text = str(screen)
    collapsed = " ".join(_screen_lines(text))
    assert_no_diagnostic_codes(text, allowed=allowed_codes)
    assert_no_duplicate_explanations(text, markers=markers)
    if outcome == "completed":
        require(bool(COMPLETED_WORDS.search(collapsed)), "completed outcome is not visible")
        require(
            not re.search(r"\b(?:run|session|agent|turn)\s+(?:failed|interrupted)\b", collapsed, re.I),
            "completed run was mislabeled failed or interrupted",
        )
    elif outcome == "failed":
        require(bool(FAILURE_WORDS.search(collapsed)), "hidden failure: failure state is not visible")
    if failure == "unknown":
        normalized = re.sub(r"\s+", " ", collapsed)
        require(
            UNKNOWN_RECOVERY_COPY in normalized,
            f"hidden failure or wrong wording: expected {UNKNOWN_RECOVERY_COPY!r}",
        )
        require(
            bool(FAILURE_WORDS.search(normalized)),
            "hidden failure: unknown failure is not visible",
        )
        if operation:
            require(
                operation not in normalized,
                "known operation was guessed for an unknown operation failure",
            )
    elif failure in {"earlier", "known", "failed"}:
        require(bool(FAILURE_WORDS.search(collapsed)), "hidden failure: earlier failure is not visible")
        if operation:
            occurrences = len(re.findall(re.escape(operation), collapsed, re.IGNORECASE))
            require(occurrences >= 1, f"known failure operation is not visible: {operation!r}")
            failure_lines = [
                line
                for line in _screen_lines(text)
                if re.search(re.escape(operation), line, re.IGNORECASE)
                and FAILURE_WORDS.search(line)
            ]
            require(
                len(failure_lines) <= 1,
                f"duplicate explanation: operation failure stated {len(failure_lines)} times",
            )
    if expected_next_action:
        require(
            bool(NEXT_ACTION_WORDS.search(collapsed)),
            "next action is not supported or visible",
        )
    missing = _missing_fact_fragments(text)
    # One honest uncertainty sentence is allowed; a ranked list of missing
    # facts is the old checklist this replaces.
    require(len(missing) < 2, f"checklist of missing facts: {' | '.join(missing)}")


def _worker_fields(screen):
    values = []
    for line in _screen_lines(screen):
        for match in re.finditer(r"\bWorker\s+([^\s·|]+)", line):
            values.append(match.group(1))
    return values


def check_destination(screen, *, source=None, session=None, worker=None, operation=None, turn=None, event=None, revision=None):
    """Verify a navigation destination names the exact synthetic owner."""
    text = str(screen)
    compact = _compact(text)
    if source is not None:
        require(source in text or source in compact, f"wrong source destination: expected {source}")
    if session is not None:
        require(session in text or session in compact, f"wrong session destination: expected {session}")
    if turn is not None and turn not in text and turn not in compact:
        raise ValueError(f"wrong destination: expected turn {turn}")
    if event is not None and event not in compact:
        raise ValueError(f"wrong occurrence destination: expected event {event}")
    if operation is not None and operation not in compact:
        raise ValueError(f"wrong occurrence destination: expected operation {operation}")
    if revision is not None and str(revision) not in compact:
        raise ValueError(f"wrong revision destination: expected revision {revision}")
    if worker is not None:
        fields = _worker_fields(text)
        if fields:
            require(
                all(field == str(worker) or str(worker) in field for field in fields),
                f"wrong worker destination: visible {fields}, expected {worker}",
            )
        require(
            str(worker) in text or str(worker) in compact,
            f"wrong worker destination: expected {worker} is not visible",
        )
    else:
        fields = _worker_fields(text)
        main_labels = {
            "main", "main-agent", "main_agent", "mainagent", "none", "unassigned",
            "not-recorded", "not_recorded", "—", "-",
        }
        require(
            all(field.lower() in main_labels or field.lower().startswith("main") for field in fields),
            f"wrong worker destination: unexpected worker {fields}",
        )


def check_hidden_failure(screen, *, markers=(), allowed_codes=()):
    """A failure or unresolved start must remain visible, not hidden by grouping."""
    text = str(screen)
    assert_no_diagnostic_codes(text, allowed=allowed_codes)
    require(bool(FAILURE_WORDS.search(text)), "hidden failure: no failure is visible")
    for marker in markers:
        if str(marker).strip():
            require(str(marker) in text, f"hidden failure: expected failure marker {marker!r} is missing")


GROUP_HINTS = re.compile(
    r"(?:\b\d+\s*(?:×|x\b|times?\b)|\b×\s*\d+|\b(?:grouped|group|repeated|in a row|similar|identical|confirmed successes)\b)",
    re.IGNORECASE,
)


def check_work_log(
    screen,
    *,
    failure_markers=(),
    group_count=None,
    grouped=False,
    expanded=False,
    allowed_codes=(),
    prohibited_codes=(),
):
    """Check Work log semantics: no codes, visible failures, grouping honesty."""
    text = str(screen)
    assert_no_diagnostic_codes(text, prohibited=prohibited_codes, allowed=allowed_codes)
    assert_no_duplicate_explanations(text)
    for marker in failure_markers:
        if str(marker).strip():
            require(str(marker) in text, f"hidden failure: expected failure marker {marker!r} is missing")
    if grouped:
        require(bool(GROUP_HINTS.search(text)), "repeated successes are not grouped")
        if group_count is not None:
            count = str(group_count)
            patterns = [
                rf"\b{re.escape(count)}\s*(?:×|x\b|times?\b)",
                rf"\b×\s*{re.escape(count)}\b",
                rf"\b{re.escape(count)}\s+(?:similar|identical|repeated|confirmed)",
                rf"\bgroup(?:ed)?[^\n]{{0,40}}\b{re.escape(count)}\b",
                rf"\b{re.escape(count)}\s*/\s*{re.escape(count)}\b",
            ]
            require(
                any(re.search(pattern, text, re.IGNORECASE) for pattern in patterns),
                f"group count {count} is not visible",
            )
    return text


def negative_controls():
    """Pure synthetic screens proving each prohibited confusion is rejected."""
    results = []
    good_variants = [
        ("completed with earlier failure", "Overview Prompts Changes\nCompleted\nEarlier cargo test failed\nRe-run cargo test", {
            "outcome": "completed", "failure": "known", "operation": "cargo test",
        }),
        ("concise completion wording", "Overview Prompts Changes\nDone\nEarlier command did not pass\nRecord a check for this change", {
            "outcome": "completed", "failure": "earlier", "operation": None,
        }),
        ("unknown operation required copy", f"Overview Prompts Changes\nCompleted\n{UNKNOWN_RECOVERY_COPY}\nReview the change", {
            "outcome": "completed", "failure": "unknown", "operation": None,
        }),
    ]
    for name, screen, options in good_variants:
        check_overview_decision(screen, **options)
        results.append({"control": f"accept {name}", "rejected": False, "reason": "accepted"})
    equivalent = (
        "Overview Prompts Changes\nCompleted\nShell command failed\n"
        "Open the failed shell operation"
    )
    check_overview_semantics(equivalent, known_markers=("shell", "command"))
    results.append(
        {"control": "accept equivalent concise known-failure wording", "rejected": False, "reason": "accepted"}
    )
    grouped_work = (
        "Work log\nUser request Recorded\n"
        "pytest · 3 repeated successes · 10:05:52–10:06:12\n"
        "cargo build · Started\ncargo test failed"
    )
    check_work_log(grouped_work, group_count=3, grouped=True, failure_markers=("cargo test",))
    check_destination(
        "Operation detail\nSource  harness.pi.a\nSession  sess-1\nWorker  worker-b\n"
        "Operation op-1\nTurn  turn-1",
        source="harness.pi.a", session="sess-1", worker="worker-b",
        operation="op-1", turn="turn-1",
    )
    for screen_line, expected_key in [
        ("Next action  Inspect failed operation · e", "e"),
        ("Enter  Open failed operation", "\r"),
        ("Action  Enter · Open exact evidence", "\r"),
        ("Next action  Press Enter to inspect failure", "\r"),
        ("Failed operation  Inspect failed operation (o)", "o"),
    ]:
        require(
            _displayed_action_key(screen_line) == expected_key,
            f"failed to parse displayed action key from {screen_line!r}",
        )
    require(
        _displayed_action_key("Next action  Inspect the failed operation and its cause.") is None,
        "parsed a sentence word as a contextual key",
    )
    results.append(
        {"control": "accept equivalent grouped successes and exact destination", "rejected": False, "reason": "accepted"}
    )
    check_overview_semantics(
        "Overview Prompts Changes\ncompleted · 4m ago · Pi\nStale checks  "
        "Check 'test' passed before a later recorded change; the pass does not cover it.\n"
        "Next action  Re-run check 'test' after the latest change.",
        require_failure=False,
    )
    results.append(
        {"control": "accept completed stale-check decision wording", "rejected": False, "reason": "accepted"}
    )

    cases = [
        (
            "duplicate explanation",
            "duplicate explanation",
            lambda: check_overview_decision(
                f"Overview Prompts Changes\nCompleted\n{UNKNOWN_RECOVERY_COPY}\nSummary: {UNKNOWN_RECOVERY_COPY}\nReview",
                outcome="completed", failure="unknown",
            ),
        ),
        (
            "duplicate paraphrased explanation",
            "duplicate explanation",
            lambda: check_overview_decision(
                "Overview Prompts Changes\nCompleted\nEarlier cargo test failed\nCargo test did not pass\nRe-run cargo test",
                outcome="completed", failure="known", operation="cargo test",
            ),
        ),
        (
            "leaked diagnostic code",
            "leaked diagnostic code",
            lambda: check_work_log(
                "Work log\nAction Result\nunsupported_opencode_message warning\nUser request Recorded",
                failure_markers=(),
            ),
        ),
        (
            "leaked provider diagnostic code",
            "leaked diagnostic code",
            lambda: check_work_log(
                "Work log\nAction Result\nprovider_unsupported_message warning\nUser request Recorded",
                failure_markers=(),
            ),
        ),
        (
            "old missing-fact checklist",
            "checklist of missing facts",
            lambda: check_overview_decision(
                "Overview Prompts Changes\nCompleted\nOutstanding risk  Failed · an earlier recorded failure has no linked recovery.\n"
                "Recorded checks  None recorded for this scope\nFreshness  No recorded check to compare with later changes.\n"
                "Next inspection  Inspect the unresolved recorded failure",
                outcome="completed", failure="earlier",
            ),
        ),
        (
            "wrong worker destination",
            "wrong worker",
            lambda: check_destination(
                "Operation detail\nWorker  worker-alpha\nSource  harness.pi.a\nSession  sess-1\nOperation op-1",
                source="harness.pi.a", session="sess-1", worker="worker-beta", operation="op-1",
            ),
        ),
        (
            "hidden failure",
            "hidden failure",
            lambda: check_work_log(
                "Work log\nUser request Recorded\nShell command Succeeded\nShell command Succeeded",
                failure_markers=("cargo test",), allowed_codes=(),
            ),
        ),
        (
            "hidden overview failure",
            "hidden failure",
            lambda: check_overview_decision(
                "Overview Prompts Changes\nCompleted\nReview the change",
                outcome="completed", failure="earlier", operation="cargo test",
            ),
        ),
        (
            "ungrouped repeated successes",
            "not grouped",
            lambda: check_work_log(
                "Work log\npytest 10:05:52 Succeeded\npytest 10:06:02 Succeeded\n"
                "pytest 10:06:12 Succeeded\ncargo test failed",
                grouped=True,
                failure_markers=("cargo test",),
            ),
        ),
    ]
    for name, expected_reason, call in cases:
        try:
            call()
        except ValueError as error:
            reason = str(error)
            require(
                expected_reason in reason,
                f"negative control {name!r} failed for wrong reason: {reason}",
            )
            results.append({"control": name, "rejected": True, "reason": reason})
        else:
            raise ValueError(f"negative control {name!r} was not rejected")
    return results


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
    "Inspector details": ["Runtime", "Review"],
    "Inspector prompts": ["Enter to read"],
    "Inspector work log": ["User request"],
    "Session usage": ["Checkout review", "whole session"],
    "MCP calls": ["search_code"],
    "MCP inventory": ["Records", "Error records"],
    "MCP detail": ["search_code", "github"],
    "Finding occurrences": ["Observed", "Checkout review", "Pi"],
    "Exact occurrence": ["Impact", "Runtime"],
    # Outcomes, not anonymous "Shell command"/"File operation" labels.
    "Inspector tools": ["UTC"],
    "Shell retry detail": ["succeeded"],
    "Shell failure detail": ["failed"],
    "File completion detail": ["succeeded"],
    "Operations": ["succeeded"],
    "Operation detail": ["Result", "Observed"],
    "Metric catalog": ["checkout.latency"],
    "Metric points": ["17 ms", "13 ms", "UTC"],
    "Metric point detail": ["Value 17 ms"],
    "Metrics from session": ["All authorized metric sources"],
}


def check_overview_semantics(screen, *, known_markers=(), require_failure=True):
    """Overview must state outcome, concern and action without a checklist."""
    text = str(screen)
    check_overview_decision(
        text,
        outcome="completed",
        failure="earlier" if require_failure else "none",
        expected_next_action=True,
        markers=known_markers,
    )
    if not require_failure:
        return
    collapsed = " ".join(_screen_lines(text))
    has_fallback = UNKNOWN_RECOVERY_COPY in re.sub(r"\s+", " ", collapsed)
    has_named_failure = any(
        re.search(re.escape(marker), collapsed, re.IGNORECASE)
        for marker in known_markers
        if str(marker).strip()
    ) or bool(
        re.search(
            r"\b(?:shell|command|check|test|edit|write|operation|tool|attempt)\b[^.]{0,80}\b(?:fail(?:ed|ure)|unresolved|error)\b|"
            r"\b(?:fail(?:ed|ure)|unresolved|error)\b[^.]{0,80}\b(?:shell|command|check|test|edit|write|operation|tool|attempt)\b",
            collapsed,
            re.IGNORECASE,
        )
    )
    require(
        has_fallback or has_named_failure,
        "overview must name the failed operation or use the required recovery-unknown copy",
    )


def check_workspace_overview_semantics(screen):
    """Workspace overview needs run identity and outcome evidence, not one heading."""
    lines = _screen_lines(screen)
    require(
        not any("Nothing needs action and no recent outcome" in line for line in lines),
        "workspace overview is empty although the fixture records outcomes",
    )
    require(
        any(
            re.search(r"\b(?:Needs you|Failure|Recent outcome|completed|failed|review|Turn)\b", line, re.IGNORECASE)
            and re.search(r"\b(?:Checkout review|Pi|Claude|OTLP|Clipboard|session)\b", line, re.IGNORECASE)
            for line in lines
        ),
        "workspace overview lacks a run identity with outcome evidence",
    )


def semantic_screen_checks(label, cells):
    if label == "Inspector overview":
        check_overview_semantics(
            cells,
            known_markers=("cargo test", "test failed", "check"),
            require_failure=False,
        )
    elif label == "Workspace overview":
        # UX34 routes `g` from Agents to the selected session Review; the
        # Workspace overview surface is no longer a primary destination.
        check_overview_semantics(
            cells,
            known_markers=("shell", "bash", "command", "operation"),
            require_failure=False,
        )
    elif label in {"Inspector tools", "Operations"}:
        require(
            re.search(r"\bsucceeded\b", cells, re.IGNORECASE)
            and re.search(r"\bfailed\b", cells, re.IGNORECASE),
            f"{label}: success and failure outcomes are not both visible",
        )
        assert_no_diagnostic_codes(cells, allowed=("search_code", "src/checkout.rs"))
    elif label == "Inspector work log":
        assert_no_diagnostic_codes(cells, allowed=("search_code", "src/checkout.rs"))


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
            if check_fixed and label in {
                "Inspector overview",
                "Workspace overview",
                "Inspector tools",
                "Operations",
                "Inspector work log",
            }:
                require(not flags, f"{label} regressed: {flags}")
                semantic_screen_checks(label, cells)
            if check_fixed and label == "Inspector overview" and width >= 120:
                require(
                    "1 reported target" not in cells and "write unverified" not in cells,
                    "incorrect overview: reported edit bookkeeping must not be repeated",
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
            wait(
                "AGENTURM",
                "Checkout review",
                "Enter Review",
                absent=("Refreshing…", "Loading session evidence"),
            )

        sample(
            "Agents / History",
            [],
            "AGENTURM",
            "Checkout review",
            "Clipboard image",
            "Enter Review",
            absent=("Refreshing…", "Loading run states", "Loading session evidence"),
        )
        sample("Agents / Today", "T", "Today", "Checkout review")
        sample("Agents / search", ["O", "/", "absent-checkout-task"], "No sessions match")
        key("\x1b")
        wait(absent=("Enter / Esc keep search",))
        key("A")
        wait("Checkout review", "Enter Review", absent=("No sessions match",))
        sample("Help", "?", "Help · Agents")
        key("\x1b")
        palette("Choose agent session")
        sample("Session chooser", [], "Choose agent session", "All sessions", absent=("Command palette",))
        key("\x1b")
        palette("Home")
        sample("Home", [], "No open requests", "For review", "Working")
        sample("Exact-turn review", ["j", "\r"], "Review · exact turn", "Tool")
        roster()
        sample("Workspace work log", "2", "Activity", "Action", "Result")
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
            wait("No references for the selected row", "search_code")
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
        wait("AGENTURM", "Checkout review", "Enter Review")
        sample("Inspector overview", "\r", "Review", "Prompts", "REQUEST", tab="Review")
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
        sample("Workspace overview", "g", "Review", "Prompts", "REQUEST", tab="Review")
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
        ("2", "No recorded actions on this page"),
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


UX32_SIZES = [(80, 24), (120, 36)]


def _fixture_meta_tokens(meta):
    tokens = []

    def walk(value):
        if isinstance(value, str):
            tokens.append(value)
        elif isinstance(value, dict):
            for item in value.values():
                walk(item)
        elif isinstance(value, (list, tuple)):
            for item in value:
                walk(item)

    walk(meta)
    return tokens


def _command_variants(command):
    words = str(command).split()
    variants = {str(command)}
    if words:
        variants.add(words[0])
    if len(words) >= 2:
        variants.add(" ".join(words[:2]))
    return sorted((item for item in variants if item), key=len, reverse=True)


def _raw_screen_lines(screen):
    lines = []
    for raw in str(screen).splitlines():
        line = BOX_BORDER.sub(" ", raw).rstrip()
        if line.strip():
            lines.append(line)
    return lines


def _privacy_flags(cells):
    return [name for name, pattern in PATTERNS.items() if re.search(pattern, cells)]


def _selected_line(screen):
    for line in _raw_screen_lines(screen):
        if "›" in line:
            return re.sub(r"\s+", " ", BOX_BORDER.sub(" ", line)).strip()
    return ""


def _key_token(token):
    token = token.strip()
    lowered = token.lower()
    if lowered in {"enter", "return"}:
        return "\r"
    if lowered == "space":
        return " "
    if lowered == "tab":
        return "\t"
    return token


def _displayed_action_key(screen):
    raw_lines = _raw_screen_lines(screen)
    verb = r"(?:opens?|open|views?|view|inspects?|inspect|shows?|show|go(?:es)?\s+to)"
    context = re.compile(r"\b(?:fail\w*|incident\w*|operation\w*|evidence|occurrence|failure)\b", re.I)
    forward = re.compile(
        rf"(?:^|\s|\||·|\(|\[)(Enter|Space|Tab|[A-Za-z?])\s*(?:·|\||:|,|-)?\s*{verb}\b",
        re.IGNORECASE,
    )
    press = re.compile(r"\bPress\s+(Enter|Space|Tab|[A-Za-z?])\b", re.IGNORECASE)
    parenthesised = re.compile(r"[\(\[]\s*(Enter|Space|Tab|[A-Za-z?])\s*[\)\]]")
    trailing = re.compile(r"(?:·|\|)\s*\[?(Enter|Space|Tab|[A-Za-z?])\]?\s*$", re.IGNORECASE)
    for line in raw_lines:
        if not context.search(line):
            continue
        if not re.search(r"\b(?:open|inspect|view|show|go|next|action)\b", line, re.IGNORECASE):
            continue
        for pattern in (forward, press, parenthesised, trailing):
            match = pattern.search(line)
            if match:
                token = match.group(1)
                if token.lower() in {"overview", "prompts", "changes", "activity", "usage"}:
                    continue
                return _key_token(token)
    return None


def _diagnostics_route_key(screen):
    raw_lines = _raw_screen_lines(screen)
    for line in raw_lines:
        if not re.search(r"\b(?:diagnostic\w*|warning\w*|unsupported)\b", line, re.IGNORECASE):
            continue
        for pattern in [
            r"(?<![A-Za-z0-9])(Enter|Space|Tab|[A-Za-z?])\s+(?:opens?|open|views?|view|shows?|show|go(?:es)?\s+to)\s+(?:collection\s+)?diagnostic",
            r"\bPress\s+(Enter|Space|Tab|[A-Za-z?])\b",
            r"\((Enter|Space|Tab|[A-Za-z?])\)",
            r"(?<![A-Za-z0-9])([A-Za-z?])\s+(?:Collection\s+)?Diagnostics\b",
        ]:
            match = re.search(pattern, line, re.IGNORECASE)
            if match:
                return _key_token(match.group(1))
    if re.search(r"\bDiagnostics\b", screen):
        return "d"
    return None


def _hint_key(screen, hint_words):
    pattern = re.compile(rf"\b(?:{'|'.join(hint_words)})\b", re.IGNORECASE)
    for line in _raw_screen_lines(screen):
        if not pattern.search(line):
            continue
        for candidate in [
            r"(?<![A-Za-z0-9])(Enter|Space|Tab|[A-Za-z?])\s+(?:to\s+)?(?:open|expand|collapse|show|view|inspect)",
            r"\bPress\s+(Enter|Space|Tab|[A-Za-z?])\b",
            r"\((Enter|Space|Tab|[A-Za-z?])\)",
            r"(?<![A-Za-z0-9])([A-Za-z?])\s+(?:expand|collapse|open|show)\b",
        ]:
            match = re.search(candidate, line, re.IGNORECASE)
            if match:
                return _key_token(match.group(1))
    return None


@contextmanager
def ux32_terminal(f, width, height, *, classic=True):
    with terminal(f, width, height, classic=classic) as send:
        def key(value):
            send("key", key=value)
            if value == "\x1b":
                send("wait", present=[], absent=[])

        def wait(*tokens, absent=(), timeout=None, underlined=None):
            fields = {"present": list(tokens), "absent": list(absent)}
            if timeout is not None:
                fields["timeout"] = timeout
            if underlined is not None:
                fields["underlined"] = underlined
            try:
                cells = send("wait", **fields)
            except ValueError as error:
                raise ValueError(
                    f"{width}×{height} waiting for {tokens}, excluding {absent}: {error}"
                ) from error
            require(CANARY not in cells, "private argument/result canary visible")
            return cells

        def screen():
            cells = send("wait", present=[], absent=[])
            require(CANARY not in cells, "private argument/result canary visible")
            return cells

        def poll(predicate, label, timeout=8.0):
            deadline = time.monotonic() + timeout
            cells = screen()
            while time.monotonic() < deadline:
                if predicate(cells):
                    return cells
                send("wait", present=["\u0000"], absent=[], timeout=0.1, soft=True)
                cells = screen()
            if predicate(cells):
                return cells
            raise ValueError(
                f"{width}×{height} {label}: expected screen state did not appear:\n{cells}"
            )

        def type_text(text):
            for character in str(text):
                key(character)

        yield key, wait, screen, poll, type_text


def _ux32_open_agent(key, wait, poll, type_text, query, title):
    key("1")
    wait("AGENTURM", "Enter Review", absent=("Refreshing…", "Loading session evidence"))
    key("/")
    type_text(query)
    wait("1 shown", title)
    key("\r")
    key("\x1b")
    wait("AGENTURM", title, "Enter Review")


def _ux32_selected_marker(screen, title):
    return any("›" in line and title in line for line in _raw_screen_lines(screen))


def ux32_overview_scenario(f, meta, width, height):
    title = meta["title"]
    with ux32_terminal(f, width, height) as (key, wait, screen, poll, type_text):
        _ux32_open_agent(key, wait, poll, type_text, title, title)
        key("\r")
        overview = wait(
            "Review",
            "Prompts",
            "REQUEST",
            underlined="Review",
            absent=("Loading session evidence", "Loading Review"),
        )
        flags = _privacy_flags(overview)
        require(not flags, f"Overview privacy pattern regression: {flags}")
        collapsed_overview = re.sub(r"\s+", " ", overview)
        has_required_copy = "An earlier operation failed. Recovery unknown." in collapsed_overview
        check_overview_semantics(overview, known_markers=("shell", "command"))
        require(
            has_required_copy
            or re.search(r"\brecovery unknown\b|\bfailed operation\b", collapsed_overview, re.I),
            "Review did not surface the earlier failed operation or the required recovery copy",
        )
        require(
            re.search(r"\b(?:shell|command|operation|check|test)\b", collapsed_overview, re.I),
            "Review did not identify the earlier failed operation or use the required fallback copy",
        )
        require(
            re.search(r"\bNext\b", collapsed_overview) or re.search(r"\bOpen Activity\b", collapsed_overview),
            "Review did not show a next action for the failed operation",
        )
        require(
            meta["session"] not in overview,
            "Overview showed raw session identity instead of human evidence",
        )
        for field in ("worker_source", "worker_session", "worker_id"):
            if meta.get(field):
                require(
                    meta[field] not in overview,
                    f"Overview borrowed sibling worker identity {field}",
                )
        require(
            "src/checkout.rs" not in overview,
            "Overview displayed the unverified edit target that is meant to stay out of the brief",
        )
        key("\x1b")
        restored = wait("AGENTURM", title, "Enter Review")
        require(
            _ux32_selected_marker(restored, title),
            "Esc from Review did not restore the selected roster row",
        )
        return {"overview": overview}


def ux32_overview_failure_scenario(f, meta, width, height):
    title = meta["title"]
    with ux32_terminal(f, width, height) as (key, wait, screen, poll, type_text):
        _ux32_open_agent(key, wait, poll, type_text, title, title)
        key("\r")
        overview = wait(
            "Review",
            "Prompts",
            "REQUEST",
            underlined="Review",
            absent=("Loading session evidence", "Loading Review"),
        )
        flags = _privacy_flags(overview)
        require(not flags, f"Overview privacy pattern regression: {flags}")
        check_overview_semantics(overview, known_markers=("shell", "bash", "command", "operation"))
        require(
            "src/checkout.rs" not in overview,
            "known-failure Overview invented a private path",
        )
        action_key = _displayed_action_key(overview)
        require(action_key, f"Overview did not display a contextual action key:\n{overview}")
        key(action_key)
        destination = poll(lambda text: text != overview, "contextual Overview destination")
        require(CANARY not in destination, "private canary visible on destination")
        results = {"overview": overview, "destination": destination}
        expected = {
            "source": meta["source"],
            "session": meta["session"],
            "worker": None,
            "operation": meta["native_operation"],
            "turn": meta["expected"]["turn_request"],
        }

        def identity_visible(text):
            compact = _compact(text)
            return (
                meta["source"] in compact
                and meta["session"] in compact
                and meta["native_operation"] in compact
            )

        combined = destination
        if not identity_visible(destination):
            # Compact 80×24 previews truncate the operation reference; Enter
            # opens the exact selected-operation detail without losing scope.
            key("\r")
            detail = poll(identity_visible, "exact operation detail destination", timeout=5.0)
            require(CANARY not in detail, "private canary visible on operation detail")
            combined = destination + "\n" + detail
            results["detail"] = detail
        check_destination(combined, **expected)
        require(
            meta["expected"]["turn_request"] in _compact(combined),
            "destination did not identify the exact request/turn occurrence",
        )
        for field in ("worker_id", "worker_session", "worker_source"):
            if meta.get(field):
                require(
                    meta[field] not in combined,
                    f"destination borrowed sibling worker identity {field}",
                )
        # Esc/Back returns through any nested Activity detail to Review, then
        # to the same selected roster row. The Review conversation projection
        # reloads asynchronously, so wait for its REQUEST section rather than a
        # transient empty Review frame.
        def review_restored(text):
            return (
                "Review" in text
                and "Prompts" in text
                and re.search(r"(?m)^\s*REQUEST\s*$", text)
                and "Selected operation" not in text
            )

        previous = results.get("detail", destination)
        restored = None
        for _ in range(4):
            key("\x1b")
            current = poll(
                lambda text: review_restored(text)
                or (text != previous and "Selected operation" in text),
                "Esc/Back step",
                timeout=4.0,
            )
            if review_restored(current):
                restored = current
                break
            previous = current
        require(restored is not None, "Esc/Back did not restore Review")
        check_overview_semantics(restored, known_markers=("shell", "bash", "command", "operation"))
        key("\x1b")
        roster = wait("AGENTURM", title, "Enter Review")
        require(
            _ux32_selected_marker(roster, title),
            "Esc/Back from incident did not restore the selected roster row",
        )
        return results


def _work_log_loaded(text):
    return (
        "Activity" in text
        and "Action" in text
        and "Result" in text
        and "Loading history" not in text
        and "Waiting for recorded evidence" not in text
        and any(token in text for token in ("User request", "pytest", "Shell command"))
    )


def _assert_meaningful_work_log_labels(screen, meta):
    expected = meta["expected"]
    repeated = _command_variants(expected["repeated_shell_command"])
    started = _command_variants(expected["unresolved_start_command"])
    failed = _command_variants(expected["failed_command"])
    require(any(v in screen for v in repeated), "repeated successful command has only an anonymous label")
    require(any(v in screen for v in started), "unresolved started command has only an anonymous label")
    require(any(v in screen for v in failed), "failed command has only an anonymous label")
    lines = _screen_lines(screen)
    failed_lines = [line for line in lines if re.search(r"\bfailed\b", line, re.I) and any(v in line for v in failed)]
    require(failed_lines, "failure row is hidden or lacks its command identity")
    started_lines = [
        line
        for line in lines
        if re.search(r"\b(?:started|running|in progress|pending)\b", line, re.I)
        and any(v in line for v in started)
    ]
    require(started_lines, "unresolved start is hidden or no longer distinct")
    require("User request" in screen, "user request boundary is missing")
    started_specific = [v for v in started if len(v.split()) >= 2] or started
    failed_specific = [v for v in failed if len(v.split()) >= 2] or failed
    for line in failed_lines:
        require(
            not any(v in line for v in started_specific),
            "unresolved start and failed command were combined",
        )
    for line in started_lines:
        require(
            not any(v in line for v in failed_specific),
            "unresolved start was rendered as the failed command",
        )


def ux32_work_log_scenario(f, meta, width, height):
    expected = meta["expected"]
    allowed = _fixture_meta_tokens(meta)
    prohibited = ("unsupported_opencode_message", "unsupported_", "diagnostic:")
    with ux32_terminal(f, width, height) as (key, wait, screen, poll, type_text):
        wait("AGENTURM", "Checkout work log", absent=("Refreshing…", "Loading run states"))
        key("2")
        work = poll(_work_log_loaded, "Work log loaded")
        flags = _privacy_flags(work)
        require(not flags, f"Work log privacy pattern regression: {flags}")
        check_work_log(
            work,
            grouped=True,
            group_count=expected["repeated_shell_successes"],
            allowed_codes=allowed,
            prohibited_codes=prohibited,
        )
        _assert_meaningful_work_log_labels(work, meta)
        # Default actions must not show routine unsupported-message diagnostics
        # or diagnostic codes; only one safe material-loss explanation is okay.
        require(
            not re.search(r"unsupported_opencode_message|diagnostic:", work, re.I),
            "default Work log leaked a diagnostic code",
        )
        diagnostics_mentions = re.findall(r"\b(?:unsupported|diagnostic)\w*\b", work, re.I)
        require(
            len(diagnostics_mentions) <= 2,
            "routine diagnostics dominate the default Work log",
        )
        # Find the grouped repeated-success row and expand it.
        group_screen = work
        selected = _selected_line(group_screen)
        for _ in range(8):
            if GROUP_HINTS.search(selected) or (
                "pytest" in selected and GROUP_HINTS.search(group_screen)
            ):
                break
            key("k")
            group_screen = poll(lambda text: _selected_line(text) != selected, "move to group row", timeout=2.5)
            selected = _selected_line(group_screen)
        require(
            GROUP_HINTS.search(selected) and "pytest" in selected,
            f"could not select grouped repeated-success row:\n{group_screen}",
        )
        require(
            str(expected["repeated_shell_successes"]) in selected
            or str(expected["repeated_shell_successes"]) in group_screen,
            "group count is not visible on the selected group",
        )
        require(
            re.search(r"\b\d{2}:\d{2}:\d{2}\s*[–-]\s*\d{2}:\d{2}:\d{2}\b", group_screen),
            "group first/last time range is not visible",
        )
        check_work_log(
            group_screen,
            grouped=True,
            group_count=expected["repeated_shell_successes"],
            allowed_codes=allowed,
            prohibited_codes=prohibited,
        )
        expand_key = _hint_key(group_screen, ("expand", "group", "individual")) or "\r"
        before_pytest = group_screen.count("pytest")
        key(expand_key)
        expanded = poll(lambda text: text != group_screen, "expanded repeated-success group")
        require(
            expanded.count("pytest") > before_pytest or expanded.count("pytest") >= 3,
            "expanded group does not show individual records",
        )
        check_work_log(
            expanded,
            expanded=True,
            allowed_codes=allowed,
            prohibited_codes=prohibited,
        )
        # Esc/Back collapses expansion and restores the same group row.
        key("\x1b")
        collapsed = poll(
            lambda text: text != expanded and bool(GROUP_HINTS.search(text)) and "pytest" in text,
            "Esc/Back restores grouped row",
            timeout=3.5,
        )
        check_work_log(
            collapsed,
            grouped=True,
            group_count=expected["repeated_shell_successes"],
            allowed_codes=allowed,
            prohibited_codes=prohibited,
        )
        require(
            any(token in collapsed for token in _command_variants(expected["failed_command"])),
            "collapsed Work log hid the separate failure",
        )
        # Filter to failures and verify the repeated successes and request are excluded.
        key("f")
        filtered = poll(lambda text: text != collapsed, "Work log kind filter", timeout=3.0)
        filtered_ok = False
        for _ in range(5):
            if "failed" in filtered.lower() and "pytest" not in filtered:
                filtered_ok = True
                break
            key("f")
            filtered = poll(lambda text: text != filtered, "Work log filter cycle", timeout=3.0)
        require(filtered_ok, "Work log failure filter did not isolate failures")
        require(
            any(token in filtered for token in _command_variants(expected["failed_command"])),
            "filtered failure lost its command identity",
        )
        require("User request" not in filtered, "failure filter retained unrelated request rows")
        # Restore Work log selection and reach the retained diagnostic route
        # (global Findings, key 7), then open the routine diagnostics.
        key("\x1b")
        restored = poll(
            lambda text: _work_log_loaded(text) and any(token in text for token in ("pytest", "cargo")),
            "Esc/Back restores Work log",
        )
        route_key = _diagnostics_route_key(restored) or "7"
        key(route_key)
        findings = poll(
            lambda text: text != restored and "Findings" in text,
            "diagnostic route destination",
            timeout=5.0,
        )
        require(CANARY not in findings, "private canary visible on diagnostic route")
        warning_selected = findings
        selected = _selected_line(warning_selected)
        for _ in range(4):
            if "warning" in selected.lower() or "unsupported" in selected.lower():
                break
            key("j")
            warning_selected = poll(
                lambda text: _selected_line(text) != selected,
                "select retained warning finding",
                timeout=2.5,
            )
            selected = _selected_line(warning_selected)
        require(
            "unsupported_opencode_message" in warning_selected,
            "diagnostic route did not keep the exact unsupported-message record",
        )
        key("\r")
        route = poll(
            lambda text: "Occurrences" in text and "unsupported_opencode_message" in text,
            "diagnostic occurrences destination",
            timeout=4.0,
        )
        require(CANARY not in route, "private canary visible on diagnostic occurrences")
        observed = route.count("Source-scoped evidence") or len(
            re.findall(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}Z", route)
        )
        require(
            observed >= expected["unsupported_diagnostics"],
            f"diagnostic route kept {observed} of {expected['unsupported_diagnostics']} records",
        )
        key("\x1b")
        poll(lambda text: "Findings" in text or "Work log" in text, "Esc returns from occurrences")
        key("2")
        back = poll(_work_log_loaded, "return to Work log from diagnostics")
        check_work_log(
            back,
            allowed_codes=allowed,
            prohibited_codes=prohibited,
        )
        return {
            "work_log": work,
            "group": group_screen,
            "expanded": expanded,
            "route": route,
        }


def ux32_classic_scenario(f, meta, width, height):
    expected = meta["expected"]
    live_title = meta["live"]["title"]
    with ux32_terminal(f, width, height) as (key, wait, screen, poll, type_text):
        home = wait(
            "AGENTURM",
            live_title,
            f"{expected['attention_filter']} need attention",
            absent=("Refreshing…", "Loading run states"),
        )
        flags = _privacy_flags(home)
        require(not flags, f"Classic Agents privacy pattern regression: {flags}")
        require(
            str(expected["total_sessions"]) in home,
            "Classic Agents lost the total session count",
        )
        require(
            re.search(r"\b(?:Needs you|Approval|Awaiting|Attention|pending)\b", home, re.IGNORECASE),
            "Classic Agents did not show the live approval request",
        )
        key("E")
        filtered = poll(
            lambda text: str(expected["failed_interrupted_filter"]) in text
            and "Failed/interrupted runs" in text
            and re.search(r"Historical (?:failed|interrupted) run", text),
            "Classic failed/interrupted filter",
        )
        require(
            live_title not in filtered,
            "Classic failed/interrupted filter mixed in the live approval request",
        )
        require(
            "Failed/interrupted runs" in filtered,
            "Classic failed/interrupted filter summary changed",
        )
        key("E")
        restored = wait(
            "AGENTURM",
            live_title,
            f"{expected['attention_filter']} need attention",
            absent=("Refreshing…", "Loading run states"),
        )
        require(
            str(expected["total_sessions"]) in restored,
            "Classic Agents did not restore all sessions after clearing the filter",
        )
        require(
            "Failed/interrupted runs" not in restored,
            "Classic failed/interrupted filter stayed active after clearing",
        )
        return {"home": home, "filtered": filtered}


def ux32_replay(bin_dir, save_cells=False):
    try:
        import ux32_fixtures as module
    except ImportError as error:
        raise ValueError(
            "UX32 checks require scripts/usability/ux32_fixtures.py (O-owned shared fixtures)"
        ) from error

    results = {"negative_controls": negative_controls(), "fixtures": {}}
    builders = [
        ("overview", module.build_overview, ux32_overview_scenario, [(80, 24), (120, 36)]),
        (
            "overview_failure",
            module.build_overview_failure,
            ux32_overview_failure_scenario,
            [(80, 24), (120, 36)],
        ),
        ("classic", module.build_classic, ux32_classic_scenario, [(80, 24), (120, 36)]),
        ("work_log", module.build_work_log, ux32_work_log_scenario, [(80, 24), (120, 36)]),
    ]
    for name, builder, scenario, sizes in builders:
        with tempfile.TemporaryDirectory(prefix=f"agenturm-ux32-{name}-") as root:
            f, meta = builder(root, bin_dir)
            per_size = {}
            for width, height in sizes:
                captured = scenario(f, meta, width, height)
                size_key = f"{width}x{height}"
                if save_cells:
                    per_size[size_key] = captured
                else:
                    per_size[size_key] = {"verified": True}
            results["fixtures"][name] = per_size
    return results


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
        "--bin-dir",
        type=Path,
        help="directory with Agenturm, host, Pi and Claude adapters",
    )
    parser.add_argument("--cells", action="store_true", help="include synthetic screen cells in JSON")
    parser.add_argument(
        "--check-fixed",
        action="store_true",
        help="CI: assert repaired surfaces and skill behavior; still report all open findings",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="run only the synthetic checker negative controls (no binaries needed)",
    )
    parser.add_argument(
        "--ux32-only",
        action="store_true",
        help="run only checker negative controls and the shared UX32 fixture scenarios",
    )
    parser.add_argument(
        "--skip-ux32",
        action="store_true",
        help="skip the shared UX32 fixture scenarios (classic replay only)",
    )
    args = parser.parse_args()
    if args.self_test:
        print(json.dumps({"negative_controls": negative_controls()}, ensure_ascii=False, indent=2))
        return 0
    if args.bin_dir is None:
        parser.error("--bin-dir is required unless --self-test is used")
    if args.ux32_only:
        result = {"ux32": ux32_replay(args.bin_dir, args.cells)}
        print(json.dumps(result, ensure_ascii=False, indent=2))
        return 0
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
    if not args.skip_ux32:
        try:
            result["ux32"] = ux32_replay(args.bin_dir, args.cells)
        except ValueError as error:
            # The shared fixture module and repaired product arrive through
            # integration; keep the legacy classic replay usable without it,
            # but never silently pass when the fixed gate is requested.
            if args.check_fixed:
                raise
            result["ux32"] = {"skipped": str(error)}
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
