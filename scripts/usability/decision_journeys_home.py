#!/usr/bin/env python3
"""Black-box PTY journey harness for the decision-first Agenturm Home.

Extends the ER-12 PTY harness with real cockpit sessions over disposable,
synthetic metadata archives built through the normal configured adapter path.
The scenarios cover first launch, explicit wait, verification gap, recovery,
acknowledgment, return fallback and while-away behavior across compact
(60x18, 80x24), wide (120x30), monochrome, resize and selected-owner
restoration.

This file is harness-only. It does not change ER-12 baseline expectations and
does not record candidate qualification results: candidate results belong to
E1 (agenturm-8gr.27). Run the control arm and self-check to verify the harness
itself, and run the journey matrix against a binary to see meaningful
assertion failures (on the pre-decision Home baseline) or assertion output
that E1 can archive.

Usage:
  python3 -B scripts/usability/decision_journeys_home.py --self-check

  UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
    scripts/usability/decision_journeys_home.py --control --bin-dir <target/debug>

  UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
    scripts/usability/decision_journeys_home.py --bin-dir <target/debug> \
    --output /tmp/opencode/decision-home-journeys.json

No real archive, operator database, native transcript, network or live home
is read. Every cockpit session gets its own isolated synthetic HOME.
"""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import decision_journeys as dj
from audit import terminal
from fixture import CANARY, Fixture, configured_harnesses

# Decision Home is opt-in; classic Agents remains the product default.
os.environ.setdefault("AGENTURM_DECISION_HOME", "1")

ROOT = Path(__file__).resolve().parents[2]
DECISION_HOME_FIXTURES = ROOT / "crates/test-support/fixtures/decision_home"
SCHEMA = "agenturm-decision-home-journey-harness/1"
CANDIDATE_RESULTS_OWNER = "agenturm-8gr.27 (E1)"
CANDIDATE_NOTE = (
    "Harness execution only. Candidate qualification and recorded results "
    "belong to E1 (agenturm-8gr.27); no live/human evidence is produced here."
)
SIZES = [(60, 18), (80, 24), (120, 30)]
MODES = [False, True]
DEFAULT_TIMEOUT = 6.0
PRIVACY_MARKER = "__DECISION_HOME_CANARY__"
PRIVATE_CANARY = "decision-home-canary-not-for-display"

WAIT_SESSION = "session-home-wait"
WAIT_TURN = "turn-home-wait"
WAIT_RAW_REQUEST = "private-approval-request-1"
GAP_SESSION = "session-home-gap"
GAP_TURN = "turn-home-gap"
RECOVERY_SESSION = "session-home-recovery"
RECOVERY_TURN = "turn-home-recovery"
CLEAN_SESSION = "session-home-clean"
CLEAN_TURN = "turn-home-clean"
AWAY_SOURCE_1 = "harness.codex.journey-away"
AWAY_SESSION_1 = "session-home-away-1"
AWAY_TURN_1 = "turn-home-away-1"
AWAY_RAW_REQUEST_1 = "private-away-approval-request-1"
AWAY_SOURCE_2 = "harness.codex.journey-away-2"
AWAY_SESSION_2 = "session-home-away-2"
AWAY_TURN_2 = "turn-home-away-2"
AWAY_RAW_REQUEST_2 = "private-away-approval-request-2"

DECISION_SECTION_LABELS = (
    "Needs a response",
    "Working",
    "Ready for review",
    "Recently finished",
)

FIRST_VISIT_STATES = (
    (
        "discovering",
        ("Discovering sessions",),
        ("R Refresh",),
        ("Saved history stays readable", "Looking for recent local agent activity"),
    ),
    (
        "empty",
        ("No sessions collected yet",),
        ("R Refresh",),
        ("Local tracing is optional", "No local agent sessions were found"),
    ),
    (
        "unavailable",
        ("Session history unavailable",),
        ("R Retry",),
        ("Retry the read", "The session history could not be read"),
    ),
    (
        "stale",
        ("Showing saved history",),
        ("R Refresh",),
        ("older than live sources", "Refresh to check for newer records"),
    ),
    (
        "filtered",
        ("No sessions match this view",),
        ("a Clear filters", "Clear filters"),
        ("Sessions are loaded", "current search or filters hide them"),
    ),
    (
        "saved_only",
        ("Saved history only",),
        ("R Refresh saved history", "Refresh saved history"),
        ("Live discovery is disabled for this saved database", "Saved records stay readable"),
    ),
)

WAIT_REASON_PHRASES = (
    "Explicit wait for operator approval",
    "Waiting for your approval",
    "Waiting for approval",
    "Needs your response",
    "Needs a response",
    "approval requested",
    "explicit approval request",
    "awaiting approval",
)
WAIT_ACTION_PHRASES = (
    "Respond",
    "Open request",
    "Read the request",
    "Review the request",
    "Open approval request",
    "Review request",
    "Answer request",
    "Open the request",
    "Respond to the recorded approval request",
)
GAP_REASON_PHRASES = (
    "Change reported after last passing test",
    "Edit after last passing test",
    "Reported edit after last passing test",
    "Change reported after last passing check",
    "A recorded check passed before a later reported edit",
    "Recorded check passed before a later reported edit",
    "Passing check predates a late recorded edit",
    "Passing check predates a later recorded edit",
    "passed before later change",
    "passed before a later",
    "later reported edit",
    "late recorded edit",
)
RECOVERY_HOME_PHRASES = (
    "Recovered",
    "recovered attempt",
    "recovered after",
    "Retry check passed after an earlier recorded failure",
    "retry check passed",
    "earlier recorded failure",
    "earlier failed attempt",
    "Review both attempts",
    "passed after an earlier failure",
)
REVISION_PASS_PHRASES = (
    "Check passed for recorded revision",
    "A recorded check passed for the same recorded revision",
    "passed for recorded revision",
)
DETAIL_RECOVERY_PHRASES = (
    "recovered",
    "recovery",
    "retry",
    "attempt",
    "earlier failure",
    "failed attempt",
)
FALLBACK_PHRASES = (
    "No live terminal route was verified",
    "No unique configured native source was verified",
    "No unique live tmux pane was verified",
    "Read the request in saved evidence",
    "Copy the resume text; no live terminal was verified",
    "terminal handoff is unavailable",
    "Open this session in its native terminal",
    "no live terminal was verified",
)
FALLBACK_ACTION_PHRASES = (
    "Read the request",
    "Review saved evidence",
    "Open saved evidence",
    "Inspect saved evidence",
    "Copy resume",
    "Copy reviewed resume",
    "Review request",
    "Open request",
)
VERIFIED_LIVE_CLAIMS = (
    "Verified unique live tmux target",
    "Verified live target",
    "live terminal verified",
    "returns to the live terminal",
)
FALSE_GREEN_PHRASES = (
    "Current worktree",
    "current worktree verified",
    "verifies the current worktree",
    "Approved for merge",
    "Ready to merge",
    "tests passed",
)
ACK_ACTION_LABELS = (
    "Mark reviewed",
    "Mark review acknowledged",
    "Mark review",
    "Acknowledge review",
    "Acknowledge",
)
ACK_CONFIRMATION_PHRASES = (
    "marked reviewed",
    "marked review",
    "acknowledged",
    "no new changes",
    "nothing new",
    "caught up",
    "scope marked",
    "reviewed history",
    "reviewed scope",
    "undo",
)


class JourneyFailure(AssertionError):
    """A meaningful black-box journey assertion failure."""


def require(condition, reason):
    if not condition:
        raise JourneyFailure(reason)


def squash(text):
    return re.sub(r"[^a-z0-9]+", "", text.lower())


def flat(text):
    return re.sub(r"\s+", " ", text).strip()


def screen_has(screen, phrase):
    """Match labels across wrapping while keeping short tokens word-bounded."""
    if not phrase:
        return True
    if " " not in phrase and len(phrase) <= 4:
        pattern = r"(?<![a-z0-9])" + re.escape(phrase.lower()) + r"(?![a-z0-9])"
        return re.search(pattern, flat(screen).lower()) is not None
    return squash(phrase) in squash(screen)


def screen_has_any(screen, phrases):
    return any(screen_has(screen, phrase) for phrase in phrases)


def screen_excerpt(screen, limit=450):
    text = flat(screen)
    if len(text) > limit:
        text = text[:limit] + "…"
    return text


def load_decision_home_corpus():
    main = json.loads(
        (DECISION_HOME_FIXTURES / "adversarial_journeys.json").read_text(encoding="utf-8")
    )
    manifest = json.loads((DECISION_HOME_FIXTURES / "manifest.json").read_text(encoding="utf-8"))
    legacy = json.loads((DECISION_HOME_FIXTURES / "legacy_archive.json").read_text(encoding="utf-8"))
    by_scenario = {journey["scenario"]: journey for journey in main["journeys"]}
    return main, manifest, legacy, by_scenario


def validate_decision_home_corpus(main, manifest, legacy, by_scenario):
    require(main.get("contract_version") == 1, "decision_home main corpus contract version")
    require(manifest.get("contract_version") == 1, "decision_home manifest contract version")
    scenarios = list(main["scenarios"])
    require(len(scenarios) == 11, "decision_home scenario count drifted")
    require(sorted(by_scenario) == sorted(scenarios), "decision_home journeys drifted")
    require(len(manifest["expected_decisions"]) == len(scenarios), "manifest expectations drifted")
    for scenario in ("explicit_wait", "late_edit", "reordered_retry"):
        require(scenario in by_scenario, f"missing decision_home fixture {scenario}")
    probe = legacy["private_canary_probe"]
    require(probe["canary_value"] == PRIVATE_CANARY, "decision_home private canary drifted")
    require(PRIVATE_CANARY not in json.dumps(main, ensure_ascii=True), "canary leaked into corpus")
    return len(scenarios)


