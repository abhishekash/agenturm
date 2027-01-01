#!/usr/bin/env python3
"""Focused PR #739 repair acceptance using synthetic fixtures and offscreen VTE.

Exercises only the repaired paths:
- discoverable/explicit assistant-reply access (no grant, cancel, approve, revoke)
- live revocation with Overview visible and with the reply reader open
- preserved original assignment across follow-ups and pending/completed states
- long replies around the 8 KiB/16 KiB bounds and Unicode cut
- Overview legibility / contradiction distinction at 80x24

Uses /tmp/opencode roots and `ux33_fixtures.py` synthetic builders only. No
personal histories, grants, paid calls, or human timing claims.
"""

from __future__ import annotations

import argparse
import json
import shutil
import sys
import time
from datetime import UTC, datetime
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

from ux32_review import VteSession  # noqa: E402
from ux33_review import (  # noqa: E402
    Capture,
    select_row,
    sha256_file,
    wait_for,
)
import ux33_fixtures as fixtures  # noqa: E402

CANARY = fixtures.CANARY
REPLY_REVIEW_TOKEN = "Reviewed the checkout retry path"
REPLY_REVIEW_SECOND = "Restore the flag before retrying"
REPLY_FOLLOWUP_FINAL = fixtures.REPLY_FOLLOWUP_FINAL
REPLY_FOLLOWUP_REQUEST = fixtures.REQUEST_FOLLOWUP
REPLY_LONG_PREFIX = "Reviewed the payment retry path. Conclusion: restore the refund flag"


class CaseResult:
    def __init__(self, name: str):
        self.name = name
        self.checks: list[dict] = []
        self.frames: list[dict] = []
        self.errors: list[str] = []
        self.timings_ms: list[float] = []

    def check(self, check_id: str, passed: bool, detail: str) -> None:
        self.checks.append({"id": check_id, "status": "pass" if passed else "fail", "detail": detail[:500]})

    def error(self, detail: str) -> None:
        self.errors.append(detail[:600])

    def passed(self) -> bool:
        return not self.errors and all(c["status"] == "pass" for c in self.checks)

    def to_dict(self) -> dict:
        return {
            "case": self.name,
            "passed": self.passed(),
            "checks": self.checks,
            "errors": self.errors,
            "timings_ms": self.timings_ms,
            "frames": self.frames,
        }


def fresh_root(base: Path, name: str) -> Path:
    path = base / name
    if path.exists():
        shutil.rmtree(path)
    path.mkdir(parents=True)
    return path


def open_overview(session: VteSession, title: str, timeout: float = 12.0) -> str:
    session.wait(["command center", title], timeout=timeout, label="roster")
    session.settle(quiet=0.2, timeout=1.5)
    select_row(session, title)
    session.settle(quiet=0.15, timeout=1.0)
    session.key("\r")
    text = wait_for(
        session,
        lambda t: "Overview" in t and title in t and "Loading" not in t,
        timeout,
        "Overview",
    )
    session.settle(quiet=0.35, timeout=2.5)
    return text


def wait_text(
    session: VteSession,
    needle: str,
    *,
    timeout: float = 6.0,
    absent: list[str] | None = None,
    label: str = "text",
) -> tuple[str, float]:
    start = time.monotonic()
    deadline = start + timeout
    last = ""
    while time.monotonic() < deadline:
        session.pump(0.05)
        last = session.text()
        if needle in last and not any(token in last for token in (absent or [])):
            return last, (time.monotonic() - start) * 1000.0
    raise TimeoutError(f"{label}: missing {needle!r} / absent {absent!r}\n--- screen ---\n{last}")


def wait_absent(
    session: VteSession,
    tokens: list[str],
    *,
    timeout: float = 5.0,
    label: str = "absence",
) -> tuple[str, float]:
    start = time.monotonic()
    deadline = start + timeout
    last = ""
    while time.monotonic() < deadline:
        session.pump(0.05)
        last = session.text()
        if all(token not in last for token in tokens):
            return last, (time.monotonic() - start) * 1000.0
    raise TimeoutError(f"{label}: still present {tokens!r}\n--- screen ---\n{last}")


