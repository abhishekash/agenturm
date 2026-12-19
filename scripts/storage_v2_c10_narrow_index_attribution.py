#!/usr/bin/env python3
"""Attribute compact C10 WAL frames to their b-tree at each commit boundary.

The script reads sealed C10 runner output and only creates temporary copies
under /tmp/opencode. For each commit boundary it opens the unchanged main DB
plus a WAL prefix ending at that commit, asks SQLite dbstat which b-tree owns
each page, then attributes frames in the just-committed transaction to that
owner. This is page-write attribution, not a physical-device write estimate.
"""

from __future__ import annotations

import argparse
import json
import shutil
import sqlite3
import struct
import tempfile
from collections import Counter
from pathlib import Path
from typing import Any


FRAME_HEADER_BYTES = 24
WAL_HEADER_BYTES = 32
SCRATCH_ROOT = Path("/tmp/opencode")


def load_run(root: Path) -> dict[str, Any]:
    report = json.loads((root / "report.json").read_text(encoding="utf-8"))
    profiles = {profile["profile"]: profile for profile in report["profiles"]}
    return {"root": root, "profiles": profiles}


def wal_frames(
    wal_path: Path, expected_page_size: int
) -> tuple[bytes, list[dict[str, int]]]:
    data = wal_path.read_bytes()
    if len(data) < WAL_HEADER_BYTES:
        raise ValueError(f"WAL is shorter than its header: {wal_path}")
    magic, version, page_size, _sequence, salt_one, salt_two, _, _ = struct.unpack(
        ">8I", data[:WAL_HEADER_BYTES]
    )
    if magic not in (0x377F0682, 0x377F0683):
        raise ValueError(f"unrecognized SQLite WAL magic {magic:#x}: {wal_path}")
    if page_size != expected_page_size:
        raise ValueError(
            f"WAL page size {page_size} does not match expected {expected_page_size}"
        )
    if len(data) < WAL_HEADER_BYTES or (
        len(data) - WAL_HEADER_BYTES
    ) % (page_size + FRAME_HEADER_BYTES):
        raise ValueError(f"WAL length does not contain whole frames: {wal_path}")

    frame_bytes = page_size + FRAME_HEADER_BYTES
    frames: list[dict[str, int]] = []
    for offset in range(WAL_HEADER_BYTES, len(data), frame_bytes):
        page_number, database_pages, frame_salt_one, frame_salt_two, _, _ = struct.unpack(
            ">6I", data[offset : offset + FRAME_HEADER_BYTES]
        )
        if (frame_salt_one, frame_salt_two) != (salt_one, salt_two):
            raise ValueError(f"WAL frame salt mismatch at byte {offset}: {wal_path}")
        frames.append(
            {
                "offset": offset,
                "page_number": page_number,
                "database_pages": database_pages,
            }
        )
    if not frames or frames[-1]["database_pages"] == 0:
        raise ValueError(f"WAL has frames beyond its final commit: {wal_path}")
    return data, frames


def database_page_owners(database_path: Path) -> tuple[dict[int, str], dict[str, dict[str, int]], list[str]]:
    connection = sqlite3.connect(database_path)
    try:
        connection.execute("PRAGMA query_only = ON")
        page_size = int(connection.execute("PRAGMA page_size").fetchone()[0])
        integrity = str(connection.execute("PRAGMA integrity_check").fetchone()[0])
        if integrity != "ok":
            raise ValueError(f"SQLite integrity check failed for {database_path}: {integrity}")
        page_rows = connection.execute(
            "SELECT pageno, name, pgsize FROM dbstat"
        ).fetchall()
        owners: dict[int, str] = {}
        object_pages: Counter[str] = Counter()
        object_bytes: Counter[str] = Counter()
        for page_number, name, page_bytes in page_rows:
            page_number = int(page_number)
            if page_number in owners:
                raise ValueError(f"dbstat returned duplicate page {page_number}")
            owners[page_number] = str(name)
            object_pages[str(name)] += 1
            object_bytes[str(name)] += int(page_bytes)
        indexes = [
            str(row[0])
            for row in connection.execute(
                "SELECT name FROM sqlite_schema WHERE type = 'index' ORDER BY name"
            )
        ]
        summary = {
            name: {"pages": object_pages[name], "bytes": object_bytes[name]}
            for name in sorted(object_pages)
        }
        return owners, summary, indexes
    finally:
        connection.close()