def fixture_year_phrases():
    """Use the new decision_home fixtures for expected ordinary-view phrases."""
    _, _, _, journeys = load_decision_home_corpus()
    wait_reason = journeys["explicit_wait"]["decision"]["reason"]
    wait_action = journeys["explicit_wait"]["decision"]["safe_next_action"]
    gap_reason = journeys["late_edit"]["decision"]["reason"]
    gap_action = journeys["late_edit"]["decision"]["safe_next_action"]
    recovery_reason = journeys["reordered_retry"]["decision"]["reason"]
    recovery_action = journeys["reordered_retry"]["decision"]["safe_next_action"]
    return (
        tuple(dict.fromkeys((*WAIT_REASON_PHRASES, wait_reason))),
        tuple(dict.fromkeys((*WAIT_ACTION_PHRASES, wait_action))),
        tuple(dict.fromkeys((*GAP_REASON_PHRASES, gap_reason, gap_action))),
        tuple(dict.fromkeys((*RECOVERY_HOME_PHRASES, recovery_reason, recovery_action))),
    )


(
    WAIT_REASON_PHRASES,
    WAIT_ACTION_PHRASES,
    GAP_REASON_PHRASES,
    RECOVERY_HOME_PHRASES,
) = fixture_year_phrases()


# --------------------------------------------------------------------------
# Pure screen assertion controls (used by scenarios and by --self-check)
# --------------------------------------------------------------------------


def first_visit_state_on(screen):
    # The status line (headline + one recovery action) is the minimum useful
    # first-visit surface; a detail line may be present when space allows.
    for name, headlines, actions, _details in FIRST_VISIT_STATES:
        if screen_has_any(screen, headlines) and screen_has_any(screen, actions):
            return name
    return None


def assert_first_visit_status(screen, label):
    state = first_visit_state_on(screen)
    require(
        state is not None,
        f"{label}: fresh/saved Home lacks a distinct first-visit status with one recovery "
        f"action before setup; visible screen: {screen_excerpt(screen)}",
    )
    return state


def assert_home_surface(screen, label):
    require("Agenturm" in screen, f"{label}: Home screen has no Agenturm brand: {screen_excerpt(screen)}")
    require(
        screen_has(screen, "Home") or screen_has(screen, "Decision home"),
        f"{label}: default launch did not reach the decision-first Home: {screen_excerpt(screen)}",
    )
    require(
        screen_has_any(screen, DECISION_SECTION_LABELS),
        f"{label}: Home lacks decision sections ({', '.join(DECISION_SECTION_LABELS)}): "
        f"{screen_excerpt(screen)}",
    )


def assert_initial_home(screen, label, extra_checks=()):
    try:
        assert_home_surface(screen, label)
    except JourneyFailure as error:
        missing = [name for name, ok in extra_checks if not ok]
        if missing:
            raise JourneyFailure(
                f"{error} | also missing journey evidence: {', '.join(missing)}"
            ) from error
        raise


def is_home_screen(screen, *titles):
    return (
        "Agenturm" in screen
        and screen_has(screen, "Home")
        and screen_has_any(screen, DECISION_SECTION_LABELS)
        and all(screen_has(screen, title) for title in titles)
        and ("›" in screen or screen_has(screen, "Selected task"))
    )


def wait_home(session, description, *titles):
    """Wait for the candidate Home; accept the old baseline surface for fast failures."""

    def ready(text):
        if "Agenturm" not in text or not all(screen_has(text, title) for title in titles):
            return False
        if is_home_screen(text, *titles):
            return True
        # Baseline Agents/command-center surface: let the assertion report the gap
        # rather than timing out before any meaningful failure is produced.
        return not screen_has(text, "Home") and (
            screen_has(text, "command center") or screen_has(text, "Explicit database")
        )

    return session.wait_screen(ready, description)


def assert_wait_lane(screen, label):
    require(
        screen_has(screen, "Needs a response")
        or screen_has(screen, "Needs your response")
        or screen_has(screen, "Waiting for approval"),
        f"{label}: explicit wait is not shown as a waiting/response lane: {screen_excerpt(screen)}",
    )
    require(
        screen_has_any(screen, WAIT_REASON_PHRASES),
        f"{label}: explicit permission wait lacks its plain-language reason "
        f"(missing one of {WAIT_REASON_PHRASES[:5]}…): {screen_excerpt(screen)}",
    )
    require(
        screen_has_any(screen, WAIT_ACTION_PHRASES),
        f"{label}: explicit permission wait lacks a safe response/request action: "
        f"{screen_excerpt(screen)}",
    )


def assert_gap_lane(screen, label):
    require(
        screen_has_any(screen, GAP_REASON_PHRASES),
        f"{label}: finished run with reported edit after last passing test lacks a "
        f"verification-gap reason: {screen_excerpt(screen)}",
    )
    require(
        not screen_has_any(screen, FALSE_GREEN_PHRASES),
        f"{label}: ordinary Home presented a false-green/current-worktree claim: "
        f"{screen_excerpt(screen)}",
    )


def assert_recorded_time(screen, label):
    require(
        re.search(r"(?:\d{4}-\d{2}-\d{2}\s+)?\d{2}:\d{2}:\d{2}", screen),
        f"{label}: ordinary view lacks a recorded clock time: {screen_excerpt(screen)}",
    )


def assert_selected_block(screen, title, owner_terms, label):
    block = selected_block(screen)
    require(
        title in block and screen_has_any(block, owner_terms),
        f"{label}: selected-owner restoration failed; selected block does not identify "
        f"{title!r} with {owner_terms}: {screen_excerpt(block)}",
    )


def selected_block(screen, max_lines=5):
    lines = screen.splitlines()
    chunks = []
    for index, line in enumerate(lines):
        if "›" not in line:
            continue
        block = [line]
        for following in lines[index + 1 : index + 1 + max_lines]:
            if "›" in following or not following.strip():
                break
            if screen_has_any(following, DECISION_SECTION_LABELS):
                break
            block.append(following)
        chunks.append("\n".join(block))
    return "\n".join(chunks)


def while_away_state(screen):
    lines = screen.splitlines()
    snippets = []
    for index, line in enumerate(lines):
        if re.search(r"while\s*away", line, re.I):
            snippets.append(line)
            if index + 1 < len(lines):
                following = lines[index + 1]
                if following.strip() and not re.search(r"while\s*away", following, re.I):
                    snippets.append(following)
            break
    if not snippets:
        return None
    lowered = re.sub(r"\s+", " ", " ".join(snippets).lower())
    # The action hint "Mark reviewed" is not itself an acknowledgment.
    without_action = re.sub(r"mark\s+review(?:ed)?", " ", lowered)
    if re.search(r"\b(?:no|0)\s+(?:new\s+)?(?:wait|change|finish|recover|verification)", without_action):
        return "clear"
    if re.search(r"\b(?:nothing new|caught up|up to date)\b", without_action):
        return "clear"
    reviewed_context = bool(
        re.search(r"\b(?:reviewed|acknowledged|undo)\b", without_action)
    )
    strong_patterns = (
        r"\bnew\s+waits?\b",
        r"\bnew\s+finishes?\b",
        r"\bnew\s+(?:finished|completed|completions?)\b",
        r"\bnew\s+recover(?:y|ies)\b",
        r"\bnew\s+verification\s+gaps?\b",
        r"\bnew\s+changes?\b",
        r"\b[1-9]\d*\s+new\b",
        r"\b[1-9]\d*\s+(?:waiting|pending|approvals?|finished|completed|recoveries|recovery|gaps?)\b",
        r"\b(?:waiting|pending|approvals?)\s*[:·-]?\s*[1-9]\b",
    )
    if any(re.search(pattern, without_action) for pattern in strong_patterns):
        return "positive"
    if reviewed_context:
        return "reviewed"
    count_patterns = (
        r"\b[1-9]\d*\s+changes?\b",
        r"\b[1-9]\d*\s+waits?\b",
        r"\b[1-9]\d*\s+finishes?\b",
        r"\bwaits?\s*[:·-]?\s*[1-9]\b",
        r"\bchanges?\s*[:·-]?\s*[1-9]\b",
        r"\bfinishes?\s*[:·-]?\s*[1-9]\b",
        r"\brecover(?:y|ies)\s*[:·-]?\s*[1-9]\b",
        r"\bverification\s+gaps?\s*[:·-]?\s*[1-9]\b",
    )
    if any(re.search(pattern, without_action) for pattern in count_patterns):
        return "positive"
    return "clear"


def assert_while_away_summary(screen, label):
    require(
        while_away_state(screen) == "positive",
        f"{label}: 'While away' compact change summary did not show new changes since "
        f"the last deliberate acknowledgment: {screen_excerpt(screen)}",
    )


def assert_fallback(detail, label):
    require(
        screen_has_any(detail, FALLBACK_PHRASES),
        f"{label}: return action lacks a meaningful no-live-route fallback explanation: "
        f"{screen_excerpt(detail)}",
    )
    require(
        screen_has_any(detail, FALLBACK_ACTION_PHRASES),
        f"{label}: return fallback offers no safe evidence/copy action: {screen_excerpt(detail)}",
    )
    require(
        not screen_has_any(detail, VERIFIED_LIVE_CLAIMS),
        f"{label}: saved synthetic history falsely claimed a verified live native target: "
        f"{screen_excerpt(detail)}",
    )


def extract_action_key(screen, labels):
    for label in labels:
        for line in screen.splitlines():
            if squash(label) not in squash(line):
                continue
            index = line.lower().find(label.lower())
            if index >= 0:
                prefix = line[:index]
                suffix = line[index + len(label) :]
            else:
                prefix = line
                suffix = ""
            match = re.search(
                r"(?:^|[\s\[\(|])(Enter|Ctrl\+\w|[A-Za-z?])(?:[\]\)])?\s*[·:\-]?\s*$",
                prefix,
            )
            if match:
                return normalize_key(match.group(1))
            match = re.match(
                r"^\s*[·:\-]?\s*(?:[\[\(]?(Enter|Ctrl\+\w|[A-Za-z?])[\]\)]?)", suffix
            )
            if match and (
                match.group(1) == "Enter"
                or len(match.group(1)) == 1
                or match.group(1).startswith("Ctrl+")
            ):
                # Avoid treating the next word's first letter as a key.
                remainder = suffix[match.start(1) + len(match.group(1)) :]
                if remainder == "" or remainder[0].isspace() or remainder[0] in "])·:-":
                    return normalize_key(match.group(1))
    return None