def capture(case: CaseResult, cap: Capture, session: VteSession, label: str) -> None:
    saved = cap.frame(session, label)
    case.frames.append(
        {
            "label": label,
            "size": saved["size"],
            "png": saved["png"],
            "txt": saved["text"],
            "png_sha256": saved["png_sha256"],
            "text_sha256": saved["text_sha256"],
        }
    )


def assert_no_canary(case: CaseResult, text: str, label: str) -> None:
    leaked = [token for token in (CANARY, CANARY + "-reasoning", CANARY + "-read-output") if token in text]
    case.check("privacy-canary", not leaked, f"{label}: leaked={leaked}")


def check_no_waiting_for_completed(case: CaseResult, text: str, label: str) -> None:
    case.check(
        "completed-not-waiting",
        "Waiting for a reply" not in text,
        f"{label}: must not say Waiting for a reply",
    )


def inspect_overview_text(case: CaseResult, text: str, label: str) -> None:
    case.check("overview-visible", "Overview" in text and "You asked" in text, label)
    case.check("no-recorded-boilerplate", "Request  Recorded" not in text and "Reported outcome  Completed" not in text, label)
    case.check("no-generic-evidence-label", "Open exact evidence" not in text, label)


def build(fx_module, name: str, root: Path, bin_dir: Path, **kwargs):
    builder = fx_module.BUILDERS[name]
    root.mkdir(parents=True, exist_ok=True)
    return builder(root, bin_dir, **kwargs)


def case_access(bin_dir: Path, review_root: Path, root: Path, label: str) -> CaseResult:
    case = CaseResult("access")
    cap = Capture(arm=label, bin_dir=bin_dir, review_root=review_root, scenario="access", cols=80, rows=24)
    f, meta = build(fixtures, "review-no-checks", fresh_root(root, "access"), bin_dir, grant=False)
    title = meta["title"]
    session = VteSession(bin_dir / "agenturm", f.home, f.db, 80, 24)
    session.private_sentinels = []
    try:
        open_overview(session, title)
        text = session.text()
        capture(case, cap, session, "access-denied-overview")
        assert_no_canary(case, text, "denied overview")
        inspect_overview_text(case, text, "denied overview")
        case.check("denied-request-visible", "checkout retry path" in text, "request shown without grant")
        case.check("denied-reply-absent", REPLY_REVIEW_TOKEN not in text and "drop the refund flag" not in text, "reply hidden without grant")
        case.check(
            "discoverable-access-action",
            "Reply access" in text and ("a inspect" in text or "review access" in text),
            "visible access action advertises how to inspect/approve",
        )
        if label == "candidate":
            # Confirmation screen: exact source, what access permits, revoke path.
            session.key("a")
            modal, _ = wait_text(session, "Permits:", timeout=3.0, label="access modal")
            capture(case, cap, session, "access-confirm-modal")
            case.check("modal-exact-source", meta["source"] in modal, "exact source id shown")
            case.check(
                "modal-permits",
                ("visible" in modal.lower() or "answer" in modal.lower())
                and ("prompt" in modal.lower() or "local" in modal.lower()),
                "what access permits explained",
            )
            case.check("modal-revoke-path", "content revoke" in modal and "opencode.assistant_text" in modal, "revoke command/control shown")
            case.check("modal-explicit-confirm", "Enter" in modal and "Esc" in modal, "explicit confirm/cancel")
            case.check("modal-no-reply-body", REPLY_REVIEW_TOKEN not in modal, "no private body in modal")
            session.key("\x1b")
            back = session.wait(
                ["Reply access"],
                absent=["Permits:", "Enter approve"],
                timeout=3.0,
                label="modal cancel",
            )
            capture(case, cap, session, "access-cancelled")
            case.check(
                "cancel-safe",
                "Reply access" in back and REPLY_REVIEW_TOKEN not in " ".join(back.split()),
                "cancel keeps denial safe",
            )
            # Confirm approve.
            session.key("a")
            wait_text(session, "Permits:", timeout=3.0, label="access modal reopen")
            session.key("\r")
            approved, _ = wait_text(session, REPLY_REVIEW_TOKEN, timeout=8.0, label="approval reply")
            session.settle(quiet=0.35, timeout=2.0)
            approved = session.text()
            capture(case, cap, session, "access-approved-overview")
            case.check("approval-shows-reply", REPLY_REVIEW_TOKEN in approved, "approved reply appears")
            case.check("approval-shows-access", "Reply access" in approved and "a inspect or revoke" in approved, "granted state/revoke route visible")
            # Revoke from the UI confirmation screen.
            session.key("a")
            modal2, _ = wait_text(session, "Permits:", timeout=3.0, label="granted modal")
            capture(case, cap, session, "access-granted-modal")
            case.check("granted-modal-revoke", "x" in modal2 and "revoke" in modal2.lower(), "explicit revoke action shown")
            session.key("x")
            wait_absent(
                session,
                [REPLY_REVIEW_TOKEN, "drop the refund flag", "Permits:"],
                timeout=8.0,
                label="ui revoke",
            )
            revoked, _ = wait_text(
                session, "Reply access", timeout=5.0, label="revoked overview refreshed"
            )
            capture(case, cap, session, "access-revoked-overview")
            case.check("ui-revoke-clears", REPLY_REVIEW_TOKEN not in revoked and "drop the refund flag" not in revoked, "UI revoke clears reply")
            case.check("ui-revoke-denied-state", "Reply access" in revoked, "denied state remains discoverable after revoke")
    except Exception as exc:  # noqa: BLE001
        case.error(f"access: {type(exc).__name__}: {exc}")
        try:
            capture(case, cap, session, "access-failure-state")
        except Exception:
            pass
    finally:
        session.close()
    return case


