#!/usr/bin/env python3
"""Exercise native names on an isolated, task-free archive through the real cockpit."""

import argparse
import hashlib
import json
import sqlite3
import tempfile
from contextlib import closing
from datetime import UTC, datetime
from pathlib import Path

from audit import ROOT, SIZES, require, terminal
from fixture import Fixture

OWNER = "ses_shared_owner"
# A managed live store can expire old fixtures; keep observations inside retention.
NOW = datetime.now(UTC)
DAY = NOW.isoformat(timespec="milliseconds").replace("+00:00", "Z")
CANARY = "private-prompt-not-a-title"
WORKSPACE = "/work/storefront"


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
        {"type": "message", "id": "req", "timestamp": DAY, "message": {"role": "user", "content": CANARY}},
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
        with terminal(f, *size) as send:
            return send(
                "wait",
                present=["command center", *present],
                absent=[
                    CANARY,
                    OWNER,
                    "Wrong session title",
                    "Wrong worker title",
                    "Superseded title",
                    *absent,
                ],
            )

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
            (OWNER, int(NOW.timestamp() * 1000), json.dumps({"text": CANARY})),
        )
        db.commit()
        collect()
        # No saved tasks or content grants. The same session ID belongs to three sources.
        for size in SIZES:
            screen(["Fix tax rounding", "Check refunds", "Review receipts"], size=size)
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
        with terminal(f, 120, 36, live=True) as send:
            send("wait", present=["Balance stock", "Check refunds"], absent=[CANARY, "Fix tax rounding"])
        # Name an actually unnamed session without opening private prompts or typing an ID.
        with terminal(f, 120, 36) as send:
            cells = send("wait", present=["Fix tax rounding", "Review receipts"], absent=[CANARY])
            for _ in range(4):
                if "Session name unavailable" in cells:
                    break
                send("key", key="j")
                cells = send("wait", present=[], absent=[CANARY])
            require("b then n: add a task title" in cells, "missing unnamed-session guidance")
            send("key", key="b")
            send("wait", present=["No saved tasks"], absent=[CANARY])
            send("key", key="n")
            send("wait", present=["Ctrl+S save", "Title"], absent=[CANARY])
            send("key", key="Check cart totals")
            send("key", key="\x13")
            send("wait", present=["Check cart totals"], absent=["Ctrl+S save", CANARY])
        screen(["Check cart totals", "Check refunds", "Fix tax rounding", "Review receipts"])
        with pi.open("a") as file:
            file.write(json.dumps(info("Audit tax rules")) + "\n")
        db.execute("UPDATE session_v2 SET title='Audit returns'")
        db.commit()
        screen(["Fix tax rounding", "Review receipts"], ["Audit tax rules", "Check refunds", "Audit returns"])
        collect()
        screen(["Audit tax rules", "Audit returns", "Review receipts"], ["Fix tax rounding"])
        # No current source proof: don't reuse a label across the replacement.
        replacement = f.home / "replacement"
        replacement.write_bytes(pi.read_bytes())
        replacement.replace(pi)
        screen(["Audit returns", "Review receipts"], ["Audit tax rules"])
        task = str(f.data("task", "add", "--title", "Recheck refunds")["id"])
        f.cli("task", "link", task, "--source-id", "harness.opencode", "--session-id", OWNER)
        plugins[-1]["roster_format"] = "unknown-labels/1"
        save(catalog, {"version": 1, "plugins": plugins})
        screen(["Recheck refunds", "storefront"], ["Audit returns", "Review receipts"])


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
        "missing format and saved-title precedence."
    )


if __name__ == "__main__":
    main()
