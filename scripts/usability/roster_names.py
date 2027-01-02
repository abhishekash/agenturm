#!/usr/bin/env python3
"""Exercise native names on an isolated, task-free archive through the real cockpit."""

import argparse
import hashlib
import json
import sqlite3
import subprocess
import tempfile
from contextlib import closing
from datetime import UTC, datetime
from pathlib import Path

from audit import ROOT, SIZES, require, terminal
from fixture import Fixture

OWNER = "ses_shared_owner"
# Use a timestamp inside the native backfill window.
NOW = datetime.now(UTC)
DAY = NOW.isoformat(timespec="milliseconds").replace("+00:00", "Z")
# UX34 Review legitimately renders the authorized user request in its wide
# split preview. Keep the prompt sentinel out of every roster name/title and
# keep a separate private tool-output canary absent from the whole screen.
PROMPT_TEXT = "private-prompt-not-a-title"
CANARY = "private-output-not-for-display"
WORKSPACE = "/work/storefront"


def assert_prompt_not_a_name(cells, width=120):
    for line in cells.splitlines():
        if PROMPT_TEXT in line:
            require(
                width >= 120 and "│" in line and PROMPT_TEXT in line.split("│", 1)[1],
                "private prompt text leaked into a roster row or title",
            )


def save(path, value):
    path.write_text(json.dumps(value), encoding="utf-8")


def transcript(path, session, *entries):
    records = [{"type": "session", "id": session, "timestamp": DAY, "cwd": WORKSPACE}, *entries]
    path.write_text("".join(json.dumps(r) + "\n" for r in records), encoding="utf-8")


def info(name, **fields):
    return {"type": "session_info", "timestamp": DAY, "name": name, **fields}


def register(binary, plugin, **fields):
    return {
        "plugin_id": plugin,
        "adapter": str(binary),
        "protocol": 1,
        "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "features": ["source-adapter/1", "configured-root/1"],
        "observation_format": "agenturm-observations/1",
        **fields,
    }


