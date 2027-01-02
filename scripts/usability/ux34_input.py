#!/usr/bin/env python3
"""Actual offscreen VTE key-sequence checks for UX34-13 asynchronous input.

Runs only disposable synthetic fixtures from ux33_fixtures.py through the
configured OpenCode adapter path. Verifies visible behavior for:
- typing in roster and work-log search never triggers global shortcuts,
- Escape closes one layer at a time (help overlay -> search draft -> detail -> list),
- search query/filter/selection survive a resize round-trip.

Usage:
  UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
    scripts/usability/ux34_input.py --bin-dir <built binary dir>
  # or Python with GTK/VTE bindings (no pyte needed):
  python3 scripts/usability/ux34_input.py --bin-dir <dir containing agenturm>
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import sys
import tempfile
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

from ux32_review import VteSession  # noqa: E402


def load_ux33_fixtures():
    path = SCRIPT_DIR / "ux33_fixtures.py"
    spec = importlib.util.spec_from_file_location("ux34_shared_ux33_fixtures", path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def flat(text: str) -> str:
    return " ".join(text.split())


def wait_ready(session: VteSession, title: str, timeout: float = 10.0) -> str:
    return session.wait(present=["command center", title], timeout=timeout, label="roster")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()
    fixtures = load_ux33_fixtures()
    report: dict = {"binary": str((args.bin_dir / "agenturm").resolve()), "checks": []}

    root = Path(tempfile.mkdtemp(prefix="ux34-input-"))
    try:
        f, meta = fixtures.build_implementation(root, args.bin_dir)
        title = meta["title"]
        session = VteSession(args.bin_dir / "agenturm", f.home, f.db, 80, 24)
        session.private_sentinels = []
        try:
            wait_ready(session, title)
            initial = session.settle()

            # 1. Typing in roster search owns printable/global-looking keys.
            session.key("/")
            typed = "gq4?:m"
            session.key(typed)
            screen = session.wait(present=[typed, "Enter / Esc keep search"], label="roster search")
            session.settle()
            screen = session.text()
            assert "KEY ACTIONS" not in screen, screen
            assert "Paused" not in screen, screen
            assert "command center" in screen, screen
            report["checks"].append(
                {"name": "roster_search_typing_no_globals", "typed": typed, "ok": True}
            )

            # Esc closes the text draft without clearing the roster or quitting.
            session.key("\x1b")
            screen = session.settle()
            assert typed in screen or title in screen, screen
            session.key("\x1b")
            screen = session.wait(present=[title], absent=[typed], label="clear roster search")
            assert "command center" in screen, screen

            # 2. Resize keeps query, filter and the selected task visible.
            session.key("/")
            session.key("retry")
            screen = session.wait(present=["retry", title], label="roster query")
            for width, height in [(120, 36), (60, 18), (80, 24)]:
                session.resize(width, height)
                screen = session.wait(
                    present=["retry", title], label=f"resize {width}x{height}"
                )
            report["checks"].append(
                {"name": "resize_preserves_query_selection", "sizes": "80x24->120x36->60x18->80x24", "ok": True}
            )
            session.key("\x1b")
            session.key("\x1b")
            session.wait(present=[title], absent=["retry"], label="reset roster query")

            # 3. Open the global Work log view.
            session.key("2")
            screen = session.wait(
                present=["Work log", "User request"], timeout=10.0, label="work log"
            )
            assert "Loading" not in screen, screen

            # 4. Work-log search typing (including g/q/?) never opens help or another view.
            session.key("/")
            wl_query = "gq4?pytest"
            session.key(wl_query)
            screen = session.wait(
                present=["Filter page:", wl_query], label="work log search"
            )
            assert "KEY ACTIONS" not in screen, screen
            assert "Permission history" not in screen, screen
            report["checks"].append(
                {"name": "history_search_typing_no_globals", "typed": wl_query, "ok": True}
            )

            # 5. Help overlay over search: Esc closes help only, keeping the draft.
            session.key("\x1bOP")  # F1
            try:
                screen = session.wait(present=["Help"], timeout=3.0, label="help overlay")
            except TimeoutError:
                # Some VTE key encodings deliver F1 as CSI P.
                session.key("\x1b[11~")
                screen = session.wait(present=["Help"], timeout=3.0, label="help overlay")
            assert "KEY ACTIONS" in screen, screen
            session.key("\x1b")
            screen = session.wait(absent=["KEY ACTIONS"], label="close help")
            assert "Filter page:" in screen and wl_query in screen, screen
            session.key("\x1b")  # close search draft only
            screen = session.settle()
            assert "Work log" in screen, screen
            assert wl_query not in screen, screen
            assert "command center" not in screen, screen

            # 6. Enter opens row detail; Esc closes detail only, then list.
            session.key("\r")
            screen = session.wait(present=["PgUp/PgDn"], label="evidence detail")
            session.key("\x1b")
            screen = session.wait(absent=["PgUp/PgDn"], label="close evidence detail")
            assert "Work log" in screen and "command center" not in screen, screen
            report["checks"].append(
                {"name": "esc_layering_help_search_detail_list", "ok": True}
            )

            # 7. Back to roster via Esc.
            session.key("\x1b")
            screen = session.wait(present=["command center", title], label="back to roster")
            session.key("\x1b")
            session.settle()
            report["checks"].append(
                {"name": "esc_returns_one_layer_to_roster", "ok": True}
            )
            report["key_sequences"] = [
                "roster / gq4?:m Esc Esc",
                "roster / retry resize 120x36 -> 60x18 -> 80x24 Esc Esc",
                "2 / gq4?pytest F1 Esc Esc",
                "Enter Esc Esc",
                "q",
            ]
            session.key("q")
            report["ok"] = True
            print(json.dumps(report, indent=2))
            return 0
        finally:
            session.close()
    except Exception as error:
        report["ok"] = False
        report["error"] = str(error)
        print(json.dumps(report, indent=2))
        print(f"FAILED: {error}", file=sys.stderr)
        return 1
    finally:
        if not args.keep:
            import shutil

            shutil.rmtree(root, ignore_errors=True)
        else:
            report["fixture_root"] = str(root)


if __name__ == "__main__":
    raise SystemExit(main())