def normalize_key(token):
    value = token.strip()
    if value.lower() == "enter":
        return "\r"
    if value.lower() == "esc":
        return "\x1b"
    if value.lower() == "space":
        return " "
    return value


def ack_confirmed(screen, before):
    if squash(screen) == squash(before):
        return False
    if screen_has_any(screen, ACK_CONFIRMATION_PHRASES):
        return True
    return while_away_state(screen) != "positive"


def ordinary_ref_pairs(screen, refs):
    hits = []
    raw = screen
    compact = flat(screen)
    for label, value in refs:
        if not value or len(value) < 4:
            continue
        if value in raw or value in compact:
            hits.append(label)
    return hits


def assert_ordinary_clean(screen, refs, label):
    try:
        dj.private_free(screen)
    except ValueError as error:
        raise JourneyFailure(f"{label}: {error}") from error
    require(PRIVATE_CANARY not in screen, f"{label}: decision_home private canary visible")
    hits = ordinary_ref_pairs(screen, refs)
    require(
        not hits,
        f"{label}: raw technical reference(s) escaped ordinary view: {', '.join(hits)}",
    )


# --------------------------------------------------------------------------
# Synthetic archives through the normal configured adapter path
# --------------------------------------------------------------------------


def workspace_for(f, project):
    path = f.home / project
    path.mkdir(exist_ok=True)
    return path


def add_home_task(f, title, source, session, project):
    workspace = workspace_for(f, project)
    task = str(
        f.data(
            "task",
            "add",
            "--title",
            title,
            "--workspace",
            str(workspace),
        )["id"]
    )
    f.cli("task", "link", task, "--source-id", source, "--session-id", session)
    return task


def query_observations(f, source, session):
    return json.loads(
        f.cli(
            "query",
            "--harness-id",
            source,
            "--session-id",
            session,
            "--limit",
            "80",
        )
    )["observations"]


def collect_refs(f, sessions, extras=()):
    pairs = []

    def add(label, value):
        if value is None:
            return
        value = str(value)
        if len(value) >= 4 and all(value != existing for _, existing in pairs):
            pairs.append((label, value))

    add("home path", str(f.home.resolve()))
    for label, value in extras:
        add(label, value)
    for source, session, tag in sessions:
        add(f"{tag} source_id", source)
        add(f"{tag} session_id", session)
        for row in query_observations(f, source, session):
            add(f"{tag} event_id", row.get("event_id"))
            identity = row.get("identity") or {}
            for key in ("source_id", "session_id", "worker_id", "turn_id", "operation_id"):
                if key in identity:
                    add(f"{tag} {key}", identity[key])
            observation = row.get("observation") or {}
            for key in ("request_id", "operation_id", "tool_call_id", "event_id"):
                if observation.get(key):
                    add(f"{tag} {key}", observation[key])
    return pairs


def merge_refs(*groups):
    merged = []
    seen = set()
    for group in groups:
        for label, value in group:
            if not value or value in seen:
                continue
            seen.add(value)
            merged.append((label, value))
    return merged


def append_configured_source(f, provider, label, source_id, rows):
    path = f.home / f"{label}.jsonl"
    path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
    plugin = f"example.rust-{provider}-harness"
    binary = f.bin / f"agenturm-{provider}-harness"
    catalog_path = f.home / "catalog.json"
    catalog = json.loads(catalog_path.read_text(encoding="utf-8"))
    if plugin not in {entry["plugin_id"] for entry in catalog["plugins"]}:
        require(binary.is_file(), f"missing adapter binary {binary}")
        catalog["plugins"].append(
            {
                "plugin_id": plugin,
                "adapter": str(binary),
                "protocol": 1,
                "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
            }
        )
        catalog_path.write_text(json.dumps(catalog), encoding="utf-8")
    config_path = f.home / "sources.json"
    config = json.loads(config_path.read_text(encoding="utf-8"))
    config["sources"].append(
        {"plugin_id": plugin, "source_root": str(path), "source_id": source_id}
    )
    config_path.write_text(json.dumps(config), encoding="utf-8")
    return config_path


