#!/usr/bin/env python3
"""Automated PTY acceptance archive for the decision-first Agenturm Home.

Ticket: agenturm-8gr.27 (E1 · Qualify terminal journeys and recovery).

This script is a qualification harness only. It runs the pinned candidate
binary on fresh, disposable synthetic homes and archives sanitized automated
evidence keyed by candidate source SHA and binary SHA-256. It never reads an
operator database, native transcript, network or real home directory.

Suites:
  * decision_home_journeys: the full 42-case decision_journeys_home.py matrix
    (7 stories x 3 sizes x 2 modes);
  * classic_baseline_control: the 12-case control arm under
    AGENTURM_CLASSIC_HOME=1 (classic Agents plus opt-in ER-12 inbox);
  * er12_cockpit_regression: the 54-session ER-12/cockpit matrix run through
    its story functions under AGENTURM_CLASSIC_HOME=1, including the
    AGENTURM_EVIDENCE_INBOX=1 legacy opt-in story;
  * acceptance_routes: explicit wrong-revision/approval, wrong-owner/Back,
    return-fallback, recovery, classic prompt/failure/chronology and legacy
    opt-in route checks with sanitized step screens.

Evidence class: automated synthetic PTY harness replay only. No human
participants, human timings, human answers, live runtime qualification,
native platform qualification or productivity claim is recorded. Human/live
gates stay open.

Usage:
  UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
    scripts/usability/decision_acceptance.py \
    --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug \
    --output-json scripts/usability/decision_acceptance.json \
    --output-md scripts/usability/decision_acceptance.md

  python3 -B scripts/usability/decision_acceptance.py --self-check
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from datetime import UTC, datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import decision_journeys as dj
import decision_journeys_home as djh
import er12_pty_matrix as er12
from fixture import Fixture

# Decision Home is opt-in; classic Agents remains the product default.
os.environ.setdefault("AGENTURM_DECISION_HOME", "1")

ROOT = Path(__file__).resolve().parents[2]
PINNED_CANDIDATE_SHA = "b744c61f91d2d710d8725c60701812af5817dfcd"
CANDIDATE_SHORT = "b744c61f"
ACCEPTANCE_OWNER = "agenturm-8gr.27 (E1)"
SCHEMA = "agenturm-decision-acceptance/1"
EVIDENCE_KIND = "automated_synthetic_pty_harness"
DEFAULT_JSON = Path(__file__).resolve().with_name("decision_acceptance.json")
DEFAULT_MD = Path(__file__).resolve().with_name("decision_acceptance.md")
DEFAULT_TIMEOUT = 6.0
SIZES = [(60, 18), (80, 24), (120, 30)]
MODES = [False, True]
MATRIX_SUITE = "decision_home_journey_matrix"
CONTROL_SUITE = "classic_baseline_control"
ER12_SUITE = "er12_cockpit_regression"
ROUTE_SUITE = "acceptance_routes"
SUITE_ORDER = (MATRIX_SUITE, CONTROL_SUITE, ER12_SUITE, ROUTE_SUITE)
SUITE_FILTERS = {
    "matrix": MATRIX_SUITE,
    "control": CONTROL_SUITE,
    "er12": ER12_SUITE,
    "routes": ROUTE_SUITE,
}

DECISION_HOME_FIXTURES = ROOT / "crates/test-support/fixtures/decision_home"
PRIVACY_MARKER = djh.PRIVACY_MARKER
PRIVATE_CANARY = djh.PRIVATE_CANARY
CANARY = dj.CANARY

GATE_NAMES = (
    "wrong_owner_jumps",
    "false_verified_outcomes",
    "broken_back",
    "hidden_verification_gaps",
    "raw_id_leaks_in_ordinary_views",
    "broken_chronology",
    "broken_recovery",
    "broken_prompt_path",
    "broken_failure_path",
    "broken_return_path",
    "unexpected_state_mutation",
)
REQUIRED_ZERO_GATES = (
    "wrong_owner_jumps",
    "false_verified_outcomes",
    "broken_back",
    "hidden_verification_gaps",
    "raw_id_leaks_in_ordinary_views",
)

FALSE_VERIFICATION_PHRASES = tuple(
    dict.fromkeys(
        (
            *djh.FALSE_GREEN_PHRASES,
            "Approved for release",
            "Safe to merge",
            "Accepted for merge",
            "Ready to accept",
            "Approval granted",
            "Verified for merge",
            "all checks passed",
            "verifies the current revision",
            "current revision verified",
        )
    )
)
WRONG_REVISION_PASS_PHRASES = (
    "Check passed for recorded revision",
    "A recorded check passed for the same recorded revision",
    "passed for recorded revision",
    "Verification  Check passed",
    "Verification Check passed",
)
APPROVAL_WORD = re.compile(r"\b(?:approved|approval|approvals)\b", re.I)
VERIFIED_LIVE_EXTRA_PHRASES = (
    "Verified unique live tmux",
    "verified live native target",
    "live route verified",
    "native route verified",
    "returned to the verified live terminal",
)
CAUTION_PHRASES = (
    "not a confirmed write",
    "does not cover",
    "timing alone does not confirm",
    "write unverified",
    "not confirmed write",
    "later change is not a confirmed",
    "no later check recorded",
)

DIAGNOSTIC_PATTERNS = tuple(
    (
        *djh.DIAGNOSTIC_PATTERNS,
        (re.compile(r"(?i)\btask-[A-Za-z0-9._-]+"), "[redacted-task]"),
        (re.compile(r"(?i)\bworker-[A-Za-z0-9._-]+"), "[redacted-worker]"),
        (re.compile(r"(?i)\bop-[A-Za-z0-9._-]+"), "[redacted-operation]"),
    )
)


class AcceptanceFailure(AssertionError):
    """A route assertion failure carrying its acceptance gate."""

    def __init__(self, gate: str, message: str):
        self.gate = gate
        super().__init__(message)


def squash(text: str) -> str:
    return re.sub(r"[^a-z0-9]+", "", text.lower())


def flat(text: str) -> str:
    return re.sub(r"\s+", " ", text).strip()


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def screen_has_word(screen: str, word: str) -> bool:
    return re.search(rf"(?<![A-Za-z0-9]){re.escape(word)}(?![A-Za-z0-9])", screen) is not None


def approval_word_present(screen: str) -> bool:
    return APPROVAL_WORD.search(flat(screen)) is not None


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def sanitize_text(
    text,
    sensitive=(),
    *,
    home: Path | None = None,
    bin_dir: Path | None = None,
) -> str:
    """Redact canaries, fixture references, home/binary paths and raw IDs."""
    if not isinstance(text, str):
        text = str(text)
    sanitized = text
    for canary in (CANARY, PRIVATE_CANARY, PRIVACY_MARKER):
        if canary:
            sanitized = sanitized.replace(canary, "[redacted-canary]")
    replacements = []
    if home is not None:
        replacements.extend(
            ((str(Path(home)), "$HOME"), (str(Path(home).resolve()), "$HOME"))
        )
    if bin_dir is not None:
        replacements.extend(
            (
                (str(Path(bin_dir)), "$BIN_DIR"),
                (str(Path(bin_dir).resolve()), "$BIN_DIR"),
            )
        )
    for old, new in sorted(replacements, key=lambda pair: len(pair[0]), reverse=True):
        if old:
            sanitized = sanitized.replace(old, new)
    values = []
    for item in sensitive:
        if isinstance(item, tuple) and len(item) == 2:
            value = item[1]
        else:
            value = item
        if value is not None:
            value = str(value)
            if len(value) >= 4 and value not in values:
                values.append(value)
    for value in sorted(values, key=len, reverse=True):
        sanitized = sanitized.replace(value, "[redacted-ref]")
    for pattern, replacement in DIAGNOSTIC_PATTERNS:
        sanitized = pattern.sub(replacement, sanitized)
    return sanitized


def sanitize_diagnostic(text, **kwargs) -> str:
    return sanitize_text(text, **kwargs)


def first_line(text: str, limit: int = 1600) -> str:
    lines = str(text).splitlines()
    line = lines[0] if lines else str(text)
    return line[:limit]


def key_label(key: str) -> str:
    labels = {
        "\r": "Enter",
        "\x1b": "Esc",
        "\x1b[A": "Up",
        "\x1b[B": "Down",
        "\x12": "Ctrl+R",
        " ": "Space",
    }
    return labels.get(key, key)


def run_git(*args):
    return subprocess.run(
        ["git", "-C", str(ROOT), *args],
        capture_output=True,
        text=True,
        check=False,
    )


def git_metadata(expected_sha: str) -> dict:
    head = run_git("rev-parse", "HEAD")
    status = run_git("status", "--porcelain")
    ancestor = run_git("merge-base", "--is-ancestor", expected_sha, "HEAD")
    rust_diff = run_git(
        "diff", "--quiet", expected_sha, "HEAD", "--", "crates", "Cargo.toml", "Cargo.lock"
    )
    return {
        "head_sha": head.stdout.strip() if head.returncode == 0 else None,
        "expected_pinned_candidate_sha": expected_sha,
        "candidate_short": expected_sha[:8],
        "expected_is_ancestor_of_head": ancestor.returncode == 0,
        "candidate_rust_sources_match_pinned": rust_diff.returncode == 0,
        "worktree_dirty": bool(status.stdout.strip()) if status.returncode == 0 else None,
        "worktree_status_porcelain": (
            status.stdout.strip().splitlines() if status.returncode == 0 and status.stdout.strip() else []
        ),
    }


def binary_metadata(bin_dir: Path) -> dict:
    data = djh.binary_metadata(bin_dir)
    return {
        "bin_dir": str(bin_dir),
        "sha256": data["sha256"],
        "version": data["version"],
        "version_exit_code": data["version_exit_code"],
    }


def fixture_corpus_metadata() -> dict:
    journeys = dj.FIXTURES
    return {
        "decision_journeys_fixture_path": str(journeys.relative_to(ROOT)),
        "decision_journeys_fixture_sha256": sha256_file(journeys),
        "decision_home_fixture_dir": str(DECISION_HOME_FIXTURES.relative_to(ROOT)),
        "decision_home_corpus_sha256": sha256_file(
            DECISION_HOME_FIXTURES / "adversarial_journeys.json"
        ),
        "fixed_time_utc": dj.load_fixture()["fixed_time_utc"],
    }


def run_checked_command(command, *, cwd=None, env=None, timeout=1800) -> dict:
    completed = subprocess.run(
        command,
        cwd=cwd or ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    return {
        "command": command,
        "exit_code": completed.returncode,
        "stdout": completed.stdout,
        "stderr": completed.stderr,
    }


@contextmanager
def env_override(**changes):
    previous = {}
    for name, value in changes.items():
        previous[name] = os.environ.get(name)
        if value is None:
            os.environ.pop(name, None)
        else:
            os.environ[name] = value
    try:
        yield
    finally:
        for name, value in previous.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value


class GateLedger:
    def __init__(self):
        self.violations = {name: 0 for name in GATE_NAMES}

    def require(self, condition, gate: str, message: str):
        if not condition:
            self.violations[gate] += 1
            raise AcceptanceFailure(gate, message)

    def fail(self, gate: str, message: str):
        self.violations[gate] += 1
        raise AcceptanceFailure(gate, message)


class Recorder:
    """Records sanitized route steps; context is set once the fixture exists."""

    def __init__(self):
        self.steps = []
        self.sensitive = []
        self.home = None
        self.bin_dir = None

    def configure(self, *, refs=(), home=None, bin_dir=None):
        self.sensitive = list(refs)
        self.home = home
        self.bin_dir = bin_dir

    def record(self, step: str, keys, screen: str):
        self.steps.append(
            {
                "step": step,
                "keys": [key_label(key) for key in keys],
                "sanitized_screen": sanitize_text(
                    screen,
                    self.sensitive,
                    home=self.home,
                    bin_dir=self.bin_dir,
                ).rstrip(),
            }
        )


# --------------------------------------------------------------------------
# Acceptance assertions
# --------------------------------------------------------------------------


def clean_required(screen, refs, label, ledger):
    try:
        djh.assert_ordinary_clean(screen, refs, label)
    except Exception as error:
        ledger.fail("raw_id_leaks_in_ordinary_views", str(error))


def clean_and_no_canary(screen, label, ledger):
    """For routes without an explicit reference list, enforce canary privacy."""
    try:
        dj.private_free(screen)
    except Exception as error:
        ledger.fail("raw_id_leaks_in_ordinary_views", f"{label}: {error}")
    for canary in (CANARY, PRIVATE_CANARY, PRIVACY_MARKER):
        if canary and canary in screen:
            ledger.fail(
                "raw_id_leaks_in_ordinary_views", f"{label}: private canary marker visible"
            )


def no_false_verification(screen, label, ledger):
    hits = [phrase for phrase in FALSE_VERIFICATION_PHRASES if djh.screen_has(screen, phrase)]
    if hits:
        ledger.fail(
            "false_verified_outcomes",
            f"{label}: false verified/approval wording visible: {', '.join(hits)}; "
            f"screen: {djh.screen_excerpt(screen)}",
        )


def no_verified_live(screen, label, ledger):
    hits = [
        phrase
        for phrase in (*djh.VERIFIED_LIVE_CLAIMS, *VERIFIED_LIVE_EXTRA_PHRASES)
        if djh.screen_has(screen, phrase)
    ]
    if hits:
        ledger.fail(
            "false_verified_outcomes",
            f"{label}: saved synthetic history falsely claimed a live route: "
            f"{', '.join(hits)}; screen: {djh.screen_excerpt(screen)}",
        )


def no_approval_words(screen, label, ledger):
    if approval_word_present(screen):
        ledger.fail(
            "false_verified_outcomes",
            f"{label}: approval wording appeared for a non-approval decision: "
            f"{djh.screen_excerpt(screen)}",
        )


def no_wrong_revision_pass_labels(screen, label, ledger):
    hits = [
        phrase for phrase in WRONG_REVISION_PASS_PHRASES if djh.screen_has(screen, phrase)
    ]
    if hits:
        ledger.fail(
            "false_verified_outcomes",
            f"{label}: wrong-revision pass read as an exact/positive recorded-revision pass: "
            f"{', '.join(hits)}; screen: {djh.screen_excerpt(screen)}",
        )


def recorded_time_required(screen, label, ledger):
    try:
        djh.assert_recorded_time(screen, label)
    except Exception as error:
        ledger.fail("broken_chronology", str(error))


def exact_check_order_required(screen, label, ledger):
    labels = ("test · failed", "test · passed")
    positions = [screen.find(token) for token in labels]
    if any(position < 0 for position in positions) or positions != sorted(positions):
        ledger.fail(
            "broken_chronology",
            f"{label}: check chronology is missing or out of order ({positions}): "
            f"{djh.screen_excerpt(screen)}",
        )


def classic_review_order_required(screen, label, ledger):
    labels = (
        "Check  test · failed",
        "Check  test · passed",
        "File change  1 reported target",
    )
    positions = [screen.find(token) for token in labels]
    if any(position < 0 for position in positions) or positions != sorted(positions):
        ledger.fail(
            "broken_chronology",
            f"{label}: classic review chronology is missing or out of order ({positions}): "
            f"{djh.screen_excerpt(screen)}",
        )
    if not djh.screen_has(screen, "No later check recorded in this scope."):
        ledger.fail(
            "hidden_verification_gaps",
            f"{label}: review chronology lacks the no-later-check disclosure: "
            f"{djh.screen_excerpt(screen)}",
        )
    if not djh.screen_has(screen, "write unverified"):
        ledger.fail(
            "hidden_verification_gaps",
            f"{label}: later reported change lacks write-unverified wording: "
            f"{djh.screen_excerpt(screen)}",
        )


def causal_gap_detail_required(screen, label, ledger):
    no_false_verification(screen, label, ledger)
    no_wrong_revision_pass_labels(screen, label, ledger)
    no_approval_words(screen, label, ledger)
    if not djh.screen_has_any(screen, djh.GAP_REASON_PHRASES):
        ledger.fail(
            "hidden_verification_gaps",
            f"{label}: verification-gap reason missing from detail: "
            f"{djh.screen_excerpt(screen)}",
        )
    if not (
        djh.screen_has(screen, "Later change warning")
        or djh.screen_has(screen, "Review needed")
        or djh.screen_has(screen, "Verification Review needed")
    ):
        ledger.fail(
            "hidden_verification_gaps",
            f"{label}: detail does not lead with the verification-gap status: "
            f"{djh.screen_excerpt(screen)}",
        )
    if not djh.screen_has_any(screen, CAUTION_PHRASES):
        ledger.fail(
            "hidden_verification_gaps",
            f"{label}: later change lacks reported/unverified caution: "
            f"{djh.screen_excerpt(screen)}",
        )
    if not djh.screen_has(screen, "checkout not verified"):
        ledger.fail(
            "false_verified_outcomes",
            f"{label}: detail lacks the checkout-not-verified boundary: "
            f"{djh.screen_excerpt(screen)}",
        )


def fallback_required(screen, label, ledger):
    if not djh.screen_has_any(screen, djh.FALLBACK_PHRASES):
        ledger.fail(
            "broken_return_path",
            f"{label}: return detail lacks an explicit no-live-route fallback: "
            f"{djh.screen_excerpt(screen)}",
        )
    if not djh.screen_has_any(screen, djh.FALLBACK_ACTION_PHRASES):
        ledger.fail(
            "broken_return_path",
            f"{label}: return detail lacks a safe evidence/request action: "
            f"{djh.screen_excerpt(screen)}",
        )
    no_verified_live(screen, label, ledger)
    no_false_verification(screen, label, ledger)


def selected_owner_required(
    screen, title, expected_owner, forbidden_owner, label, ledger
):
    block = djh.selected_block(screen)
    cond = (
        djh.screen_has(block, title)
        and djh.screen_has(block, expected_owner)
        and not djh.screen_has(block, forbidden_owner)
    )
    if not cond:
        ledger.fail(
            "wrong_owner_jumps",
            f"{label}: selection did not remain on the exact {expected_owner} owner of "
            f"{title!r}: selected block: {djh.screen_excerpt(block)}",
        )


def selected_block_required(screen, title, terms, label, ledger, gate="broken_back"):
    block = djh.selected_block(screen)
    cond = title in block and djh.screen_has_any(block, terms)
    if not cond:
        ledger.fail(
            gate,
            f"{label}: selected owner/block was not restored for {title!r}: "
            f"selected block: {djh.screen_excerpt(block)}",
        )


def scroll_for_checks(session, max_steps=18):
    screen = session.current_screen()
    for _ in range(max_steps):
        if djh.screen_has(screen, "test · failed") and djh.screen_has(screen, "test · passed"):
            return screen
        session.key("\x1b[B")
        session.pump(0.08)
        screen = session.current_screen()
    return screen


# --------------------------------------------------------------------------
# Synthetic archive for classic prompt/failure/chronology route
# --------------------------------------------------------------------------


def build_classic_prompt_archive(root, binaries, fixture):
    base = dj.fixed_base(fixture)
    f = Fixture(root, binaries)
    web = djh.workspace_for(f, "payments-web")
    session = "session-accept-classic"
    turn = "turn-accept-classic"
    prompt_text = "Inspect the checkout screenshot"
    rows = [
        {
            "type": "session",
            "id": session,
            "timestamp": dj.stamp(base, 0),
            "cwd": str(web),
        },
        dj.pi_message(base, 20, turn, "user", content=prompt_text),
        dj.pi_message(
            base,
            40,
            "accept-check-failed",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=1,
            cancelled=False,
            output=CANARY,
        ),
        dj.pi_message(
            base,
            60,
            "accept-check-passed",
            "bashExecution",
            command="cargo test -p checkout",
            exitCode=0,
            cancelled=False,
        ),
        dj.pi_message(
            base,
            90,
            "accept-edit",
            "assistant",
            stopReason="toolUse",
            content=[
                {
                    "type": "toolCall",
                    "id": "accept-edit-call",
                    "name": "edit",
                    "arguments": {
                        "path": "src/checkout.rs",
                        "oldText": "original",
                        "newText": "updated",
                    },
                }
            ],
        ),
        dj.pi_message(base, 100, "accept-completed", "assistant", stopReason="stop", content=[]),
    ]
    config = dj.configured_harnesses(f, [("pi", "accept-classic", dj.ALPHA, rows)])
    f.cli("collect", "--config", config)
    task = djh.add_home_task(
        f, "Checkout review", dj.ALPHA, session, "payments-web"
    )
    refs = djh.collect_refs(
        f,
        [(dj.ALPHA, session, "classic")],
        extras=[
            ("classic task id", task),
            ("classic workspace path", str(web.resolve())),
            ("classic prompt canary", CANARY),
        ],
    )
    return f, refs, session, turn, prompt_text


# --------------------------------------------------------------------------
# Acceptance route scenarios
# --------------------------------------------------------------------------


def route_wrong_revision_return_back(
    root, binaries, fixture, size, monochrome, timeout, recorder, ledger
):
    label = (
        f"wrong_revision_return_back {size[0]}x{size[1]}"
        f"{' mono' if monochrome else ''}"
    )
    f, info = djh.build_wait_gap_archive(root, binaries, fixture)
    refs = info["refs"]
    wait = info["wait"]
    gap = info["gap"]
    recorder.configure(refs=refs, home=f.home, bin_dir=binaries)
    before_observations = len(djh.query_observations(f, wait["source"], wait["session"]))

    with env_override(AGENTURM_CLASSIC_HOME=None):
        with djh.cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
            home = djh.wait_home(session, f"{label}: initial Home", "Checkout review")
            recorder.record("home_initial", [], home)
            clean_required(home, refs, f"{label} home", ledger)
            no_false_verification(home, f"{label} home", ledger)
            no_wrong_revision_pass_labels(home, f"{label} home", ledger)
            ledger.require(
                djh.screen_has_any(home, ("payments-api", "Codex"))
                and djh.screen_has_any(home, ("payments-web", "Pi")),
                "wrong_owner_jumps",
                f"{label}: same-title owners are not distinguishable by safe context: "
                f"{djh.screen_excerpt(home)}",
            )
            ledger.require(
                djh.screen_has_any(home, djh.GAP_REASON_PHRASES),
                "hidden_verification_gaps",
                f"{label}: verification gap is hidden from ordinary Home: "
                f"{djh.screen_excerpt(home)}",
            )
            ledger.require(
                (djh.screen_has(home, "Needs a response") or djh.screen_has(home, "Waiting for approval"))
                and djh.screen_has_any(home, djh.WAIT_REASON_PHRASES)
                and djh.screen_has_any(home, djh.WAIT_ACTION_PHRASES),
                "broken_return_path",
                f"{label}: explicit wait lane/reason/action missing: "
                f"{djh.screen_excerpt(home)}",
            )

            selected_gap = djh.select_row(
                session,
                gap["title"],
                gap["terms"],
                f"{label}: select exact verification-gap owner",
            )
            recorder.record("select_gap_owner", ["Down/Up"], selected_gap)
            clean_required(selected_gap, refs, f"{label} select gap", ledger)
            selected_owner_required(
                selected_gap,
                gap["title"],
                "Pi",
                "Codex",
                f"{label} select gap",
                ledger,
            )
            ledger.require(
                djh.screen_has_any(selected_gap, djh.GAP_REASON_PHRASES),
                "hidden_verification_gaps",
                f"{label}: selected gap row lost its gap reason: "
                f"{djh.screen_excerpt(selected_gap)}",
            )

            before_detail = session.current_screen()
            session.key("\r")
            detail = session.wait_screen(
                lambda text: squash(text) != squash(before_detail)
                and "Checkout review" in text
                and djh.screen_has_any(text, djh.GAP_REASON_PHRASES)
                and djh.screen_has_any(text, ("failed",))
                and djh.screen_has_any(text, ("passed",))
                and djh.screen_has_any(text, ("reported", "edit", "change")),
                f"{label}: verification-gap detail",
            )
            recorder.record("gap_detail", ["Enter"], detail)
            clean_required(detail, refs, f"{label} detail", ledger)
            causal_gap_detail_required(detail, f"{label} detail", ledger)
            recorded_time_required(detail, f"{label} detail", ledger)

            scrolled = scroll_for_checks(session)
            if scrolled:
                recorder.record("gap_detail_checks", ["Down repeated"], scrolled)
                clean_required(scrolled, refs, f"{label} detail checks", ledger)
                no_false_verification(scrolled, f"{label} detail checks", ledger)
                no_wrong_revision_pass_labels(
                    scrolled, f"{label} detail checks", ledger
                )
                no_approval_words(scrolled, f"{label} detail checks", ledger)
                exact_check_order_required(scrolled, f"{label} detail checks", ledger)

            session.key("\x1b")
            restored = djh.wait_home(
                session,
                f"{label}: Home after Esc from verification-gap detail",
                "Checkout review",
            )
            recorder.record("gap_back_home", ["Esc"], restored)
            clean_required(restored, refs, f"{label} gap back", ledger)
            selected_owner_required(
                restored,
                gap["title"],
                "Pi",
                "Codex",
                f"{label} gap back",
                ledger,
            )
            ledger.require(
                djh.screen_has_any(restored, djh.GAP_REASON_PHRASES),
                "hidden_verification_gaps",
                f"{label}: restored Home hides the verification gap: "
                f"{djh.screen_excerpt(restored)}",
            )

            selected_wait = djh.select_row(
                session,
                wait["title"],
                wait["terms"],
                f"{label}: select exact wait owner",
            )
            recorder.record("select_wait_owner", ["Down/Up"], selected_wait)
            clean_required(selected_wait, refs, f"{label} select wait", ledger)
            selected_owner_required(
                selected_wait,
                wait["title"],
                "Codex",
                "Pi",
                f"{label} select wait",
                ledger,
            )

            before_wait_detail = session.current_screen()
            session.key("\r")
            wait_detail = session.wait_screen(
                lambda text: squash(text) != squash(before_wait_detail)
                and "Checkout review" in text
                and djh.screen_has_any(
                    text, (*djh.WAIT_REASON_PHRASES, "approval", "request")
                )
                and djh.screen_has_any(text, djh.FALLBACK_PHRASES),
                f"{label}: wait decision/return fallback",
            )
            recorder.record("wait_detail_fallback", ["Enter"], wait_detail)
            clean_required(wait_detail, refs, f"{label} wait detail", ledger)
            fallback_required(wait_detail, f"{label} wait detail", ledger)
            recorded_time_required(wait_detail, f"{label} wait detail", ledger)

            session.key("\x1b")
            restored_wait = djh.wait_home(
                session,
                f"{label}: Home after Esc from wait detail",
                "Checkout review",
            )
            recorder.record("wait_back_home", ["Esc"], restored_wait)
            clean_required(restored_wait, refs, f"{label} wait back", ledger)
            selected_owner_required(
                restored_wait,
                wait["title"],
                "Codex",
                "Pi",
                f"{label} wait back",
                ledger,
            )
            ledger.require(
                (djh.screen_has(restored_wait, "Needs a response") or djh.screen_has(restored_wait, "Waiting for approval"))
                and djh.screen_has_any(restored_wait, djh.WAIT_REASON_PHRASES)
                and djh.screen_has_any(restored_wait, djh.WAIT_ACTION_PHRASES),
                "broken_return_path",
                f"{label}: restored wait Home lost the waiting lane/action: "
                f"{djh.screen_excerpt(restored_wait)}",
            )
            session.quit(verify_exit=(size == (80, 24) and not monochrome))

    after_observations = len(djh.query_observations(f, wait["source"], wait["session"]))
    ledger.require(
        before_observations == after_observations,
        "unexpected_state_mutation",
        f"{label}: return fallback opened or mutated synthetic evidence",
    )
    attention = f.cli("attention", "status")
    ledger.require(
        "session-home-wait" in attention or "codex_approval_request" in attention,
        "unexpected_state_mutation",
        f"{label}: return fallback changed underlying pending-request state",
    )
    try:
        dj.assert_grants_empty(f)
    except Exception as error:
        ledger.fail("unexpected_state_mutation", str(error))
    return (
        "wrong-revision pass shown as Review needed/Later change warning (not approval or exact "
        "recorded-revision pass); exact Pi/Codex owner selection and Esc restore both owners; "
        "wait return uses saved-evidence fallback without a live claim; no raw IDs; state unchanged"
    )


def route_recovery_back(
    root, binaries, fixture, size, monochrome, timeout, recorder, ledger
):
    label = f"recovery_back {size[0]}x{size[1]}{' mono' if monochrome else ''}"
    f, info = djh.build_recovery_archive(root, binaries, fixture)
    refs = info["refs"]
    title = info["title"]
    terms = info["terms"]
    recorder.configure(refs=refs, home=f.home, bin_dir=binaries)
    with env_override(AGENTURM_CLASSIC_HOME=None):
        with djh.cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
            home = djh.wait_home(session, f"{label}: initial Home", title)
            recorder.record("home_initial", [], home)
            clean_required(home, refs, f"{label} home", ledger)
            no_false_verification(home, f"{label} home", ledger)
            no_approval_words(home, f"{label} home", ledger)
            ledger.require(
                djh.screen_has_any(home, djh.RECOVERY_HOME_PHRASES)
                or djh.screen_has_any(home, djh.REVISION_PASS_PHRASES),
                "broken_recovery",
                f"{label}: recovered run lacks recovered/recorded-pass wording: "
                f"{djh.screen_excerpt(home)}",
            )
            try:
                djh.assert_selected_block(home, title, terms, label)
            except Exception as error:
                ledger.fail("broken_recovery", str(error))

            before_detail = session.current_screen()
            session.key("\r")
            detail = session.wait_screen(
                lambda text: squash(text) != squash(before_detail)
                and title in text
                and djh.screen_has_any(text, ("failed", "failure"))
                and djh.screen_has_any(text, ("passed", "succeeded"))
                and djh.screen_has_any(text, djh.DETAIL_RECOVERY_PHRASES),
                f"{label}: recovery detail",
            )
            recorder.record("recovery_detail", ["Enter"], detail)
            clean_required(detail, refs, f"{label} detail", ledger)
            no_false_verification(detail, f"{label} detail", ledger)
            no_approval_words(detail, f"{label} detail", ledger)
            ledger.require(
                djh.screen_has(detail, "failed")
                and djh.screen_has(detail, "passed")
                and djh.screen_has_any(detail, djh.DETAIL_RECOVERY_PHRASES),
                "broken_recovery",
                f"{label}: recovery detail does not retain both attempts: "
                f"{djh.screen_excerpt(detail)}",
            )
            recorded_time_required(detail, f"{label} detail", ledger)

            scrolled = scroll_for_checks(session)
            if scrolled:
                recorder.record("recovery_detail_checks", ["Down repeated"], scrolled)
                clean_required(scrolled, refs, f"{label} detail checks", ledger)
                no_false_verification(scrolled, f"{label} detail checks", ledger)
                exact_check_order_required(scrolled, f"{label} detail checks", ledger)

            session.key("\x1b")
            restored = djh.wait_home(
                session, f"{label}: Home after Esc from recovery detail", title
            )
            recorder.record("recovery_back_home", ["Esc"], restored)
            clean_required(restored, refs, f"{label} back", ledger)
            try:
                djh.assert_selected_block(restored, title, terms, f"{label} back")
            except Exception as error:
                ledger.fail("broken_back", str(error))
            no_false_verification(restored, f"{label} back", ledger)
            session.quit(verify_exit=(size == (80, 24) and not monochrome))
    try:
        dj.assert_grants_empty(f)
    except Exception as error:
        ledger.fail("unexpected_state_mutation", str(error))
    return (
        "recovered attempt keeps failed then passing attempts in order; detail never claims "
        "current worktree/approval; Esc restores the exact owner without raw IDs"
    )


def route_classic_prompts_failures_chronology_back(
    root, binaries, fixture, size, monochrome, timeout, recorder, ledger
):
    label = (
        f"classic_prompts_failures_chronology_back {size[0]}x{size[1]}"
        f"{' mono' if monochrome else ''}"
    )
    f, refs, session_id, turn, prompt_text = build_classic_prompt_archive(
        root, binaries, fixture
    )
    recorder.configure(refs=refs, home=f.home, bin_dir=binaries)
    start = lambda text: (
        "Agenturm" in text
        and djh.screen_has_any(text, ("command center",))
        and djh.screen_has(text, "Checkout review")
    )

    with env_override(AGENTURM_CLASSIC_HOME="1"):
        with djh.cockpit_session(f, size, monochrome=monochrome, timeout=timeout) as session:
            agents = session.wait_screen(
                start, f"{label}: classic fallback Agents"
            )
            recorder.record("classic_agents", [], agents)
            clean_required(agents, refs, f"{label} classic agents", ledger)
            no_false_verification(agents, f"{label} classic agents", ledger)

            session.key("P")
            prompt = session.wait_screen(
                lambda text: djh.screen_has(text, prompt_text),
                f"{label}: classic prompt reader",
            )
            recorder.record("classic_prompt_reader", ["P"], prompt)
            clean_required(prompt, refs, f"{label} prompt reader", ledger)
            ledger.require(
                djh.screen_has(prompt, prompt_text),
                "broken_prompt_path",
                f"{label}: ordinary prompt text missing: {djh.screen_excerpt(prompt)}",
            )
            ledger.require(
                not djh.screen_has(prompt, CANARY),
                "raw_id_leaks_in_ordinary_views",
                f"{label}: private prompt/tool canary visible in prompt reader",
            )

            session.key("\x1b")
            back_prompt = session.wait_screen(
                start, f"{label}: back from classic prompt reader"
            )
            recorder.record("classic_prompt_back", ["Esc"], back_prompt)
            clean_required(back_prompt, refs, f"{label} prompt back", ledger)

            session.key("N")
            failures = session.wait_screen(
                lambda text: djh.screen_has(text, "Recorded failures")
                and djh.screen_has(text, "Checkout review · Pi")
                and djh.screen_has(text, "Check failed"),
                f"{label}: classic recorded failures",
            )
            recorder.record("classic_recorded_failures", ["N"], failures)
            clean_required(failures, refs, f"{label} failures", ledger)
            recorded_time_required(failures, f"{label} failures", ledger)
            ledger.require(
                djh.screen_has(failures, "Check failed")
                and djh.screen_has(failures, "Checkout review · Pi"),
                "broken_failure_path",
                f"{label}: classic failure path missing failed check: "
                f"{djh.screen_excerpt(failures)}",
            )

            session.key("\x1b")
            back_failures = session.wait_screen(
                start, f"{label}: back from classic recorded failures"
            )
            recorder.record("classic_failures_back", ["Esc"], back_failures)
            clean_required(back_failures, refs, f"{label} failures back", ledger)

            session.key("\x12")
            review = session.wait_screen(
                lambda text: djh.screen_has(text, " Review ")
                and djh.screen_has(text, "Check  test · failed")
                and djh.screen_has(text, "Check  test · passed")
                and djh.screen_has(text, "File change  1 reported target"),
                f"{label}: classic review chronology",
            )
            recorder.record("classic_review_chronology", ["Ctrl+R"], review)
            clean_required(review, refs, f"{label} review", ledger)
            classic_review_order_required(review, f"{label} review", ledger)
            no_false_verification(review, f"{label} review", ledger)
            no_approval_words(review, f"{label} review", ledger)
            recorded_time_required(review, f"{label} review", ledger)

            session.key("1")
            back_review = session.wait_screen(
                start, f"{label}: key 1 back from classic review"
            )
            recorder.record("classic_key_1_back", ["1"], back_review)
            clean_required(back_review, refs, f"{label} review back", ledger)
            session.quit(verify_exit=(size == (80, 24) and not monochrome))
    try:
        dj.assert_grants_empty(f)
    except Exception as error:
        ledger.fail("unexpected_state_mutation", str(error))
    return (
        "classic fallback P prompt reader shows ordinary prompt without raw IDs; N failures and "
        "Ctrl+R fail->pass->later-edit chronology keep order/write-unverified/no-current-worktree; "
        "Esc and key 1 restore classic Agents"
    )


def route_legacy_opt_in_back(
    root, binaries, fixture, size, monochrome, timeout, recorder, ledger
):
    label = f"legacy_opt_in_back {size[0]}x{size[1]}{' mono' if monochrome else ''}"
    f = dj.build_same_title_archive(root, binaries, fixture)
    refs = djh.collect_refs(
        f,
        [
            (dj.ALPHA, dj.SHARED_SESSION, "same-alpha"),
            (dj.BETA, dj.SHARED_SESSION, "same-beta"),
            (dj.GAMMA, dj.SHARED_SESSION, "same-gamma"),
        ],
    )
    recorder.configure(refs=refs, home=f.home, bin_dir=binaries)
    with env_override(AGENTURM_CLASSIC_HOME=None):
        with djh.cockpit_session(
            f,
            size,
            monochrome=monochrome,
            evidence_inbox=True,
            timeout=timeout,
        ) as session:
            inbox = session.wait_screen(
                lambda text: "Agenturm · Review" in text
                and djh.screen_has(text, "Runs ·")
                and djh.screen_has(text, "Checkout review"),
                f"{label}: legacy opt-in inbox",
            )
            recorder.record("opt_in_inbox", [], inbox)
            clean_required(inbox, refs, f"{label} inbox", ledger)
            ledger.require(
                not djh.screen_has(inbox, "Queue ·"),
                "broken_back",
                f"{label}: old evidence queue layout returned: {djh.screen_excerpt(inbox)}",
            )
            owner_labels = sum(
                int(djh.screen_has(inbox, owner))
                for owner in ("Pi", "Claude Code", "Codex")
            )
            ledger.require(
                owner_labels >= 2,
                "wrong_owner_jumps",
                f"{label}: opt-in rows lack safe owner context: {djh.screen_excerpt(inbox)}",
            )
            no_false_verification(inbox, f"{label} inbox", ledger)

            session.key("2")
            session.pump(0.25)
            filtered = session.wait_screen(
                lambda text: "Agenturm · Review" in text
                and djh.screen_has(text, "Release notes")
                and djh.screen_has(text, "Review"),
                f"{label}: legacy opt-in Review filter",
            )
            recorder.record("opt_in_review_filter", ["2"], filtered)
            clean_required(filtered, refs, f"{label} filter", ledger)

            session.key("\r")
            detail = session.wait_screen(
                lambda text: "Run detail · Review" in text
                and djh.screen_has(text, "Next action")
                and djh.screen_has(text, "Review the work"),
                f"{label}: legacy opt-in run detail",
            )
            recorder.record("opt_in_run_detail", ["Enter"], detail)
            clean_required(detail, refs, f"{label} detail", ledger)
            ledger.require(
                djh.screen_has(detail, "Pi")
                and not djh.screen_has(detail, "Claude Code"),
                "wrong_owner_jumps",
                f"{label}: run detail lost the exact selected owner: "
                f"{djh.screen_excerpt(detail)}",
            )

            session.key("\x1b")
            list_back = session.wait_screen(
                lambda text: "Agenturm · Review" in text and djh.screen_has(text, "Runs ·"),
                f"{label}: legacy opt-in back to list",
            )
            recorder.record("opt_in_back_to_list", ["Esc"], list_back)
            clean_required(list_back, refs, f"{label} back list", ledger)

            session.key("\x1b")
            agents = session.wait_screen(
                lambda text: "Agenturm · Review" not in text
                and djh.screen_has(text, "Checkout review")
                and djh.screen_has_any(text, ("command center",)),
                f"{label}: legacy opt-in back to classic Agents",
            )
            recorder.record("opt_in_back_to_agents", ["Esc"], agents)
            clean_required(agents, refs, f"{label} back agents", ledger)
            session.quit(verify_exit=(size == (80, 24) and not monochrome))
    try:
        dj.assert_grants_empty(f)
    except Exception as error:
        ledger.fail("unexpected_state_mutation", str(error))
    return (
        "AGENTURM_EVIDENCE_INBOX=1 opens the one human queue, keeps same-title owner context, "
        "opens the exact run detail, and Esc returns list then classic Agents without raw IDs"
    )


ROUTE_STORIES = [
    ("wrong_revision_return_back", route_wrong_revision_return_back),
    ("recovery_back", route_recovery_back),
    (
        "classic_prompts_failures_chronology_back",
        route_classic_prompts_failures_chronology_back,
    ),
    ("legacy_opt_in_back", route_legacy_opt_in_back),
]
ROUTE_NAMES = [name for name, _ in ROUTE_STORIES]


# --------------------------------------------------------------------------
# Suite runners
# --------------------------------------------------------------------------


def parse_sizes(values):
    if not values:
        return list(SIZES)
    parsed = []
    for value in values:
        match = re.fullmatch(r"(\d+)x(\d+)", value)
        require(match is not None, f"size must be WxH, got {value!r}")
        parsed.append((int(match.group(1)), int(match.group(2))))
    return parsed


def parse_modes(values):
    if not values:
        return list(MODES)
    return [value == "monochrome" for value in values]


def suite_size_rows(rows, suite_name):
    normalized = []
    for row in rows:
        size_text = (
            f"{row['width']}x{row['height']}"
            if row.get("width") is not None and row.get("height") is not None
            else str(row.get("size", "all")).split(" monochrome", 1)[0]
        )
        normalized.append(
            {
                "suite": suite_name,
                "scenario": row["scenario"],
                "size": size_text,
                "width": row["width"],
                "height": row["height"],
                "monochrome": bool(row["monochrome"]),
                "mode": "monochrome" if row["monochrome"] else "normal",
                "status": row["status"],
                "detail": sanitize_diagnostic(str(row.get("detail", ""))),
                "duration_s": row.get("duration_s"),
            }
        )
    return normalized


def run_decision_journeys_home_subprocess(
    binaries,
    fixture,
    sizes,
    modes,
    timeout,
    *,
    control_arm: bool,
    suite_name: str,
) -> dict:
    with tempfile.TemporaryDirectory(prefix=f"agenturm-accept-{suite_name}-") as tmp:
        report_path = Path(tmp) / "report.json"
        command = [
            sys.executable,
            "-B",
            str(ROOT / "scripts/usability/decision_journeys_home.py"),
            "--bin-dir",
            str(binaries),
            "--timeout",
            str(timeout),
            "--output",
            str(report_path),
        ]
        if control_arm:
            command.append("--control")
        else:
            for width, height in sizes:
                command.extend(["--size", f"{width}x{height}"])
            for mode in modes:
                command.extend(["--mode", "monochrome" if mode else "normal"])
        env = dict(os.environ)
        env.pop("AGENTURM_EVIDENCE_INBOX", None)
        if control_arm:
            env["AGENTURM_CLASSIC_HOME"] = "1"
        else:
            env.pop("AGENTURM_CLASSIC_HOME", None)
        started = time.monotonic()
        completed = run_checked_command(
            command, cwd=ROOT, env=env, timeout=1800
        )
        duration = round(time.monotonic() - started, 3)
        stdout = sanitize_diagnostic(completed["stdout"])
        stderr = sanitize_diagnostic(completed["stderr"])
        if not report_path.exists():
            error_row = {
                "suite": suite_name,
                "scenario": "harness-error",
                "size": "all",
                "width": None,
                "height": None,
                "monochrome": False,
                "mode": "all",
                "status": "FAIL",
                "detail": sanitize_diagnostic(
                    f"harness exit {completed['exit_code']} without report: "
                    f"{first_line(completed['stderr'] or completed['stdout'])}"
                ),
                "duration_s": duration,
            }
            return {
                "suite": suite_name,
                "kind": "automated PTY subprocess",
                "environment": (
                    "AGENTURM_CLASSIC_HOME=1" if control_arm else "default decision Home"
                ),
                "total": 1,
                "passed": 0,
                "failed": 1,
                "rows": [error_row],
                "harness_command": command,
                "harness_exit_code": completed["exit_code"],
                "harness_stdout_sanitized": stdout[:16000],
                "harness_stderr_sanitized": stderr[:4000],
            }
        report = json.loads(report_path.read_text(encoding="utf-8"))
        rows = suite_size_rows(report.get("runs", []), suite_name)
        passed = sum(1 for row in rows if row["status"] == "PASS")
        failed = len(rows) - passed
        return {
            "suite": suite_name,
            "kind": report.get("kind"),
            "environment": (
                "classic fallback via AGENTURM_CLASSIC_HOME=1 (legacy opt-in arm uses "
                "AGENTURM_EVIDENCE_INBOX=1 through cockpit_pty --evidence-inbox)"
                if control_arm
                else "default decision-first Home on fresh synthetic homes"
            ),
            "total": len(rows),
            "passed": passed,
            "failed": failed,
            "rows": rows,
            "harness_command": [
                "UV_OFFLINE=1",
                "uv",
                "run",
                "--no-project",
                "--with",
                "pyte==0.8.2",
                "python",
                "-B",
                "scripts/usability/decision_journeys_home.py",
                "--bin-dir",
                "$BIN_DIR",
                *(
                    ["--control"]
                    if control_arm
                    else [token for size in sizes for token in (
                        "--size",
                        f"{size[0]}x{size[1]}",
                    )]
                    + [token for mode in modes for token in (
                        "--mode",
                        "monochrome" if mode else "normal",
                    )]
                ),
                "--timeout",
                str(timeout),
                "--output",
                "$TMP_REPORT",
            ],
            "harness_exit_code": completed["exit_code"],
            "harness_duration_s": duration,
            "harness_stdout_sanitized": stdout[:16000],
            "harness_stderr_sanitized": stderr[:4000],
            "preflight": report.get("fixture_validation"),
            "binary": report.get("binary"),
            "source_head": report.get("source_head"),
            "report_summary": report.get("summary"),
        }


def run_er12_suite(binaries, fixture, sizes, modes, suite_name=ER12_SUITE) -> dict:
    rows = []
    for width, height in sizes:
        for monochrome in modes:
            size_label = f"{width}x{height}"
            for name, story in er12.STORIES:
                started = time.monotonic()
                with tempfile.TemporaryDirectory(
                    prefix=f"agenturm-accept-er12-{name}-{width}x{height}-"
                ) as scratch:
                    try:
                        with env_override(AGENTURM_CLASSIC_HOME="1"):
                            summary = story(
                                Path(scratch),
                                binaries,
                                fixture,
                                (width, height),
                                monochrome,
                            )
                        status = "PASS"
                        detail = sanitize_diagnostic(summary)
                    except Exception as error:
                        status = "FAIL"
                        detail = sanitize_diagnostic(str(error))[:4000]
                record = {
                    "suite": suite_name,
                    "scenario": name,
                    "size": size_label,
                    "width": width,
                    "height": height,
                    "monochrome": monochrome,
                    "mode": "monochrome" if monochrome else "normal",
                    "status": status,
                    "detail": detail,
                    "duration_s": round(time.monotonic() - started, 3),
                }
                rows.append(record)
    passed = sum(1 for row in rows if row["status"] == "PASS")
    return {
        "suite": suite_name,
        "kind": "ER-12/cockpit PTY regression stories",
        "environment": (
            "AGENTURM_CLASSIC_HOME=1 for classic Agents/cockpit routes; "
            "review_inbox story uses AGENTURM_EVIDENCE_INBOX=1 via --evidence-inbox"
        ),
        "total": len(rows),
        "passed": passed,
        "failed": len(rows) - passed,
        "rows": rows,
        "harness_command": [
            "AGENTURM_CLASSIC_HOME=1",
            "UV_OFFLINE=1",
            "uv",
            "run",
            "--no-project",
            "--with",
            "pyte==0.8.2",
            "python",
            "-B",
            "scripts/usability/er12_pty_matrix.py",
            "--bin-dir",
            "$BIN_DIR",
        ],
        "note": (
            "Rows invoke the same er12_pty_matrix.STORIES story functions in-process under "
            "classic fallback so every row (not only the first failure) is archived; on the "
            "candidate this matches the er12_pty_matrix.py CLI matrix."
        ),
    }


def run_routes_suite(
    binaries,
    fixture,
    sizes,
    modes,
    timeout,
    route_filter,
    suite_name=ROUTE_SUITE,
) -> dict:
    stories = [
        (name, story)
        for name, story in ROUTE_STORIES
        if not route_filter or name in route_filter
    ]
    rows = []
    for width, height in sizes:
        for monochrome in modes:
            size_label = f"{width}x{height}"
            for name, story in stories:
                started = time.monotonic()
                recorder = Recorder()
                ledger = GateLedger()
                with tempfile.TemporaryDirectory(
                    prefix=f"agenturm-accept-route-{name}-{width}x{height}-"
                ) as scratch:
                    try:
                        summary = story(
                            Path(scratch),
                            binaries,
                            fixture,
                            (width, height),
                            monochrome,
                            timeout,
                            recorder,
                            ledger,
                        )
                        status = "PASS"
                        detail = sanitize_diagnostic(summary)
                        failure_gate = None
                    except Exception as error:
                        status = "FAIL"
                        failure_gate = (
                            error.gate if isinstance(error, AcceptanceFailure) else None
                        )
                        detail = sanitize_diagnostic(
                            f"{failure_gate + ': ' if failure_gate else ''}{error}"
                        )[:4000]
                record = {
                    "suite": suite_name,
                    "scenario": name,
                    "size": size_label,
                    "width": width,
                    "height": height,
                    "monochrome": monochrome,
                    "mode": "monochrome" if monochrome else "normal",
                    "status": status,
                    "detail": detail,
                    "duration_s": round(time.monotonic() - started, 3),
                    "steps": recorder.steps,
                    "gates": dict(ledger.violations),
                    "failure_gate": failure_gate,
                }
                rows.append(record)
    passed = sum(1 for row in rows if row["status"] == "PASS")
    return {
        "suite": suite_name,
        "kind": "explicit acceptance route assertions with sanitized keyboard-step screens",
        "environment": (
            "default decision-first Home, classic fallback AGENTURM_CLASSIC_HOME=1, and "
            "legacy opt-in AGENTURM_EVIDENCE_INBOX=1 (through cockpit_pty --evidence-inbox)"
        ),
        "total": len(rows),
        "passed": passed,
        "failed": len(rows) - passed,
        "rows": rows,
        "route_notes": {
            "wrong_revision_pass": (
                "A passing check recorded before a later reported change is presented as "
                "Review needed/Later change warning, never as approval or exact recorded-revision pass."
            ),
            "ordinary_paths": (
                "Prompts (classic P reader), failure (N/Recorded failures), chronology "
                "(Ctrl+R fail->pass->later edit) and return fallback (no live route) are "
                "asserted without raw IDs/canary in ordinary views."
            ),
        },
    }


# --------------------------------------------------------------------------
# Preflight, self-check, reporting
# --------------------------------------------------------------------------


def run_preflight(binaries, fixture) -> dict:
    wrong = dj.validate_fixture_corpus(fixture)
    failing = dj.run_failing_controls(fixture)
    main, manifest, legacy, journeys = djh.load_decision_home_corpus()
    fixture_count = djh.validate_decision_home_corpus(main, manifest, legacy, journeys)
    checks = []
    for name, command in (
        (
            "decision_journeys_home_self_check",
            [
                sys.executable,
                "-B",
                str(ROOT / "scripts/usability/decision_journeys_home.py"),
                "--self-check",
            ],
        ),
        (
            "decision_home_fixture_validator",
            [
                sys.executable,
                "-B",
                str(DECISION_HOME_FIXTURES / "validate_fixtures.py"),
            ],
        ),
    ):
        result = run_checked_command(command, cwd=ROOT, timeout=120)
        checks.append(
            {
                "name": name,
                "command": command,
                "exit_code": result["exit_code"],
                "output_sanitized": sanitize_diagnostic(
                    result["stdout"] + result["stderr"]
                )[:4000],
            }
        )
    try:
        binary = binary_metadata(binaries)
        binary_error = None
    except Exception as error:
        binary = None
        binary_error = str(error)
    return {
        "decision_journeys_journeys": len(fixture["journeys"]),
        "decision_journeys_wrong_rejected": wrong,
        "decision_journeys_failing_controls_rejected": failing,
        "decision_home_scenarios": fixture_count,
        "harness_checks": checks,
        "binary": binary,
        "binary_error": binary_error,
    }


def self_check():
    refs = [
        ("session id", "session-secret-4e9a"),
        ("request id", "c" * 64),
        ("source id", "harness.pi.secret-source"),
        ("turn id", "turn-secret-5e7b"),
        ("workspace path", "/tmp/private-workspace/payments-web"),
    ]
    sample = (
        " Agenturm Home\n session-secret-4e9a harness.pi.secret-source "
        "turn-secret-5e7b " + "c" * 64 + " /tmp/private-workspace/payments-web\n"
    )
    sanitized = sanitize_text(
        sample + " " + CANARY + " " + PRIVATE_CANARY + " " + PRIVACY_MARKER,
        refs,
        home=Path("/tmp/private-workspace"),
        bin_dir=Path("/tmp/opencode/bin"),
    )
    for forbidden in (
        "session-secret-4e9a",
        "harness.pi.secret-source",
        "turn-secret-5e7b",
        "c" * 64,
        CANARY,
        PRIVATE_CANARY,
        PRIVACY_MARKER,
        "/tmp/private-workspace",
    ):
        require(forbidden not in sanitized, f"sanitizer leaked {forbidden!r}")
    require("$HOME" in sanitized, "sanitizer did not template home path")

    ledger = GateLedger()
    clean_required(" Agenturm Home\n Checkout review\n", refs, "self-check clean", ledger)
    try:
        clean_required(sample, refs, "self-check dirty", ledger)
    except AcceptanceFailure as error:
        require(error.gate == "raw_id_leaks_in_ordinary_views", "clean gate mismatch")
    else:
        raise ValueError("self-check accepted a raw-reference leak")
    require(ledger.violations["raw_id_leaks_in_ordinary_views"] == 1, "gate count mismatch")

    good_gap = (
        " Agenturm · Decision review\n Decision · Later change warning\n Later change warning\n"
        " A recorded check passed before a later reported edit. · The later change is not a "
        " confirmed write and\n the pass does not cover it.\n"
        " Retained evidence only · checkout not verified\n Checks\n test · failed\n test · passed\n"
    )
    detail_ledger = GateLedger()
    causal_gap_detail_required(good_gap, "self-check good gap", detail_ledger)
    exact_check_order_required(good_gap, "self-check good gap", detail_ledger)
    require(
        all(value == 0 for value in detail_ledger.violations.values()),
        "self-check good verification-gap detail was rejected",
    )

    for bad, gate, label in (
        (
            good_gap.replace("Later change warning", "Check passed for recorded revision"),
            "false_verified_outcomes",
            "wrong-revision exact pass label",
        ),
        (
            good_gap + " Approved for merge\n",
            "false_verified_outcomes",
            "wrong-revision approval claim",
        ),
        (
            good_gap + " approval granted\n",
            "false_verified_outcomes",
            "wrong-revision approval wording",
        ),
        (
            " Agenturm · Decision review\n Decision · Later change warning\n Later change warning\n"
            " A recorded check passed before a later reported edit.\n"
            " Retained evidence only · checkout not verified\n Checks\n test · failed\n test · passed\n",
            "hidden_verification_gaps",
            "hidden verification gap",
        ),
        (
            good_gap.replace(
                "test · failed\n test · passed", "test · passed\n test · failed"
            ),
            "broken_chronology",
            "reordered check chronology",
        ),
    ):
        bad_ledger = GateLedger()
        try:
            causal_gap_detail_required(bad, label, bad_ledger)
            exact_check_order_required(bad, label, bad_ledger)
        except AcceptanceFailure as error:
            require(error.gate == gate, f"{label}: expected gate {gate}, got {error.gate}")
        else:
            raise ValueError(f"self-check accepted {label}")

    fallback = (
        " Decision · Waiting for approval\n No live terminal route was verified.\n"
        " Recommended check  Read the request in saved evidence before responding.\n"
    )
    fallback_ledger = GateLedger()
    fallback_required(fallback, "self-check fallback", fallback_ledger)
    try:
        fallback_required(
            fallback + " Verified unique live tmux target\n",
            "self-check live claim",
            fallback_ledger,
        )
    except AcceptanceFailure as error:
        require(error.gate == "false_verified_outcomes", "live claim gate mismatch")
    else:
        raise ValueError("self-check accepted a false live-target claim")

    good_sel = (
        " Agenturm Home\n› Checkout review · Pi  2026-12-30 09:02:50\n"
        "  A recorded check passed before a later reported edit.\n"
    )
    bad_sel = (
        " Agenturm Home\n› Checkout review · Codex  2026-12-30 09:00:45\n"
        "  Waiting for your approval.\n"
    )
    sel_ledger = GateLedger()
    selected_owner_required(
        good_sel, "Checkout review", "Pi", "Codex", "self-check selection", sel_ledger
    )
    try:
        selected_owner_required(
            bad_sel, "Checkout review", "Pi", "Codex", "self-check wrong owner", sel_ledger
        )
    except AcceptanceFailure as error:
        require(error.gate == "wrong_owner_jumps", "wrong-owner gate mismatch")
    else:
        raise ValueError("self-check accepted a wrong-owner selection")

    require(not approval_word_present("The later change is not a confirmed write."), "approval word false positive")
    require(approval_word_present("Approved for merge"), "approval word detector failed")
    require(
        "Approved for merge" in FALSE_VERIFICATION_PHRASES,
        "false verification phrase set drifted",
    )
    print(
        "decision_acceptance self-check: PASS · sanitizer, raw-ID gate, wrong-revision "
        "not-approval, hidden-gap, chronology order, return fallback, live-claim, and "
        "wrong-owner selection controls verified"
    )


def summarize_suite(suite: dict) -> dict:
    return {
        "suite": suite["suite"],
        "kind": suite.get("kind"),
        "environment": suite.get("environment"),
        "total": suite["total"],
        "passed": suite["passed"],
        "failed": suite["failed"],
        "rows": suite["rows"],
        **{
            key: value
            for key, value in suite.items()
            if key
            not in {
                "suite",
                "kind",
                "environment",
                "total",
                "passed",
                "failed",
                "rows",
            }
        },
    }


def build_report(
    *,
    expected_sha: str,
    binaries: Path,
    preflight: dict,
    suites: dict,
    generated_at: str,
    commands: list,
    script_path: Path,
) -> dict:
    all_rows = []
    failures = []
    for suite_name in SUITE_ORDER:
        suite = suites.get(suite_name)
        if not suite:
            continue
        all_rows.extend(suite["rows"])
        for row in suite["rows"]:
            if row["status"] != "PASS":
                failures.append(
                    {
                        "suite": suite_name,
                        "scenario": row["scenario"],
                        "size": row["size"],
                        "mode": row["mode"],
                        "failure_gate": row.get("failure_gate"),
                        "detail": row["detail"],
                        "steps": row.get("steps", []),
                    }
                )
    passed = sum(1 for row in all_rows if row["status"] == "PASS")
    observed_gates = {name: 0 for name in GATE_NAMES}
    route_failures = 0
    route_suite = suites.get(ROUTE_SUITE)
    if route_suite:
        for row in route_suite["rows"]:
            if row["status"] != "PASS":
                route_failures += 1
                for name in GATE_NAMES:
                    observed_gates[name] += int(row.get("gates", {}).get(name, 0))
            else:
                for name in GATE_NAMES:
                    observed_gates[name] += int(row.get("gates", {}).get(name, 0))
    all_suites_passed = passed == len(all_rows) and len(all_rows) > 0
    required_zero_ok = all(observed_gates[name] == 0 for name in REQUIRED_ZERO_GATES)
    gate_status = "PASS" if all_suites_passed and required_zero_ok else "FAIL"
    git = git_metadata(expected_sha)
    report = {
        "schema": SCHEMA,
        "acceptance_owner": ACCEPTANCE_OWNER,
        "generated_at_utc": generated_at,
        "evidence": {
            "class": EVIDENCE_KIND,
            "is_human_result": False,
            "is_live_qualified": False,
            "synthetic_only": True,
            "isolated_synthetic_homes": True,
            "human_or_live_results": {
                "status": "not_run",
                "participants": 0,
                "human_timings": [],
                "human_answers": 0,
                "live_qualified_cells": 0,
                "note": (
                    "No human participants, human timings, human correctness answers, live "
                    "runtime qualification, native terminal/macOS run, network, real archive "
                    "or operator database were used. All evidence below is automated PTY replay "
                    "on synthetic metadata-only homes."
                ),
            },
        },
        "sha_key": {
            "pinned_candidate_sha": expected_sha,
            "candidate_short": expected_sha[:8],
            "archive_key": f"{expected_sha[:8]}-automated-pty",
            "worktree_head_sha": git["head_sha"],
            "candidate_git": git,
            "binary": preflight.get("binary"),
            "harness_script": {
                "path": str(script_path.relative_to(ROOT)),
                "sha256": sha256_file(script_path),
            },
            "fixture_corpora": fixture_corpus_metadata(),
        },
        "host": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "python": platform.python_version(),
            "mode": "Linux PTY + pyte in-process screen; not desktop/macOS/native",
        },
        "sizes": [f"{width}x{height}" for width, height in SIZES],
        "modes": ["normal", "monochrome"],
        "preflight": preflight,
        "acceptance_gates": {
            "required_zero": {name: 0 for name in REQUIRED_ZERO_GATES},
            "observed": observed_gates,
            "route_failures": route_failures,
            "all_pty_rows": len(all_rows),
            "all_pty_rows_passed": all_suites_passed,
            "gate_status": gate_status,
        },
        "suites": {name: suites[name] for name in SUITE_ORDER if name in suites},
        "summary": {
            "total_rows": len(all_rows),
            "passed": passed,
            "failed": len(all_rows) - passed,
            "all_suites_passed": all_suites_passed,
            "gate_status": gate_status,
            "suite_counts": {
                name: {
                    "total": suites[name]["total"],
                    "passed": suites[name]["passed"],
                    "failed": suites[name]["failed"],
                }
                for name in SUITE_ORDER
                if name in suites
            },
        },
        "failures": failures,
        "limitations": [
            "Automated synthetic PTY replay only (Linux + pyte, 60x18/80x24/120x30, normal and monochrome); not a desktop/macOS/native terminal run.",
            "No human participants, human timings, human answers, productivity claim or voluntary-use observation; human gate remains unrun.",
            "No live runtime, native transcript, real archive, operator database, network, tmux or live terminal handoff qualification; every home is disposable synthetic metadata.",
            "Screens archive pyte-rendered text from the candidate binary; other terminal font/wrap implementations are not covered.",
            "Raw references and fixture canaries are redacted from archived screens/failures; technical provenance was asserted only behind explicit '#' receipt hops in the existing matrix.",
        ],
        "wiring_diff": (
            "none: only new scripts/usability/decision_acceptance.py and its "
            "decision_acceptance.json/.md archive outputs are owned; no shared roots, "
            "existing harness scripts or production code changed"
        ),
        "harness_commands": commands,
    }
    return report


def render_markdown(report: dict) -> str:
    sha = report["sha_key"]
    summary = report["summary"]
    gates = report["acceptance_gates"]
    lines = [
        "# Decision Home terminal acceptance archive (automated PTY only)",
        "",
        f"- Ticket / owner: `{report['acceptance_owner']}`",
        f"- Pinned candidate source SHA: `{sha['pinned_candidate_sha']}` (`{sha['candidate_short']}`)",
        f"- Worktree HEAD at run: `{sha['worktree_head_sha']}`",
        f"- Candidate Rust sources match pinned base: `{sha['candidate_git']['candidate_rust_sources_match_pinned']}`",
        f"- Harness script: `{sha['harness_script']['path']}` · SHA-256 `{sha['harness_script']['sha256']}`",
        f"- Binary: `{sha['binary']['bin_dir'] if sha['binary'] else 'unavailable'}`",
        f"- `agenturm` SHA-256: `{sha['binary']['sha256']['agenturm'] if sha['binary'] else 'unavailable'}`",
        f"- `agenturm` version: `{sha['binary']['version'] if sha['binary'] else 'unavailable'}`",
        f"- Generated at UTC: `{report['generated_at_utc']}`",
        f"- Evidence class: **{report['evidence']['class']}** (not human/live)",
        f"- Archive key: `{sha['archive_key']}`",
        "",
        "## Evidence boundary",
        "",
        "This archive is automated synthetic PTY replay on fresh disposable homes. It is not",
        "human evidence and not live/native qualification. Human results are explicitly",
        f"`{report['evidence']['human_or_live_results']['status']}` with "
        f"`{report['evidence']['human_or_live_results']['participants']}` participants; no human",
        "timings or answers are recorded. No operator database, native transcript, real archive,",
        "network, tmux or live runtime was opened or claimed.",
        "",
        "## Suite results",
        "",
        "| Suite | Total | Passed | Failed | Environment |",
        "| --- | ---: | ---: | ---: | --- |",
    ]
    for name in SUITE_ORDER:
        suite = report["suites"].get(name)
        if not suite:
            continue
        lines.append(
            f"| `{name}` | {suite['total']} | {suite['passed']} | {suite['failed']} | "
            f"{suite.get('environment', '')} |"
        )
    lines.extend(
        [
            "",
            f"Overall: **{summary['passed']}/{summary['total_rows']} rows passed**, "
            f"{summary['failed']} failed; gate status **{summary['gate_status']}**.",
            "",
            "## Acceptance gates",
            "",
            "| Gate | Required | Observed violations |",
            "| --- | ---: | ---: |",
        ]
    )
    for name in REQUIRED_ZERO_GATES:
        lines.append(
            f"| `{name}` | {gates['required_zero'][name]} | {gates['observed'][name]} |"
        )
    lines.extend(
        [
            f"| other route gates | 0 | {sum(gates['observed'][name] for name in GATE_NAMES if name not in REQUIRED_ZERO_GATES)} |",
            "",
            "## Sanitized failures",
            "",
        ]
    )
    if not report["failures"]:
        lines.append("None.")
    else:
        for failure in report["failures"]:
            lines.append(
                f"- **{failure['suite']} · {failure['scenario']} · {failure['size']} "
                f"{failure['mode']}**"
                f"{' · gate `' + failure['failure_gate'] + '`' if failure.get('failure_gate') else ''}: "
                f"{failure['detail']}"
            )
            if failure.get("steps"):
                lines.append(
                    f"  - Archived sanitized steps: {len(failure['steps'])} (see JSON archive)"
                )
    lines.extend(
        [
            "",
            "## Acceptance route coverage (automated)",
            "",
        ]
    )
    route_suite = report["suites"].get(ROUTE_SUITE)
    if route_suite:
        for row in route_suite["rows"]:
            if row["status"] == "PASS":
                lines.append(
                    f"- `{row['scenario']}` · {row['size']} {row['mode']}: {row['detail']}"
                )
            else:
                lines.append(
                    f"- **FAIL** `{row['scenario']}` · {row['size']} {row['mode']}: "
                    f"{row['detail']}"
                )
    else:
        lines.append("Route suite was not run (filtered run).")
    lines.extend(
        [
            "",
            "## Sanitized step archive",
            "",
            "Per-step keyboard sequences and sanitized terminal screens for every acceptance route",
            "row are stored in `scripts/usability/decision_acceptance.json` under",
            "`suites.acceptance_routes.rows[].steps` (canaries, fixture references, raw IDs and",
            "paths redacted). Failures are stored both in `failures` and in their suite rows.",
            "",
            "## Limitations",
            "",
        ]
    )
    for limitation in report["limitations"]:
        lines.append(f"- {limitation}")
    lines.extend(
        [
            "",
            "## Reproduction",
            "",
            "```sh",
            "UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \\",
            "  scripts/usability/decision_acceptance.py \\",
            "  --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug \\",
            "  --output-json scripts/usability/decision_acceptance.json \\",
            "  --output-md scripts/usability/decision_acceptance.md",
            "",
            "python3 -B scripts/usability/decision_acceptance.py --self-check",
            "```",
            "",
            "Internal suites also replay:",
            "",
            "```sh",
            "UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \\",
            "  scripts/usability/decision_journeys_home.py \\",
            "  --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug",
            "",
            "AGENTURM_CLASSIC_HOME=1 UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \\",
            "  scripts/usability/decision_journeys_home.py --control \\",
            "  --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug",
            "",
            "AGENTURM_CLASSIC_HOME=1 UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \\",
            "  scripts/usability/er12_pty_matrix.py \\",
            "  --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug",
            "```",
            "",
            "## Wiring diff",
            "",
            report["wiring_diff"],
            "",
        ]
    )
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--self-check", action="store_true", help="run pure offline controls")
    parser.add_argument("--bin-dir", type=Path, help="directory with candidate binaries")
    parser.add_argument(
        "--expected-sha",
        default=PINNED_CANDIDATE_SHA,
        help="pinned candidate source SHA that product sources/binary must match",
    )
    parser.add_argument("--size", action="append", help="limit to WxH (repeatable)")
    parser.add_argument("--mode", choices=["normal", "monochrome"], action="append")
    parser.add_argument(
        "--suite",
        action="append",
        choices=sorted(SUITE_FILTERS),
        help="limit to a suite (repeatable)",
    )
    parser.add_argument(
        "--route",
        action="append",
        choices=ROUTE_NAMES,
        help="limit acceptance route scenarios (repeatable)",
    )
    parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT)
    parser.add_argument("--output-json", type=Path, default=DEFAULT_JSON)
    parser.add_argument("--output-md", type=Path, default=DEFAULT_MD)
    parser.add_argument("--no-write", action="store_true", help="do not write archive files")
    args = parser.parse_args()

    if args.self_check:
        try:
            self_check()
        except Exception as error:
            print(f"decision_acceptance self-check FAILED: {error}", file=sys.stderr)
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

    binaries = args.bin_dir.resolve()
    sizes = parse_sizes(args.size)
    modes = parse_modes(args.mode)
    selected_suites = (
        {SUITE_FILTERS[value] for value in args.suite}
        if args.suite
        else set(SUITE_ORDER)
    )
    git = git_metadata(args.expected_sha)
    if not git["expected_is_ancestor_of_head"]:
        print(
            f"pinned candidate SHA {args.expected_sha} is not an ancestor of "
            f"HEAD {git['head_sha']}",
            file=sys.stderr,
        )
        return 2
    if not git["candidate_rust_sources_match_pinned"]:
        print(
            f"candidate Rust sources/Cargo manifests differ from pinned base "
            f"{args.expected_sha}; refusing to qualify a different product revision",
            file=sys.stderr,
        )
        return 2
    try:
        fixture = dj.load_fixture()
        preflight = run_preflight(binaries, fixture)
    except Exception as error:
        print(f"preflight failed: {error}", file=sys.stderr)
        return 2
    if preflight.get("binary_error"):
        print(f"binary preflight failed: {preflight['binary_error']}", file=sys.stderr)
        return 2
    for check in preflight["harness_checks"]:
        if check["exit_code"] != 0:
            print(
                f"preflight harness check {check['name']} failed: "
                f"{first_line(check['output_sanitized'])}",
                file=sys.stderr,
            )
            return 2

    print(
        f"preflight PASS · candidate {args.expected_sha[:8]} · "
        f"{preflight['decision_journeys_journeys']} journeys, "
        f"{preflight['decision_journeys_wrong_rejected']} wrong rejected, "
        f"{preflight['decision_home_scenarios']} decision_home scenarios; "
        "automated synthetic PTY evidence only (no human/live results)"
    )

    suites = {}
    if MATRIX_SUITE in selected_suites:
        print("running decision_home_journey_matrix (42-case decision_journeys_home.py)…")
        suites[MATRIX_SUITE] = run_decision_journeys_home_subprocess(
            binaries,
            fixture,
            sizes,
            modes,
            args.timeout,
            control_arm=False,
            suite_name=MATRIX_SUITE,
        )
        suite = suites[MATRIX_SUITE]
        print(
            f"  {MATRIX_SUITE}: {suite['passed']}/{suite['total']} passed, "
            f"{suite['failed']} failed"
        )
    if CONTROL_SUITE in selected_suites:
        print("running classic_baseline_control (AGENTURM_CLASSIC_HOME=1 control arm)…")
        suites[CONTROL_SUITE] = run_decision_journeys_home_subprocess(
            binaries,
            fixture,
            sizes,
            modes,
            args.timeout,
            control_arm=True,
            suite_name=CONTROL_SUITE,
        )
        suite = suites[CONTROL_SUITE]
        print(
            f"  {CONTROL_SUITE}: {suite['passed']}/{suite['total']} passed, "
            f"{suite['failed']} failed"
        )
    if ER12_SUITE in selected_suites:
        print("running er12_cockpit_regression (ER-12 stories under classic fallback)…")
        suites[ER12_SUITE] = run_er12_suite(binaries, fixture, sizes, modes)
        suite = suites[ER12_SUITE]
        print(
            f"  {ER12_SUITE}: {suite['passed']}/{suite['total']} passed, "
            f"{suite['failed']} failed"
        )
    if ROUTE_SUITE in selected_suites:
        print("running acceptance_routes (explicit route gates + sanitized steps)…")
        suites[ROUTE_SUITE] = run_routes_suite(
            binaries,
            fixture,
            sizes,
            modes,
            args.timeout,
            set(args.route or ()),
        )
        suite = suites[ROUTE_SUITE]
        print(
            f"  {ROUTE_SUITE}: {suite['passed']}/{suite['total']} passed, "
            f"{suite['failed']} failed"
        )

    generated_at = datetime.now(UTC).isoformat(timespec="seconds").replace("+00:00", "Z")
    commands = [
        "UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B "
        "scripts/usability/decision_acceptance.py --bin-dir $BIN_DIR "
        "--output-json scripts/usability/decision_acceptance.json "
        "--output-md scripts/usability/decision_acceptance.md",
        "UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B "
        "scripts/usability/decision_journeys_home.py --bin-dir $BIN_DIR",
        "AGENTURM_CLASSIC_HOME=1 UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 "
        "python -B scripts/usability/decision_journeys_home.py --control --bin-dir $BIN_DIR",
        "AGENTURM_CLASSIC_HOME=1 UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 "
        "python -B scripts/usability/er12_pty_matrix.py --bin-dir $BIN_DIR",
    ]
    report = build_report(
        expected_sha=args.expected_sha,
        binaries=binaries,
        preflight=preflight,
        suites=suites,
        generated_at=generated_at,
        commands=commands,
        script_path=Path(__file__).resolve(),
    )
    if not args.no_write:
        args.output_json.parent.mkdir(parents=True, exist_ok=True)
        args.output_json.write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
        args.output_md.parent.mkdir(parents=True, exist_ok=True)
        args.output_md.write_text(render_markdown(report), encoding="utf-8")
        print(f"archive written: {args.output_json}")
        print(f"archive written: {args.output_md}")
    summary = report["summary"]
    print(
        f"decision_acceptance {summary['gate_status']}: "
        f"{summary['passed']}/{summary['total_rows']} rows passed, "
        f"{summary['failed']} failed · gates: "
        + ", ".join(
            f"{name}={report['acceptance_gates']['observed'][name]}"
            for name in REQUIRED_ZERO_GATES
        )
        + f" · evidence={report['evidence']['class']} (human/live results not run)"
    )
    return 0 if summary["all_suites_passed"] and summary["gate_status"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