def case_revocation(bin_dir: Path, review_root: Path, root: Path, label: str) -> CaseResult:
    case = CaseResult("revocation")
    title = "Checkout review"
    # A. Revoke while Overview is visible.
    cap = Capture(arm=label, bin_dir=bin_dir, review_root=review_root, scenario="revocation-overview", cols=80, rows=24)
    f, meta = build(fixtures, "review-no-checks", fresh_root(root, "revocation-overview"), bin_dir, grant=True)
    session = VteSession(bin_dir / "agenturm", f.home, f.db, 80, 24)
    session.private_sentinels = []
    try:
        open_overview(session, title)
        wait_text(session, REPLY_REVIEW_TOKEN, timeout=8.0, label="overview reply")
        session.settle(quiet=0.25, timeout=1.5)
        before = session.text()
        capture(case, cap, session, "revocation-overview-before")
        case.check("overview-before-has-reply", REPLY_REVIEW_TOKEN in before and "r read agent reply" in before, "reply + r hint visible before revoke")
        fixtures.set_assistant_grant(f, Path(meta["config"]), meta["source"], enable=False)
        start = time.monotonic()
        after, _ = wait_absent(
            session,
            [REPLY_REVIEW_TOKEN, "drop the refund flag", "Restore the flag", "r read agent reply"],
            timeout=4.0,
            label="overview revoked",
        )
        elapsed = (time.monotonic() - start) * 1000.0
        case.timings_ms.append(round(elapsed, 1))
        capture(case, cap, session, "revocation-overview-after")
        case.check("overview-cleared", REPLY_REVIEW_TOKEN not in after, "old reply cleared after external revoke")
        case.check("overview-cleared-fast", elapsed < 2500.0, f"cleared in {elapsed:.0f} ms after CLI revoke")
        # Idle redraw, resize, Back and re-entry cannot resurrect it.
        session.pump(0.8)
        idle = session.text()
        case.check("idle-no-resurrection", REPLY_REVIEW_TOKEN not in idle, "idle redraw stayed clear")
        session.resize(110, 30)
        resized = session.text()
        case.check("resize-no-resurrection", REPLY_REVIEW_TOKEN not in resized, "resize stayed clear")
        session.resize(80, 24)
        session.key("\x1b")
        roster = wait_for(session, lambda t: "command center" in t, 3.0, "roster after back")
        case.check("back-roster-no-reply", REPLY_REVIEW_TOKEN not in roster, "Back to roster has no reply")
        session.settle(quiet=0.2, timeout=1.0)
        select_row(session, title)
        session.key("\r")
        reentry = wait_for(session, lambda t: "Overview" in t and title in t and "Loading" not in t, 8.0, "re-entry overview")
        session.settle(quiet=0.4, timeout=2.0)
        reentry = session.text()
        capture(case, cap, session, "revocation-reentry")
        case.check("reentry-no-resurrection", REPLY_REVIEW_TOKEN not in reentry, "re-entry stayed clear")
        case.check("reentry-status-visible", "Reply access" in reentry or "Permission" in reentry or "Denied" in reentry, "status/action visible after re-entry")
    except Exception as exc:  # noqa: BLE001
        case.error(f"revocation overview: {type(exc).__name__}: {exc}")
        try:
            capture(case, cap, session, "revocation-overview-failure")
        except Exception:
            pass
    finally:
        session.close()

    # B. Revoke while the full reply reader is open.
    cap = Capture(arm=label, bin_dir=bin_dir, review_root=review_root, scenario="revocation-reader", cols=80, rows=24)
    f, meta = build(fixtures, "review-no-checks", fresh_root(root, "revocation-reader"), bin_dir, grant=True)
    session = VteSession(bin_dir / "agenturm", f.home, f.db, 80, 24)
    session.private_sentinels = []
    try:
        open_overview(session, title)
        wait_text(session, REPLY_REVIEW_TOKEN, timeout=8.0, label="overview reply")
        session.settle(quiet=0.2, timeout=1.0)
        session.key("r")
        reader, _ = wait_text(session, "Agent reply", timeout=6.0, label="reply reader")
        wait_text(session, REPLY_REVIEW_SECOND, timeout=4.0, label="reply reader body")
        capture(case, cap, session, "revocation-reader-before")
        case.check("reader-before-open", "Agent reply" in session.text() and REPLY_REVIEW_TOKEN in session.text(), "reader open before revoke")
        fixtures.set_assistant_grant(f, Path(meta["config"]), meta["source"], enable=False)
        start = time.monotonic()
        after, _ = wait_absent(
            session,
            [REPLY_REVIEW_TOKEN, "drop the refund flag", "Restore the flag"],
            timeout=5.0,
            label="reader revoked",
        )
        elapsed = (time.monotonic() - start) * 1000.0
        case.timings_ms.append(round(elapsed, 1))
        capture(case, cap, session, "revocation-reader-after")
        case.check("reader-cleared", REPLY_REVIEW_TOKEN not in after, "open reader body cleared after external revoke")
        case.check("reader-cleared-fast", elapsed < 3000.0, f"reader cleared in {elapsed:.0f} ms")
        case.check("reader-closed-to-overview", "Overview" in after and "r read agent reply" not in after, "returned to cleared Overview without reply shortcut")
        # Escape must not repaint cached reply in Overview.
        if "Overview" in after:
            session.key("\x1b")
            session.settle(quiet=0.2, timeout=1.0)
            if "command center" not in session.text():
                session.key("\r")
                wait_for(session, lambda t: "Overview" in t and title in t, 5.0, "overview after Esc")
                session.settle(quiet=0.3, timeout=1.5)
            esc = session.text()
            capture(case, cap, session, "revocation-reader-escape")
            case.check("escape-no-repaint", REPLY_REVIEW_TOKEN not in esc, "Esc never repaints revoked reply")
    except Exception as exc:  # noqa: BLE001
        case.error(f"revocation reader: {type(exc).__name__}: {exc}")
        try:
            capture(case, cap, session, "revocation-reader-failure")
        except Exception:
            pass
    finally:
        session.close()

    # C. Fresh denied read: revoke then immediately press r; old excerpt clears.
    cap = Capture(arm=label, bin_dir=bin_dir, review_root=review_root, scenario="revocation-fresh-read", cols=80, rows=24)
    f, meta = build(fixtures, "review-no-checks", fresh_root(root, "revocation-fresh-read"), bin_dir, grant=True)
    session = VteSession(bin_dir / "agenturm", f.home, f.db, 80, 24)
    session.private_sentinels = []
    try:
        open_overview(session, title)
        wait_text(session, REPLY_REVIEW_TOKEN, timeout=8.0, label="fresh-read overview reply")
        session.settle(quiet=0.2, timeout=1.0)
        fixtures.set_assistant_grant(f, Path(meta["config"]), meta["source"], enable=False)
        session.key("r")
        after, _ = wait_absent(
            session,
            [REPLY_REVIEW_TOKEN, "drop the refund flag", "Restore the flag"],
            timeout=4.0,
            label="fresh denied read cleared",
        )
        capture(case, cap, session, "revocation-fresh-read-after")
        case.check("fresh-denied-read-clears", REPLY_REVIEW_TOKEN not in after, "rejected fresh read cleared cached excerpt immediately")
        case.check(
            "fresh-denied-explanation",
            any(word in after.lower() for word in ["permission", "denied", "not shared", "revok", "approval", "unavailable", "stale"]),
            "refusal explanation visible",
        )
    except Exception as exc:  # noqa: BLE001
        case.error(f"fresh denied read: {type(exc).__name__}: {exc}")
        try:
            capture(case, cap, session, "revocation-fresh-read-failure")
        except Exception:
            pass
    finally:
        session.close()
    return case