def owners_at_commit(
    database_path: Path,
    wal_data: bytes,
    frames: list[dict[str, int]],
    end_index: int,
    page_size: int,
) -> dict[int, str]:
    scratch = Path(tempfile.mkdtemp(prefix="c10-wal-commit-", dir=SCRATCH_ROOT))
    try:
        scratch_database = scratch / "history.sqlite"
        shutil.copyfile(database_path, scratch_database)
        wal_prefix_end = frames[end_index]["offset"] + FRAME_HEADER_BYTES + page_size
        (scratch / "history.sqlite-wal").write_bytes(
            wal_data[:wal_prefix_end]
        )
        connection = sqlite3.connect(scratch_database)
        try:
            connection.execute("PRAGMA query_only = ON")
            return {
                int(page_number): str(name)
                for page_number, name in connection.execute(
                    "SELECT pageno, name FROM dbstat"
                )
            }
        finally:
            connection.close()
    finally:
        shutil.rmtree(scratch)


def analyze_database(
    database_path: Path,
    expected_page_size: int,
    expected_frames: int,
) -> dict[str, Any]:
    wal_path = database_path.with_name(database_path.name + "-wal")
    wal_data, frames = wal_frames(wal_path, expected_page_size)
    if len(frames) != expected_frames:
        raise ValueError(
            f"WAL frame count {len(frames)} does not match C10 report {expected_frames}"
        )

    commits = [
        index for index, frame in enumerate(frames) if frame["database_pages"] != 0
    ]
    if not commits or commits[-1] != len(frames) - 1:
        raise ValueError("WAL contains uncommitted frames after the final commit")
    transaction_start = 0
    frame_owner_counts: Counter[str] = Counter()
    frame_owner_pages: dict[str, set[int]] = {}
    previous_commit = -1
    for commit_index in commits:
        owners = owners_at_commit(
            database_path, wal_data, frames, commit_index, expected_page_size
        )
        transaction_frames = frames[previous_commit + 1 : commit_index + 1]
        for frame in transaction_frames:
            page_number = frame["page_number"]
            owner = owners.get(page_number, "unmapped")
            frame_owner_counts[owner] += 1
            frame_owner_pages.setdefault(owner, set()).add(page_number)
        transaction_start = commit_index + 1
        previous_commit = commit_index
    if transaction_start != len(frames):
        raise ValueError("not all WAL frames belonged to a committed transaction")
    if sum(frame_owner_counts.values()) != len(frames):
        raise ValueError("per-object WAL frame attribution does not reconcile")

    with tempfile.TemporaryDirectory(
        prefix="c10-narrow-final-", dir=SCRATCH_ROOT
    ) as scratch:
        scratch_database = Path(scratch) / database_path.name
        shutil.copyfile(database_path, scratch_database)
        scratch_database.with_name(scratch_database.name + "-wal").write_bytes(wal_data)
        final_owners, final_objects, indexes = database_page_owners(scratch_database)
    index_details = {
        name: {
            "committed_pages": final_objects.get(name, {}).get("pages", 0),
            "committed_page_bytes": final_objects.get(name, {}).get("bytes", 0),
            "wal_frames": frame_owner_counts.get(name, 0),
            "distinct_wal_pages": len(frame_owner_pages.get(name, set())),
            "wal_frame_bytes": frame_owner_counts.get(name, 0)
            * (expected_page_size + FRAME_HEADER_BYTES),
        }
        for name in indexes
    }
    return {
        "database": str(database_path),
        "wal_frames": len(frames),
        "wal_commits": len(commits),
        "unmapped_frames": frame_owner_counts.get("unmapped", 0),
        "frame_attribution_reconciled": sum(frame_owner_counts.values()) == len(frames),
        "allocated_bytes": sum(
            int(entry["allocated_bytes"])
            for entry in file_inventory_for_database(database_path).values()
        ),
        "logical_bytes": sum(
            int(entry["logical_bytes"])
            for entry in file_inventory_for_database(database_path).values()
        ),
        "committed_objects": final_objects,
        "indexes": index_details,
        "other_btree_wal_frames": {
            name: count
            for name, count in sorted(frame_owner_counts.items())
            if name not in indexes and name != "unmapped"
        },
        "unmapped_page_numbers": sorted(
            frame_owner_pages.get("unmapped", set())
        ),
        "final_dbstat_pages": len(final_owners),
    }


