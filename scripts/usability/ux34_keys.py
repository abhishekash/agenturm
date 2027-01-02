#!/usr/bin/env python3
"""UX34 real-terminal keyboard contract checks on synthetic fixtures.

One authoritative keymap drives these sequences in the real cockpit binary
through the offscreen VTE terminal harness. The script verifies visible
destinations, contextual messages and layer ownership for:

- Agents: Up/Down, search typing, Space mark reviewed, c Changes, ? help,
  Ctrl+P palette, Esc layering and q quit.
- Overview: r reply reader, a permission modal (granted and ungranted),
  reader/modal key ownership, Esc one layer, s Activity, / search filtering,
  contextual help search.
- Review: Space mark reviewed, c Changes, s Activity, r explanation,
  Tab controls, Esc control/view layers, contextual help.
- Activity: / filter owns typed keys and Esc clears/returns.
- Unauthorized reply: r explains permission; a opens modal; Tab/Enter/Esc
  controls work and grant approval.

All identifiers and contents come from synthetic ``ux33_fixtures`` builders.
No private history, network or paid call is read. Default offscreen sizes are
80x24; this is an automated terminal capture, not a human timing study.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import tempfile
import time
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(SCRIPT_DIR))

from ux32_review import VteSession  # noqa: E402
import ux33_fixtures as fx  # noqa: E402


def flat(text: str) -> str:
    return " ".join(text.split())


def fresh_dir(path: Path) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    return path


def wait_for(session: VteSession, predicate, label: str, timeout: float = 10.0) -> str:
    deadline = time.monotonic() + timeout
    last = ""
    while time.monotonic() < deadline:
        session.pump(0.04)
        last = session.text()
        if predicate(last):
            return last
    raise AssertionError(f"{label}\n--- screen ---\n{last}")


def wait_text(session: VteSession, needle: str, label: str | None = None, timeout: float = 10.0) -> str:
    return wait_for(
        session,
        lambda text: needle in flat(text) or needle in text,
        label or f"wait for {needle!r}",
        timeout,
    )


def wait_absent(session: VteSession, needle: str, label: str | None = None, timeout: float = 8.0) -> str:
    return wait_for(
        session,
        lambda text: needle not in flat(text) and needle not in text,
        label or f"wait absent {needle!r}",
        timeout,
    )


def require(condition: bool, message: str, screen: str) -> None:
    if not condition:
        raise AssertionError(f"{message}\n--- screen ---\n{screen}")


def send(session: VteSession, keys: str, pause: float = 0.08) -> None:
    session.key(keys)
    session.pump(pause)


def settle(session: VteSession, quiet: float = 0.18, timeout: float = 1.5) -> str:
    return session.settle(quiet=quiet, timeout=timeout)


def back_to_roster(session: VteSession, title: str) -> None:
    screen = session.text()
    for _ in range(5):
        if "agenturm" in screen.lower() and title in screen:
            return
        send(session, "\x1b")
        screen = settle(session)
    raise AssertionError(f"could not return to roster\n--- screen ---\n{screen}")


def open_overview(session: VteSession, title: str) -> str:
    screen = wait_text(session, title, "roster ready")
    require("AGENTURM" in screen, "Agents roster did not open", screen)
    # Select the fixture row if it is not already selected, then open it.
    send(session, "\x1b[B")
    send(session, "\x1b[A")
    send(session, "\r")
    screen = wait_for(
        session,
        lambda text: ("Review" in text or "Overview" in text)
        and ("REQUEST" in flat(text) or "You asked" in flat(text))
        and "Loading" not in text,
        "overview ready",
        12.0,
    )
    settle(session)
    return screen


def verify_agents(root: Path, binary: Path, bin_dir: Path) -> None:
    f, meta = fx.build_review_no_checks(fresh_dir(root / "agents"), bin_dir)
    title = meta["title"]
    session = VteSession(binary, f.home, f.db, 80, 24)
    try:
        screen = wait_text(session, title, "roster ready")
        require("AGENTURM" in screen, "roster missing AGENTURM header", screen)
        require("Agents" in screen, "roster missing Agents navigation", screen)

        # Up/Down select without leaving the roster.
        send(session, "\x1b[B")
        send(session, "\x1b[A")
        screen = settle(session)
        require(title in screen and "AGENTURM" in screen, "Up/Down left roster", screen)

        # r without a visible compact reply points at the Review route.
        send(session, "r")
        screen = wait_text(
            session,
            "Open Review with Enter to read agent replies",
            "roster r message",
            4.0,
        )
        settle(session)
        require("Review" in screen, "roster r message lacks Review route", screen)

        # Search input owns every printable key, including q/c/s/r/a/?/Space.
        send(session, "/")
        send(session, "q?rcsa ")
        screen = wait_text(session, "q?rcsa", "search field shows literal text", 4.0)
        require("Help ·" not in flat(screen), "help opened from search text", screen)
        require("Command palette" not in flat(screen), "palette opened from search text", screen)
        require("AGENTURM" in screen, "search text left the roster", screen)
        # First Esc leaves text editing; second clears the search.
        send(session, "\x1b")
        send(session, "\x1b")
        screen = settle(session)
        require("q?rcsa" not in screen, "search was not cleared", screen)
        require("AGENTURM" in screen, "search Esc left roster", screen)

        # Space marks the selected review version reviewed.
        before = session.text()
        send(session, " ")
        screen = wait_for(
            session,
            lambda text: "Review saved" in flat(text) or "review saved" in flat(text),
            "Space mark reviewed",
            8.0,
        )
        require("Review saved" in flat(screen) or "review saved" in flat(screen), "review message missing", screen)
        require("AGENTURM" in screen, "Space left the roster", screen)

        # c opens Changes for the selected session; Esc returns one layer.
        send(session, "c")
        screen = wait_for(
            session,
            lambda text: "Review Prompts Changes Activity" in flat(text)
            and "Changes" in text,
            "c opens Changes",
            10.0,
        )
        settle(session)
        require("AGENTURM" not in screen, "c did not leave roster", screen)
        send(session, "\x1b")
        screen = wait_for(
            session,
            lambda text: "AGENTURM" in text and title in text,
            "Esc returns to roster",
            8.0,
        )

        # Contextual help opens over the roster, searches its own lines, closes
        # one layer with Esc, and preserves the roster selection.
        send(session, "?")
        help_screen = wait_text(session, "Help · Agents", "roster help")
        require("KEY ACTIONS" in help_screen, "roster help lacks KEY ACTIONS", help_screen)
        send(session, "/")
        send(session, "themes")
        help_screen = wait_text(session, "F2 Themes", "help search finds themes", 5.0)
        require("Help · Agents" in help_screen, "help search left help", help_screen)
        send(session, "\x1b")
        screen = settle(session)
        require("Help ·" not in screen, "Esc did not close help", screen)
        require(title in screen and "AGENTURM" in screen, "help did not restore roster", screen)

        # Ctrl+P opens the palette; q is literal in its search; Esc closes one layer.
        send(session, "\x10")
        palette_screen = wait_text(session, "Command palette", "palette open")
        send(session, "q?")
        palette_screen = wait_text(session, "q?", "palette literal query", 4.0)
        require("Command palette" in palette_screen, "palette closed on literal q?", palette_screen)
        send(session, "\x1b")
        screen = settle(session)
        require("Command palette" not in screen, "Esc did not close palette", screen)
        require("AGENTURM" in screen, "palette Esc did not return to roster", screen)

        # q quits from the root.
        send(session, "q")
        deadline = time.monotonic() + 5.0
        exited = False
        while time.monotonic() < deadline:
            session.pump(0.05)
            try:
                os.kill(session.pid, 0)
            except ProcessLookupError:
                exited = True
                break
        require(exited, "q did not quit the cockpit from the roster", session.text())
    finally:
        if session.pid:
            try:
                session.close()
            except Exception:
                pass


def verify_overview_and_modal(root: Path, binary: Path, bin_dir: Path) -> None:
    # Granted fixture: reply reader, granted permission modal, Activity search.
    f, meta = fx.build_review_no_checks(fresh_dir(root / "overview"), bin_dir)
    title = meta["title"]
    session = VteSession(binary, f.home, f.db, 80, 24)
    try:
        screen = open_overview(session, title)
        require("r read agent reply" in flat(screen), "Review lacks r read agent reply", screen)
        require("s Activity" in flat(screen), "Review lacks s Activity", screen)

        # Contextual help in Overview searches to the reply action and closes one layer.
        send(session, "?")
        help_screen = wait_text(session, "Help · Review", "review help")
        send(session, "/")
        send(session, "reply")
        help_screen = wait_text(session, "Read agent reply", "overview help search", 5.0)
        require("Manage reply access" in flat(help_screen) or "Read agent reply" in flat(help_screen), "help filtered incorrectly", help_screen)
        send(session, "\x1b")
        screen = settle(session)
        require("Help ·" not in screen, "Esc did not close overview help", screen)
        require("REQUEST" in flat(screen), "review help did not restore Review", screen)

        # r opens the reply reader; its keys do not trigger shell actions; Esc closes one layer.
        send(session, "r")
        reader = wait_text(session, "Restore the flag before retrying", "reply reader body", 10.0)
        require("Agent reply" in reader, "reply reader title missing", reader)
        send(session, "\x1b[B")
        send(session, "c")
        reader = settle(session)
        require("Restore the flag before retrying" in reader, "reader key c closed/changed the reader", reader)
        require("Agent reply" in reader, "reader was replaced", reader)
        send(session, "\x1b")
        screen = wait_for(
            session,
            lambda text: "REQUEST" in flat(text) and "Agent reply ·" not in text and "Loading" not in text,
            "Esc returns from reader to Overview",
            8.0,
        )
        settle(session)
        require("r read agent reply" in flat(screen), "Review footer lost after reader", screen)

        # a opens the granted permission modal; modal owns q; Esc closes one layer.
        send(session, "a")
        modal = wait_text(session, "Agent reply access", "granted permission modal", 6.0)
        require("x revoke" in modal, "granted modal lacks revoke control", modal)
        send(session, "q")
        modal = wait_text(session, "Permission modal owns keys", "modal q notice", 4.0)
        require("Agent reply access" in modal, "modal quit on q", modal)
        send(session, "\x1b")
        screen = wait_absent(session, "Agent reply access", "Esc closes modal", 6.0)
        require("REQUEST" in flat(screen), "modal Esc did not restore Review", screen)

        # s opens Activity; / search owns literal keys; Esc clears and returns.
        send(session, "s")
        activity = wait_for(
            session,
            lambda text: "Activity" in flat(text)
            and "Time" in flat(text)
            and "Action" in flat(text)
            and "REQUEST" not in flat(text)
            and "Loading" not in text,
            "s opens Activity",
            10.0,
        )
        settle(session)
        send(session, "/")
        send(session, "q?rcsa ")
        activity = wait_text(session, "q?rcsa", "activity filter literal", 5.0)
        require("Help ·" not in flat(activity), "activity filter opened help", activity)
        require("Command palette" not in flat(activity), "activity filter opened palette", activity)
        require("Activity" in flat(activity), "activity filter left Activity", activity)
        send(session, "\x1b")
        send(session, "\x1b")
        activity = settle(session)
        require("q?rcsa" not in activity, "activity filter did not clear", activity)
        require("Activity" in flat(activity), "activity Esc quit or left Activity", activity)
        back_to_roster(session, title)
    finally:
        try:
            session.close()
        except Exception:
            pass

    # Unauthorized fixture: r explains permission; a opens modal; Tab moves to
    # Cancel; Enter closes; second Enter approves; Esc layers stay intact.
    f2, meta2 = fx.build_unauthorized(fresh_dir(root / "unauthorized"), bin_dir)
    session2 = VteSession(binary, f2.home, f2.db, 80, 24)
    try:
        screen = open_overview(session2, meta2["title"])
        concave = flat(screen)
        concise_hidden = (
            "Agent reply hidden" in concave and "a Enable replies" in concave
        )
        legacy_hidden = (
            "Permission required" in concave
            or "Agent reply needs separate content approval" in concave
        )
        require(
            concise_hidden or legacy_hidden,
            "unauthorized reply state missing",
            screen,
        )
        require(
            "Restore the flag before retrying" not in concave,
            "unauthorized reply body leaked",
            screen,
        )
        require("r read agent reply" not in flat(screen), "unauthorized view advertised r reply", screen)
        send(session2, "r")
        screen = wait_for(
            session2,
            lambda text: (
                "session Review" in flat(text)
                or (
                    "Agent reply needs permission" in flat(text)
                    and "press a to manage reply access" in flat(text)
                )
            ),
            "unauthorized r explanation",
            5.0,
        )
        send(session2, "a")
        modal = wait_text(session2, "Agent reply access", "unauthorized modal", 6.0)
        require("Enter approve · Esc cancel" in flat(modal), "modal approval control missing", modal)
        # Tab moves focus from Approve to Cancel; Enter closes without granting.
        send(session2, "\t")
        send(session2, "\r")
        screen = wait_absent(session2, "Agent reply access", "Tab+Enter cancels modal", 6.0)
        require("REQUEST" in flat(screen), "cancel did not restore Review", screen)
        # Reopen and approve with the default focused control.
        send(session2, "a")
        wait_text(session2, "Agent reply access", "modal reopened", 5.0)
        send(session2, "\r")
        screen = wait_for(
            session2,
            lambda text: "Enter approve" not in text
            and "x revoke" not in text
            and (
                "approved for this exact source" in flat(text)
                or "REQUEST" in flat(text)
            ),
            "Enter approves access",
            8.0,
        )
        settle(session2)
        # q from root quits.
        back_to_roster(session2, meta2["title"])
        send(session2, "q")
        deadline = time.monotonic() + 5.0
        exited = False
        while time.monotonic() < deadline:
            session2.pump(0.05)
            try:
                os.kill(session2.pid, 0)
            except ProcessLookupError:
                exited = True
                break
        require(exited, "q did not quit after modal layering", session2.text())
    finally:
        try:
            session2.close()
        except Exception:
            pass


def verify_review(root: Path, binary: Path, bin_dir: Path) -> None:
    f, meta = fx.build_implementation(fresh_dir(root / "review"), bin_dir)
    title = meta["title"]
    session = VteSession(binary, f.home, f.db, 80, 24)
    try:
        open_overview(session, title)
        # Ctrl+R opens Review for the exact selected session.
        send(session, "\x12")
        review = wait_for(
            session,
            lambda text: "Review" in text
            and ("Check" in flat(text) or "Tool" in flat(text))
            and "Loading" not in text
            and "REQUEST" not in flat(text),
            "Review opens from Overview",
            12.0,
        )
        settle(session)
        require("Review" in review, "Review screen missing title", review)
        # Contextual help in Review lists review controls and not roster filters.
        send(session, "?")
        help_screen = wait_text(session, "Help · Session review", "review help")
        require("Mark review acknowledged" in flat(help_screen), "review help lacks mark reviewed", help_screen)
        send(session, "/")
        send(session, "controls")
        help_screen = wait_text(session, "Review controls", "review help search controls", 5.0)
        require("Recorded failures" not in flat(help_screen), "review help advertises roster failure filter", help_screen)
        send(session, "\x1b")
        review = settle(session)
        require("Help ·" not in review, "Esc did not close review help", review)
        # Tab cycles visible controls; Esc dismisses the control layer first.
        send(session, "\t")
        review = wait_text(session, "Review controls › Earlier", "Tab first control", 5.0)
        send(session, "\t")
        review = wait_text(session, "Review controls › Refresh", "Tab second control", 5.0)
        send(session, "\x1b")
        review = settle(session)
        require("Review controls ›" not in review, "Esc did not clear control focus", review)
        require("Review" in review, "first Esc left Review entirely", review)
        # r in Review explains the Overview route; no silent no-op.
        send(session, "r")
        review = wait_text(session, "session Review", "Review r explanation", 5.0)
        # Space marks reviewed.
        send(session, " ")
        review = wait_for(
            session,
            lambda text: "Review saved" in flat(text),
            "Review Space mark reviewed",
            8.0,
        )
        # s opens Activity from Review and returns one layer with Esc.
        send(session, "s")
        activity = wait_for(
            session,
            lambda text: "Activity" in flat(text)
            and "Time" in flat(text)
            and "Action" in flat(text)
            and "REQUEST" not in flat(text)
            and "Loading" not in text,
            "Review s Activity",
            10.0,
        )
        settle(session)
        send(session, "\x1b")
        settle(session)
        # Return to the roster and reopen Review for the Changes route.
        back_to_roster(session, title)
        send(session, "\x12")
        wait_for(
            session,
            lambda text: "Review" in text
            and ("Check" in flat(text) or "Tool" in flat(text))
            and "REQUEST" not in flat(text)
            and "Loading" not in text,
            "Review reopens from roster",
            12.0,
        )
        settle(session)
        send(session, "c")
        changes = wait_for(
            session,
            lambda text: "Changes" in text
            and "Change detail" in flat(text)
            and "REQUEST" not in flat(text)
            and "Loading" not in text,
            "Review c Changes",
            10.0,
        )
        settle(session)
        require("AGENTURM" not in changes, "Review c returned to roster", changes)
        send(session, "\x1b")
        settle(session)
        back_to_roster(session, title)
        send(session, "q")
        deadline = time.monotonic() + 5.0
        exited = False
        while time.monotonic() < deadline:
            session.pump(0.05)
            try:
                os.kill(session.pid, 0)
            except ProcessLookupError:
                exited = True
                break
        require(exited, "q did not quit after Review layering", session.text())
    finally:
        try:
            session.close()
        except Exception:
            pass


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path)
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()
    candidates = []
    if args.bin_dir:
        candidates.append(args.bin_dir)
    if os.environ.get("UX34_BIN_DIR"):
        candidates.append(Path(os.environ["UX34_BIN_DIR"]))
    candidates += [
        REPO / "target" / "debug",
        REPO.parent / "target" / "debug",
        REPO.parent.parent / "target" / "debug",
    ]
    bin_dir = None
    for candidate in candidates:
        candidate = candidate.resolve()
        if (candidate / "agenturm").is_file() and (
            candidate / "agenturm-plugin-host"
        ).is_file():
            bin_dir = candidate
            break
    if bin_dir is None:
        print(
            "pass --bin-dir with agenturm, agenturm-plugin-host and harnesses",
            file=sys.stderr,
        )
        return 2
    binary = bin_dir / "agenturm"
    for name in [
        "agenturm",
        "agenturm-plugin-host",
        "agenturm-opencode-harness",
        "agenturm-pi-harness",
    ]:
        if not (bin_dir / name).is_file():
            print(f"missing binary: {bin_dir / name}", file=sys.stderr)
            return 2
    tmp_root = Path("/tmp/opencode")
    tmp_root.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="ux34-keys-", dir=tmp_root))
    results = []
    try:
        for name, fn in [
            ("agents", verify_agents),
            ("overview-access-activity", verify_overview_and_modal),
            ("review", verify_review),
        ]:
            try:
                fn(root, binary, bin_dir)
                results.append({"scenario": name, "ok": True})
                print(f"OK {name}", flush=True)
            except Exception as exc:  # noqa: BLE001
                results.append({"scenario": name, "ok": False, "error": str(exc)})
                print(f"FAIL {name}: {exc}", flush=True)
    finally:
        if not args.keep:
            shutil.rmtree(root, ignore_errors=True)
        else:
            print(f"kept fixtures at {root}")
    print(json.dumps({"results": results}, indent=1))
    return 0 if all(item["ok"] for item in results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