def case_assignment(bin_dir: Path, review_root: Path, root: Path, label: str) -> CaseResult:
    case = CaseResult("assignment")
    # Follow-up preserves original assignment.
    cap = Capture(arm=label, bin_dir=bin_dir, review_root=review_root, scenario="followup", cols=80, rows=24)
    f, meta = build(fixtures, "followup", fresh_root(root, "followup"), bin_dir, grant=True)
    session = VteSession(bin_dir / "agenturm", f.home, f.db, 80, 24)
    session.private_sentinels = []
    try:
        open_overview(session, meta["title"])
        try:
            wait_text(session, REPLY_FOLLOWUP_FINAL, timeout=8.0, label="followup reply")
        except Exception:
            pass
        session.settle(quiet=0.35, timeout=2.0)
        text = session.text()
        capture(case, cap, session, "followup-overview")
        assert_no_canary(case, text, "followup")
        case.check("followup-original-assignment", REPLY_FOLLOWUP_REQUEST in text, "earliest assignment remains visible")
        case.check("followup-latest-instruction", "Go ahead" in text, "distinct follow-up instruction preserved")
        case.check("followup-paired-reply", REPLY_FOLLOWUP_FINAL in text, "reply paired to latest turn")
    except Exception as exc:  # noqa: BLE001
        case.error(f"followup: {type(exc).__name__}: {exc}")
    finally:
        session.close()

    # Pending third turn does not inherit old reply.
    cap = Capture(arm=label, bin_dir=bin_dir, review_root=review_root, scenario="pending-third", cols=80, rows=24)
    f, meta = build(fixtures, "pending-third", fresh_root(root, "pending-third"), bin_dir, grant=True)
    session = VteSession(bin_dir / "agenturm", f.home, f.db, 80, 24)
    session.private_sentinels = []
    try:
        open_overview(session, meta["title"])
        try:
            wait_text(session, "settlement ledger", timeout=8.0, label="pending third question")
        except Exception:
            pass
        session.settle(quiet=0.35, timeout=2.0)
        text = session.text()
        capture(case, cap, session, "pending-third-overview")
        case.check("pending-third-question", "settlement ledger" in text, "latest pending question surfaced")
        case.check("pending-third-no-old-reply", "timeout now retries once" not in text and "First reply" not in text and "Second reply" not in text, "old reply not paired")
        case.check(
            "pending-has-explicit-state",
            "Waiting for a reply" in text or "No reply captured" in text,
            "unanswered request has an explicit answer state and no inherited reply",
        )
    except Exception as exc:  # noqa: BLE001
        case.error(f"pending-third: {type(exc).__name__}: {exc}")
    finally:
        session.close()

    # Completed run without visible reply is not "Waiting".
    cap = Capture(arm=label, bin_dir=bin_dir, review_root=review_root, scenario="completed-no-reply", cols=80, rows=24)
    f, meta = build(fixtures, "completed-no-reply", fresh_root(root, "completed-no-reply"), bin_dir, grant=True)
    session = VteSession(bin_dir / "agenturm", f.home, f.db, 80, 24)
    session.private_sentinels = []
    try:
        open_overview(session, meta["title"])
        try:
            wait_text(session, "settlement worker", timeout=8.0, label="completed no-reply request")
        except Exception:
            pass
        session.settle(quiet=0.35, timeout=2.0)
        text = session.text()
        capture(case, cap, session, "completed-no-reply-overview")
        case.check("completed-no-reply-request", "settlement worker" in text, "request remains visible")
        check_no_waiting_for_completed(case, text, "completed no reply")
        case.check("completed-no-reply-status", "No reply captured" in text or "No visible reply" in text, "completed-without-reply is labelled usefully")
    except Exception as exc:  # noqa: BLE001
        case.error(f"completed-no-reply: {type(exc).__name__}: {exc}")
    finally:
        session.close()
    return case