def file_inventory_for_database(database_path: Path) -> dict[str, dict[str, int]]:
    inventory: dict[str, dict[str, int]] = {}
    for suffix in ("", "-wal", "-shm", "-journal"):
        path = database_path.with_name(database_path.name + suffix)
        if not path.exists():
            continue
        stat = path.stat()
        inventory[path.name] = {
            "logical_bytes": stat.st_size,
            "allocated_bytes": getattr(stat, "st_blocks", 0) * 512,
        }
    return inventory


def analyze_run(root: Path) -> dict[str, Any]:
    run = load_run(root)
    result: dict[str, Any] = {"root": str(root), "profiles": {}}
    for profile_name, profile in run["profiles"].items():
        storage = profile["storage"]
        compact_report = storage["compact"]
        database_path = root / profile_name / "compact" / "history.sqlite"
        measured = analyze_database(
            database_path,
            int(storage["page_size_bytes"]),
            int(profile["storage"]["wal_frames"]["compact"]),
        )
        measured["candidate_session_index_path"] = profile.get(
            "candidate_session_index_path", "unreported"
        )
        measured["c10_compact_allocated_bytes"] = int(
            compact_report["allocated_bytes"]
        )
        measured["c10_compact_logical_bytes"] = int(compact_report["logical_bytes"])
        measured["c10_compact_file_inventory"] = compact_report["files"]
        measured["v1_allocated_bytes"] = int(storage["v1"]["allocated_bytes"])
        measured["half_v1_allocated_bytes"] = int(storage["v1"]["allocated_bytes"]) // 2
        measured["allocated_gap_to_half_v1_bytes"] = (
            int(storage["v1"]["allocated_bytes"]) // 2
            - int(compact_report["allocated_bytes"])
        )
        measured["read_equivalence"] = profile["read_equivalence"]
        result["profiles"][profile_name] = measured
    return result


def compare_runs(control: dict[str, Any], narrow: dict[str, Any]) -> dict[str, Any]:
    profiles: dict[str, Any] = {}
    for profile_name in sorted(control["profiles"]):
        full = control["profiles"][profile_name]
        slim = narrow["profiles"][profile_name]
        all_indexes = sorted(set(full["indexes"]) | set(slim["indexes"]))
        profiles[profile_name] = {
            "control_allocated_bytes": full["c10_compact_allocated_bytes"],
            "narrow_allocated_bytes": slim["c10_compact_allocated_bytes"],
            "allocated_bytes_saved": full["c10_compact_allocated_bytes"]
            - slim["c10_compact_allocated_bytes"],
            "narrow_allocated_gap_to_half_v1_bytes": slim[
                "allocated_gap_to_half_v1_bytes"
            ],
            "per_index": {
                name: {
                    "control_wal_frames": full["indexes"].get(name, {}).get(
                        "wal_frames", 0
                    ),
                    "narrow_wal_frames": slim["indexes"].get(name, {}).get(
                        "wal_frames", 0
                    ),
                    "control_committed_page_bytes": full["indexes"].get(name, {}).get(
                        "committed_page_bytes", 0
                    ),
                    "narrow_committed_page_bytes": slim["indexes"].get(name, {}).get(
                        "committed_page_bytes", 0
                    ),
                }
                for name in all_indexes
            },
        }
    return {
        "method": (
            "Each committed WAL transaction is reconstructed from the sealed "
            "main database and a valid WAL prefix; dbstat page ownership at that "
            "commit boundary assigns the transaction's frames to b-trees."
        ),
        "scope": "compact candidate databases only; V1 file totals come from C10 reports",
        "sqlite_version": sqlite3.sqlite_version,
        "control": control,
        "narrow": narrow,
        "profiles": profiles,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("control", type=Path, help="fresh full-order C10 output root")
    parser.add_argument("narrow", type=Path, help="fresh narrow-index C10 output root")
    args = parser.parse_args()
    SCRATCH_ROOT.mkdir(parents=True, exist_ok=True)
    result = compare_runs(analyze_run(args.control), analyze_run(args.narrow))
    print(json.dumps(result, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