def build_wait_gap_archive(root, binaries, fixture):
    base = dj.fixed_base(fixture)
    f = Fixture(root, binaries)
    api = workspace_for(f, "payments-api")
    web = workspace_for(f, "payments-web")
    wait_rows = [
        {"type": "session_meta", "payload": {"id": WAIT_SESSION, "cwd": str(api)}},
        {
            "type": "event_msg",
            "timestamp": dj.stamp(base, 10),
            "payload": {"type": "task_started", "turn_id": WAIT_TURN},
        },
        {
            "type": "event_msg",
            "timestamp": dj.stamp(base, 45),
            "payload": {
                "type": "approval_request",
                "turn_id": WAIT_TURN,
                "request_id": WAIT_RAW_REQUEST,
            },
        },
    ]
    gap_rows = [
        {
            "type": "session",
            "id": GAP_SESSION,
            "timestamp": dj.stamp(base, 0),
            "cwd": str(web),
        },
        dj.pi_message(base, 30, GAP_TURN, "user", content=CANARY),
        dj.pi_message(
            base,
            60,
            "gap-check-failed",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        dj.pi_message(
            base,
            90,
            "gap-check-passed",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=0,
            cancelled=False,
        ),
        dj.pi_message(
            base,
            150,
            "gap-edit-later",
            "assistant",
            stopReason="toolUse",
            content=[
                {
                    "type": "toolCall",
                    "id": "gap-edit-call",
                    "name": "edit",
                    "arguments": {
                        "path": "src/checkout.rs",
                        "oldText": "original",
                        "newText": "updated",
                    },
                }
            ],
        ),
        dj.pi_message(base, 170, "gap-completed", "assistant", stopReason="stop", content=[]),
    ]
    config = configured_harnesses(
        f,
        [
            ("codex", "home-wait", dj.GAMMA, wait_rows),
            ("pi", "home-gap", dj.ALPHA, gap_rows),
        ],
    )
    f.cli("collect", "--config", config)
    wait_task = add_home_task(f, "Checkout review", dj.GAMMA, WAIT_SESSION, "payments-api")
    gap_task = add_home_task(f, "Checkout review", dj.ALPHA, GAP_SESSION, "payments-web")
    refs = collect_refs(
        f,
        [(dj.GAMMA, WAIT_SESSION, "wait"), (dj.ALPHA, GAP_SESSION, "gap")],
        extras=[
            ("raw request id", WAIT_RAW_REQUEST),
            ("wait task id", wait_task),
            ("gap task id", gap_task),
            ("gap workspace path", str(web.resolve())),
            ("wait workspace path", str(api.resolve())),
        ],
    )
    return f, {
        "config": Path(config),
        "base": base,
        "refs": refs,
        "wait": {
            "source": dj.GAMMA,
            "session": WAIT_SESSION,
            "turn": WAIT_TURN,
            "task": wait_task,
            "title": "Checkout review",
            "terms": ("payments-api", "Codex", "approval", "Waiting", "Respond", "Read the request"),
        },
        "gap": {
            "source": dj.ALPHA,
            "session": GAP_SESSION,
            "turn": GAP_TURN,
            "task": gap_task,
            "title": "Checkout review",
            "terms": ("payments-web", "Pi", "edit", "reported", "Passing check", "Review needed"),
        },
    }


def build_recovery_archive(root, binaries, fixture):
    base = dj.fixed_base(fixture)
    f = Fixture(root, binaries)
    mobile = workspace_for(f, "payments-mobile")
    rows = [
        {
            "type": "session",
            "id": RECOVERY_SESSION,
            "timestamp": dj.stamp(base, 0),
            "cwd": str(mobile),
        },
        dj.pi_message(base, 20, RECOVERY_TURN, "user", content=CANARY),
        dj.pi_message(
            base,
            50,
            "recovery-check-failed",
            "bashExecution",
            command="cargo test -p billing",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        dj.pi_message(
            base,
            80,
            "recovery-check-passed",
            "bashExecution",
            command="cargo test -p billing",
            exitCode=0,
            cancelled=False,
        ),
        dj.pi_message(base, 100, "recovery-completed", "assistant", stopReason="stop", content=[]),
    ]
    config = configured_harnesses(f, [("pi", "home-recovery", dj.ALPHA, rows)])
    f.cli("collect", "--config", config)
    task = add_home_task(
        f, "Retry settlement job", dj.ALPHA, RECOVERY_SESSION, "payments-mobile"
    )
    refs = collect_refs(
        f,
        [(dj.ALPHA, RECOVERY_SESSION, "recovery")],
        extras=[("recovery task id", task), ("recovery workspace path", str(mobile.resolve()))],
    )
    return f, {
        "refs": refs,
        "title": "Retry settlement job",
        "terms": ("payments-mobile", "Pi", "failed", "passed", "Recovered", "retry", "attempt"),
    }


def build_clean_archive(root, binaries, fixture):
    base = dj.fixed_base(fixture)
    f = Fixture(root, binaries)
    web = workspace_for(f, "payments-web")
    rows = [
        {
            "type": "session",
            "id": CLEAN_SESSION,
            "timestamp": dj.stamp(base, 0),
            "cwd": str(web),
        },
        dj.pi_message(base, 20, CLEAN_TURN, "user", content=CANARY),
        dj.pi_message(
            base,
            60,
            "clean-check-passed",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=0,
            cancelled=False,
        ),
        dj.pi_message(base, 80, "clean-completed", "assistant", stopReason="stop", content=[]),
    ]
    config = configured_harnesses(f, [("pi", "home-clean", dj.ALPHA, rows)])
    f.cli("collect", "--config", config)
    task = add_home_task(f, "Checkout review", dj.ALPHA, CLEAN_SESSION, "payments-web")
    refs = collect_refs(
        f,
        [(dj.ALPHA, CLEAN_SESSION, "clean")],
        extras=[("clean task id", task), ("clean workspace path", str(web.resolve()))],
    )
    return f, {
        "config": Path(config),
        "base": base,
        "refs": refs,
        "title": "Checkout review",
    }


def append_away_arrival(f, info, index):
    if index == 1:
        source, label, session, turn, raw_request = (
            AWAY_SOURCE_1,
            "home-away-1",
            AWAY_SESSION_1,
            AWAY_TURN_1,
            AWAY_RAW_REQUEST_1,
        )
        title = "Late approval request"
    else:
        source, label, session, turn, raw_request = (
            AWAY_SOURCE_2,
            "home-away-2",
            AWAY_SESSION_2,
            AWAY_TURN_2,
            AWAY_RAW_REQUEST_2,
        )
        title = "Second late approval"
    project = "payments-api" if index == 1 else "payments-mobile"
    workspace = workspace_for(f, project)
    rows = [
        {"type": "session_meta", "payload": {"id": session, "cwd": str(workspace)}},
        {
            "type": "event_msg",
            "timestamp": dj.stamp(info["base"], 200 + index * 20),
            "payload": {"type": "task_started", "turn_id": turn},
        },
        {
            "type": "event_msg",
            "timestamp": dj.stamp(info["base"], 225 + index * 20),
            "payload": {
                "type": "approval_request",
                "turn_id": turn,
                "request_id": raw_request,
            },
        },
    ]
    config = append_configured_source(f, "codex", label, source, rows)
    output = f.cli("collect", "--config", str(config))
    require("0 source failures" in output, f"explicit collection reported a source failure: {output}")
    task = add_home_task(f, title, source, session, project)
    info["refs"] = merge_refs(
        info["refs"],
        collect_refs(
            f,
            [(source, session, f"away{index}")],
            extras=[
                (f"raw away {index} request id", raw_request),
                (f"away {index} task id", task),
                (f"away {index} workspace path", str(workspace.resolve())),
            ],
        ),
    )
    return source, session, turn, title


# --------------------------------------------------------------------------
# PTY driver wrapper
# --------------------------------------------------------------------------


@contextmanager
def cockpit_session(fixture, size, *, monochrome=False, evidence_inbox=False, timeout=DEFAULT_TIMEOUT):
    with terminal(
        fixture,
        *size,
        monochrome=monochrome,
        evidence_inbox=evidence_inbox,
    ) as send:

        def raw_wait(present, absent=(), timeout_value=None, soft=False):
            result = send(
                "wait",
                present=list(present),
                absent=list(absent),
                timeout=timeout if timeout_value is None else timeout_value,
                soft=soft,
            )
            if soft and isinstance(result, dict):
                return result.get("text", "") if result.get("matched") else ""
            if isinstance(result, dict):
                return result.get("text", "")
            return result

        class Session:
            def __init__(self):
                self.size = tuple(size)
                self.monochrome = monochrome

            def key(self, value):
                send("key", key=value)
                if value == "\x1b":
                    send("wait", present=[], absent=[], timeout=0.4)

            def resize(self, width, height):
                send("resize", width=width, height=height)
                self.size = (width, height)

            def current_screen(self):
                try:
                    return raw_wait([], timeout_value=0.15, soft=True)
                except Exception as error:
                    raise JourneyFailure(f"PTY driver failed: {error}") from error

            def pump(self, duration=0.2):
                deadline = time.monotonic() + duration
                last = ""
                while time.monotonic() < deadline:
                    last = self.current_screen()
                    dj.private_free(last)
                return last

            def wait_screen(self, predicate, description, timeout_value=None):
                limit = timeout if timeout_value is None else timeout_value
                deadline = time.monotonic() + limit
                last = ""
                while time.monotonic() < deadline:
                    text = self.current_screen()
                    if text:
                        last = text
                        try:
                            dj.private_free(text)
                        except ValueError as error:
                            raise JourneyFailure(f"{description}: {error}") from error
                        if predicate(text):
                            return text
                raise JourneyFailure(
                    f"{description}: expected screen did not appear within {limit:g}s; "
                    f"visible screen: {screen_excerpt(last)}"
                )

            def wait_tokens(self, *present, absent=(), timeout_value=None):
                result = raw_wait(
                    present,
                    absent=absent,
                    timeout_value=timeout if timeout_value is None else timeout_value,
                )
                text = result if isinstance(result, str) else result.get("text", "")
                dj.private_free(text)
                return text

            def quit(self, verify_exit=False):
                send("key", key="q")
                if verify_exit:
                    send("wait-exit")

            def dismiss_setup_if_present(self):
                screen = self.current_screen()
                if screen_has(screen, "Enable local OpenTelemetry tracing"):
                    self.key("\x1b")
                    self.pump(0.2)
                    return True
                return False

        yield Session()


# --------------------------------------------------------------------------
# Scenario helpers
# --------------------------------------------------------------------------





def assert_both_owners_visible(screen, info, label):
    wait = info["wait"]
    gap = info["gap"]
    require(
        screen_has(screen, wait["title"]) and screen_has(screen, gap["title"]),
        f"{label}: same-title owners are not both visible: {screen_excerpt(screen)}",
    )
    require(
        screen_has_any(screen, ("payments-api", "Codex"))
        and screen_has_any(screen, ("payments-web", "Pi")),
        f"{label}: same-title rows are not distinguishable by safe project/runtime context: "
        f"{screen_excerpt(screen)}",
    )


def select_row(session, title, match_terms, description):
    for attempt in range(7):
        screen = session.current_screen()
        block = selected_block(screen)
        if title in block and screen_has_any(block, match_terms):
            return screen
        direction = "\x1b[B" if attempt < 3 else "\x1b[A"
        session.key(direction)
        session.pump(0.2)
    screen = session.current_screen()
    raise JourneyFailure(
        f"{description}: could not select exact owner for {title!r}; "
        f"selected block: {screen_excerpt(selected_block(screen))}"
    )


def resize_roundtrip(session, original_size, title, check_screen, label, refs):
    target = (60, 18) if original_size[0] >= 120 else (120, 30)
    refreshed = []
    for new_size in (target, original_size):
        session.resize(*new_size)
        session.pump(0.25)
        screen = wait_home(
            session,
            f"{label} Home after resize to {new_size[0]}x{new_size[1]}",
            title,
        )
        assert_ordinary_clean(screen, refs, f"{label} after resize to {new_size[0]}x{new_size[1]}")
        check_screen(screen, f"{label} at {new_size[0]}x{new_size[1]}")
        refreshed.append(screen)
    return refreshed


def discover_action_key(session, labels, description):
    screen = session.current_screen()
    key = extract_action_key(screen, labels)
    if key is not None:
        return key, screen, False
    session.key("?")
    session.pump(0.3)
    help_screen = session.current_screen()
    key = extract_action_key(help_screen, labels)
    if key is not None:
        session.key("\x1b")
        session.pump(0.2)
        return key, session.current_screen(), True
    session.key("\x1b")
    session.pump(0.2)
    raise JourneyFailure(
        f"{description}: no discoverable typed action hint/key for {labels[0]!r}; "
        f"visible screen: {screen_excerpt(screen)}"
    )


def harness_setting_files(root):
    hits = []
    for base_name in (".config", ".local/state", ".local/share"):
        base = root / base_name
        if not base.exists():
            continue
        for path in base.rglob("*"):
            if not path.is_file():
                continue
            if "sqlite" in path.name or ".db" in path.name:
                continue
            if path.suffix.lower() not in {
                "",
                ".json",
                ".toml",
                ".yaml",
                ".yml",
                ".conf",
                ".ini",
                ".cfg",
                ".txt",
            }:
                continue
            if path.stat().st_size > 512 * 1024:
                continue
            try:
                text = path.read_text(encoding="utf-8", errors="ignore").lower()
            except OSError:
                continue
            if any(token in text for token in ("opentelemetry", "tracing", "harness", "otlp")):
                hits.append(str(path.relative_to(root)))
    return sorted(hits)


# --------------------------------------------------------------------------
# Scenarios
# --------------------------------------------------------------------------


def scenario_first_launch(root, binaries, fixture, size, monochrome, timeout):
    failures = []
    label = f"first_launch {size[0]}x{size[1]}{' mono' if monochrome else ''}"
    fresh_root = root / "fresh"
    fresh_root.mkdir()
    fresh = Fixture(fresh_root, binaries)
    try:
        with terminal(fresh, *size, monochrome=monochrome, live=True) as send:
            deadline = time.monotonic() + timeout
            last = ""
            first_screen = None
            while time.monotonic() < deadline:
                result = send(
                    "wait", present=[], absent=[], timeout=0.15, soft=True
                )
                text = result.get("text", "") if isinstance(result, dict) else result
                if text:
                    last = text
                    dj.private_free(text)
                    if "Agenturm" in text and (
                        first_visit_state_on(text) is not None
                        or screen_has_any(
                            text,
                            (
                                "command center",
                                "Enable local OpenTelemetry tracing",
                            ),
                        )
                    ):
                        first_screen = text
                        break
            require(
                first_screen is not None,
                f"{label} fresh: no useful first frame appeared; last screen: "
                f"{screen_excerpt(last)}",
            )
            fresh_problems = []
            state = None
            try:
                state = assert_first_visit_status(first_screen, f"{label} fresh")
            except JourneyFailure as error:
                fresh_problems.append(str(error))
            if screen_has(first_screen, "Enable local OpenTelemetry tracing"):
                fresh_problems.append(
                    f"{label} fresh: blocking telemetry setup wall appeared before useful "
                    f"status: {screen_excerpt(first_screen)}"
                )
            require(not fresh_problems, " | ".join(fresh_problems))
            assert_ordinary_clean(
                first_screen,
                [("home path", str(fresh_root.resolve()))],
                f"{label} fresh",
            )
            settle_deadline = time.monotonic() + 0.4
            latest = first_screen
            while time.monotonic() < settle_deadline:
                result = send("wait", present=[], absent=[], timeout=0.15, soft=True)
                latest = result.get("text", "") if isinstance(result, dict) else result
                if screen_has(latest, "Enable local OpenTelemetry tracing"):
                    break
            if screen_has(latest, "Enable local OpenTelemetry tracing") or screen_has(
                first_screen, "Enable local OpenTelemetry tracing"
            ):
                send("key", key="\x1b")  # Later, no preference write.
                dismiss_deadline = time.monotonic() + 1.0
                while time.monotonic() < dismiss_deadline:
                    after = send("wait", present=[], absent=[], timeout=0.15, soft=True)
                    after_text = after.get("text", "") if isinstance(after, dict) else after
                    if "Enable local OpenTelemetry tracing" not in after_text:
                        break
                require(
                    first_visit_state_on(after_text) is not None,
                    f"{label} fresh: dismissing optional setup lost the useful first-visit status",
                )
            send("key", key="q")
            if size == (80, 24) and not monochrome:
                send("wait-exit")
            writes = harness_setting_files(fresh_root)
            require(
                not writes,
                f"{label} fresh: first launch wrote harness settings without consent: {writes}",
            )
            summary = f"first-visit status {state}; no consent write"
    except Exception as error:
        failures.append(f"fresh: {error}")

    saved_root = root / "saved"
    saved_root.mkdir()
    saved_f, saved_info = build_clean_archive(saved_root, binaries, fixture)
    try:
        with cockpit_session(
            saved_f, size, monochrome=monochrome, timeout=timeout
        ) as session:
            screen = session.wait_screen(
                lambda text: "Agenturm" in text
                and screen_has(text, "Checkout review")
                and (
                    first_visit_state_on(text) is not None
                    or is_home_screen(text, "Checkout review")
                    or (
                        not screen_has(text, "Home")
                        and (
                            screen_has(text, "command center")
                            or screen_has(text, "Explicit database")
                        )
                    )
                ),
                f"{label} saved-only first frame",
            )
            state = assert_first_visit_status(screen, f"{label} saved_only")
            require(
                screen_has(screen, "Checkout review"),
                f"{label} saved_only: saved content is hidden behind first-visit setup: "
                f"{screen_excerpt(screen)}",
            )
            assert_ordinary_clean(screen, saved_info["refs"], f"{label} saved_only")
            session.dismiss_setup_if_present()
            session.quit(verify_exit=(size == (80, 24) and not monochrome))
            writes = harness_setting_files(saved_root)
            require(
                not writes,
                f"{label} saved_only: saved launch wrote harness settings without consent: {writes}",
            )
            saved_summary = f"saved-only status {state}; saved rows visible"
    except Exception as error:
        failures.append(f"saved_only: {error}")

    require(not failures, f"{label}: " + " | ".join(failures))
    return f"fresh launch ({summary}); explicit saved database ({saved_summary})"


def scenario_wait(root, binaries, fixture, size, monochrome, timeout):
    label = f"wait {size[0]}x{size[1]}{' mono' if monochrome else ''}"
    f, info = build_wait_gap_archive(root, binaries, fixture)
    refs = info["refs"]
    with cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
        screen = wait_home(session, f"{label}: initial Home", "Checkout review")
        assert_initial_home(
            screen,
            label,
            (
                (
                    "explicit wait lane/reason/action",
                    screen_has(screen, "Needs a response")
                    and screen_has_any(screen, WAIT_REASON_PHRASES)
                    and screen_has_any(screen, WAIT_ACTION_PHRASES),
                ),
                ("verification-gap reason", screen_has_any(screen, GAP_REASON_PHRASES)),
                (
                    "same-title project/runtime context",
                    screen_has_any(screen, ("payments-api", "Codex"))
                    and screen_has_any(screen, ("payments-web", "Pi")),
                ),
            ),
        )
        assert_ordinary_clean(screen, refs, label)
        assert_both_owners_visible(screen, info, label)
        assert_wait_lane(screen, label)
        assert_gap_lane(screen, label)
        require(
            not screen_has_any(screen, FALSE_GREEN_PHRASES),
            f"{label}: wait/gap Home made a false-green claim: {screen_excerpt(screen)}",
        )
        if size[0] >= 120:
            assert_recorded_time(screen, label)

        def check_resized(text, where):
            assert_home_surface(text, where)
            assert_both_owners_visible(text, info, where)
            assert_wait_lane(text, where)
            assert_gap_lane(text, where)

        resize_roundtrip(session, size, "Checkout review", check_resized, label, refs)
        session.quit(verify_exit=(size == (80, 24) and not monochrome))
    return (
        "explicit permission wait and finished run with reported edit after last passing "
        "test stay separate; same-title context visible; resize preserves both"
    )


def scenario_verification_gap(root, binaries, fixture, size, monochrome, timeout):
    label = f"verification_gap {size[0]}x{size[1]}{' mono' if monochrome else ''}"
    f, info = build_wait_gap_archive(root, binaries, fixture)
    refs = info["refs"]
    gap = info["gap"]
    with cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
        screen = wait_home(session, f"{label}: initial Home", "Checkout review")
        assert_initial_home(
            screen,
            label,
            (
                ("verification-gap reason", screen_has_any(screen, GAP_REASON_PHRASES)),
                ("explicit wait lane", screen_has(screen, "Needs a response")),
            ),
        )
        assert_ordinary_clean(screen, refs, label)
        assert_gap_lane(screen, label)

        screen = select_row(
            session,
            gap["title"],
            gap["terms"],
            f"{label}: select verification-gap owner",
        )
        assert_selected_block(screen, gap["title"], gap["terms"], label)
        assert_ordinary_clean(screen, refs, label)

        def check_selected(text, where):
            assert_home_surface(text, where)
            assert_selected_block(text, gap["title"], gap["terms"], where)

        resize_roundtrip(session, size, gap["title"], check_selected, label, refs)

        before_detail = session.current_screen()
        session.key("\r")
        detail = session.wait_screen(
            lambda text: squash(text) != squash(before_detail)
            and "Checkout review" in text
            and screen_has_any(text, GAP_REASON_PHRASES)
            and screen_has_any(text, ("failed",))
            and screen_has_any(text, ("passed",))
            and screen_has_any(text, ("reported", "edit", "change")),
            f"{label}: verification-gap detail",
        )
        assert_ordinary_clean(detail, refs, f"{label} detail")
        require(
            not screen_has_any(detail, FALSE_GREEN_PHRASES),
            f"{label} detail: verification gap promoted to a false-green/current-worktree "
            f"claim: {screen_excerpt(detail)}",
        )
        require(
            screen_has_any(
                detail,
                (
                    "reported",
                    "unverified",
                    "not a confirmed write",
                    "write unverified",
                    "reported edit",
                    "reported change",
                    "does not verify the current",
                ),
            ),
            f"{label} detail: later reported change is not marked reported/unverified: "
            f"{screen_excerpt(detail)}",
        )
        assert_recorded_time(detail, f"{label} detail")

        session.key("#")
        references = session.wait_screen(
            lambda text: screen_has_any(text, ("References", "Technical references"))
            and (gap["session"] in text or gap["turn"] in text or "Session" in text),
            f"{label}: references",
        )
        require(
            gap["session"] in references or gap["turn"] in references,
            f"{label}: technical references did not expose exact session/turn provenance: "
            f"{screen_excerpt(references)}",
        )
        session.key("\x1b")
        session.wait_screen(
            lambda text: "Checkout review" in text
            and screen_has_any(text, GAP_REASON_PHRASES)
            and gap["session"] not in text
            and gap["turn"] not in text,
            f"{label}: detail after closing references",
        )
        session.key("\x1b")
        restored = wait_home(
            session, f"{label}: Home after Esc from detail", "Checkout review"
        )
        assert_home_surface(restored, f"{label} restored")
        assert_selected_block(restored, gap["title"], gap["terms"], f"{label} restored")
        assert_ordinary_clean(restored, refs, f"{label} restored")
        session.quit(verify_exit=(size == (80, 24) and not monochrome))
    return (
        "Home shows the reported-edit verification gap without a false green; one Enter "
        "opens chronology, # exposes raw provenance only behind the receipt, Esc/resize "
        "restore the exact gap owner"
    )


def scenario_recovery(root, binaries, fixture, size, monochrome, timeout):
    label = f"recovery {size[0]}x{size[1]}{' mono' if monochrome else ''}"
    f, info = build_recovery_archive(root, binaries, fixture)
    refs = info["refs"]
    with cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
        screen = wait_home(session, f"{label}: initial Home", "Retry settlement job")
        assert_initial_home(
            screen,
            label,
            (
                (
                    "recovered/recorded-pass wording",
                    screen_has_any(screen, RECOVERY_HOME_PHRASES)
                    or screen_has_any(screen, REVISION_PASS_PHRASES),
                ),
            ),
        )
        assert_ordinary_clean(screen, refs, label)
        require(
            screen_has_any(screen, RECOVERY_HOME_PHRASES)
            or screen_has_any(screen, REVISION_PASS_PHRASES),
            f"{label}: recovered run is not shown as recovered/recorded pass: "
            f"{screen_excerpt(screen)}",
        )
        require(
            not screen_has_any(screen, FALSE_GREEN_PHRASES),
            f"{label}: recovered run made a false-green/current-worktree claim: "
            f"{screen_excerpt(screen)}",
        )
        assert_selected_block(screen, info["title"], info["terms"], label)

        def check_selected(text, where):
            assert_home_surface(text, where)
            assert_selected_block(text, info["title"], info["terms"], where)

        resize_roundtrip(session, size, info["title"], check_selected, label, refs)

        before_detail = session.current_screen()
        session.key("\r")
        detail = session.wait_screen(
            lambda text: squash(text) != squash(before_detail)
            and "Retry settlement job" in text
            and screen_has_any(text, ("failed", "failure"))
            and screen_has_any(text, ("passed", "succeeded"))
            and screen_has_any(text, DETAIL_RECOVERY_PHRASES),
            f"{label}: recovery detail",
        )
        assert_ordinary_clean(detail, refs, f"{label} detail")
        require(
            not screen_has_any(detail, FALSE_GREEN_PHRASES),
            f"{label} detail: recovery made a false-green/current-worktree claim: "
            f"{screen_excerpt(detail)}",
        )
        assert_recorded_time(detail, f"{label} detail")
        session.key("\x1b")
        restored = wait_home(
            session, f"{label}: Home after Esc from recovery detail", "Retry settlement job"
        )
        assert_home_surface(restored, f"{label} restored")
        assert_selected_block(restored, info["title"], info["terms"], f"{label} restored")
        assert_ordinary_clean(restored, refs, f"{label} restored")
        session.quit(verify_exit=(size == (80, 24) and not monochrome))
    return (
        "failed attempt followed by passing retry stays grouped as recovered evidence; "
        "detail shows both attempts; Esc/resize restore the owner"
    )


def scenario_return_fallback(root, binaries, fixture, size, monochrome, timeout):
    label = f"return_fallback {size[0]}x{size[1]}{' mono' if monochrome else ''}"
    f, info = build_wait_gap_archive(root, binaries, fixture)
    refs = info["refs"]
    wait = info["wait"]
    before_observations = len(query_observations(f, wait["source"], wait["session"]))
    with cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
        screen = wait_home(session, f"{label}: initial Home", "Checkout review")
        assert_initial_home(
            screen,
            label,
            (
                (
                    "explicit wait lane/reason/action",
                    screen_has(screen, "Needs a response")
                    and screen_has_any(screen, WAIT_REASON_PHRASES)
                    and screen_has_any(screen, WAIT_ACTION_PHRASES),
                ),
            ),
        )
        assert_ordinary_clean(screen, refs, label)
        assert_wait_lane(screen, label)
        screen = select_row(session, wait["title"], wait["terms"], f"{label}: select wait owner")
        assert_selected_block(screen, wait["title"], wait["terms"], label)
        assert_ordinary_clean(screen, refs, label)

        before_detail = session.current_screen()
        session.key("\r")
        detail = session.wait_screen(
            lambda text: squash(text) != squash(before_detail)
            and "Checkout review" in text
            and screen_has_any(text, WAIT_REASON_PHRASES + ("approval", "request"))
            and screen_has_any(text, FALLBACK_PHRASES),
            f"{label}: wait decision/return fallback",
        )
        assert_ordinary_clean(detail, refs, f"{label} detail")
        assert_fallback(detail, f"{label} detail")
        require(
            screen_has_any(detail, ("Recorded", "Evidence", "Next action", "Next step", "Request")),
            f"{label} detail: fallback lacks recorded evidence/next context: "
            f"{screen_excerpt(detail)}",
        )
        assert_recorded_time(detail, f"{label} detail")
        session.key("\x1b")
        restored = wait_home(
            session, f"{label}: Home after Esc from wait detail", "Checkout review"
        )
        assert_home_surface(restored, f"{label} restored")
        assert_selected_block(restored, wait["title"], wait["terms"], f"{label} restored")
        assert_ordinary_clean(restored, refs, f"{label} restored")

        def check_selected(text, where):
            assert_home_surface(text, where)
            assert_selected_block(text, wait["title"], wait["terms"], where)

        resize_roundtrip(session, size, wait["title"], check_selected, label, refs)
        session.quit(verify_exit=(size == (80, 24) and not monochrome))
    after_observations = len(query_observations(f, wait["source"], wait["session"]))
    require(
        before_observations == after_observations,
        f"{label}: return fallback opened or mutated synthetic evidence (observations changed)",
    )
    require(
        "session-home-wait" in f.cli("attention", "status"),
        f"{label}: return fallback changed underlying pending-request state",
    )
    dj.assert_grants_empty(f)
    return (
        "waiting owner without a verified live route shows explicit saved-evidence/copy "
        "fallback, keeps control and underlying state unchanged, and Esc/resize restore selection"
    )


def away_first_visit(f, info, size, monochrome, timeout, label):
    refs = info["refs"]
    with cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
        screen = wait_home(session, f"{label}: first-visit Home", "Checkout review")
        assert_initial_home(
            screen,
            f"{label} first visit",
            (
                (
                    "no fabricated first-visit backlog",
                    while_away_state(screen) != "positive",
                ),
            ),
        )
        assert_ordinary_clean(screen, refs, f"{label} first visit")
        require(
            while_away_state(screen) != "positive",
            f"{label}: first visit fabricated changes-since-last-visit: {screen_excerpt(screen)}",
        )
        session.quit(verify_exit=(size == (80, 24) and not monochrome))


def away_arrival_summary(session, away_title, size, label, refs):
    screen = wait_home(session, f"{label}: arrival Home", away_title)
    assert_initial_home(
        screen,
        f"{label} arrival",
        (
            ("While away change summary", while_away_state(screen) == "positive"),
            ("new after-collection task", screen_has(screen, away_title)),
        ),
    )
    assert_ordinary_clean(screen, refs, f"{label} arrival")
    assert_while_away_summary(screen, f"{label} arrival")
    require(
        screen_has(screen, away_title),
        f"{label}: new pending request after collection is missing from Home: "
        f"{screen_excerpt(screen)}",
    )

    def check_summary(text, where):
        assert_home_surface(text, where)
        assert_while_away_summary(text, where)

    resize_roundtrip(session, size, away_title, check_summary, label, refs)
    return session.current_screen()


def away_drill_down(session, home_screen, label, refs):
    key, screen, _ = discover_action_key(
        session,
        ("View changes", "Open changes", "Review changes", "While away", "Changes"),
        f"{label}: while-away drill-down",
    )
    before_drill = screen
    session.key(key)
    drill = session.wait_screen(
        lambda text: squash(text) != squash(before_drill)
        and screen_has_any(
            text,
            (
                "New waits",
                "New wait",
                "Waiting requests",
                "Waiting request",
                "New finishes",
                "Recoveries",
                "Verification gaps",
                "Changes since",
            ),
        ),
        f"{label}: while-away drill-down screen",
    )
    assert_ordinary_clean(drill, refs, f"{label} drill-down")
    session.key("\x1b")
    session.pump(0.2)
    return drill


def scenario_while_away(root, binaries, fixture, size, monochrome, timeout):
    label = f"while_away {size[0]}x{size[1]}{' mono' if monochrome else ''}"
    f, info = build_clean_archive(root, binaries, fixture)
    away_first_visit(f, info, size, monochrome, timeout, label)
    _, away_session_1, _, away_title_1 = append_away_arrival(f, info, 1)
    refs = info["refs"]

    # Arrival: compact while-away summary with drill-down; opening Home never clears it.
    with cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
        screen = away_arrival_summary(session, away_title_1, size, label, refs)
        away_drill_down(session, screen, label, refs)
        session.quit()

    with cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
        screen = wait_home(
            session, f"{label}: reopen Home after unacknowledged view", away_title_1
        )
        assert_home_surface(screen, f"{label} reopen")
        assert_ordinary_clean(screen, refs, f"{label} reopen")
        assert_while_away_summary(screen, f"{label} reopen after viewing without ack")
        session.quit(verify_exit=(size == (80, 24) and not monochrome))
    dj.assert_grants_empty(f)
    return (
        "first visit fabricates no backlog; new arrival shows While away summary with "
        "drill-down; opening Home and reopening without acknowledgment never clear it"
    )


def scenario_acknowledgment(root, binaries, fixture, size, monochrome, timeout):
    label = f"acknowledgment {size[0]}x{size[1]}{' mono' if monochrome else ''}"
    f, info = build_clean_archive(root, binaries, fixture)
    away_first_visit(f, info, size, monochrome, timeout, label)
    _, away_session_1, _, away_title_1 = append_away_arrival(f, info, 1)
    refs = info["refs"]

    with cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
        away_arrival_summary(session, away_title_1, size, label, refs)
        ack_key, ack_screen, _ = discover_action_key(
            session, ACK_ACTION_LABELS, f"{label}: Mark reviewed action"
        )
        before_ack = ack_screen
        session.key(ack_key)
        deadline = time.monotonic() + min(timeout, 3.0)
        confirmed = False
        last = ""
        while time.monotonic() < deadline:
            last = session.current_screen()
            dj.private_free(last)
            if ack_confirmed(last, before_ack):
                confirmed = True
                break
            if (
                squash(last) != squash(before_ack)
                and (
                    screen_has_any(
                        last,
                        (
                            "confirm",
                            "Press Enter",
                            "Enter to confirm",
                            "mark reviewed scope",
                            "acknowledge scope",
                            "reviewed scope",
                        ),
                    )
                    or ("Enter" in last and "Esc" in last)
                )
                and not ack_confirmed(last, before_ack)
            ):
                session.key("\r")
            session.pump(0.15)
        require(
            confirmed,
            f"{label}: deliberate acknowledgment did not confirm or clear the displayed "
            f"scope: {screen_excerpt(last)}",
        )
        assert_ordinary_clean(last, refs, f"{label} acknowledged")
        session.quit(verify_exit=(size == (80, 24) and not monochrome))

    # Restart after ack: reviewed scope is persistent, underlying request stays pending.
    with cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
        screen = wait_home(
            session, f"{label}: restart after acknowledgment", away_title_1
        )
        assert_home_surface(screen, f"{label} restarted")
        assert_ordinary_clean(screen, refs, f"{label} restarted")
        require(
            screen_has(screen, away_title_1),
            f"{label}: acknowledged pending request vanished instead of staying an "
            f"unresolved incident: {screen_excerpt(screen)}",
        )
        require(
            while_away_state(screen) != "positive",
            f"{label}: restart after acknowledgment still reported the reviewed change as "
            f"new: {screen_excerpt(screen)}",
        )
        session.quit(verify_exit=(size == (80, 24) and not monochrome))

    attention = f.cli("attention", "status")
    require(
        away_session_1 in attention or "codex_approval_request" in attention,
        f"{label}: acknowledgment altered underlying pending request state: {attention[:300]}",
    )
    dj.assert_grants_empty(f)

    _, away_session_2, _, away_title_2 = append_away_arrival(f, info, 2)
    refs = info["refs"]

    # New arrival after ack must appear again; prior ack never suppresses new incidents.
    with cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
        screen = wait_home(session, f"{label}: Home after second arrival", away_title_2)
        assert_home_surface(screen, f"{label} second arrival")
        assert_ordinary_clean(screen, refs, f"{label} second arrival")
        assert_while_away_summary(screen, f"{label} second arrival")
        require(
            screen_has(screen, away_title_2),
            f"{label}: new incident after acknowledgment was suppressed from Home: "
            f"{screen_excerpt(screen)}",
        )
        session.quit()
    dj.assert_grants_empty(f)
    return (
        "Mark reviewed advances only the displayed scope after deliberate action; ack "
        "persists across restart without resolving the pending request; a later arrival "
        "reappears"
    )


STORIES = [
    ("first_launch", scenario_first_launch),
    ("wait", scenario_wait),
    ("verification_gap", scenario_verification_gap),
    ("recovery", scenario_recovery),
    ("acknowledgment", scenario_acknowledgment),
    ("return_fallback", scenario_return_fallback),
    ("while_away", scenario_while_away),
]


# --------------------------------------------------------------------------
# Control arm (unchanged ER-12 baseline expectations on existing paths)
# --------------------------------------------------------------------------


def control_legacy_agents(root, binaries, fixture, size, monochrome, timeout):
    label = f"control legacy_agents {size[0]}x{size[1]}{' mono' if monochrome else ''}"
    f, turn = dj.build_review_archive(root, binaries, fixture)
    refs = collect_refs(
        f,
        [(dj.ALPHA, dj.REVIEW_SESSION, "review")],
        extras=[("review turn", turn)],
    )
    with cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
        screen = session.wait_screen(
            lambda text: "Agenturm" in text
            and screen_has_any(text, ("command center",))
            and screen_has(text, "Checkout review"),
            f"{label}: default Agents",
        )
        assert_ordinary_clean(screen, refs, label)
        require(screen_has(screen, "Checkout review"), f"{label}: task row missing")
        session.key("N")
        failures = session.wait_screen(
            lambda text: screen_has(text, "Recorded failures")
            and screen_has(text, "Checkout review · Pi")
            and screen_has(text, "Check failed"),
            f"{label}: Recorded failures",
        )
        assert_ordinary_clean(failures, refs, f"{label} failures")
        session.key("\x1b")
        session.wait_screen(
            lambda text: screen_has_any(text, ("command center",))
            and screen_has(text, "Checkout review"),
            f"{label}: back to Agents",
        )
        session.key("\x12")
        review = session.wait_screen(
            lambda text: screen_has(text, "Review")
            and screen_has(text, "Check  test · failed")
            and screen_has(text, "Check  test · passed")
            and screen_has(text, "File change  1 reported target"),
            f"{label}: Review chronology",
        )
        assert_ordinary_clean(review, refs, f"{label} review")
        session.key("1")
        session.wait_screen(
            lambda text: screen_has_any(text, ("command center",))
            and screen_has(text, "Checkout review"),
            f"{label}: back after review",
        )
        session.quit(verify_exit=(size == (80, 24) and not monochrome))
    return "default Agents failures/review chronology baseline unchanged"


def control_legacy_inbox(root, binaries, fixture, size, monochrome, timeout):
    label = f"control legacy_opt_in_inbox {size[0]}x{size[1]}{' mono' if monochrome else ''}"
    f = dj.build_same_title_archive(root, binaries, fixture)
    refs = collect_refs(
        f,
        [
            (dj.ALPHA, dj.SHARED_SESSION, "same-alpha"),
            (dj.BETA, dj.SHARED_SESSION, "same-beta"),
            (dj.GAMMA, dj.SHARED_SESSION, "same-gamma"),
        ],
    )
    with cockpit_session(
        f, size, monochrome=monochrome, evidence_inbox=True, timeout=timeout
    ) as session:
        screen = session.wait_screen(
            lambda text: "Agenturm · Review" in text
            and screen_has(text, "Needs you")
            and screen_has(text, "Review")
            and screen_has(text, "Checkout review"),
            f"{label}: opt-in inbox",
        )
        require(
            not screen_has(screen, "Queue ·"),
            f"{label}: old evidence queue layout returned: {screen_excerpt(screen)}",
        )
        assert_ordinary_clean(screen, refs, label)
        session.key("2")
        review = session.wait_screen(
            lambda text: "Agenturm · Review" in text
            and screen_has(text, "Checkout review")
            and screen_has(text, "Release notes")
            and screen_has(text, "Review"),
            f"{label}: Review filter",
        )
        assert_ordinary_clean(review, refs, f"{label} review filter")
        session.key("\r")
        detail = session.wait_screen(
            lambda text: screen_has(text, "Run detail · Review")
            and screen_has(text, "Next action")
            and screen_has(text, "Review the work"),
            f"{label}: run detail",
        )
        assert_ordinary_clean(detail, refs, f"{label} run detail")
        session.key("\x1b")
        session.wait_screen(
            lambda text: "Agenturm · Review" in text and screen_has(text, "Runs ·"),
            f"{label}: back to Review",
        )
        session.key("\x1b")
        session.wait_screen(
            lambda text: screen_has(text, "Checkout review")
            and not screen_has(text, "Agenturm · Review"),
            f"{label}: back to Agents",
        )
        session.quit(verify_exit=(size == (80, 24) and not monochrome))
    return "opt-in ER-12 evidence inbox baseline unchanged"


CONTROL_ARMS = [
    ("legacy_agents", control_legacy_agents),
    ("legacy_opt_in_inbox", control_legacy_inbox),
]


# --------------------------------------------------------------------------
# Self-check, reporting and CLI
# --------------------------------------------------------------------------


def self_check():
    fixture = dj.load_fixture()
    wrong = dj.validate_fixture_corpus(fixture)
    failing = dj.run_failing_controls(fixture)
    require(wrong > 0 and failing > 0, "decision_journeys fixture controls did not run")
    main, manifest, legacy, journeys = load_decision_home_corpus()
    scenario_count = validate_decision_home_corpus(main, manifest, legacy, journeys)
    require(PRIVATE_CANARY in json.dumps(legacy["private_canary_probe"]), "canary probe missing")

    good_home = (
        " Agenturm Home  ·  v0.3.32\n"
        " Needs a response · 1\n"
        " › Checkout review · payments-api · Codex\n"
        "   Waiting for your approval             Enter Read the request\n"
        " Ready for review · 1\n"
        "   Checkout review · payments-web · Pi\n"
        "   A recorded check passed before a later reported edit.\n"
        "   Enter Review changes          2026-12-30 09:03:10\n"
        " While away · 1 new wait · Enter View changes\n"
        " Mark reviewed [y]  ? help  q quit\n"
    )
    baseline_home = (
        " Agenturm command center · v0.3.32\n"
        " Tasks · Pi\n"
        " › Checkout review · payments-web Pi Ready 8h ago\n"
        " N Recorded failures  Enter inspect  / search  ? help\n"
    )
    assert_home_surface(good_home, "self-check good")
    assert_wait_lane(good_home, "self-check good")
    assert_gap_lane(good_home, "self-check good")
    require(
        not screen_has_any(baseline_home, WAIT_REASON_PHRASES),
        "baseline control accidentally carries explicit wait wording",
    )
    require(
        not screen_has_any(baseline_home, GAP_REASON_PHRASES),
        "baseline control accidentally carries verification-gap wording",
    )
    assert_selected_block(good_home, "Checkout review", ("payments-api", "Codex"), "self-check select")
    try:
        assert_selected_block(good_home, "Checkout review", ("payments-web", "Pi"), "self-check")
    except JourneyFailure:
        pass
    else:
        raise ValueError("self-check selected wait row as the gap owner")
    for bad, label in (
        (baseline_home, "baseline Agents"),
        ("Agenturm Home\nWorking · 1\nCheckout review\n", "missing sections/wait phrase"),
    ):
        try:
            assert_home_surface(bad, label)
            assert_wait_lane(bad, label)
            assert_gap_lane(bad, label)
        except JourneyFailure:
            pass
        else:
            raise ValueError(f"self-check accepted invalid Home control: {label}")
    good_recovery = (
        " Agenturm Home\n Ready for review · 1\n › Retry settlement job\n"
        "   Check passed for recorded revision\n A recorded check passed for the same recorded revision.\n"
    )
    require(
        screen_has_any(good_recovery, RECOVERY_HOME_PHRASES)
        or screen_has_any(good_recovery, REVISION_PASS_PHRASES),
        "recovery positive control failed",
    )
    require(
        not (
            screen_has_any(baseline_home, RECOVERY_HOME_PHRASES)
            or screen_has_any(baseline_home, REVISION_PASS_PHRASES)
        ),
        "recovery baseline control unexpectedly matched",
    )

    good_first = (
        " Agenturm Home · v0.3.32\n"
        " Session history unavailable  R Retry\n"
        " The session history could not be read. Retry the read; diagnostics stay separate.\n"
    )
    bad_first = (
        " Agenturm command center · v0.3.32\n"
        " Session history unavailable   R r\n"
        " ┌ Local tracing ─────────────────────────────┐\n"
        " │ Enable local OpenTelemetry tracing?        │\n"
        " └────────────────────────────────────────────┘\n"
    )
    require(first_visit_state_on(good_first) == "unavailable", "first-visit positive control failed")
    require(first_visit_state_on(bad_first) is None, "first-visit baseline modal control accepted")
    require(extract_action_key(good_home, ACK_ACTION_LABELS) == "y", "Mark reviewed hint parse failed")
    require(
        extract_action_key(" Mark reviewed (m)\n", ACK_ACTION_LABELS) == "m",
        "trailing key parse failed",
    )
    require(while_away_state(good_home) == "positive", "while-away summary control failed")
    require(
        while_away_state("Agenturm Home\nWhile away · No new changes\n") == "clear",
        "clear while-away state misparsed",
    )
    require(
        while_away_state("Agenturm Home\nWhile away · Reviewed 1 change · Undo\n") == "reviewed",
        "reviewed while-away history was misread as pending",
    )
    require(
        while_away_state(
            "Agenturm Home\nWhile away · 1 reviewed · 1 new wait\n"
        ) == "positive",
        "new arrival after reviewed history was hidden",
    )
    require(
        while_away_state("Agenturm Home\nWhile away · Mark reviewed [y]\n") == "clear",
        "acknowledgment action hint was misread as a previous acknowledgment",
    )
    cleared = " Agenturm Home\n Checkout review\n Mark reviewed [y]\n"
    require(ack_confirmed(cleared, good_home), "ack confirmation control rejected")
    require(not ack_confirmed(good_home, good_home), "ack confirmation accepted unchanged screen")

    detail = good_home + (
        "\n Checkout review\n"
        " Failed check recorded; passing check preceded a later reported edit.\n"
        " Edit reported · write unverified\n"
        " Mark reviewed [y]\n"
    )
    require(screen_has_any(detail, GAP_REASON_PHRASES), "gap detail control failed")

    fallback = (
        " Checkout review\n Approval request · Waiting for approval\n"
        " Next action  Read the request\n"
        " No live terminal route was verified. Read the request in saved evidence before responding.\n"
    )
    assert_fallback(fallback, "self-check fallback")
    try:
        assert_fallback(
            fallback + " Verified unique live tmux target.\n", "self-check live claim"
        )
    except JourneyFailure:
        pass
    else:
        raise ValueError("self-check accepted a false live-target claim")

    refs = [("session id", "session-secret-4e9a"), ("request id", "c" * 64)]
    assert_ordinary_clean(" Agenturm Home\n Checkout review\n", refs, "self-check clean")
    for leaked, kind in (
        (" Agenturm Home\n session-secret-4e9a\n", "raw session leak"),
        (f" Agenturm Home\n {CANARY}\n", "canary leak"),
        (f" Agenturm Home\n {PRIVATE_CANARY}\n", "private canary leak"),
    ):
        try:
            assert_ordinary_clean(leaked, refs, kind)
        except JourneyFailure:
            pass
        else:
            raise ValueError(f"self-check privacy control accepted {kind}")

    require(
        ordinary_ref_pairs("raw " + "c" * 64, refs) == ["request id"],
        "raw reference detector failed on 64-hex reference",
    )
    require(
        not harness_setting_files(Path(tempfile.gettempdir()) / "definitely-absent-home"),
        "harness settings detector invented files",
    )
    print(
        "decision_journeys_home self-check: PASS · "
        f"{len(fixture['journeys'])} decision_journeys journeys, {wrong} wrong decisions "
        f"rejected, {failing} failing controls rejected, {scenario_count} decision_home "
        "fixtures validated; Home/wait/gap/while-away/fallback/privacy/action controls verified"
    )


def binary_metadata(bin_dir):
    required = (
        "agenturm",
        "agenturm-plugin-host",
        "agenturm-pi-harness",
        "agenturm-claude-harness",
        "agenturm-codex-harness",
    )
    missing = [name for name in required if not (bin_dir / name).is_file()]
    require(not missing, f"missing binaries in {bin_dir}: {', '.join(missing)}")
    digests = {}
    for name in required:
        path = bin_dir / name
        digests[name] = hashlib.sha256(path.read_bytes()).hexdigest()
    with tempfile.TemporaryDirectory(prefix="agenturm-home-version-") as tmp:
        env = {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "HOME": tmp}
        version = subprocess.run(
            [str(bin_dir / "agenturm"), "--version"],
            capture_output=True,
            text=True,
            env=env,
            cwd=tmp,
            timeout=15,
            check=False,
        )
    return {
        "bin_dir": str(bin_dir),
        "sha256": digests,
        "version": version.stdout.strip(),
        "version_exit_code": version.returncode,
    }


def git_head():
    result = subprocess.run(
        ["git", "-C", str(ROOT), "rev-parse", "HEAD"],
        capture_output=True,
        text=True,
        check=False,
    )
    return result.stdout.strip() if result.returncode == 0 else None


def parse_sizes(values):
    if not values:
        return list(SIZES)
    parsed = []
    for value in values:
        match = re.fullmatch(r"(\d+)x(\d+)", value)
        require(match is not None, f"size must be WxH, got {value!r}")
        parsed.append((int(match.group(1)), int(match.group(2))))
    return parsed


DIAGNOSTIC_PATTERNS = (
    (re.compile(r"(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"), "[redacted-uuid]"),
    (re.compile(r"(?i)\b[0-9a-f]{32,}\b"), "[redacted-hex]"),
    (re.compile(r"(?i)\bsession-[A-Za-z0-9._-]+"), "[redacted-session]"),
    (re.compile(r"(?i)\bturn-[A-Za-z0-9._-]+"), "[redacted-turn]"),
    (re.compile(r"(?i)\bharness\.[A-Za-z0-9._-]+"), "[redacted-source]"),
    (re.compile(r"(?i)\bprivate-[a-z0-9._-]+"), "[redacted-request]"),
    (re.compile(r"/tmp/[^\s|,;]+|/home/[^\s|,;]+"), "[redacted-path]"),
)


def sanitize_diagnostic(text):
    sanitized = text
    for canary in (CANARY, PRIVATE_CANARY, PRIVACY_MARKER):
        sanitized = sanitized.replace(canary, "[redacted-canary]")
    for pattern, replacement in DIAGNOSTIC_PATTERNS:
        sanitized = pattern.sub(replacement, sanitized)
    return sanitized


def run_matrix(binaries, fixture, sizes, modes, timeout, names, kind):
    results = []
    for width, height in sizes:
        for monochrome in modes:
            label = f"{width}x{height}{' monochrome' if monochrome else ''}"
            for name, story in names:
                started = time.monotonic()
                with tempfile.TemporaryDirectory(
                    prefix=f"agenturm-home-{name}-{width}x{height}-"
                ) as scratch:
                    root = Path(scratch)
                    try:
                        summary = story(root, binaries, fixture, (width, height), monochrome, timeout)
                        status = "PASS"
                        detail = summary
                    except Exception as error:  # keep running all rows for baseline evidence
                        status = "FAIL"
                        detail = sanitize_diagnostic(str(error).splitlines()[0][:1600])
                    duration = round(time.monotonic() - started, 3)
                record = {
                    "kind": kind,
                    "scenario": name,
                    "size": label,
                    "width": width,
                    "height": height,
                    "monochrome": monochrome,
                    "status": status,
                    "detail": detail,
                    "duration_s": duration,
                }
                results.append(record)
                if status == "PASS":
                    print(f"  PASS {label} · {name}: {detail}")
                else:
                    print(f"  FAIL {label} · {name}: {detail}")
            passed = sum(1 for row in results if row["size"] == label and row["status"] == "PASS")
            total = sum(1 for row in results if row["size"] == label)
            print(f"{label}: {passed}/{total} {kind} cases passed")
    return results


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--bin-dir", type=Path, help="directory with agenturm and adapter binaries")
    parser.add_argument("--size", action="append", help="limit to WxH, e.g. 80x24")
    parser.add_argument("--mode", choices=["normal", "monochrome"], action="append")
    parser.add_argument(
        "--scenario",
        action="append",
        choices=[name for name, _ in STORIES],
        help="limit journey scenario",
    )
    parser.add_argument("--control", action="store_true", help="run PTY control arm only")
    parser.add_argument("--self-check", action="store_true", help="offline self-check controls only")
    parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT, help="wait timeout seconds")
    parser.add_argument("--output", type=Path, help="write JSON report to this path")
    args = parser.parse_args()

    if args.self_check:
        try:
            self_check()
        except Exception as error:
            print(f"decision_journeys_home self-check FAILED: {error}", file=sys.stderr)
            return 2
        return 0

    if args.bin_dir is None:
        parser.error("--bin-dir is required unless --self-check is set")
    try:
        import pyte  # noqa: F401
    except ImportError:
        parser.error(
            "pyte is required for PTY runs; use UV_OFFLINE=1 uv run --no-project "
            "--with pyte==0.8.2 python -B ..."
        )

    try:
        main_corpus, manifest, legacy, journeys = load_decision_home_corpus()
        fixture_count = validate_decision_home_corpus(main_corpus, manifest, legacy, journeys)
        fixture = dj.load_fixture()
        wrong = dj.validate_fixture_corpus(fixture)
        failing = dj.run_failing_controls(fixture)
    except Exception as error:
        print(f"fixture preflight failed: {error}", file=sys.stderr)
        return 2
    print(
        f"fixture corpus verified: {len(fixture['journeys'])} journeys, {wrong} wrong decisions "
        f"rejected, {failing} failing controls rejected; decision_home {fixture_count} scenarios"
    )
    bins = args.bin_dir.resolve()
    try:
        binary = binary_metadata(bins)
    except Exception as error:
        print(f"binary preflight failed: {error}", file=sys.stderr)
        return 2
    sizes = parse_sizes(args.size)
    modes = [False, True] if not args.mode else [item == "monochrome" for item in args.mode]
    timeout = args.timeout

    if args.control:
        print(f"control arm (ER-12 baseline expectations unchanged); {CANDIDATE_NOTE}")
        results = run_matrix(
            bins, fixture, sizes, modes, timeout, CONTROL_ARMS, "control"
        )
        kind = "control-arm"
    else:
        if args.scenario:
            selected = [
                (name, story) for name, story in STORIES if name in args.scenario
            ]
        else:
            selected = list(STORIES)
        print(
            "decision-home journey assertions (black-box PTY); "
            f"{CANDIDATE_NOTE}"
        )
        results = run_matrix(bins, fixture, sizes, modes, timeout, selected, "journey")
        kind = "journey-matrix"

    passed = sum(1 for row in results if row["status"] == "PASS")
    failed = len(results) - passed
    report = {
        "schema": SCHEMA,
        "kind": kind,
        "candidate_results_owner": CANDIDATE_RESULTS_OWNER,
        "candidate_results_note": CANDIDATE_NOTE,
        "source_head": git_head(),
        "binary": binary,
        "fixture_validation": {
            "decision_journeys_journeys": len(fixture["journeys"]),
            "decision_journeys_wrong_rejected": wrong,
            "decision_journeys_failing_controls_rejected": failing,
            "decision_home_scenarios": fixture_count,
        },
        "sizes": [f"{w}x{h}" for w, h in sizes],
        "modes": ["normal", "monochrome"] if modes == [False, True] else [
            "monochrome" if mode else "normal" for mode in modes
        ],
        "summary": {"total": len(results), "passed": passed, "failed": failed},
        "runs": results,
    }
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"report written: {args.output}")
    print(
        f"decision_journeys_home {kind}: {passed}/{len(results)} passed, {failed} failed · "
        f"candidate results belong to E1 ({CANDIDATE_RESULTS_OWNER})"
    )
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