def case_long(bin_dir: Path, review_root: Path, root: Path, label: str) -> CaseResult:
    case = CaseResult("long-replies")
    # 9.9 KB visible answer: must not vanish; excerpt + truncation notice.
    cap = Capture(arm=label, bin_dir=bin_dir, review_root=review_root, scenario="long-reply", cols=80, rows=24)
    f, meta = build(fixtures, "long-reply", fresh_root(root, "long-reply"), bin_dir, grant=True)
    session = VteSession(bin_dir / "agenturm", f.home, f.db, 80, 24)
    session.private_sentinels = []
    try:
        open_overview(session, meta["title"])
        try:
            wait_text(session, "long payment report", timeout=8.0, label="long request")
        except Exception:
            pass
        session.settle(quiet=0.4, timeout=2.0)
        session.pump(0.8)
        session.settle(quiet=0.3, timeout=1.5)
        text = session.text()
        capture(case, cap, session, "long-9k-overview")
        assert_no_canary(case, text, "long overview")
        case.check("long-request-visible", "long payment report" in text, "request visible for long reply")
        case.check("long-not-silent", REPLY_LONG_PREFIX.split(".")[0] in text or "Reviewed the payment retry path" in text, "verified excerpt is shown, not silently omitted")
        case.check("long-truncation-notice", any(w in text.lower() for w in ["truncat", "8 kib", "excerpt"]), "explicit truncation/limit notice visible")
        case.check("long-no-replacement-char", "\ufffd" not in text, "no Unicode replacement character at cut")
        if "r read agent reply" in text:
            session.key("r")
            reader, _ = wait_text(session, "Agent reply", timeout=5.0, label="long reader")
            wait_text(session, "Reviewed the payment retry path", timeout=4.0, label="long reader body")
            capture(case, cap, session, "long-9k-reader")
            rtext = session.text()
            case.check("long-reader-excerpt", "Reviewed the payment retry path" in rtext, "reader shows verified excerpt")
            case.check("long-reader-notice", any(w in rtext.lower() for w in ["truncat", "8 kib", "excerpt"]), "reader states truncation/limit")
            case.check("long-reader-no-replacement", "\ufffd" not in rtext, "reader preserves Unicode boundary")
            session.key("\x1b")
            wait_for(session, lambda t: "Overview" in t, 4.0, "back from long reader")
        else:
            case.check("long-reader-route", False, "reply reader shortcut advertised for long reply")
    except Exception as exc:  # noqa: BLE001
        case.error(f"long-reply: {type(exc).__name__}: {exc}")
        try:
            capture(case, cap, session, "long-9k-failure")
        except Exception:
            pass
    finally:
        session.close()

    # 18.9 KB answer beyond the 16 KiB adapter bound: explicit specific limit.
    cap = Capture(arm=label, bin_dir=bin_dir, review_root=review_root, scenario="too-long-reply", cols=80, rows=24)
    f, meta = build(fixtures, "too-long-reply", fresh_root(root, "too-long-reply"), bin_dir, grant=True)
    session = VteSession(bin_dir / "agenturm", f.home, f.db, 80, 24)
    session.private_sentinels = []
    try:
        open_overview(session, meta["title"])
        try:
            wait_text(session, "oversized payment report", timeout=8.0, label="too-long request")
        except Exception:
            pass
        session.settle(quiet=0.4, timeout=2.0)
        session.pump(0.8)
        session.settle(quiet=0.3, timeout=1.5)
        text = session.text()
        capture(case, cap, session, "too-long-18k-overview")
        assert_no_canary(case, text, "too-long overview")
        case.check("too-long-request-visible", "oversized payment report" in text, "request visible even when answer exceeds bound")
        case.check(
            "too-long-explicit-limit",
            any(
                phrase in text
                for phrase in [
                    "16 KiB",
                    "16 KB",
                    "16384",
                    "exceeds",
                    "too large",
                    "size limit",
                    "excerpt limit",
                    "Truncated",
                    "Unavailable ·",
                ]
            ),
            "explicit specific size limit/error shown, not silent omission",
        )
        flat_text = " ".join(text.split())
        case.check("too-long-not-waiting", "Waiting for a reply" not in text, "oversized answer is not mislabelled as waiting")
        case.check(
            "too-long-verified-excerpt",
            "Reviewed the payment retry path" in flat_text,
            "bounded verified excerpt shown instead of dropping the answer",
        )
        case.check(
            "too-long-specific-source-limit",
            "18.4 KiB" in flat_text and "16 KiB source limit" in flat_text,
            "exact full-size and 16 KiB source limit reported",
        )
        case.check("too-long-unicode-intact", "\ufffd" not in text, "no replacement character in bounded excerpt")
    except Exception as exc:  # noqa: BLE001
        case.error(f"too-long-reply: {type(exc).__name__}: {exc}")
        try:
            capture(case, cap, session, "too-long-18k-failure")
        except Exception:
            pass
    finally:
        session.close()
    return case