def story(root, binaries, fixture_adapter):
    f = Fixture(root, binaries)
    version = subprocess.check_output(
        [f.bin / "agenturm", "--version"], env=f.env, cwd=f.home, text=True, timeout=5
    ).strip().removeprefix("agenturm ")
    pi = f.home / "first.jsonl"
    blank = f.home / "blank.jsonl"
    other = f.home / "independent.jsonl"
    database = f.home / "native #1.db"
    transcript(
        pi,
        OWNER,
        info("Superseded title"),
        info("Fix tax rounding"),
        info("Wrong session title", sessionId="another"),
        info("Wrong worker title", agentId="builder"),
    )
    transcript(
        blank,
        "unlabeled",
        {"type": "message", "id": "req", "timestamp": DAY, "message": {"role": "user", "content": PROMPT_TEXT}},
        {
            "type": "message", "id": "shell", "timestamp": DAY,
            "message": {"role": "bashExecution", "command": "cargo test", "exitCode": 1,
                        "cancelled": False, "output": CANARY},
        },
    )
    transcript(other, OWNER, info("Review receipts"))
    plugins = [
        register(f.bin / "agenturm-pi-harness", "example.rust-pi-harness"),
        register(f.bin / "agenturm-opencode-harness", "example.rust-opencode-harness"),
        register(fixture_adapter, "fixture.standalone-harness", roster_format="pi-session-info/1"),
    ]
    catalog = f.home / "plugins.json"
    save(catalog, {"version": 1, "plugins": plugins})
    config = f.home / "sources.json"
    save(
        config,
        {
            "version": 2,
            "plugin_host": str(f.bin / "agenturm-plugin-host"),
            "plugin_catalog": catalog.name,
            "sources": [
                {"plugin_id": plugins[i]["plugin_id"], "source_id": src, "source_root": str(path)}
                for i, src, path in [
                    (0, "harness.pi.first", pi),
                    (0, "harness.pi.blank", blank),
                    (1, "harness.opencode", database),
                    (2, "fixture.reader", other),
                ]
            ],
        },
    )

    def collect():
        f.cli("collect", "--config", config)

    def screen(present, absent=(), size=(120, 36)):
        with terminal(f, *size, classic=True) as send:
            cells = send(
                "wait",
                present=["AGENTURM", *present],
                absent=[
                    CANARY,
                    OWNER,
                    "Wrong session title",
                    "Wrong worker title",
                    "Superseded title",
                    "cargo test",
                    "not-a-session-name",
                    *absent,
                ],
            )
            assert_prompt_not_a_name(cells, size[0])
            return cells

    fixture = json.loads(
        (ROOT / "crates/test-support/fixtures/native_review/opencode-2.2.5.synthetic.json").read_text()
    )
    with closing(sqlite3.connect(database)) as db:
        db.execute("PRAGMA journal_mode=WAL")
        db.execute("PRAGMA wal_autocheckpoint=0")
        for sql in fixture["schema"]:
            db.execute(sql)
        db.execute(
            """INSERT INTO session_v2(id,project_id,slug,directory,title,version,time_created,time_updated)
                      VALUES(?,'shop','not-a-session-name',?,'Check refunds','2.2.5',?3,?3)""",
            (OWNER, WORKSPACE, int(NOW.timestamp() * 1000)),
        )
        db.execute(
            "INSERT INTO session_message VALUES('msg_r',?,'user',1,?2,?2,?3)",
            (OWNER, int(NOW.timestamp() * 1000), json.dumps({"text": PROMPT_TEXT})),
        )
        db.commit()
        collect()
        # The UX34 Agents header no longer prints the version; verify it in the
        # contextual Help header, which carries the running CLI version.
        with terminal(f, 120, 36, classic=True) as send:
            send("wait", present=["AGENTURM", "Fix tax rounding", "Review receipts"], absent=[CANARY])
            send("key", key="?")
            help_cells = send("wait", present=["Help · Agents", f"Agenturm v{version}"], absent=[CANARY])
            require(f"Agenturm v{version}" in help_cells, "cockpit help version must match the running CLI version")
        # No saved tasks or content grants. The same session ID belongs to three sources.
        for size in SIZES:
            cells = screen(["Fix tax rounding", "Check refunds", "Review receipts", "Pi session"], size=size)
            require("AGENTURM" in cells.splitlines()[0], "cockpit roster header is missing")
            require("Unknown" not in cells, "roster or selected task showed a placeholder status")
            require(any("Pi" in line and "Pi session" in line for line in cells.splitlines()),
                    "the unnamed Pi row keeps a stable one-line fallback name")
        # Also run the default cockpit, with no --db and no saved tasks. It must recover
        # members from the configured follow roots, not from archive sources.json.
        live_root = f.home / ".pi/agent/sessions"
        live_root.mkdir(parents=True)
        transcript(live_root / "inventory.jsonl", OWNER, info("Balance stock"))
        state = f.home / ".local/state/agenturm-rust"
        state.mkdir(parents=True, exist_ok=True)
        follow = []
        for plugin, namespace, shape, path in [
            (plugins[0], "pi", "jsonl_tree", live_root),
            (plugins[1], "opencode", "sqlite_file", database),
        ]:
            plugin["discovery"] = {"namespace": namespace, "shape": shape, "default_root": "native"}
            follow.append(
                {"namespace": namespace, "shape": shape, "root": str(path), "plugin_id": plugin["plugin_id"]}
            )
        save(catalog, {"version": 1, "plugins": plugins})
        save(
            state / "live-sources.json",
            {
                "version": 2,
                "plugin_host": str(f.bin / "agenturm-plugin-host"),
                "plugin_catalog": str(catalog),
                "follow": {"targets": follow, "sessions_per_harness": 1},
            },
        )
        with terminal(f, 120, 36, live=True, classic=True) as send:
            send("wait", present=["Enable local OpenTelemetry tracing"], absent=[])
            send("key", key="S")
            send("wait", present=["AGENTURM", "Agents"], absent=["Local tracing"])
            live_cells = send(
                "wait", present=["AGENTURM", "Balance stock", "Check refunds"],
                absent=[CANARY, "Fix tax rounding"],
            )
            assert_prompt_not_a_name(live_cells, 120)
        # Name an actually unnamed session without opening private prompts or typing an ID.
        with terminal(f, 120, 36, classic=True) as send:
            naming_cells = send(
                "wait", present=["AGENTURM", "Fix tax rounding", "Review receipts"], absent=[CANARY]
            )
            assert_prompt_not_a_name(naming_cells, 120)
            send("key", key="/tests failed")
            search_cells = send(
                "wait", present=["Pi session · storefront", "Tests failed", "Next"],
                absent=["Fix tax rounding", CANARY],
            )
            assert_prompt_not_a_name(search_cells, 120)
            send("key", key="\r")
            send("key", key="b")
            send("wait", present=["No saved tasks"], absent=[CANARY])
            send("key", key="n")
            send("wait", present=["Ctrl+S save", "Title"], absent=[CANARY])
            send("key", key="Check cart totals")
            send("key", key="\x13")
            send("wait", present=[], absent=["Ctrl+S save", CANARY])
        screen(["Check cart totals", "Check refunds", "Fix tax rounding", "Review receipts"])
        with pi.open("a") as file:
            file.write(json.dumps(info("Audit tax rules")) + "\n")
        # A current title is readable for the previously admitted owner. The new
        # owner becomes readable in the first eligible page, before detail catches up.
        db.execute("UPDATE session_v2 SET title='Audit returns',time_updated=time_updated+1")
        db.execute(
            """INSERT INTO session_v2(id,project_id,slug,directory,title,version,time_created,time_updated)
               SELECT 'new-owner',project_id,'new-slug',directory,'New owner title',version,time_created,time_updated
               FROM session_v2 WHERE id=?""", (OWNER,)
        )
        now_ms = int(NOW.timestamp() * 1000)
        # Only users after a verified turn boundary consume a prompt-proof slot.
        db.execute("INSERT INTO session_message VALUES('msg_boundary',?,'idle',0,?2,?2,'{}')",
                   (OWNER, now_ms))
        db.executemany(
            "INSERT INTO session_message VALUES(?,?,'user',?,?,?,?)",
            [(f"msg_{i}", "new-owner" if i == 2 else OWNER, i, now_ms, now_ms,
              json.dumps({"text": PROMPT_TEXT})) for i in range(2, 12)],
        )
        db.commit()
        # The admitted OpenCode session's explicit title updates live; the Pi
        # rename still waits for its committed prefix to be collected.
        screen(
            ["Fix tax rounding", "Review receipts", "Audit returns"],
            ["Audit tax rules", "Check refunds"],
        )
        collect()
        new_rows = f.data("query", "--harness-id", "harness.opencode", "--session-id", "new-owner")["observations"]
        require(any(r["observation"]["kind"] == "lifecycle" for r in new_rows),
                "first backfill page did not publish the new eligible owner")
        detail = f.data("query", "--harness-id", "harness.opencode", "--session-id", OWNER)["observations"]
        require(sum(r["observation"]["kind"] == "message" for r in detail) < 10,
                "fixture did not leave detail for a later backfill page")
        screen(["Audit tax rules", "Audit returns", "Review receipts", "New owner title"], ["Fix tax rounding"])
        collect()
        screen(["Audit returns", "New owner title"])
        # No current source proof: don't reuse a label across the replacement.
        replacement = f.home / "replacement"
        replacement.write_bytes(pi.read_bytes())
        replacement.replace(pi)
        screen(["Audit returns", "Review receipts"], ["Audit tax rules"])
        task = str(f.data("task", "add", "--title", "Recheck refunds")["id"])
        f.cli("task", "link", task, "--source-id", "harness.opencode", "--session-id", OWNER)
        plugins[-1]["roster_format"] = "unknown-labels/1"
        save(catalog, {"version": 1, "plugins": plugins})
        screen(["Recheck refunds"], ["Audit returns", "Review receipts", "storefront"])

        # Same native ID in a replacement database must not inherit the old
        # epoch's receipt. Make the replacement while SQLite can see the WAL.
        replacement = f.home / "replacement.db"
        with closing(sqlite3.connect(replacement)) as new_db:
            db.backup(new_db)
            new_db.execute("PRAGMA journal_mode=DELETE")  # closed replacement has no WAL sidecars
            new_db.execute("UPDATE session_v2 SET title='Replacement title' WHERE id='new-owner'")
            new_db.commit()
    replacement.replace(database)
    screen(["Recheck refunds"], ["New owner title", "Replacement title"])
    collect()
    screen(["Replacement title", "Recheck refunds"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--fixture-adapter", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="agenturm-names-") as root:
        story(root, args.bin_dir, args.fixture_adapter.resolve())
    print(
        "Native roster names passed: Pi, OpenCode WAL and an independent configured reader; "
        "three sizes, no-argument follow discovery, interactive naming, rename, stale/replaced source, "
        "metadata-first discovery during detail backfill, epoch replacement, one-line unnamed fallback, missing format and saved-title precedence."
    )


if __name__ == "__main__":
    main()