def case_legibility(bin_dir: Path, review_root: Path, root: Path, label: str) -> CaseResult:
    case = CaseResult("legibility")
    # Review without checks: concise rows, readable words, named destination.
    cap = Capture(arm=label, bin_dir=bin_dir, review_root=review_root, scenario="review-no-checks", cols=80, rows=24)
    f, meta = build(fixtures, "review-no-checks", fresh_root(root, "review-no-checks"), bin_dir, grant=True)
    session = VteSession(bin_dir / "agenturm", f.home, f.db, 80, 24)
    session.private_sentinels = []
    try:
        open_overview(session, meta["title"])
        wait_text(session, REPLY_REVIEW_TOKEN, timeout=8.0, label="review overview reply")
        session.settle(quiet=0.35, timeout=2.0)
        session.pump(0.4)
        session.settle(quiet=0.25, timeout=1.5)
        text = session.text()
        capture(case, cap, session, "review-no-checks-overview")
        assert_no_canary(case, text, "review overview")
        inspect_overview_text(case, text, "review overview")
        flat_text = " ".join(text.split())
        case.check("review-request", "checkout retry path" in flat_text, "request shown")
        case.check("review-reply", REPLY_REVIEW_TOKEN in flat_text and "Restore the flag" in flat_text, "reply shown and words wrap whole")
        case.check("review-observed-read", "checkout.rs" in text or "read" in text.lower(), "named observed work present")
        case.check(
            "word-wrap",
            "fla\n" not in text and "flag\n" not in text.replace("flags", "") or "refund flag" in " ".join(text.split()),
            "words wrap without splitting short words at 80 columns",
        )
        # Contradiction keeps claim and observed failure distinct and visible.
        cap2 = Capture(arm=label, bin_dir=bin_dir, review_root=review_root, scenario="contradiction", cols=80, rows=24)
        f, meta = build(fixtures, "contradiction", fresh_root(root, "contradiction"), bin_dir, grant=True)
        session2 = VteSession(bin_dir / "agenturm", f.home, f.db, 80, 24)
        session2.private_sentinels = []
        try:
            open_overview(session2, meta["title"])
            wait_text(session2, "checkout checks pass", timeout=8.0, label="contradiction claim")
            session2.settle(quiet=0.35, timeout=2.0)
            session2.pump(0.4)
            session2.settle(quiet=0.25, timeout=1.5)
            ctext = session2.text()
            capture(case, cap2, session2, "contradiction-overview")
            case.check("contradiction-claim", "all checkout checks pass" in ctext, "agent claim visible")
            case.check("contradiction-failure", "cargo test" in ctext and "fail" in ctext.lower(), "observed failed check visible")
            case.check("contradiction-attribution", "Agent reported" in ctext and "Failed operation" in ctext, "claim and failure attributed separately")
        finally:
            session2.close()
    except Exception as exc:  # noqa: BLE001
        case.error(f"legibility: {type(exc).__name__}: {exc}")
        try:
            capture(case, cap, session, "review-failure")
        except Exception:
            pass
    finally:
        session.close()
    return case


CASES = {
    "access": case_access,
    "revocation": case_revocation,
    "assignment": case_assignment,
    "long": case_long,
    "legibility": case_legibility,
}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--label", required=True)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--review-root", type=Path, required=True)
    parser.add_argument("--fixture-root", type=Path, default=Path("/tmp/opencode/repair739-fixtures"))
    parser.add_argument(
        "--cases",
        default="all",
        help="comma-separated case names or all: access,revocation,assignment,long,legibility",
    )
    args = parser.parse_args()
    bin_dir = args.bin_dir.resolve()
    review_root = args.review_root.resolve()
    fixture_root = args.fixture_root.resolve()
    review_root.mkdir(parents=True, exist_ok=True)
    fixture_root.mkdir(parents=True, exist_ok=True)
    binary = bin_dir / "agenturm"
    if not binary.is_file():
        raise SystemExit(f"missing agenturm binary at {binary}")
    names = list(CASES) if args.cases == "all" else [n.strip() for n in args.cases.split(",") if n.strip()]
    manifest = {
        "label": args.label,
        "synthetic_only": True,
        "automated_offscreen_vte": True,
        "created_at": datetime.now(UTC).isoformat(),
        "binary": {
            "path": str(binary),
            "sha256": sha256_file(binary),
        },
        "fixture_module_sha256": sha256_file(SCRIPT_DIR / "ux33_fixtures.py"),
        "cases": {},
    }
    failures = 0
    for name in names:
        if name not in CASES:
            raise SystemExit(f"unknown case {name}")
        print(f"[repair739] {args.label} {name}", flush=True)
        result = CASES[name](bin_dir, review_root, fixture_root, args.label)
        manifest["cases"][name] = result.to_dict()
        if not result.passed():
            failures += 1
        print(
            f"[repair739]   {'PASS' if result.passed() else 'FAIL'} "
            f"({len(result.checks)} checks, {len(result.errors)} errors)",
            flush=True,
        )
    manifest["failures"] = failures
    out = review_root / f"{args.label}-manifest.json"
    out.write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"[repair739] wrote {out} failures={failures}", flush=True)
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
