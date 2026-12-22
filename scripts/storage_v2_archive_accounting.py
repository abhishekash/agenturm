#!/usr/bin/env python3
"""Physical archive accounting and reclamation measurement for storage v2.

This module accounts for every file in a storage layout with raw file length and
physical allocation (``st_blocks * 512``) kept separate.  It never opens source
artifacts writable.  SQLite facts are collected from a disposable copy, and
``VACUUM INTO`` runs against a separate disposable copy with peak temporary disk
usage, free-space and elapsed-time measurements.  Failed or interrupted runs
preserve their workspace and evidence and are labelled ``INCOMPLETE``.

The qualification gate evaluates sealed, post-checkpoint and separately rebuilt
pairs produced by the supported lifecycle driver.  It does not accept a
hand-vacuumed or cherry-picked pair as PASS.
"""

from __future__ import annotations

import argparse
import copy
import hashlib
import json
import os
import re
import shutil
import sqlite3
import stat
import sys
import tempfile
import threading
import time
import urllib.parse
from pathlib import Path

sys.dont_write_bytecode = True

SCHEMA = "agenturm-storage-v2-archive-accounting/1"
RECLAMATION_SCHEMA = "agenturm-storage-v2-archive-reclamation/1"
RECOVERY_SCHEMA = "agenturm-storage-v2-archive-recovery/1"
LIFECYCLE_SCHEMA = "agenturm-storage-v2-archive-lifecycle/1"
BINDING_SCHEMA = "agenturm-storage-v2-archive-binding/1"
ATTRIBUTION_SCHEMA = "agenturm-storage-v2-archive-attribution/1"
RECONCILIATION_SCHEMA = "agenturm-storage-v2-archive-reconciliation/1"
GATE_SCHEMA = "agenturm-storage-v2-archive-accounting-gate/1"

SUPPORTED_LIFECYCLE_PRODUCER = (
    "agenturm.storage-v2.archive-accounting.supported-lifecycle/1"
)

STAGES = ("sealed", "post_checkpoint", "rebuilt")
ARMS = ("baseline", "archive")
COMPONENTS = ("locator", "replay", "blob")

LOCATOR_TABLE = "agenturm_v4_observation_locators"
SEQUENCE_INDEX = "agenturm_v4_observation_locators_by_sequence"
OWNER_TIME_INDEX = "agenturm_v5_active_locators_by_owner_time"
SLOT_UNIQUENESS_INDEX = (
    "sqlite_autoindex_agenturm_v4_observation_locators_2"
)
EXPECTED_LOCATOR_INDEXES = (
    ("owner_time", OWNER_TIME_INDEX),
    ("slot_uniqueness", SLOT_UNIQUENESS_INDEX),
    ("sequence", SEQUENCE_INDEX),
)
INTERNAL_LIVE_NAMES = frozenset(("sqlite_schema", "sqlite_sequence"))

D08_SIZE_NUMERATOR = 30
D08_SIZE_DENOMINATOR = 100
FREE_PAGES_ARE_DISK_SAVINGS = False

MAX_LAYOUT_FILES = 20000
MAX_LAYOUT_BYTES = 2 * 1024 * 1024 * 1024
SIDECAR_ROLES = ("wal", "shm", "journal", "sidecar")
REPORT_STATUS_PRECEDENCE = ("FAIL", "INCOMPLETE", "BLOCKED", "PASS")

HEX40 = re.compile(r"^[0-9a-f]{40}$")
HEX64 = re.compile(r"^[0-9a-f]{64}$")

REUSABLE_EVIDENCE_FIELDS = {
    "D12U": [
        "binding",
        "inventory",
        "attribution",
        "reconciliation",
        "reclamation",
        "sqlite_version",
        "candidate_sha",
        "fixture_digest",
    ],
    "D12T": [
        "binding",
        "inventory",
        "attribution",
        "reconciliation",
        "reclamation",
        "peak_temporary_disk_bytes",
        "elapsed_ms",
        "free_space_before_bytes",
        "free_space_after_bytes",
    ],
    "D14": [
        "binding",
        "inventory",
        "attribution",
        "reconciliation",
        "reclamation",
        "stage_comparison",
        "lifecycle",
    ],
}


class AccountingError(Exception):
    """Raised for invalid accounting inputs or layout violations."""


# ---------------------------------------------------------------------------
# Layout inventory


def _file_role(name):
    lower = name.lower()
    if lower.endswith("-wal") or lower.endswith(".wal"):
        return "wal"
    if lower.endswith("-shm") or lower.endswith(".shm"):
        return "shm"
    if lower.endswith("-journal"):
        return "journal"
    if (
        lower.endswith(".workspace.sqlite")
        or lower.endswith(".reviews.sqlite")
        or lower.endswith(".desktop-attention.sqlite")
    ):
        return "sidecar"
    if "replay" in lower or "receipt" in lower:
        return "replay"
    if lower in ("history.sqlite", "history.parquet", "history.redb"):
        return "main"
    if "locator" in lower:
        return "locator"
    if "block" in lower:
        return "blocks"
    if "index" in lower:
        return "index"
    if lower.endswith(".sqlite") or lower.endswith(".parquet") or lower.endswith(".redb"):
        return "main"
    return "other"


def _sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        while True:
            chunk = stream.read(1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def inventory_layout(directory):
    """Inventory every file in ``directory`` once, separating raw and allocated bytes."""
    directory = Path(directory)
    if not directory.exists():
        raise FileNotFoundError(f"layout directory does not exist: {directory}")
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError(f"layout path is not a regular directory: {directory}")

    entries = []
    seen_inodes = set()
    total_raw = 0
    total_allocated = 0
    for current_root, directory_names, file_names in os.walk(
        directory, followlinks=False
    ):
        current_path = Path(current_root)
        for name in sorted(directory_names):
            candidate = current_path / name
            if candidate.is_symlink():
                raise ValueError(f"layout contains symlink directory: {candidate}")
        for name in sorted(file_names):
            path = current_path / name
            try:
                info = os.lstat(path)
            except OSError as error:
                raise ValueError(f"cannot lstat layout file {path}: {error}") from error
            if stat.S_ISLNK(info.st_mode):
                raise ValueError(f"layout contains symlink file: {path}")
            if not stat.S_ISREG(info.st_mode):
                raise ValueError(f"layout contains non-regular file: {path}")
            if info.st_nlink != 1:
                raise ValueError(
                    f"layout contains hardlinked file (nlink={info.st_nlink}): {path}"
                )
            inode_key = (info.st_dev, info.st_ino)
            if inode_key in seen_inodes:
                raise ValueError(f"layout contains duplicate inode alias: {path}")
            seen_inodes.add(inode_key)
            relative = path.relative_to(directory).as_posix()
            if relative == "" or relative.startswith("../") or relative.startswith("/"):
                raise ValueError(f"invalid layout path: {relative!r}")
            raw_bytes = int(info.st_size)
            allocated_bytes = int(getattr(info, "st_blocks", 0)) * 512
            entries.append(
                {
                    "path": relative,
                    "role": _file_role(name),
                    "raw_bytes": raw_bytes,
                    "allocated_bytes": allocated_bytes,
                    "sha256": _sha256_file(path),
                    "nlink": int(info.st_nlink),
                }
            )
            total_raw += raw_bytes
            total_allocated += allocated_bytes

    entries.sort(key=lambda item: item["path"])
    if len(entries) > MAX_LAYOUT_FILES:
        raise ValueError(
            f"layout has too many files: {len(entries)} > {MAX_LAYOUT_FILES}"
        )
    if total_raw > MAX_LAYOUT_BYTES:
        raise ValueError(
            f"layout raw bytes exceed limit: {total_raw} > {MAX_LAYOUT_BYTES}"
        )

    roles = {}
    for entry in entries:
        role = entry["role"]
        bucket = roles.setdefault(
            role,
            {"files": 0, "raw_bytes": 0, "allocated_bytes": 0},
        )
        bucket["files"] += 1
        bucket["raw_bytes"] += entry["raw_bytes"]
        bucket["allocated_bytes"] += entry["allocated_bytes"]

    main_entries = [entry for entry in entries if entry["role"] == "main"]
    main = main_entries[0] if main_entries else None
    sidecar_paths = sorted(
        entry["path"] for entry in entries if entry["role"] in SIDECAR_ROLES
    )
    sidecar_raw = sum(
        entry["raw_bytes"] for entry in entries if entry["role"] in SIDECAR_ROLES
    )
    sidecar_allocated = sum(
        entry["allocated_bytes"]
        for entry in entries
        if entry["role"] in SIDECAR_ROLES
    )
    return {
        "status": "ok",
        "reason": None,
        "directory": str(directory),
        "files": entries,
        "raw_bytes": total_raw,
        "allocated_bytes": total_allocated,
        "roles": roles,
        "main": main,
        "sidecars": sidecar_paths,
        "sidecar_raw_bytes": sidecar_raw,
        "sidecar_allocated_bytes": sidecar_allocated,
        "included_once": True,
        "double_counted": False,
    }


def _layout_file_signature(inventory):
    return [
        (entry["path"], entry["role"], entry["raw_bytes"], entry["sha256"])
        for entry in inventory["files"]
    ]


def _copy_file_readonly(source, destination, expected_sha256=None):
    destination.parent.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha256()
    written = 0
    with open(source, "rb") as input_stream, open(destination, "wb") as output_stream:
        while True:
            chunk = input_stream.read(1024 * 1024)
            if not chunk:
                break
            output_stream.write(chunk)
            digest.update(chunk)
            written += len(chunk)
    actual = digest.hexdigest()
    if expected_sha256 is not None and actual != expected_sha256:
        raise AccountingError(
            f"source changed while copying {source}: "
            f"expected {expected_sha256}, got {actual}"
        )
    return written, actual


def _copy_layout(source_inventory, source_directory, destination_directory):
    destination_directory = Path(destination_directory)
    destination_directory.mkdir(parents=True, exist_ok=False)
    for entry in source_inventory["files"]:
        source = Path(source_directory) / entry["path"]
        destination = destination_directory / entry["path"]
        _copy_file_readonly(source, destination, entry["sha256"])
    return destination_directory


# ---------------------------------------------------------------------------
# SQLite inspection on disposable copies


def _quote_identifier(name):
    return '"' + name.replace('"', '""') + '"'


def _readonly_uri(path):
    return "file:" + urllib.parse.quote(str(Path(path)), safe="/") + "?mode=ro"


def _set_sqlite_temp_directory(connection, directory):
    """Redirect SQLite temp_store_directory to scratch; return prior value."""
    row = connection.execute("PRAGMA temp_store_directory").fetchone()
    previous = row[0] if row and row[0] else None
    target = str(Path(directory).resolve()) if directory is not None else ""
    escaped = target.replace("'", "''")
    connection.execute(f"PRAGMA temp_store_directory = '{escaped}'")
    observed = connection.execute("PRAGMA temp_store_directory").fetchone()
    observed_value = observed[0] if observed else None
    if directory is not None and (
        not observed_value or Path(observed_value).resolve() != Path(directory).resolve()
    ):
        raise AccountingError(
            f"SQLite temp_store_directory was not redirected to {directory}"
        )
    return previous


def _restore_sqlite_temp_directory(connection, previous):
    value = str(previous or "").replace("'", "''")
    connection.execute(f"PRAGMA temp_store_directory = '{value}'")



def _value_bytes(value):
    if value is None:
        return b"N;"
    if isinstance(value, int):
        return b"I" + str(value).encode("ascii") + b";"
    if isinstance(value, float):
        return b"F" + repr(value).encode("ascii") + b";"
    if isinstance(value, str):
        payload = value.encode("utf-8")
        return b"S" + str(len(payload)).encode("ascii") + b":" + payload + b";"
    if isinstance(value, (bytes, bytearray, memoryview)):
        payload = bytes(value)
        return b"B" + str(len(payload)).encode("ascii") + b":" + payload + b";"
    payload = str(value).encode("utf-8")
    return b"O" + str(len(payload)).encode("ascii") + b":" + payload + b";"


def _row_digest(row):
    digest = hashlib.sha256()
    for value in row:
        digest.update(_value_bytes(value))
    return digest.digest()


def _public_snapshot(connection, schema_rows):
    user_entries = []
    user_tables = []
    for row in schema_rows:
        name = row["name"]
        if not isinstance(name, str) or name.startswith("sqlite_"):
            continue
        user_entries.append(
            {
                "type": row["type"],
                "name": name,
                "tbl_name": row["tbl_name"],
                "sql": row["sql"],
            }
        )
        if row["type"] == "table":
            user_tables.append(name)
    user_entries.sort(key=lambda item: (item["type"], item["name"]))
    user_tables = sorted(set(user_tables))

    schema_payload = []
    overall = hashlib.sha256()
    row_counts = {}
    for table in user_tables:
        table_info = connection.execute(
            f"PRAGMA table_info({_quote_identifier(table)})"
        ).fetchall()
        columns = [
            {
                "cid": row[0],
                "name": row[1],
                "type": row[2],
                "notnull": row[3],
                "dflt_value": row[4],
                "pk": row[5],
            }
            for row in table_info
        ]
        schema_payload.append({"kind": "table", "name": table, "columns": columns})
        row_hashes = []
        count = 0
        for row in connection.execute(
            f"SELECT * FROM {_quote_identifier(table)}"
        ):
            row_hashes.append(_row_digest(row))
            count += 1
        row_hashes.sort()
        table_digest = hashlib.sha256()
        table_digest.update(table.encode("utf-8"))
        table_digest.update(b"\x00")
        table_digest.update(str(count).encode("ascii"))
        for row_hash in row_hashes:
            table_digest.update(row_hash)
        row_counts[table] = count
        overall.update(table.encode("utf-8"))
        overall.update(b"\x00")
        overall.update(table_digest.digest())

    schema_payload.append({"kind": "schema", "entries": user_entries})
    serialized_schema = json.dumps(
        schema_payload, sort_keys=True, separators=(",", ":"), default=str
    ).encode("utf-8")
    schema_digest = hashlib.sha256(serialized_schema).hexdigest()
    return {
        "digest": overall.hexdigest(),
        "schema_digest": schema_digest,
        "row_counts": row_counts,
        "tables": user_tables,
        "schema_entries": len(user_entries),
    }


def _inspect_connection_copy(database_path, layout_root, *, temp_directory=None):
    """Read SQLite facts from a disposable database copy, read-only."""
    connection = sqlite3.connect(
        _readonly_uri(database_path), uri=True, timeout=10.0
    )
    previous_temp_directory = None
    try:
        connection.execute("PRAGMA query_only=ON")
        connection.execute("PRAGMA busy_timeout=5000")
        if temp_directory is not None:
            previous_temp_directory = _set_sqlite_temp_directory(
                connection, temp_directory
            )
        sqlite_version = connection.execute("SELECT sqlite_version()").fetchone()[0]
        page_size = int(connection.execute("PRAGMA page_size").fetchone()[0])
        page_count = int(connection.execute("PRAGMA page_count").fetchone()[0])
        freelist_count = int(
            connection.execute("PRAGMA freelist_count").fetchone()[0]
        )
        journal_mode = str(
            connection.execute("PRAGMA journal_mode").fetchone()[0]
        ).lower()
        schema_version = int(
            connection.execute("PRAGMA schema_version").fetchone()[0]
        )
        user_version = int(
            connection.execute("PRAGMA user_version").fetchone()[0]
        )

        integrity_rows = connection.execute("PRAGMA integrity_check").fetchall()
        integrity_values = [str(row[0]) for row in integrity_rows]
        integrity = (
            "ok"
            if integrity_values == ["ok"]
            else "; ".join(integrity_values)[:4000] or "integrity_check returned no rows"
        )

        schema_rows = []
        for row in connection.execute(
            "SELECT type, name, tbl_name, rootpage, sql "
            "FROM sqlite_schema ORDER BY type, name"
        ):
            schema_rows.append(
                {
                    "type": row[0],
                    "name": row[1],
                    "tbl_name": row[2],
                    "rootpage": row[3],
                    "sql": row[4],
                }
            )

        meta = {}
        if any(
            row["type"] == "table" and row["name"] == "agenturm_store_meta"
            for row in schema_rows
        ):
            try:
                for key, value in connection.execute(
                    "SELECT key, value FROM agenturm_store_meta"
                ):
                    if isinstance(value, bytes):
                        value = value.decode("utf-8", "replace")
                    meta[str(key)] = value
            except sqlite3.Error:
                meta = {}

        index_list = []
        if any(
            row["type"] == "table" and row["name"] == LOCATOR_TABLE
            for row in schema_rows
        ):
            for row in connection.execute(
                f"PRAGMA index_list({_quote_identifier(LOCATOR_TABLE)})"
            ):
                index_list.append(
                    {
                        "seq": int(row[0]),
                        "name": row[1],
                        "unique": bool(row[2]),
                        "origin": row[3],
                        "partial": bool(row[4]),
                    }
                )
            index_list.sort(key=lambda item: item["name"])

        dbstat = {
            "available": False,
            "reason": None,
            "rows": [],
            "total_pages": None,
            "total_bytes": None,
        }
        try:
            rows = []
            for name, pages, total_bytes in connection.execute(
                "SELECT name, COUNT(*), SUM(pgsize) FROM dbstat "
                "GROUP BY name ORDER BY name"
            ):
                rows.append(
                    {
                        "name": name,
                        "pages": int(pages),
                        "bytes": int(total_bytes),
                    }
                )
            rows.sort(key=lambda item: item["name"])
            dbstat = {
                "available": True,
                "reason": None,
                "rows": rows,
                "total_pages": sum(row["pages"] for row in rows),
                "total_bytes": sum(row["bytes"] for row in rows),
            }
        except sqlite3.Error as error:
            dbstat["available"] = False
            dbstat["reason"] = str(error)

        public_snapshot = _public_snapshot(connection, schema_rows)
        return {
            "page_size": page_size,
            "page_count": page_count,
            "freelist_count": freelist_count,
            "journal_mode": journal_mode,
            "sqlite_version": sqlite_version,
            "schema_version": schema_version,
            "user_version": user_version,
            "integrity": integrity,
            "meta": meta,
            "meta_fixture_digest": meta.get("fixture_digest"),
            "schema": schema_rows,
            "index_list_locators": index_list,
            "dbstat": dbstat,
            "public_snapshot": public_snapshot,
        }
    finally:
        if previous_temp_directory is not None or temp_directory is not None:
            try:
                _restore_sqlite_temp_directory(connection, previous_temp_directory)
            except sqlite3.Error:
                pass
        connection.close()


def inspect_database_readonly(layout, workroot):
    """Capture SQLite facts from a copy; the source layout is never opened."""
    layout = Path(layout)
    workroot = Path(workroot)
    workroot.mkdir(parents=True, exist_ok=True)
    before = inventory_layout(layout)
    if before["main"] is None:
        raise AccountingError(f"layout has no main database file: {layout}")
    main_relative = before["main"]["path"]

    workdir = Path(tempfile.mkdtemp(prefix="inspect-", dir=str(workroot)))
    try:
        temp_directory = workdir / "sqlite-temp"
        temp_directory.mkdir(parents=True, exist_ok=True)
        copy_directory = _copy_layout(before, layout, workdir / "copy")
        facts = _inspect_connection_copy(
            copy_directory / main_relative,
            copy_directory,
            temp_directory=temp_directory,
        )
    finally:
        shutil.rmtree(workdir, ignore_errors=True)

    after = inventory_layout(layout)
    source_hashes = {
        entry["path"]: entry["sha256"] for entry in after["files"]
    }
    facts.update(
        {
            "main_path": main_relative,
            "source_unchanged": before["files"] == after["files"],
            "source_hashes": source_hashes,
            # Design invariant: the source layout is only read as bytes for copying.
            "writable_source_opens": 0,
            "inspection_copy_used": True,
        }
    )
    return facts


# ---------------------------------------------------------------------------
# Binding


def binding_from_facts(
    facts,
    *,
    candidate_sha,
    fixture,
    fixture_digest,
    arm=None,
    database=None,
    database_sha256=None,
):
    meta_fixture_digest = facts.get("meta_fixture_digest")
    meta_matches = (
        None
        if meta_fixture_digest is None
        else meta_fixture_digest == fixture_digest
    )
    return {
        "schema": BINDING_SCHEMA,
        "candidate_sha": candidate_sha,
        "fixture": fixture,
        "fixture_digest": fixture_digest,
        "arm": arm,
        "database": database,
        "database_sha256": database_sha256,
        "page_size": facts["page_size"],
        "journal_mode": facts["journal_mode"],
        "sqlite_version": facts["sqlite_version"],
        "schema_version": facts["schema_version"],
        "user_version": facts["user_version"],
        "integrity": facts["integrity"],
        "meta_fixture_digest": meta_fixture_digest,
        "meta_matches_fixture_digest": meta_matches,
    }


def validate_binding(binding, expected=None):
    """Return a list of binding failures; empty means bound and self-consistent."""
    failures = []
    if not isinstance(binding, dict):
        return ["binding is missing or not an object"]

    required = (
        "candidate_sha",
        "fixture",
        "fixture_digest",
        "page_size",
        "journal_mode",
        "sqlite_version",
        "integrity",
    )
    for key in required:
        if key not in binding:
            failures.append(f"binding missing field: {key}")
    if failures:
        return failures

    candidate_sha = binding["candidate_sha"]
    if not isinstance(candidate_sha, str) or not HEX40.match(candidate_sha):
        failures.append("binding candidate_sha must be a 40-character lowercase hex SHA")
    if not isinstance(binding["fixture"], str) or not binding["fixture"]:
        failures.append("binding fixture must be a non-empty string")
    fixture_digest = binding["fixture_digest"]
    if not isinstance(fixture_digest, str) or not HEX64.match(fixture_digest):
        failures.append("binding fixture_digest must be a 64-character lowercase hex digest")
    page_size = binding["page_size"]
    if isinstance(page_size, bool) or not isinstance(page_size, int) or page_size <= 0:
        failures.append("binding page_size must be a positive integer")
    if not isinstance(binding["journal_mode"], str) or not binding["journal_mode"]:
        failures.append("binding journal_mode must be a non-empty string")
    if not isinstance(binding["sqlite_version"], str) or not binding["sqlite_version"]:
        failures.append("binding sqlite_version must be a non-empty string")
    if binding["integrity"] != "ok":
        failures.append(f"binding integrity is not ok: {binding['integrity']}")

    if "database_sha256" in binding and binding["database_sha256"] is not None:
        if not isinstance(binding["database_sha256"], str) or not HEX64.match(
            binding["database_sha256"]
        ):
            failures.append("binding database_sha256 must be a 64-character hex digest")
    if "schema_version" in binding and (
        isinstance(binding["schema_version"], bool)
        or not isinstance(binding["schema_version"], int)
    ):
        failures.append("binding schema_version must be an integer")
    if "user_version" in binding and (
        isinstance(binding["user_version"], bool)
        or not isinstance(binding["user_version"], int)
    ):
        failures.append("binding user_version must be an integer")

    meta_fixture_digest = binding.get("meta_fixture_digest")
    meta_matches = binding.get("meta_matches_fixture_digest")
    if meta_fixture_digest is not None:
        if not isinstance(meta_fixture_digest, str) or not HEX64.match(meta_fixture_digest):
            failures.append("binding meta_fixture_digest must be a hex digest or null")
        elif isinstance(fixture_digest, str) and meta_fixture_digest != fixture_digest:
            failures.append(
                "binding fixture_digest does not match database metadata fixture digest"
            )
        if meta_matches is not True:
            failures.append("binding meta_matches_fixture_digest is not true")
    elif meta_matches is not None:
        failures.append("binding meta_matches_fixture_digest must be null when meta is absent")

    if expected is not None:
        if not isinstance(expected, dict):
            failures.append("expected binding is not an object")
        else:
            for key in (
                "candidate_sha",
                "fixture",
                "fixture_digest",
                "page_size",
                "journal_mode",
                "sqlite_version",
                "schema_version",
                "user_version",
                "integrity",
                "database_sha256",
                "meta_fixture_digest",
            ):
                if key in expected and binding.get(key) != expected.get(key):
                    failures.append(f"binding {key} differs from expected binding")
    return failures


# ---------------------------------------------------------------------------
# dbstat grouping and attribution


def group_dbstat(
    schema_rows,
    dbstat_rows,
    *,
    dbstat_available=True,
    dbstat_reason=None,
    index_list_locators=None,
    arm="archive",
):
    """Group dbstat pages by sqlite_schema.tbl_name and attribute v2 components."""
    schema_by_name = {}
    for row in schema_rows or []:
        name = row.get("name")
        if isinstance(name, str):
            schema_by_name[name] = row

    index_origins = {}
    for row in index_list_locators or []:
        name = row.get("name")
        if isinstance(name, str):
            index_origins[name] = row

    failures = []
    groups = {}
    structural_internal = []
    unknown_ownership = []
    duplicate_objects = []
    seen_names = set()
    owned_objects = {}
    live_pages = 0
    live_bytes = 0

    if not dbstat_available or dbstat_rows is None:
        reason = dbstat_reason or "dbstat virtual table unavailable"
        failures.append(f"dbstat unavailable: {reason}")
        groups = {}
        owned_objects = {}
        live_pages = None
        live_bytes = None
    else:
        for row in dbstat_rows:
            name = row.get("name")
            pages = int(row.get("pages", 0))
            total_bytes = int(row.get("bytes", 0))
            if name in seen_names:
                if name not in duplicate_objects:
                    duplicate_objects.append(name)
            else:
                seen_names.add(name)
            live_pages += pages
            live_bytes += total_bytes
            if name in INTERNAL_LIVE_NAMES:
                structural_internal.append(
                    {"name": name, "pages": pages, "bytes": total_bytes}
                )
                continue
            schema_row = schema_by_name.get(name)
            if schema_row is None:
                unknown_ownership.append(
                    {"name": name, "pages": pages, "bytes": total_bytes}
                )
                continue
            object_info = {
                "name": name,
                "type": schema_row.get("type"),
                "tbl_name": schema_row.get("tbl_name") or schema_row.get("name"),
                "pages": pages,
                "bytes": total_bytes,
                "is_autoindex": isinstance(name, str)
                and name.startswith("sqlite_autoindex_"),
                "origin": index_origins.get(name, {}).get("origin"),
            }
            owned_objects[name] = object_info
            table_name = object_info["tbl_name"]
            group = groups.setdefault(
                table_name,
                {
                    "tbl_name": table_name,
                    "objects": [],
                    "table": None,
                    "indexes": [],
                    "pages": 0,
                    "bytes": 0,
                },
            )
            group["objects"].append(object_info)
            group["pages"] += pages
            group["bytes"] += total_bytes
            if object_info["type"] == "table":
                group["table"] = object_info
            elif object_info["type"] == "index":
                group["indexes"].append(object_info)

        for group in groups.values():
            group["objects"].sort(key=lambda item: item["name"])
            group["indexes"].sort(key=lambda item: item["name"])

        if duplicate_objects:
            failures.append(
                "duplicate dbstat objects: " + ", ".join(duplicate_objects)
            )
        if unknown_ownership:
            failures.append(
                "unknown dbstat ownership: "
                + ", ".join(
                    f"{item['name']} ({item['bytes']} bytes)"
                    for item in unknown_ownership
                )
            )

    locator_group = groups.get(LOCATOR_TABLE)
    locator_indexes = {}
    missing_locator_indexes = []
    for key, index_name in EXPECTED_LOCATOR_INDEXES:
        obj = None
        if locator_group is not None:
            for candidate in locator_group["objects"]:
                if candidate["name"] == index_name and candidate["type"] == "index":
                    obj = candidate
                    break
        present = obj is not None
        attributed = bool(
            present
            and locator_group is not None
            and locator_group.get("table") is not None
        )
        info = {
            "key": key,
            "name": index_name,
            "present": present,
            "attributed_to_locator": attributed,
            "tbl_name": obj["tbl_name"] if obj else None,
            "origin": index_origins.get(index_name, {}).get("origin")
            if present
            else None,
            "pages": obj["pages"] if obj else None,
            "bytes": obj["bytes"] if obj else None,
        }
        locator_indexes[key] = info
        if dbstat_available and arm == "archive" and not (present and attributed):
            missing_locator_indexes.append(index_name)
    if missing_locator_indexes:
        failures.append(
            "missing locator indexes: " + ", ".join(missing_locator_indexes)
        )

    components = {}
    for component in COMPONENTS:
        objects = []
        if component == "locator":
            if locator_group is not None:
                objects = list(locator_group["objects"])
        else:
            prefix = (
                "agenturm_evidence_blocks"
                if component == "blob"
                else "agenturm_v3_replay_"
            )
            for name in sorted(owned_objects):
                obj = owned_objects[name]
                if name.startswith(prefix) or (
                    isinstance(obj.get("tbl_name"), str)
                    and obj["tbl_name"].startswith(prefix)
                ):
                    objects.append(obj)
        total_bytes = sum(int(item["bytes"]) for item in objects) if objects else 0
        total_pages = sum(int(item["pages"]) for item in objects) if objects else 0
        info = {
            "present": bool(objects),
            "bytes": total_bytes if objects else (0 if dbstat_available else None),
            "pages": total_pages if objects else (0 if dbstat_available else None),
            "objects": [item["name"] for item in objects],
            "included_in_physical_total": False,
        }
        if component == "locator":
            info["legacy_rust_prefix_bytes"] = sum(
                int(item["bytes"])
                for item in objects
                if isinstance(item["name"], str)
                and item["name"].startswith(LOCATOR_TABLE)
            )
            info["omitted_index_bytes"] = int(info["bytes"] or 0) - int(
                info["legacy_rust_prefix_bytes"]
            )
            info["omitted_index_objects"] = [
                item["name"]
                for item in objects
                if not (
                    isinstance(item["name"], str)
                    and item["name"].startswith(LOCATOR_TABLE)
                )
            ]
        components[component] = info
        if dbstat_available and arm == "archive" and not objects:
            failures.append(f"missing component: {component}")

    structural_pages = sum(item["pages"] for item in structural_internal)
    structural_bytes = sum(item["bytes"] for item in structural_internal)
    component_sum_bytes = sum(
        int(info["bytes"] or 0)
        for info in components.values()
        if info["present"]
    )

    if not dbstat_available:
        status = "INCOMPLETE"
    elif failures:
        status = "FAIL"
    else:
        status = "OK"

    return {
        "schema": ATTRIBUTION_SCHEMA,
        "arm": arm,
        "dbstat_available": bool(dbstat_available),
        "dbstat_reason": dbstat_reason,
        "missing_dbstat": not dbstat_available,
        "status": status,
        "failures": failures,
        "groups": groups,
        "structural_internal": structural_internal,
        "structural_internal_pages": structural_pages,
        "structural_internal_bytes": structural_bytes,
        "unknown_ownership": unknown_ownership,
        "duplicate_objects": duplicate_objects,
        "missing_locator_indexes": missing_locator_indexes,
        "locator_indexes": locator_indexes,
        "components": components,
        "component_sum_bytes": component_sum_bytes,
        "live_pages": live_pages,
        "live_bytes": live_bytes,
    }


# ---------------------------------------------------------------------------
# Reconciliation


def reconcile_database(facts, inventory, attribution, *, arm="archive"):
    """Reconcile dbstat live pages, freelist and structural overhead."""
    page_size = int(facts["page_size"])
    page_count = int(facts["page_count"])
    freelist_pages = int(facts["freelist_count"])
    freelist_bytes = freelist_pages * page_size
    main_entry = inventory.get("main")
    if main_entry is None:
        raise AccountingError("inventory has no main database entry")
    main_raw = int(main_entry["raw_bytes"])
    main_allocated = int(main_entry["allocated_bytes"])
    layout_raw = int(inventory["raw_bytes"])
    layout_allocated = int(inventory["allocated_bytes"])
    sidecar_raw = sum(
        int(entry["raw_bytes"])
        for entry in inventory["files"]
        if entry["role"] in SIDECAR_ROLES
    )
    sidecar_allocated = sum(
        int(entry["allocated_bytes"])
        for entry in inventory["files"]
        if entry["role"] in SIDECAR_ROLES
    )
    other_raw = sum(
        int(entry["raw_bytes"])
        for entry in inventory["files"]
        if entry["role"] not in SIDECAR_ROLES and entry["role"] != "main"
    )
    other_allocated = sum(
        int(entry["allocated_bytes"])
        for entry in inventory["files"]
        if entry["role"] not in SIDECAR_ROLES and entry["role"] != "main"
    )

    failures = []
    physical = {
        "layout_raw_bytes": layout_raw,
        "layout_allocated_bytes": layout_allocated,
        "main_raw_bytes": main_raw,
        "main_allocated_bytes": main_allocated,
        "main_allocation_minus_raw_bytes": main_allocated - main_raw,
        "sidecar_raw_bytes": sidecar_raw,
        "sidecar_allocated_bytes": sidecar_allocated,
        "other_raw_bytes": other_raw,
        "other_allocated_bytes": other_allocated,
        "included_once": bool(inventory.get("included_once")),
        "double_counted": bool(inventory.get("double_counted")),
        "logical_components_added_to_physical_total": False,
        "components_added_to_physical_total": False,
        "logical_pages_added_to_physical_total": False,
        "freelist_subtracted_from_physical_total": False,
    }

    if not inventory.get("included_once") or inventory.get("double_counted"):
        failures.append("layout inventory is not counted exactly once")
    if (
        sum(int(item["raw_bytes"]) for item in inventory["files"]) != layout_raw
        or sum(int(item["allocated_bytes"]) for item in inventory["files"])
        != layout_allocated
    ):
        failures.append("layout inventory totals do not equal file sums")

    attribution_status = attribution.get("status")
    if attribution.get("missing_dbstat"):
        failures.append(
            "dbstat unavailable: "
            + str(attribution.get("dbstat_reason") or "missing dbstat")
        )
        failures.extend(attribution.get("failures") or [])
        return {
            "schema": RECONCILIATION_SCHEMA,
            "arm": arm,
            "status": "INCOMPLETE",
            "reconciled": False,
            "failures": list(dict.fromkeys(failures)),
            "page_size": page_size,
            "page_count": page_count,
            "main_raw_bytes": main_raw,
            "main_allocated_bytes": main_allocated,
            "live_pages": None,
            "live_bytes": None,
            "freelist_pages": freelist_pages,
            "freelist_bytes": freelist_bytes,
            "structural_overhead_pages": None,
            "structural_overhead_bytes": None,
            "trailing_bytes": None,
            "sqlite_internal_live_pages": 0,
            "sqlite_internal_live_bytes": 0,
            "component_sum_bytes": None,
            "component_sum_subset_of_live": None,
            "freelist_is_disk_savings": FREE_PAGES_ARE_DISK_SAVINGS,
            "physical": physical,
        }

    failures.extend(attribution.get("failures") or [])
    live_pages = int(attribution["live_pages"])
    live_bytes = int(attribution["live_bytes"])
    internal_pages = int(attribution.get("structural_internal_pages", 0))
    internal_bytes = int(attribution.get("structural_internal_bytes", 0))
    trailing_bytes = main_raw - page_count * page_size
    overhead_pages = page_count - live_pages - freelist_pages
    overhead_bytes = main_raw - live_bytes - freelist_bytes
    component_sum = int(attribution.get("component_sum_bytes", 0))

    if live_bytes != live_pages * page_size:
        failures.append(
            f"dbstat live bytes {live_bytes} do not equal live pages {live_pages} * {page_size}"
        )
    dbstat_facts = facts.get("dbstat") if isinstance(facts, dict) else None
    if isinstance(dbstat_facts, dict) and dbstat_facts.get("available") is True:
        if dbstat_facts.get("total_pages") != attribution.get("live_pages"):
            failures.append("dbstat page totals disagree")
    if overhead_pages < 0:
        failures.append(
            f"dbstat live pages {live_pages} plus freelist {freelist_pages} exceed page_count {page_count}"
        )
    if trailing_bytes < 0:
        failures.append(
            f"main raw length {main_raw} is smaller than page_count {page_count} * {page_size}"
        )
    if main_raw < live_bytes + freelist_bytes:
        failures.append(
            "main raw length is smaller than dbstat live bytes plus freelist bytes"
        )
    if overhead_bytes != overhead_pages * page_size + max(trailing_bytes, 0):
        failures.append("structural overhead does not reconcile to main raw length")
    if component_sum > live_bytes:
        failures.append(
            f"component bytes {component_sum} exceed live dbstat bytes {live_bytes}"
        )

    if attribution_status == "INCOMPLETE":
        status = "INCOMPLETE"
    elif attribution_status == "FAIL" or failures:
        status = "FAIL"
    else:
        status = "OK"

    return {
        "schema": RECONCILIATION_SCHEMA,
        "arm": arm,
        "status": status,
        "reconciled": status == "OK",
        "failures": list(dict.fromkeys(failures)),
        "page_size": page_size,
        "page_count": page_count,
        "main_raw_bytes": main_raw,
        "main_allocated_bytes": main_allocated,
        "live_pages": live_pages,
        "live_bytes": live_bytes,
        "freelist_pages": freelist_pages,
        "freelist_bytes": freelist_bytes,
        "structural_overhead_pages": overhead_pages,
        "structural_overhead_bytes": overhead_bytes,
        "trailing_bytes": trailing_bytes,
        "sqlite_internal_live_pages": internal_pages,
        "sqlite_internal_live_bytes": internal_bytes,
        "component_sum_bytes": component_sum,
        "component_sum_subset_of_live": component_sum <= live_bytes,
        "freelist_is_disk_savings": FREE_PAGES_ARE_DISK_SAVINGS,
        "physical": physical,
    }


# ---------------------------------------------------------------------------
# Measurement and VACUUM INTO copy reclamation


def measure_database_layout(
    layout,
    workroot,
    *,
    candidate_sha,
    fixture,
    fixture_digest,
    arm,
    database=None,
):
    layout = Path(layout)
    inventory = inventory_layout(layout)
    if inventory["main"] is None:
        raise AccountingError(f"layout has no main database file: {layout}")
    database = database or inventory["main"]["path"]
    facts = inspect_database_readonly(layout, workroot)
    dbstat = facts["dbstat"]
    attribution = group_dbstat(
        facts["schema"],
        dbstat["rows"] if dbstat["available"] else None,
        dbstat_available=dbstat["available"],
        dbstat_reason=dbstat["reason"],
        index_list_locators=facts["index_list_locators"],
        arm=arm,
    )
    binding = binding_from_facts(
        facts,
        candidate_sha=candidate_sha,
        fixture=fixture,
        fixture_digest=fixture_digest,
        arm=arm,
        database=database,
        database_sha256=inventory["main"]["sha256"],
    )
    reconciliation = reconcile_database(facts, inventory, attribution, arm=arm)
    return {
        "arm": arm,
        "database": database,
        "inventory": inventory,
        "facts": facts,
        "binding": binding,
        "attribution": attribution,
        "reconciliation": reconciliation,
    }


def _facts_for_report(facts):
    summary = {}
    for key in (
        "main_path",
        "page_size",
        "page_count",
        "freelist_count",
        "journal_mode",
        "sqlite_version",
        "schema_version",
        "user_version",
        "integrity",
        "meta",
        "meta_fixture_digest",
        "index_list_locators",
        "source_unchanged",
        "source_hashes",
        "writable_source_opens",
        "inspection_copy_used",
    ):
        summary[key] = copy.deepcopy(facts.get(key))
    summary["schema_object_count"] = len(facts.get("schema") or [])
    dbstat = facts.get("dbstat") or {}
    summary["dbstat"] = {
        "available": dbstat.get("available"),
        "reason": dbstat.get("reason"),
        "total_pages": dbstat.get("total_pages"),
        "total_bytes": dbstat.get("total_bytes"),
        "row_count": len(dbstat.get("rows") or []),
    }
    snapshot = facts.get("public_snapshot") or {}
    summary["public_digest"] = snapshot.get("digest")
    summary["public_schema_digest"] = snapshot.get("schema_digest")
    summary["row_counts"] = copy.deepcopy(snapshot.get("row_counts") or {})
    return summary


class _TemporaryDiskMonitor:
    def __init__(self, root):
        if isinstance(root, (str, Path)):
            roots = [Path(root)]
        else:
            roots = [Path(item) for item in root]
        self.roots = roots
        self.root = roots[0]
        self._stop_event = threading.Event()
        self._lock = threading.Lock()
        self.samples = []
        self.peak_raw = 0
        self.peak_allocated = 0
        self.peak_bytes = 0
        self._thread = None

    def _sample_once(self):
        raw_total = 0
        allocated_total = 0
        seen_directories = set()
        for root in self.roots:
            if not root.exists():
                continue
            for current_root, directories, file_names in os.walk(
                root, followlinks=False
            ):
                resolved_root = os.path.realpath(current_root)
                if resolved_root in seen_directories:
                    directories[:] = []
                    continue
                seen_directories.add(resolved_root)
                current = Path(current_root)
                for name in file_names:
                    try:
                        info = os.lstat(current / name)
                    except OSError:
                        continue
                    if stat.S_ISREG(info.st_mode):
                        raw_total += int(info.st_size)
                        allocated_total += int(getattr(info, "st_blocks", 0)) * 512
        total = max(raw_total, allocated_total)
        with self._lock:
            self.samples.append(total)
            if len(self.samples) > 2000:
                self.samples = self.samples[-2000:]
            self.peak_raw = max(self.peak_raw, raw_total)
            self.peak_allocated = max(self.peak_allocated, allocated_total)
            self.peak_bytes = max(self.peak_bytes, total)
        return total

    def sample(self):
        return self._sample_once()

    def start(self):
        self._sample_once()

        def run():
            while not self._stop_event.wait(0.005):
                self._sample_once()

        self._thread = threading.Thread(target=run, daemon=True)
        self._thread.start()

    def stop(self):
        self._stop_event.set()
        if self._thread is not None:
            self._thread.join(timeout=5.0)
        self._sample_once()
        with self._lock:
            return {
                "peak_bytes": self.peak_bytes,
                "peak_raw_bytes": self.peak_raw,
                "peak_allocated_bytes": self.peak_allocated,
                "samples": list(self.samples),
            }


def _write_json(path, payload):
    if path is None:
        return
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + f".tmp-{os.getpid()}-{time.monotonic_ns()}")
    temporary.write_text(
        json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    os.replace(temporary, path)


def _source_inventory_gone(inventory, layouts_root):
    main = inventory.get("main")
    if not main:
        return False
    return not (Path(layouts_root) / main["path"]).exists()


def vacuum_into_copy(
    layout,
    workroot,
    *,
    evidence_path=None,
    database=None,
    interruption_plan=None,
    free_space_override=None,
    progress_callback_threshold=2,
):
    """VACUUM INTO a disposable copy and measure physical reclamation.

    The source layout is only read (inventory and byte copies).  VACUUM INTO is
    executed on a separate disposable copy, never on the source artifact.  Any
    interruption preserves the workspace and writes INCOMPLETE evidence.
    """
    if FREE_PAGES_ARE_DISK_SAVINGS:
        raise AccountingError("free pages must not be treated as disk savings")
    layout = Path(layout)
    workroot = Path(workroot)
    workroot.mkdir(parents=True, exist_ok=True)
    evidence_path = Path(evidence_path) if evidence_path is not None else None

    started = time.monotonic()
    source_before = inventory_layout(layout)
    if source_before["main"] is None:
        raise AccountingError(f"layout has no main database file: {layout}")
    main_relative = source_before["main"]["path"]
    database = database or main_relative
    main_raw = int(source_before["main"]["raw_bytes"])
    main_allocated = int(source_before["main"]["allocated_bytes"])
    required_free = max(2 * main_raw, 1024 * 1024)
    plan = interruption_plan if isinstance(interruption_plan, dict) else None

    workdir = Path(tempfile.mkdtemp(prefix="vacuum-", dir=str(workroot)))
    sqlite_scratch = workdir / "sqlite-temp"
    sqlite_scratch.mkdir(parents=True, exist_ok=True)
    monitor = _TemporaryDiskMonitor(workdir)
    monitor.start()
    result = {
        "schema": RECLAMATION_SCHEMA,
        "status": "INCOMPLETE",
        "complete": False,
        "interruption": None,
        "database": database,
        "source_layout": str(layout),
        "source_inventory_before": source_before,
        "source_inventory_after": None,
        "source_hashes_unchanged": False,
        "source_inventory_unchanged": False,
        # Design invariant: the source layout is only read as bytes for copying.
        "source_writable_opens": 0,
        "vacuum_connection_target": "disposable_copy",
        "free_pages_are_disk_savings": FREE_PAGES_ARE_DISK_SAVINGS,
        "input": None,
        "vacuumed": None,
        "integrity": {"input": None, "vacuumed": None, "passed": False},
        "a03_public_parity": {
            "passed": False,
            "input_digest": None,
            "vacuumed_digest": None,
        },
        "reclaimed": None,
        "free_space_before_bytes": None,
        "free_space_after_bytes": None,
        "required_free_space_bytes": required_free,
        "sqlite_temp_directory": str(sqlite_scratch),
        "sqlite_temp_store_redirected": False,
        "peak_temporary_disk_bytes": 0,
        "peak_temporary_disk_raw_bytes": 0,
        "peak_temporary_disk_allocated_bytes": 0,
        "temporary_disk_samples": [],
        "elapsed_ms": 0.0,
        "workspace": str(workdir),
        "workspace_preserved": True,
        "workspace_cleaned": False,
        "partial_evidence_preserved": False,
        "evidence_path": str(evidence_path) if evidence_path is not None else None,
        "failure": None,
    }

    def finish_incomplete(kind, phase, reason, extra=None):
        source_after = inventory_layout(layout)
        result["source_inventory_after"] = source_after
        result["source_hashes_unchanged"] = _layout_file_signature(
            source_before
        ) == _layout_file_signature(source_after)
        result["source_inventory_unchanged"] = (
            source_before["files"] == source_after["files"]
        )
        result["interruption"] = {
            "kind": kind,
            "phase": phase,
            "reason": reason,
        }
        if extra:
            result["interruption"].update(extra)
        result["failure"] = {"reason": reason, "phase": phase}
        result["status"] = "INCOMPLETE"
        result["complete"] = False
        result["partial_evidence_preserved"] = True
        result["workspace_preserved"] = True
        result["workspace_cleaned"] = False
        try:
            result["free_space_after_bytes"] = int(
                shutil.disk_usage(str(workroot)).free
            )
        except OSError:
            result["free_space_after_bytes"] = None
        metrics = monitor.stop()
        result["peak_temporary_disk_bytes"] = metrics["peak_bytes"]
        result["peak_temporary_disk_raw_bytes"] = metrics["peak_raw_bytes"]
        result["peak_temporary_disk_allocated_bytes"] = metrics[
            "peak_allocated_bytes"
        ]
        result["temporary_disk_samples"] = metrics["samples"]
        result["elapsed_ms"] = (time.monotonic() - started) * 1000.0
        _write_json(evidence_path, result)
        return result

    try:
        try:
            actual_free = int(shutil.disk_usage(str(workroot)).free)
        except OSError:
            actual_free = 0
        if free_space_override is not None:
            available_free = int(free_space_override)
            if plan and plan.get("kind") == "disk_full":
                available_free = min(available_free, 0)
            else:
                available_free = min(available_free, actual_free)
        elif plan and plan.get("kind") == "disk_full":
            available_free = 0
        else:
            available_free = actual_free
        result["free_space_before_bytes"] = available_free
        monitor.sample()
        if available_free < required_free:
            return finish_incomplete(
                "disk_full",
                "free_space_preflight",
                f"insufficient free space: {available_free} < {required_free}",
                {
                    "free_space_bytes": available_free,
                    "required_free_bytes": required_free,
                },
            )

        if plan and plan.get("kind") == "cancelled" and plan.get("phase") == "before_copy":
            return finish_incomplete(
                "cancelled", "before_copy", "vacuum cancelled before copy"
            )

        input_directory = _copy_layout(
            source_before, layout, workdir / "input"
        )
        input_inventory = inventory_layout(input_directory)
        monitor.sample()
        input_database = input_directory / main_relative
        input_facts = _inspect_connection_copy(
            input_database, input_directory, temp_directory=sqlite_scratch
        )
        input_snapshot = input_facts["public_snapshot"]
        result["input"] = {
            "page_size": input_facts["page_size"],
            "page_count": input_facts["page_count"],
            "freelist_pages": input_facts["freelist_count"],
            "freelist_bytes": input_facts["freelist_count"]
            * input_facts["page_size"],
            "journal_mode": input_facts["journal_mode"],
            "sqlite_version": input_facts["sqlite_version"],
            "integrity": input_facts["integrity"],
            "main_raw_bytes": main_raw,
            "main_allocated_bytes": main_allocated,
            "meta_fixture_digest": input_facts.get("meta_fixture_digest"),
            "public_digest": input_snapshot["digest"],
            "public_schema_digest": input_snapshot["schema_digest"],
            "row_counts": copy.deepcopy(input_snapshot["row_counts"]),
        }
        result["integrity"]["input"] = input_facts["integrity"]
        monitor.sample()

        if plan and plan.get("kind") == "cancelled" and plan.get("phase") == "before_vacuum":
            return finish_incomplete(
                "cancelled", "before_vacuum", "vacuum cancelled before VACUUM INTO"
            )

        output_dir = workdir / "vacuumed"
        output_dir.mkdir(parents=True, exist_ok=False)
        output_path = output_dir / "history.sqlite"

        connection = sqlite3.connect(str(input_database), timeout=10.0)
        progress_counter = [0]
        interruption_error = None
        previous_temp_directory = None
        try:
            connection.execute("PRAGMA busy_timeout=5000")
            previous_temp_directory = _set_sqlite_temp_directory(
                connection, sqlite_scratch
            )
            result["sqlite_temp_store_redirected"] = True
            if (
                plan
                and plan.get("kind") == "cancelled"
                and plan.get("phase") == "during_vacuum"
            ):
                threshold = max(
                    1,
                    int(
                        plan.get(
                            "after_callbacks", progress_callback_threshold
                        )
                    ),
                )

                def progress_handler():
                    progress_counter[0] += 1
                    if progress_counter[0] >= threshold:
                        return 1
                    return 0

                connection.set_progress_handler(progress_handler, 1)
            try:
                connection.execute("VACUUM INTO ?", (str(output_path),))
            except sqlite3.OperationalError as error:
                if plan and plan.get("kind") == "cancelled":
                    interruption_error = error
                else:
                    raise
            finally:
                connection.set_progress_handler(None, 1)
        finally:
            try:
                _restore_sqlite_temp_directory(connection, previous_temp_directory)
            except sqlite3.Error:
                pass
            connection.close()
        monitor.sample()

        if interruption_error is not None:
            return finish_incomplete(
                plan.get("kind", "cancelled"),
                plan.get("phase", "during_vacuum"),
                str(interruption_error),
                {
                    "progress_callbacks": progress_counter[0],
                    "output_exists": output_path.exists(),
                },
            )

        if plan and plan.get("kind") == "cancelled" and plan.get("phase") == "after_vacuum":
            return finish_incomplete(
                "cancelled",
                "after_vacuum",
                "vacuum cancelled after VACUUM INTO before measurement",
            )

        output_inventory = inventory_layout(output_dir)
        if output_inventory["main"] is None:
            raise AccountingError("VACUUM INTO did not produce a database file")
        output_facts = inspect_database_readonly(output_dir, workroot=workdir)
        monitor.sample()
        output_snapshot = output_facts["public_snapshot"]
        output_raw = int(output_inventory["main"]["raw_bytes"])
        output_allocated = int(output_inventory["main"]["allocated_bytes"])
        input_main_raw = main_raw
        input_main_allocated = main_allocated

        integrity_passed = (
            input_facts["integrity"] == "ok"
            and output_facts["integrity"] == "ok"
        )
        digest_equal = input_snapshot["digest"] == output_snapshot["digest"]
        schema_equal = (
            input_snapshot["schema_digest"] == output_snapshot["schema_digest"]
        )
        row_counts_equal = (
            input_snapshot["row_counts"] == output_snapshot["row_counts"]
        )
        meta_equal = input_facts["meta"] == output_facts["meta"]
        parity_passed = (
            integrity_passed
            and digest_equal
            and schema_equal
            and row_counts_equal
            and meta_equal
        )

        result["integrity"] = {
            "input": input_facts["integrity"],
            "vacuumed": output_facts["integrity"],
            "passed": integrity_passed,
        }
        result["a03_public_parity"] = {
            "passed": parity_passed,
            "input_digest": input_snapshot["digest"],
            "vacuumed_digest": output_snapshot["digest"],
            "input_schema_digest": input_snapshot["schema_digest"],
            "vacuumed_schema_digest": output_snapshot["schema_digest"],
            "input_row_counts": copy.deepcopy(input_snapshot["row_counts"]),
            "vacuumed_row_counts": copy.deepcopy(output_snapshot["row_counts"]),
            "digest_equal": digest_equal,
            "schema_equal": schema_equal,
            "row_counts_equal": row_counts_equal,
            "meta_equal": meta_equal,
            "integrity_passed": integrity_passed,
        }
        result["vacuumed"] = {
            "raw_bytes": output_raw,
            "allocated_bytes": output_allocated,
            "sha256": output_inventory["main"]["sha256"],
            "page_size": output_facts["page_size"],
            "page_count": output_facts["page_count"],
            "freelist_pages": output_facts["freelist_count"],
            "journal_mode": output_facts["journal_mode"],
            "sqlite_version": output_facts["sqlite_version"],
            "integrity": output_facts["integrity"],
            "meta_fixture_digest": output_facts.get("meta_fixture_digest"),
            "public_digest": output_snapshot["digest"],
            "public_schema_digest": output_snapshot["schema_digest"],
            "row_counts": copy.deepcopy(output_snapshot["row_counts"]),
            "database": "vacuumed/history.sqlite",
        }
        whole_input_raw = int(input_inventory["raw_bytes"])
        whole_input_allocated = int(input_inventory["allocated_bytes"])
        whole_output_raw = int(output_inventory["raw_bytes"])
        whole_output_allocated = int(output_inventory["allocated_bytes"])
        input_sidecar_raw = int(input_inventory["sidecar_raw_bytes"])
        input_sidecar_allocated = int(input_inventory["sidecar_allocated_bytes"])
        output_sidecar_raw = int(output_inventory["sidecar_raw_bytes"])
        output_sidecar_allocated = int(
            output_inventory["sidecar_allocated_bytes"]
        )
        result["reclaimed"] = {
            "raw_bytes": input_main_raw - output_raw,
            "allocated_bytes": input_main_allocated - output_allocated,
            "fraction_raw": (
                (input_main_raw - output_raw) / input_main_raw
                if input_main_raw > 0
                else 0.0
            ),
            "fraction_allocated": (
                (input_main_allocated - output_allocated) / input_main_allocated
                if input_main_allocated > 0
                else 0.0
            ),
            "page_count_removed": input_facts["page_count"]
            - output_facts["page_count"],
            "free_pages_removed": input_facts["freelist_count"]
            - output_facts["freelist_count"],
            "freelist_floor_bytes": input_facts["freelist_count"]
            * input_facts["page_size"],
            "free_pages_are_disk_savings": FREE_PAGES_ARE_DISK_SAVINGS,
            "measured_from_physical_files": True,
            "whole_layout": {
                "input_raw_bytes": whole_input_raw,
                "input_allocated_bytes": whole_input_allocated,
                "vacuumed_raw_bytes": whole_output_raw,
                "vacuumed_allocated_bytes": whole_output_allocated,
                "reclaimed_raw_bytes": whole_input_raw - whole_output_raw,
                "reclaimed_allocated_bytes": (
                    whole_input_allocated - whole_output_allocated
                ),
                "input_sidecar_raw_bytes": input_sidecar_raw,
                "input_sidecar_allocated_bytes": input_sidecar_allocated,
                "vacuumed_sidecar_raw_bytes": output_sidecar_raw,
                "vacuumed_sidecar_allocated_bytes": output_sidecar_allocated,
                "reclaimed_sidecar_raw_bytes": (
                    input_sidecar_raw - output_sidecar_raw
                ),
                "reclaimed_sidecar_allocated_bytes": (
                    input_sidecar_allocated - output_sidecar_allocated
                ),
            },
        }
        metrics = monitor.stop()
        result["peak_temporary_disk_bytes"] = metrics["peak_bytes"]
        result["peak_temporary_disk_raw_bytes"] = metrics["peak_raw_bytes"]
        result["peak_temporary_disk_allocated_bytes"] = metrics[
            "peak_allocated_bytes"
        ]
        result["temporary_disk_samples"] = metrics["samples"]
        result["source_inventory_after"] = inventory_layout(layout)
        result["source_hashes_unchanged"] = _layout_file_signature(
            source_before
        ) == _layout_file_signature(result["source_inventory_after"])
        result["source_inventory_unchanged"] = (
            source_before["files"] == result["source_inventory_after"]["files"]
        )
        validation_passed = (
            integrity_passed
            and parity_passed
            and result["source_hashes_unchanged"]
            and result["source_inventory_unchanged"]
        )
        if validation_passed:
            result["workspace_preserved"] = False
            result["workspace_cleaned"] = True
            result["partial_evidence_preserved"] = False
            shutil.rmtree(workdir, ignore_errors=True)
            result["status"] = "COMPLETE"
            result["complete"] = True
        else:
            result["workspace_preserved"] = True
            result["workspace_cleaned"] = False
            result["partial_evidence_preserved"] = True
            result["status"] = "INCOMPLETE"
            result["complete"] = False
            result["failure"] = {
                "reason": "reclamation evidence failed integrity/parity/source checks",
                "phase": "measurement",
            }
            result["interruption"] = {
                "kind": "validation",
                "phase": "measurement",
                "reason": result["failure"]["reason"],
            }
        try:
            result["free_space_after_bytes"] = int(
                shutil.disk_usage(str(workroot)).free
            )
        except OSError:
            result["free_space_after_bytes"] = None
        result["elapsed_ms"] = (time.monotonic() - started) * 1000.0
        _write_json(evidence_path, result)
        return result
    except Exception as error:
        result["failure"] = {
            "reason": f"{type(error).__name__}: {error}",
            "phase": "unexpected",
        }
        result["status"] = "INCOMPLETE"
        result["complete"] = False
        result["source_inventory_after"] = inventory_layout(layout)
        result["source_hashes_unchanged"] = _layout_file_signature(
            source_before
        ) == _layout_file_signature(result["source_inventory_after"])
        result["source_inventory_unchanged"] = (
            source_before["files"] == result["source_inventory_after"]["files"]
        )
        metrics = monitor.stop()
        result["peak_temporary_disk_bytes"] = metrics["peak_bytes"]
        result["peak_temporary_disk_raw_bytes"] = metrics["peak_raw_bytes"]
        result["peak_temporary_disk_allocated_bytes"] = metrics["peak_allocated_bytes"]
        result["temporary_disk_samples"] = metrics["samples"]
        result["elapsed_ms"] = (time.monotonic() - started) * 1000.0
        result["workspace_preserved"] = True
        result["partial_evidence_preserved"] = True
        _write_json(evidence_path, result)
        raise


def recover_interrupted_reclamation(
    interrupted_evidence,
    workroot,
    *,
    evidence_path=None,
):
    """Validate an interrupted workspace and restart VACUUM INTO from the source.

    The preserved workspace is inventoried and any disposable SQLite databases
    inside it are reopened read-only through inspection copies.  The source
    layout must still match the inventory recorded before interruption.  When
    validation passes, a fresh VACUUM INTO run is measured; the interrupted
    evidence itself remains INCOMPLETE and is never rewritten.
    """
    if isinstance(interrupted_evidence, (str, Path)):
        interrupted_path = Path(interrupted_evidence)
        evidence = json.loads(interrupted_path.read_text(encoding="utf-8"))
        interrupted_reference = str(interrupted_path)
    elif isinstance(interrupted_evidence, dict):
        evidence = interrupted_evidence
        interrupted_reference = None
    else:
        raise AccountingError("interrupted evidence must be a path or object")

    if evidence.get("schema") != RECLAMATION_SCHEMA:
        raise AccountingError("interrupted evidence schema is not reclamation")
    if evidence.get("status") != "INCOMPLETE" or evidence.get("complete") is True:
        raise AccountingError(
            "recovery requires interrupted INCOMPLETE reclamation evidence"
        )
    if (
        evidence.get("workspace_preserved") is not True
        or evidence.get("workspace_cleaned") is True
    ):
        raise AccountingError(
            "interrupted reclamation workspace was not preserved"
        )
    source_layout_value = evidence.get("source_layout")
    if not isinstance(source_layout_value, str) or not source_layout_value:
        raise AccountingError("interrupted evidence lacks source_layout")
    source_before = evidence.get("source_inventory_before")
    if not isinstance(source_before, dict) or not isinstance(
        source_before.get("files"), list
    ):
        raise AccountingError(
            "interrupted evidence lacks source_inventory_before"
        )
    workspace_value = evidence.get("workspace")
    if not isinstance(workspace_value, str) or not workspace_value:
        raise AccountingError("interrupted evidence lacks workspace")
    workspace = Path(workspace_value)
    if not workspace.exists():
        raise AccountingError(
            f"preserved workspace is missing: {workspace}"
        )

    workroot = Path(workroot)
    workroot.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    workspace_inventory = inventory_layout(workspace)
    source_layout = Path(source_layout_value)
    source_current = inventory_layout(source_layout)
    source_unchanged = _layout_file_signature(source_before) == _layout_file_signature(
        source_current
    )

    preserved_workspace_raw = int(workspace_inventory.get("raw_bytes") or 0)
    preserved_workspace_allocated = int(
        workspace_inventory.get("allocated_bytes") or 0
    )
    recovery_monitor = _TemporaryDiskMonitor([workroot, workspace])
    recovery_monitor.start()
    sqlite_checks = {}
    workspace_validation_failure = None
    source_change_failure = None
    validation_failure = None
    workspace_validated = False
    restarted = False
    reclamation = None
    elapsed_before_restart = 0.0
    try:
        try:
            with tempfile.TemporaryDirectory(
                prefix="recover-validate-", dir=str(workroot)
            ) as validation_workroot:
                for name in ("input", "vacuumed"):
                    candidate = workspace / name
                    if not candidate.is_dir():
                        continue
                    candidate_inventory = inventory_layout(candidate)
                    if candidate_inventory.get("main") is None:
                        continue
                    try:
                        facts = inspect_database_readonly(
                            candidate, Path(validation_workroot)
                        )
                    except (
                        AccountingError,
                        OSError,
                        ValueError,
                        sqlite3.Error,
                    ) as error:
                        if name == "input":
                            raise
                        # A partial VACUUM INTO output may be unreadable after an
                        # interruption; it is disposable and never reused.
                        sqlite_checks[name] = {
                            "integrity": "unavailable",
                            "error": str(error),
                        }
                        continue
                    snapshot = facts.get("public_snapshot") or {}
                    sqlite_checks[name] = {
                        "integrity": facts.get("integrity"),
                        "page_count": facts.get("page_count"),
                        "public_digest": snapshot.get("digest"),
                    }
                    if facts.get("integrity") != "ok" and name == "input":
                        workspace_validation_failure = (
                            "preserved workspace input database integrity is not ok"
                        )
        except (AccountingError, OSError, ValueError, sqlite3.Error) as error:
            workspace_validation_failure = (
                f"preserved workspace validation failed: {error}"
            )

        workspace_validated = workspace_validation_failure is None
        if not source_unchanged:
            source_change_failure = (
                "source layout changed since the interrupted reclamation"
            )
        failure_reasons = [
            reason
            for reason in (workspace_validation_failure, source_change_failure)
            if reason
        ]
        validation_failure = (
            "; ".join(failure_reasons) if failure_reasons else None
        )
        elapsed_before_restart = (time.monotonic() - started) * 1000.0
        if validation_failure is None:
            reclamation = vacuum_into_copy(
                source_layout,
                workroot,
                database=evidence.get("database"),
            )
            restarted = True
    finally:
        recovery_metrics = recovery_monitor.stop()
    recovered = bool(
        validation_failure is None
        and restarted
        and reclamation is not None
        and reclamation.get("status") == "COMPLETE"
        and reclamation.get("complete") is True
    )
    interruption_peak = int(
        evidence.get("peak_temporary_disk_bytes") or 0
    )
    recovery_fresh = reclamation or {}
    fresh_raw_peak = int(
        recovery_fresh.get("peak_temporary_disk_raw_bytes") or 0
    )
    fresh_allocated_peak = int(
        recovery_fresh.get("peak_temporary_disk_allocated_bytes") or 0
    )
    recovery_peak_raw = max(
        int(recovery_metrics["peak_raw_bytes"]),
        preserved_workspace_raw + fresh_raw_peak,
    )
    recovery_peak_allocated = max(
        int(recovery_metrics["peak_allocated_bytes"]),
        preserved_workspace_allocated + fresh_allocated_peak,
    )
    recovery_peak = max(recovery_peak_raw, recovery_peak_allocated)
    result = {
        "schema": RECOVERY_SCHEMA,
        "status": "RECOVERED" if recovered else "INCOMPLETE",
        "recovered": recovered,
        "interrupted_evidence": interrupted_reference,
        "interrupted_status": evidence.get("status"),
        "interrupted_interruption": copy.deepcopy(
            evidence.get("interruption")
        ),
        "workspace": str(workspace),
        "workspace_inventory": workspace_inventory,
        "workspace_sqlite_checks": sqlite_checks,
        "workspace_validated": workspace_validated,
        "workspace_validation_failure": workspace_validation_failure,
        "workspace_preserved_after_recovery": workspace.exists(),
        "source_layout": str(source_layout),
        "source_unchanged_since_interruption": source_unchanged,
        "source_change_failure": source_change_failure,
        "restarted": restarted,
        "reclamation": reclamation,
        "preserved_workspace_raw_bytes": preserved_workspace_raw,
        "preserved_workspace_allocated_bytes": preserved_workspace_allocated,
        "interruption_peak_temporary_disk_bytes": interruption_peak,
        "recovery_peak_temporary_disk_bytes": recovery_peak,
        "recovery_peak_temporary_disk_raw_bytes": recovery_peak_raw,
        "recovery_peak_temporary_disk_allocated_bytes": (
            recovery_peak_allocated
        ),
        "recovery_temporary_disk_samples": recovery_metrics["samples"],
        "recovery_scope": (
            "preserved_workspace_validation_scratch_and_fresh_reclamation_workspace"
        ),
        "peak_temporary_disk_bytes": max(interruption_peak, recovery_peak),
        "recovery_elapsed_ms": elapsed_before_restart
        + float((reclamation or {}).get("elapsed_ms") or 0.0),
        "elapsed_ms": (time.monotonic() - started) * 1000.0,
        "failure": (
            None
            if recovered
            else {
                "reason": validation_failure
                or "recovery VACUUM INTO did not complete",
            }
        ),
    }
    _write_json(Path(evidence_path) if evidence_path is not None else None, result)
    return result


# ---------------------------------------------------------------------------
# Supported lifecycle driver and report assembly


def _copy_for_checkpoint_stage(source_layout, destination_layout):
    source_layout = Path(source_layout)
    destination_layout = Path(destination_layout)
    source_inventory = inventory_layout(source_layout)
    _copy_layout(source_inventory, source_layout, destination_layout)
    return destination_layout


def _checkpoint_stage_database(database_path):
    connection = sqlite3.connect(str(database_path), timeout=10.0)
    try:
        connection.execute("PRAGMA busy_timeout=5000")
        row = connection.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()
        busy, log_frames, checkpointed_frames = (
            int(row[0]),
            int(row[1]),
            int(row[2]),
        )
        if busy != 0:
            raise AccountingError(
                f"post-checkpoint stage checkpoint was busy: {row!r}"
            )
        return {
            "busy": busy,
            "log_frames": log_frames,
            "checkpointed_frames": checkpointed_frames,
            "checkpointed": True,
        }
    finally:
        connection.close()


def _measure_stage_arm(
    layout,
    root,
    *,
    stage,
    arm,
    candidate_sha,
    fixture,
    fixture_digest,
    database,
):
    workroot = Path(root) / "_accounting_work"
    workroot.mkdir(parents=True, exist_ok=True)
    evidence_dir = Path(root) / "reclamation-evidence"
    evidence_dir.mkdir(parents=True, exist_ok=True)
    evidence_path = evidence_dir / f"{stage}-{arm}.json"
    measure = measure_database_layout(
        layout,
        workroot,
        candidate_sha=candidate_sha,
        fixture=fixture,
        fixture_digest=fixture_digest,
        arm=arm,
        database=database,
    )
    reclamation = vacuum_into_copy(
        layout,
        workroot,
        evidence_path=evidence_path,
        database=database,
    )
    return {
        "layout": Path(layout).relative_to(root).as_posix(),
        "database": database,
        "inventory": measure["inventory"],
        "binding": measure["binding"],
        "attribution": measure["attribution"],
        "reconciliation": measure["reconciliation"],
        "facts": _facts_for_report(measure["facts"]),
        "reclamation": reclamation,
        "reclamation_evidence": evidence_path.relative_to(root).as_posix(),
    }, reclamation


def _top_binding(report_binding):
    binding = copy.deepcopy(report_binding)
    binding["schema"] = BINDING_SCHEMA
    return binding


def _build_top_binding(
    stages,
    *,
    candidate_sha,
    fixture,
    fixture_digest,
    database,
):
    base = stages["sealed"]["baseline"]["binding"]
    archive = stages["sealed"]["archive"]["binding"]
    meta_values = {
        "baseline": base.get("meta_fixture_digest"),
        "archive": archive.get("meta_fixture_digest"),
    }
    if meta_values["baseline"] == meta_values["archive"]:
        meta_fixture_digest = meta_values["baseline"]
    else:
        meta_fixture_digest = None
    meta_matches = None
    if meta_fixture_digest is not None:
        meta_matches = meta_fixture_digest == fixture_digest
    return {
        "schema": BINDING_SCHEMA,
        "candidate_sha": candidate_sha,
        "fixture": fixture,
        "fixture_digest": fixture_digest,
        "database": database,
        "page_size": base.get("page_size"),
        "journal_mode": base.get("journal_mode"),
        "sqlite_version": base.get("sqlite_version"),
        "integrity": base.get("integrity")
        if base.get("integrity") == archive.get("integrity")
        else "mismatch",
        "meta_fixture_digest": meta_fixture_digest,
        "meta_matches_fixture_digest": meta_matches,
        "meta_fixture_digests": meta_values,
        "arm_bindings": {
            "baseline": {
                key: base.get(key)
                for key in (
                    "page_size",
                    "journal_mode",
                    "sqlite_version",
                    "meta_fixture_digest",
                    "database_sha256",
                    "schema_version",
                    "user_version",
                )
            },
            "archive": {
                key: archive.get(key)
                for key in (
                    "page_size",
                    "journal_mode",
                    "sqlite_version",
                    "meta_fixture_digest",
                    "database_sha256",
                    "schema_version",
                    "user_version",
                )
            },
        },
    }


def _build_lifecycle(stages, post_checkpoint_info, fixture_digest):
    arms = {}
    for arm in ARMS:
        hashes = {
            stage: stages[stage][arm]["inventory"]["main"]["sha256"]
            for stage in STAGES
        }
        public_digests = {
            stage: stages[stage][arm]["facts"].get("public_digest")
            for stage in STAGES
        }
        meta_digests = {
            stage: stages[stage][arm]["facts"].get("meta_fixture_digest")
            for stage in STAGES
        }
        hash_identical = len(set(hashes.values())) == 1
        public_identical = len(set(public_digests.values())) == 1
        meta_identical = len(set(meta_digests.values())) == 1
        checkpoint_info = post_checkpoint_info[arm]
        arms[arm] = {
            "sealed_main_sha256": hashes["sealed"],
            "post_checkpoint_main_sha256": hashes["post_checkpoint"],
            "rebuilt_main_sha256": hashes["rebuilt"],
            "sealed_public_digest": public_digests["sealed"],
            "post_checkpoint_public_digest": public_digests["post_checkpoint"],
            "rebuilt_public_digest": public_digests["rebuilt"],
            "sealed_meta_fixture_digest": meta_digests["sealed"],
            "post_checkpoint_meta_fixture_digest": meta_digests[
                "post_checkpoint"
            ],
            "rebuilt_meta_fixture_digest": meta_digests["rebuilt"],
            "main_sha_identical": hash_identical,
            "public_digest_identical": public_identical,
            "fixture_meta_identical": meta_identical,
            "post_checkpoint": copy.deepcopy(checkpoint_info),
            "post_checkpoint_checkpointed": bool(
                checkpoint_info.get("checkpointed")
                and checkpoint_info.get("busy") == 0
            ),
            "identical": (
                hash_identical
                and public_identical
                and meta_identical
                and bool(checkpoint_info.get("checkpointed"))
            ),
        }

    baseline_meta = stages["sealed"]["baseline"]["facts"].get("meta_fixture_digest")
    archive_meta = stages["sealed"]["archive"]["facts"].get("meta_fixture_digest")
    meta_equal = baseline_meta is not None and baseline_meta == archive_meta
    meta_matches_fixture = (
        baseline_meta is not None and baseline_meta == fixture_digest
    )
    paired_fixture_identical = bool(meta_equal and meta_matches_fixture)

    return {
        "schema": LIFECYCLE_SCHEMA,
        "producer": SUPPORTED_LIFECYCLE_PRODUCER,
        "supported": True,
        "hand_vacuumed": False,
        "cherry_picked": False,
        "fixture_digest": fixture_digest,
        "stages": list(STAGES),
        "arms": arms,
        "paired_fixture_identical": paired_fixture_identical,
        "stage_actions": {
            "sealed": "builder produced sealed baseline/archive pair",
            "post_checkpoint": "copied sealed pair, verified PRAGMA wal_checkpoint(TRUNCATE)",
            "rebuilt": "builder independently rebuilt identical baseline/archive pair",
        },
    }


def _stage_measurement_signature(entry):
    reclamation = entry.get("reclamation") or {}
    vacuumed = reclamation.get("vacuumed") or {}
    reclaimed = reclamation.get("reclaimed") or {}
    return {
        "main_sha256": (entry.get("inventory") or {}).get("main", {}).get("sha256"),
        "main_raw_bytes": (entry.get("inventory") or {})
        .get("main", {})
        .get("raw_bytes"),
        "main_allocated_bytes": (entry.get("inventory") or {})
        .get("main", {})
        .get("allocated_bytes"),
        "vacuumed_raw_bytes": vacuumed.get("raw_bytes"),
        "vacuumed_allocated_bytes": vacuumed.get("allocated_bytes"),
        "reclaimed_raw_bytes": reclaimed.get("raw_bytes"),
        "reclaimed_allocated_bytes": reclaimed.get("allocated_bytes"),
        "public_digest": (entry.get("facts") or {}).get("public_digest"),
        "meta_fixture_digest": (entry.get("facts") or {}).get("meta_fixture_digest"),
    }


def _build_stage_comparison(stages):
    arm_results = {}
    all_identical = True
    for arm in ARMS:
        if not all(stage in stages and arm in stages[stage] for stage in STAGES):
            return {
                "arms": {},
                "all_identical": False,
                "reason": f"stage entries missing for {arm}",
            }
        signatures = {
            stage: _stage_measurement_signature(stages[stage][arm])
            for stage in STAGES
        }
        fields_equal = {}
        for field in signatures["sealed"]:
            values = [signatures[stage][field] for stage in STAGES]
            fields_equal[field] = len(set(
                json.dumps(value, sort_keys=True) if isinstance(value, (dict, list)) else value
                for value in values
            )) == 1
        identical = all(fields_equal.values())
        all_identical = all_identical and identical
        arm_results[arm] = {
            "signatures": signatures,
            "fields_equal": fields_equal,
            "identical": identical,
        }
    return {
        "arms": arm_results,
        "all_identical": all_identical,
    }


def _assemble_report(
    stages,
    *,
    candidate_sha,
    fixture,
    fixture_digest,
    database,
    lifecycle,
    post_checkpoint_info=None,
):
    if "sealed" not in stages or not all(
        arm in stages["sealed"] for arm in ARMS
    ):
        raise AccountingError("sealed baseline and archive measurements are required")
    report = {
        "schema": SCHEMA,
        "candidate_sha": candidate_sha,
        "fixture": fixture,
        "fixture_digest": fixture_digest,
        "database": database,
        "binding": _build_top_binding(
            stages,
            candidate_sha=candidate_sha,
            fixture=fixture,
            fixture_digest=fixture_digest,
            database=database,
        ),
        "stages": stages,
        "stage_comparison": _build_stage_comparison(stages),
        "reusable_evidence_fields": copy.deepcopy(REUSABLE_EVIDENCE_FIELDS),
    }
    if lifecycle is not None:
        report["lifecycle"] = lifecycle
    elif all(
        stage in stages and all(arm in stages[stage] for arm in ARMS)
        for stage in STAGES
    ):
        report["lifecycle"] = _build_lifecycle(
            stages,
            post_checkpoint_info or {
                arm: {"checkpointed": False, "busy": None} for arm in ARMS
            },
            fixture_digest,
        )
    return report


def build_accounting_evidence(
    builders,
    *,
    root,
    candidate_sha,
    fixture,
    fixture_digest,
    database="history.sqlite",
):
    """Run the real supported lifecycle and return gated accounting evidence.

    The driver builds sealed, post-checkpoint (copied and checkpointed through
    SQLite) and independently rebuilt baseline/archive pairs.  It measures each
    stage with VACUUM INTO on disposable copies only, then evaluates the gate
    against the real artifacts on disk.
    """
    root = Path(root)
    root.mkdir(parents=True, exist_ok=True)
    if not isinstance(builders, dict) or not all(
        callable(builders.get(arm)) for arm in ARMS
    ):
        raise AccountingError("builders must supply baseline and archive callables")

    stages = {stage: {} for stage in STAGES}
    post_checkpoint_info = {}

    for arm in ARMS:
        layout = root / "sealed" / arm
        layout.mkdir(parents=True, exist_ok=False)
        builders[arm](layout)
        if not (layout / database).exists():
            raise AccountingError(
                f"builder for {arm} did not produce {layout / database}"
            )
        stages["sealed"][arm], _ = _measure_stage_arm(
            layout,
            root,
            stage="sealed",
            arm=arm,
            candidate_sha=candidate_sha,
            fixture=fixture,
            fixture_digest=fixture_digest,
            database=database,
        )

    for arm in ARMS:
        source_layout = root / "sealed" / arm
        destination_layout = root / "post_checkpoint" / arm
        destination_layout.parent.mkdir(parents=True, exist_ok=True)
        _copy_for_checkpoint_stage(source_layout, destination_layout)
        post_checkpoint_info[arm] = _checkpoint_stage_database(
            destination_layout / database
        )
        stages["post_checkpoint"][arm], _ = _measure_stage_arm(
            destination_layout,
            root,
            stage="post_checkpoint",
            arm=arm,
            candidate_sha=candidate_sha,
            fixture=fixture,
            fixture_digest=fixture_digest,
            database=database,
        )

    for arm in ARMS:
        layout = root / "rebuilt" / arm
        layout.mkdir(parents=True, exist_ok=False)
        builders[arm](layout)
        if not (layout / database).exists():
            raise AccountingError(
                f"builder for {arm} did not produce {layout / database}"
            )
        stages["rebuilt"][arm], _ = _measure_stage_arm(
            layout,
            root,
            stage="rebuilt",
            arm=arm,
            candidate_sha=candidate_sha,
            fixture=fixture,
            fixture_digest=fixture_digest,
            database=database,
        )

    report = _assemble_report(
        stages,
        candidate_sha=candidate_sha,
        fixture=fixture,
        fixture_digest=fixture_digest,
        database=database,
        lifecycle=None,
        post_checkpoint_info=post_checkpoint_info,
    )
    if "lifecycle" not in report:
        report["lifecycle"] = _build_lifecycle(
            stages, post_checkpoint_info, fixture_digest
        )
    report["gate"] = evaluate_accounting_evidence(report, artifact_root=root)
    return report


# ---------------------------------------------------------------------------
# Gate evaluation


def _check_result(status, failures=None, **details):
    result = {"status": status, "failures": list(failures or [])}
    result.update(details)
    return result


def _inventory_failures(inventory):
    failures = []
    if not isinstance(inventory, dict):
        return ["inventory is missing or not an object"]
    files = inventory.get("files")
    if not isinstance(files, list) or not files:
        return ["inventory files list is missing or empty"]
    if not inventory.get("included_once"):
        failures.append("inventory included_once is not true")
    if inventory.get("double_counted"):
        failures.append("inventory double_counted is true")
    paths = []
    raw_total = 0
    allocated_total = 0
    role_raw = {}
    role_allocated = {}
    for index, entry in enumerate(files):
        if not isinstance(entry, dict):
            failures.append(f"inventory file {index} is not an object")
            continue
        path = entry.get("path")
        if not isinstance(path, str) or not path:
            failures.append(f"inventory file {index} has no path")
            continue
        if path.startswith("/") or ".." in Path(path).parts:
            failures.append(f"inventory path is not relative-safe: {path}")
        paths.append(path)
        raw_bytes = entry.get("raw_bytes")
        allocated_bytes = entry.get("allocated_bytes")
        if isinstance(raw_bytes, bool) or not isinstance(raw_bytes, int) or raw_bytes < 0:
            failures.append(f"inventory {path} raw_bytes is invalid")
            continue
        if (
            isinstance(allocated_bytes, bool)
            or not isinstance(allocated_bytes, int)
            or allocated_bytes < 0
        ):
            failures.append(f"inventory {path} allocated_bytes is invalid")
            continue
        sha = entry.get("sha256")
        if not isinstance(sha, str) or not HEX64.match(sha):
            failures.append(f"inventory {path} sha256 is invalid")
        role = entry.get("role")
        if not isinstance(role, str) or not role:
            failures.append(f"inventory {path} role is invalid")
            role = str(role)
        raw_total += raw_bytes
        allocated_total += allocated_bytes
        role_raw[role] = role_raw.get(role, 0) + raw_bytes
        role_allocated[role] = role_allocated.get(role, 0) + allocated_bytes
    if len(paths) != len(set(paths)):
        failures.append("inventory contains duplicate file paths")
    if inventory.get("raw_bytes") != raw_total:
        failures.append(
            f"inventory raw_bytes {inventory.get('raw_bytes')} != file sum {raw_total}"
        )
    if inventory.get("allocated_bytes") != allocated_total:
        failures.append(
            "inventory allocated_bytes "
            f"{inventory.get('allocated_bytes')} != file sum {allocated_total}"
        )
    if inventory.get("double_counted"):
        failures.append("inventory reports double counting")
    sidecars = inventory.get("sidecars")
    expected_sidecars = sorted(
        entry["path"]
        for entry in files
        if isinstance(entry, dict)
        and entry.get("role") in SIDECAR_ROLES
        and isinstance(entry.get("path"), str)
    )
    if sidecars != expected_sidecars:
        failures.append("inventory sidecars are not listed exactly once")
    if len(expected_sidecars) != len(set(expected_sidecars)):
        failures.append("inventory sidecar paths repeat")
    main = inventory.get("main")
    if not isinstance(main, dict) or not isinstance(main.get("path"), str):
        failures.append("inventory main database entry is missing")
    elif main.get("path") not in paths:
        failures.append("inventory main entry is not present in files")
    roles = inventory.get("roles")
    if not isinstance(roles, dict):
        failures.append("inventory roles summary is missing")
    else:
        for role, role_totals in roles.items():
            if not isinstance(role_totals, dict):
                failures.append(f"inventory role {role} is invalid")
                continue
            if role_totals.get("raw_bytes") != role_raw.get(role, 0):
                failures.append(f"inventory role {role} raw bytes disagree")
            if role_totals.get("allocated_bytes") != role_allocated.get(role, 0):
                failures.append(f"inventory role {role} allocated bytes disagree")
    return failures


def _stored_inventory_vs_fresh_failures(stored, fresh):
    failures = []
    stored_files = {
        entry["path"]: entry
        for entry in (stored.get("files") or [])
        if isinstance(entry, dict) and "path" in entry
    }
    fresh_files = {
        entry["path"]: entry
        for entry in (fresh.get("files") or [])
        if isinstance(entry, dict) and "path" in entry
    }
    if set(stored_files) != set(fresh_files):
        failures.append("stored inventory file set does not match artifact")
        return failures
    for path, fresh_entry in fresh_files.items():
        stored_entry = stored_files[path]
        for key in ("role", "raw_bytes", "sha256"):
            if stored_entry.get(key) != fresh_entry.get(key):
                failures.append(
                    f"stored inventory {path} {key} does not match artifact"
                )
    return failures


def _attribution_core(attribution):
    if not isinstance(attribution, dict):
        return None
    return {
        "status": attribution.get("status"),
        "dbstat_available": attribution.get("dbstat_available"),
        "missing_dbstat": attribution.get("missing_dbstat"),
        "dbstat_reason": attribution.get("dbstat_reason"),
        "unknown_ownership": attribution.get("unknown_ownership"),
        "duplicate_objects": attribution.get("duplicate_objects"),
        "missing_locator_indexes": attribution.get("missing_locator_indexes"),
        "locator_indexes": attribution.get("locator_indexes"),
        "components": attribution.get("components"),
        "structural_internal": attribution.get("structural_internal"),
        "live_pages": attribution.get("live_pages"),
        "live_bytes": attribution.get("live_bytes"),
        "component_sum_bytes": attribution.get("component_sum_bytes"),
        "groups": attribution.get("groups"),
    }


def _reconciliation_core(reconciliation):
    if not isinstance(reconciliation, dict):
        return None
    return {
        "status": reconciliation.get("status"),
        "reconciled": reconciliation.get("reconciled"),
        "page_size": reconciliation.get("page_size"),
        "page_count": reconciliation.get("page_count"),
        "main_raw_bytes": reconciliation.get("main_raw_bytes"),
        "live_pages": reconciliation.get("live_pages"),
        "live_bytes": reconciliation.get("live_bytes"),
        "freelist_pages": reconciliation.get("freelist_pages"),
        "freelist_bytes": reconciliation.get("freelist_bytes"),
        "structural_overhead_pages": reconciliation.get("structural_overhead_pages"),
        "structural_overhead_bytes": reconciliation.get("structural_overhead_bytes"),
        "sqlite_internal_live_pages": reconciliation.get(
            "sqlite_internal_live_pages"
        ),
        "component_sum_bytes": reconciliation.get("component_sum_bytes"),
        "freelist_is_disk_savings": reconciliation.get("freelist_is_disk_savings"),
    }


def _reconciliation_structure_failures(reconciliation, attribution, inventory):
    failures = []
    if not isinstance(reconciliation, dict):
        return ["reconciliation is missing"]
    if not reconciliation.get("reconciled") or reconciliation.get("status") != "OK":
        failures.append(
            "reconciliation did not pass: " + ", ".join(
                reconciliation.get("failures") or [reconciliation.get("status")]
            )
        )
    if reconciliation.get("freelist_is_disk_savings") is not False:
        failures.append("freelist_is_disk_savings must be false")
    physical = reconciliation.get("physical")
    if not isinstance(physical, dict):
        failures.append("reconciliation physical section is missing")
    else:
        for key in (
            "logical_components_added_to_physical_total",
            "components_added_to_physical_total",
            "logical_pages_added_to_physical_total",
            "freelist_subtracted_from_physical_total",
        ):
            if physical.get(key) is not False:
                failures.append(f"physical {key} must be false")
        if not physical.get("included_once"):
            failures.append("physical inventory included_once is not true")
        if physical.get("double_counted"):
            failures.append("physical inventory double_counted is true")
        if isinstance(inventory, dict):
            if physical.get("layout_raw_bytes") != inventory.get("raw_bytes"):
                failures.append("physical layout raw bytes disagree with inventory")
            if physical.get("layout_allocated_bytes") != inventory.get(
                "allocated_bytes"
            ):
                failures.append(
                    "physical layout allocated bytes disagree with inventory"
                )
    page_count = reconciliation.get("page_count")
    live_pages = reconciliation.get("live_pages")
    freelist_pages = reconciliation.get("freelist_pages")
    overhead_pages = reconciliation.get("structural_overhead_pages")
    if all(
        isinstance(value, int)
        for value in (page_count, live_pages, freelist_pages, overhead_pages)
    ):
        if page_count != live_pages + freelist_pages + overhead_pages:
            failures.append("page_count does not equal live + freelist + overhead pages")
        if overhead_pages < 0:
            failures.append("structural overhead pages is negative")
    main_raw = reconciliation.get("main_raw_bytes")
    live_bytes = reconciliation.get("live_bytes")
    freelist_bytes = reconciliation.get("freelist_bytes")
    overhead_bytes = reconciliation.get("structural_overhead_bytes")
    if all(
        isinstance(value, int)
        for value in (main_raw, live_bytes, freelist_bytes, overhead_bytes)
    ):
        if main_raw != live_bytes + freelist_bytes + overhead_bytes:
            failures.append(
                "main raw bytes do not equal live + freelist + structural overhead"
            )
    if isinstance(attribution, dict):
        if attribution.get("live_pages") != live_pages:
            failures.append("reconciliation live pages disagree with attribution")
        if attribution.get("live_bytes") != live_bytes:
            failures.append("reconciliation live bytes disagree with attribution")
    return failures


def evaluate_accounting_evidence(report, *, artifact_root=None):
    """Evaluate D09 accounting evidence and return PASS/FAIL/INCOMPLETE/BLOCKED."""
    if not isinstance(report, dict):
        return {
            "schema": GATE_SCHEMA,
            "status": "BLOCKED",
            "checks": {},
            "failures": ["evidence is not an object"],
        }
    checks = {}
    stages = report.get("stages") if isinstance(report.get("stages"), dict) else {}
    top_binding = report.get("binding")
    binding_failures = []
    inventory_failures = []
    index_failures = []
    lifecycle_failures = []
    reclamation_failures = []
    reclamation_incomplete_reasons = []
    physical_failures = []
    binding_blocked = False
    inventory_blocked = False
    index_blocked = False
    lifecycle_blocked = False
    reclamation_blocked = False
    reclamation_incomplete = False
    physical_blocked = False

    # Shared artifact verification.
    fresh = {}
    artifact_missing = []
    artifact_violations = []
    if artifact_root is not None:
        artifact_root_path = Path(artifact_root)
        for stage in STAGES:
            for arm in ARMS:
                entry = stages.get(stage, {}).get(arm)
                if not isinstance(entry, dict):
                    continue
                relative = entry.get("layout")
                if not isinstance(relative, str) or not relative or relative.startswith("/") or ".." in Path(relative).parts:
                    artifact_violations.append(
                        f"{stage}/{arm} has unsafe layout path {relative!r}"
                    )
                    continue
                layout_path = artifact_root_path / relative
                try:
                    fresh_inventory = inventory_layout(layout_path)
                except FileNotFoundError as error:
                    artifact_missing.append(f"{stage}/{arm}: {error}")
                    continue
                except (ValueError, OSError) as error:
                    artifact_violations.append(f"{stage}/{arm}: {error}")
                    continue
                fresh[(stage, arm)] = {"inventory": fresh_inventory}
        for arm in ARMS:
            entry = stages.get("sealed", {}).get(arm)
            if not isinstance(entry, dict) or (("sealed", arm) not in fresh):
                continue
            layout_path = artifact_root_path / entry["layout"]
            candidate_sha = (
                top_binding.get("candidate_sha")
                if isinstance(top_binding, dict)
                else report.get("candidate_sha")
            )
            fixture = (
                top_binding.get("fixture")
                if isinstance(top_binding, dict)
                else report.get("fixture")
            )
            fixture_digest = (
                top_binding.get("fixture_digest")
                if isinstance(top_binding, dict)
                else report.get("fixture_digest")
            )
            try:
                with tempfile.TemporaryDirectory(prefix="d09-gate-") as gate_work:
                    fresh_measure = measure_database_layout(
                        layout_path,
                        gate_work,
                        candidate_sha=candidate_sha,
                        fixture=fixture,
                        fixture_digest=fixture_digest,
                        arm=arm,
                        database=entry.get("database"),
                    )
                fresh[("sealed", arm)].update(
                    {
                        "facts": fresh_measure["facts"],
                        "binding": fresh_measure["binding"],
                        "attribution": fresh_measure["attribution"],
                        "reconciliation": fresh_measure["reconciliation"],
                    }
                )
            except FileNotFoundError as error:
                artifact_missing.append(f"sealed/{arm}: {error}")
            except Exception as error:
                artifact_violations.append(
                    f"sealed/{arm}: {type(error).__name__}: {error}"
                )

    # 1. Binding check.
    if not isinstance(top_binding, dict):
        binding_blocked = True
        binding_failures.append("top-level binding is missing")
    else:
        binding_failures.extend(validate_binding(top_binding))
        for key in ("candidate_sha", "fixture", "fixture_digest"):
            if report.get(key) != top_binding.get(key):
                binding_failures.append(
                    f"top-level {key} does not match binding"
                )
        for stage in STAGES:
            for arm in ARMS:
                entry = stages.get(stage, {}).get(arm)
                if not isinstance(entry, dict):
                    continue
                stage_binding = entry.get("binding")
                if not isinstance(stage_binding, dict):
                    binding_failures.append(f"{stage}/{arm} binding is missing")
                    continue
                binding_failures.extend(
                    f"{stage}/{arm}: {failure}"
                    for failure in validate_binding(
                        stage_binding, expected=top_binding
                    )
                )
                fresh_binding = fresh.get((stage, arm), {}).get("binding")
                if fresh_binding is not None:
                    fresh_failures = validate_binding(fresh_binding)
                    binding_failures.extend(
                        f"artifact sealed/{arm}: {failure}"
                        for failure in fresh_failures
                    )
                    for key in (
                        "candidate_sha",
                        "fixture",
                        "fixture_digest",
                        "page_size",
                        "journal_mode",
                        "sqlite_version",
                        "meta_fixture_digest",
                        "database_sha256",
                    ):
                        if stage_binding.get(key) != fresh_binding.get(key):
                            binding_failures.append(
                                f"stored binding {key} for sealed/{arm} does not match artifact"
                            )
    if artifact_missing:
        binding_blocked = True
        binding_failures.extend(f"artifact missing: {item}" for item in artifact_missing)
    if artifact_violations:
        binding_failures.extend(f"artifact violation: {item}" for item in artifact_violations)
    checks["v2_d09_binding"] = _check_result(
        "BLOCKED" if binding_blocked else ("FAIL" if binding_failures else "PASS"),
        binding_failures,
        candidate_sha=top_binding.get("candidate_sha") if isinstance(top_binding, dict) else None,
        fixture_digest=top_binding.get("fixture_digest") if isinstance(top_binding, dict) else None,
        page_size=top_binding.get("page_size") if isinstance(top_binding, dict) else None,
        journal_mode=top_binding.get("journal_mode") if isinstance(top_binding, dict) else None,
        sqlite_version=top_binding.get("sqlite_version") if isinstance(top_binding, dict) else None,
    )

    # 2. Inventory check.
    if artifact_missing:
        inventory_blocked = True
        inventory_failures.extend(f"artifact missing: {item}" for item in artifact_missing)
    if artifact_violations:
        inventory_failures.extend(
            f"artifact violation: {item}" for item in artifact_violations
        )
    for stage in STAGES:
        for arm in ARMS:
            entry = stages.get(stage, {}).get(arm)
            if not isinstance(entry, dict):
                continue
            inventory = entry.get("inventory")
            inventory_failures.extend(
                f"{stage}/{arm}: {failure}"
                for failure in _inventory_failures(inventory)
            )
            fresh_inventory = fresh.get((stage, arm), {}).get("inventory")
            if fresh_inventory is not None and isinstance(inventory, dict):
                inventory_failures.extend(
                    f"{stage}/{arm}: {failure}"
                    for failure in _stored_inventory_vs_fresh_failures(
                        inventory, fresh_inventory
                    )
                )
    checks["v2_d09_inventory"] = _check_result(
        "BLOCKED" if inventory_blocked else ("FAIL" if inventory_failures else "PASS"),
        inventory_failures,
    )

    # 3. Indexes and reconciliation check.
    if artifact_missing:
        index_blocked = True
        index_failures.extend(f"artifact missing: {item}" for item in artifact_missing)
    if artifact_violations:
        index_failures.extend(
            f"artifact violation: {item}" for item in artifact_violations
        )
    for stage in STAGES:
        for arm in ARMS:
            entry = stages.get(stage, {}).get(arm)
            if not isinstance(entry, dict):
                continue
            attribution = entry.get("attribution")
            reconciliation = entry.get("reconciliation")
            inventory = entry.get("inventory")
            if not isinstance(attribution, dict):
                index_blocked = True
                index_failures.append(f"{stage}/{arm} attribution is missing")
                continue
            if attribution.get("missing_dbstat") or not attribution.get(
                "dbstat_available"
            ):
                index_blocked = True
                index_failures.append(
                    f"{stage}/{arm}: dbstat missing/unavailable: "
                    f"{attribution.get('dbstat_reason')}"
                )
            if attribution.get("status") == "INCOMPLETE":
                index_blocked = True
                index_failures.extend(
                    f"{stage}/{arm}: {failure}"
                    for failure in attribution.get("failures") or []
                )
            elif attribution.get("status") == "FAIL":
                index_failures.extend(
                    f"{stage}/{arm}: {failure}"
                    for failure in attribution.get("failures") or ["attribution failed"]
                )
            if attribution.get("unknown_ownership"):
                index_failures.append(
                    f"{stage}/{arm}: unknown ownership visible: "
                    + ", ".join(
                        str(item.get("name"))
                        for item in attribution["unknown_ownership"]
                    )
                )
            if attribution.get("duplicate_objects"):
                index_failures.append(
                    f"{stage}/{arm}: duplicate objects visible: "
                    + ", ".join(str(item) for item in attribution["duplicate_objects"])
                )
            if attribution.get("missing_locator_indexes"):
                index_failures.append(
                    f"{stage}/{arm}: missing locator indexes visible: "
                    + ", ".join(attribution["missing_locator_indexes"])
                )
            if arm == "archive":
                locator_indexes = attribution.get("locator_indexes") or {}
                for key, expected_name in EXPECTED_LOCATOR_INDEXES:
                    info = locator_indexes.get(key)
                    if not isinstance(info, dict):
                        index_failures.append(
                            f"{stage}/{arm}: locator index {key} is missing from attribution"
                        )
                        continue
                    if info.get("name") != expected_name:
                        index_failures.append(
                            f"{stage}/{arm}: locator index {key} name mismatch"
                        )
                    if not info.get("present"):
                        index_failures.append(
                            f"{stage}/{arm}: locator index {expected_name} is not present"
                        )
                    if not info.get("attributed_to_locator"):
                        index_failures.append(
                            f"{stage}/{arm}: locator index {expected_name} is not attributed to locators"
                        )
                    if not isinstance(info.get("bytes"), int) or info.get("bytes") <= 0:
                        index_failures.append(
                            f"{stage}/{arm}: locator index {expected_name} has no bytes"
                        )
                components = attribution.get("components") or {}
                for component in COMPONENTS:
                    info = components.get(component)
                    if not isinstance(info, dict) or not info.get("present"):
                        index_failures.append(
                            f"{stage}/{arm}: component {component} is missing"
                        )
                    elif info.get("included_in_physical_total") is not False:
                        index_failures.append(
                            f"{stage}/{arm}: component {component} included in physical total"
                        )
            index_failures.extend(
                f"{stage}/{arm}: {failure}"
                for failure in _reconciliation_structure_failures(
                    reconciliation, attribution, inventory
                )
            )
            fresh_entry = fresh.get((stage, arm), {})
            fresh_attribution = fresh_entry.get("attribution")
            if fresh_attribution is not None:
                if _attribution_core(attribution) != _attribution_core(
                    fresh_attribution
                ):
                    index_failures.append(
                        f"{stage}/{arm}: stored attribution does not match artifact"
                    )
            fresh_reconciliation = fresh_entry.get("reconciliation")
            if fresh_reconciliation is not None:
                if _reconciliation_core(reconciliation) != _reconciliation_core(
                    fresh_reconciliation
                ):
                    index_failures.append(
                        f"{stage}/{arm}: stored reconciliation does not match artifact"
                    )
    checks["v2_d09_indexes"] = _check_result(
        "BLOCKED" if index_blocked else ("FAIL" if index_failures else "PASS"),
        index_failures,
    )

    # 4. Lifecycle check.
    lifecycle = report.get("lifecycle")
    if not isinstance(lifecycle, dict):
        lifecycle_blocked = True
        lifecycle_failures.append("lifecycle attestation is missing")
    else:
        required_lifecycle_fields = (
            "supported",
            "hand_vacuumed",
            "cherry_picked",
            "stages",
            "arms",
            "producer",
        )
        missing_fields = [
            field for field in required_lifecycle_fields if field not in lifecycle
        ]
        if missing_fields:
            lifecycle_blocked = True
            lifecycle_failures.append(
                "lifecycle attestation missing fields: "
                + ", ".join(missing_fields)
            )
        else:
            if lifecycle.get("producer") != SUPPORTED_LIFECYCLE_PRODUCER:
                lifecycle_blocked = True
                lifecycle_failures.append(
                    "lifecycle producer is not the supported lifecycle driver"
                )
            if lifecycle.get("supported") is not True:
                lifecycle_failures.append("lifecycle supported is not true")
            if lifecycle.get("hand_vacuumed") is not False:
                lifecycle_failures.append("lifecycle hand_vacuumed is not false")
            if lifecycle.get("cherry_picked") is not False:
                lifecycle_failures.append("lifecycle cherry_picked is not false")
            if lifecycle.get("stages") != list(STAGES):
                lifecycle_blocked = True
                lifecycle_failures.append(
                    "lifecycle stages do not include sealed, post_checkpoint and rebuilt"
                )
            if lifecycle.get("paired_fixture_identical") is not True:
                lifecycle_failures.append("lifecycle paired fixture is not identical")
        for stage in STAGES:
            for arm in ARMS:
                if not isinstance(stages.get(stage, {}).get(arm), dict):
                    lifecycle_blocked = True
                    lifecycle_failures.append(
                        f"stage entry missing: {stage}/{arm}"
                    )
        stage_comparison = report.get("stage_comparison")
        if not isinstance(stage_comparison, dict):
            lifecycle_blocked = True
            lifecycle_failures.append("stage comparison is missing")
        else:
            if stage_comparison.get("all_identical") is not True:
                lifecycle_failures.append("stage comparison is not identical")
            arms = lifecycle.get("arms") if isinstance(lifecycle.get("arms"), dict) else {}
            for arm in ARMS:
                arm_lifecycle = arms.get(arm)
                if not isinstance(arm_lifecycle, dict):
                    lifecycle_failures.append(
                        f"lifecycle arm {arm} attestation is missing"
                    )
                    continue
                if arm_lifecycle.get("identical") is not True:
                    lifecycle_failures.append(
                        f"lifecycle arm {arm} is not identical"
                    )
                if arm_lifecycle.get("main_sha_identical") is not True:
                    lifecycle_failures.append(
                        f"lifecycle arm {arm} main sha differs across stages"
                    )
                if arm_lifecycle.get("public_digest_identical") is not True:
                    lifecycle_failures.append(
                        f"lifecycle arm {arm} public digest differs across stages"
                    )
                if arm_lifecycle.get("fixture_meta_identical") is not True:
                    lifecycle_failures.append(
                        f"lifecycle arm {arm} fixture metadata differs across stages"
                    )
                if arm_lifecycle.get("post_checkpoint_checkpointed") is not True:
                    lifecycle_failures.append(
                        f"lifecycle arm {arm} post-checkpoint was not checkpointed"
                    )
                if all(
                    isinstance(stages.get(stage, {}).get(arm), dict)
                    for stage in STAGES
                ):
                    hashes = {
                        stage: stages[stage][arm]["inventory"]["main"]["sha256"]
                        for stage in STAGES
                    }
                    if len(set(hashes.values())) != 1:
                        lifecycle_failures.append(
                            f"stored stage main shas differ for {arm}"
                        )
                    if arm_lifecycle.get("sealed_main_sha256") != hashes["sealed"]:
                        lifecycle_failures.append(
                            f"lifecycle arm {arm} sealed main sha does not match stored inventory"
                        )
                    comparison_arm = None
                    if isinstance(stage_comparison.get("arms"), dict):
                        comparison_arm = stage_comparison["arms"].get(arm)
                    if not isinstance(comparison_arm, dict) or comparison_arm.get(
                        "identical"
                    ) is not True:
                        lifecycle_failures.append(
                            f"stored stage measurements differ for {arm}"
                        )
            sealed_baseline = stages.get("sealed", {}).get("baseline")
            sealed_archive = stages.get("sealed", {}).get("archive")
            if isinstance(sealed_baseline, dict) and isinstance(
                sealed_archive, dict
            ):
                baseline_meta = (sealed_baseline.get("facts") or {}).get(
                    "meta_fixture_digest"
                )
                archive_meta = (sealed_archive.get("facts") or {}).get(
                    "meta_fixture_digest"
                )
                if baseline_meta is None:
                    lifecycle_failures.append(
                        "paired baseline fixture metadata is missing"
                    )
                if archive_meta is None:
                    lifecycle_failures.append(
                        "paired archive fixture metadata is missing"
                    )
                if baseline_meta != archive_meta:
                    lifecycle_failures.append(
                        "paired baseline/archive fixture metadata differs"
                    )
                if baseline_meta != report.get("fixture_digest"):
                    lifecycle_failures.append(
                        "paired baseline fixture metadata does not match fixture digest"
                    )
                if archive_meta != report.get("fixture_digest"):
                    lifecycle_failures.append(
                        "paired archive fixture metadata does not match fixture digest"
                    )
    checks["v2_d09_lifecycle"] = _check_result(
        "BLOCKED" if lifecycle_blocked else ("FAIL" if lifecycle_failures else "PASS"),
        lifecycle_failures,
    )

    # 5. Reclamation check.
    for stage in STAGES:
        for arm in ARMS:
            entry = stages.get(stage, {}).get(arm)
            if not isinstance(entry, dict):
                reclamation_blocked = True
                continue
            reclamation = entry.get("reclamation")
            if not isinstance(reclamation, dict):
                reclamation_blocked = True
                reclamation_failures.append(
                    f"{stage}/{arm} reclamation evidence is missing"
                )
                continue
            status = reclamation.get("status")
            incomplete_entry = (
                status == "INCOMPLETE"
                or reclamation.get("complete") is not True
                or reclamation.get("interruption") is not None
            )
            if incomplete_entry:
                reclamation_incomplete = True
                interruption = reclamation.get("interruption")
                interruption_label = ""
                if isinstance(interruption, dict) and interruption:
                    interruption_label = (
                        f" ({interruption.get('kind')}/{interruption.get('phase')})"
                    )
                reclamation_incomplete_reasons.append(
                    f"{stage}/{arm}: reclamation evidence is incomplete"
                    + interruption_label
                )

            # Invariants that must hold for every reclamation record, including
            # an interrupted or otherwise incomplete one, so a stale or
            # tampered incomplete entry cannot mask a failure.
            if reclamation.get("schema") != RECLAMATION_SCHEMA:
                reclamation_failures.append(
                    f"{stage}/{arm} reclamation schema is wrong"
                )
            if incomplete_entry:
                if status not in ("COMPLETE", "INCOMPLETE"):
                    reclamation_failures.append(
                        f"{stage}/{arm} reclamation status is invalid"
                    )
                elif status == "COMPLETE":
                    reclamation_failures.append(
                        f"{stage}/{arm} incomplete reclamation claims COMPLETE status"
                    )
                if reclamation.get("complete") is True:
                    reclamation_failures.append(
                        f"{stage}/{arm} incomplete reclamation claims complete"
                    )
            elif status != "COMPLETE":
                reclamation_failures.append(
                    f"{stage}/{arm} reclamation status is not COMPLETE"
                )
            if reclamation.get("vacuum_connection_target") != "disposable_copy":
                reclamation_failures.append(
                    f"{stage}/{arm} VACUUM INTO did not target a disposable copy"
                )
            if reclamation.get("source_writable_opens") != 0:
                reclamation_failures.append(
                    f"{stage}/{arm} reports writable source opens"
                )
            if reclamation.get("source_hashes_unchanged") is not True:
                reclamation_failures.append(
                    f"{stage}/{arm} source hashes changed"
                )
            if reclamation.get("source_inventory_unchanged") is not True:
                reclamation_failures.append(
                    f"{stage}/{arm} source inventory changed"
                )
            if reclamation.get("free_pages_are_disk_savings") is not False:
                reclamation_failures.append(
                    f"{stage}/{arm} treats free pages as disk savings"
                )
            integrity = reclamation.get("integrity") or {}
            parity = reclamation.get("a03_public_parity") or {}
            input_summary = reclamation.get("input") or {}
            vacuumed = reclamation.get("vacuumed") or {}
            reclaimed = reclamation.get("reclaimed") or {}
            interruption = reclamation.get("interruption")
            integrity_evidenced = (
                not incomplete_entry
                or (
                    integrity.get("input") is not None
                    and integrity.get("vacuumed") is not None
                )
                or integrity.get("passed") is True
                or (
                    isinstance(interruption, dict)
                    and interruption.get("kind") == "validation"
                )
            )
            parity_evidenced = (
                not incomplete_entry
                or parity.get("passed") is True
                or any(
                    parity.get(key) is not None
                    for key in (
                        "input_digest",
                        "vacuumed_digest",
                        "input_row_counts",
                        "vacuumed_row_counts",
                        "input_schema_digest",
                        "vacuumed_schema_digest",
                    )
                )
            )
            if integrity_evidenced:
                if integrity.get("passed") is not True:
                    reclamation_failures.append(
                        f"{stage}/{arm} integrity check did not pass"
                    )
                if integrity.get("input") != "ok" or integrity.get("vacuumed") != "ok":
                    reclamation_failures.append(
                        f"{stage}/{arm} integrity values are not ok"
                    )
            if parity_evidenced:
                if parity.get("passed") is not True:
                    reclamation_failures.append(
                        f"{stage}/{arm} A03 public parity did not pass"
                    )
                for key in (
                    "input_digest",
                    "vacuumed_digest",
                    "input_row_counts",
                    "vacuumed_row_counts",
                ):
                    if key not in parity:
                        reclamation_failures.append(
                            f"{stage}/{arm} A03 public parity missing {key}"
                        )
                if (
                    "input_digest" in parity
                    and parity.get("input_digest") != parity.get("vacuumed_digest")
                ):
                    reclamation_failures.append(
                        f"{stage}/{arm} A03 public digests differ"
                    )
                if (
                    "input_row_counts" in parity
                    and parity.get("input_row_counts")
                    != parity.get("vacuumed_row_counts")
                ):
                    reclamation_failures.append(
                        f"{stage}/{arm} A03 row counts differ"
                    )
            if not (input_summary and vacuumed and reclaimed):
                if not incomplete_entry or vacuumed or reclaimed:
                    reclamation_failures.append(
                        f"{stage}/{arm} reclamation measurements are incomplete"
                    )
            else:
                if vacuumed.get("freelist_pages") != 0:
                    reclamation_failures.append(
                        f"{stage}/{arm} VACUUM INTO output still has free pages"
                    )
                if (
                    reclaimed.get("free_pages_are_disk_savings") is not False
                    or reclaimed.get("measured_from_physical_files") is not True
                ):
                    reclamation_failures.append(
                        f"{stage}/{arm} reclamation physical measurement flags invalid"
                    )
                try:
                    expected_raw = (
                        int(input_summary["main_raw_bytes"])
                        - int(vacuumed["raw_bytes"])
                    )
                    expected_allocated = (
                        int(input_summary["main_allocated_bytes"])
                        - int(vacuumed["allocated_bytes"])
                    )
                    if reclaimed.get("raw_bytes") != expected_raw:
                        reclamation_failures.append(
                            f"{stage}/{arm} reclaimed raw bytes disagree"
                        )
                    if reclaimed.get("allocated_bytes") != expected_allocated:
                        reclamation_failures.append(
                            f"{stage}/{arm} reclaimed allocated bytes disagree"
                        )
                except (KeyError, TypeError, ValueError):
                    reclamation_failures.append(
                        f"{stage}/{arm} reclamation byte fields are missing"
                    )
                whole = reclaimed.get("whole_layout")
                whole_keys = (
                    "input_raw_bytes",
                    "input_allocated_bytes",
                    "vacuumed_raw_bytes",
                    "vacuumed_allocated_bytes",
                    "reclaimed_raw_bytes",
                    "reclaimed_allocated_bytes",
                    "input_sidecar_raw_bytes",
                    "input_sidecar_allocated_bytes",
                    "vacuumed_sidecar_raw_bytes",
                    "vacuumed_sidecar_allocated_bytes",
                    "reclaimed_sidecar_raw_bytes",
                    "reclaimed_sidecar_allocated_bytes",
                )
                if not isinstance(whole, dict):
                    reclamation_failures.append(
                        f"{stage}/{arm} whole-layout reclamation measurements are missing"
                    )
                else:
                    missing_whole = [key for key in whole_keys if key not in whole]
                    if missing_whole:
                        reclamation_failures.append(
                            f"{stage}/{arm} whole-layout reclamation missing "
                            + ", ".join(missing_whole)
                        )
                    else:
                        try:
                            whole_values = {
                                key: int(whole[key]) for key in whole_keys
                            }
                            main_raw_input = int(input_summary["main_raw_bytes"])
                            main_alloc_input = int(
                                input_summary["main_allocated_bytes"]
                            )
                            main_raw_vacuumed = int(vacuumed["raw_bytes"])
                            main_alloc_vacuumed = int(vacuumed["allocated_bytes"])
                            main_raw_reclaimed = int(reclaimed["raw_bytes"])
                            main_alloc_reclaimed = int(
                                reclaimed["allocated_bytes"]
                            )
                            equations = (
                                (
                                    "input raw",
                                    whole_values["input_raw_bytes"],
                                    whole_values["vacuumed_raw_bytes"]
                                    + whole_values["reclaimed_raw_bytes"],
                                ),
                                (
                                    "input allocated",
                                    whole_values["input_allocated_bytes"],
                                    whole_values["vacuumed_allocated_bytes"]
                                    + whole_values["reclaimed_allocated_bytes"],
                                ),
                                (
                                    "sidecar input raw",
                                    whole_values["input_sidecar_raw_bytes"],
                                    whole_values["vacuumed_sidecar_raw_bytes"]
                                    + whole_values[
                                        "reclaimed_sidecar_raw_bytes"
                                    ],
                                ),
                                (
                                    "sidecar input allocated",
                                    whole_values["input_sidecar_allocated_bytes"],
                                    whole_values[
                                        "vacuumed_sidecar_allocated_bytes"
                                    ]
                                    + whole_values[
                                        "reclaimed_sidecar_allocated_bytes"
                                    ],
                                ),
                                (
                                    "input raw minus sidecars",
                                    whole_values["input_raw_bytes"]
                                    - whole_values["input_sidecar_raw_bytes"],
                                    main_raw_input,
                                ),
                                (
                                    "input allocated minus sidecars",
                                    whole_values["input_allocated_bytes"]
                                    - whole_values[
                                        "input_sidecar_allocated_bytes"
                                    ],
                                    main_alloc_input,
                                ),
                                (
                                    "vacuumed raw minus sidecars",
                                    whole_values["vacuumed_raw_bytes"]
                                    - whole_values["vacuumed_sidecar_raw_bytes"],
                                    main_raw_vacuumed,
                                ),
                                (
                                    "vacuumed allocated minus sidecars",
                                    whole_values["vacuumed_allocated_bytes"]
                                    - whole_values[
                                        "vacuumed_sidecar_allocated_bytes"
                                    ],
                                    main_alloc_vacuumed,
                                ),
                                (
                                    "reclaimed raw",
                                    whole_values["reclaimed_raw_bytes"],
                                    main_raw_reclaimed
                                    + whole_values[
                                        "reclaimed_sidecar_raw_bytes"
                                    ],
                                ),
                                (
                                    "reclaimed allocated",
                                    whole_values["reclaimed_allocated_bytes"],
                                    main_alloc_reclaimed
                                    + whole_values[
                                        "reclaimed_sidecar_allocated_bytes"
                                    ],
                                ),
                            )
                            for label, actual, expected in equations:
                                if actual != expected:
                                    reclamation_failures.append(
                                        f"{stage}/{arm} whole-layout {label} disagrees"
                                    )
                        except (KeyError, TypeError, ValueError):
                            reclamation_failures.append(
                                f"{stage}/{arm} whole-layout reclamation byte fields are invalid"
                            )
                binding = entry.get("binding") if isinstance(entry.get("binding"), dict) else {}
                if input_summary.get("page_size") != binding.get("page_size"):
                    reclamation_failures.append(
                        f"{stage}/{arm} reclamation page_size disagrees with binding"
                    )
                if input_summary.get("sqlite_version") != binding.get(
                    "sqlite_version"
                ):
                    reclamation_failures.append(
                        f"{stage}/{arm} reclamation sqlite_version disagrees with binding"
                    )
                if input_summary.get("journal_mode") != binding.get("journal_mode"):
                    reclamation_failures.append(
                        f"{stage}/{arm} reclamation journal_mode disagrees with binding"
                    )
            if not incomplete_entry:
                if reclamation.get("sqlite_temp_store_redirected") is not True:
                    reclamation_failures.append(
                        f"{stage}/{arm} SQLite temp store was not redirected"
                    )
                for key in (
                    "elapsed_ms",
                    "peak_temporary_disk_bytes",
                    "free_space_before_bytes",
                    "free_space_after_bytes",
                ):
                    if key not in reclamation:
                        reclamation_failures.append(
                            f"{stage}/{arm} reclamation missing {key}"
                        )
                if not isinstance(reclamation.get("temporary_disk_samples"), list) or not reclamation.get("temporary_disk_samples"):
                    reclamation_failures.append(
                        f"{stage}/{arm} temporary disk samples are missing"
                    )
                if reclamation.get("workspace_preserved") is not False:
                    reclamation_failures.append(
                        f"{stage}/{arm} completed workspace was not cleaned"
                    )
    if reclamation_failures:
        reclamation_status = "FAIL"
    elif reclamation_incomplete:
        reclamation_status = "INCOMPLETE"
    elif reclamation_blocked:
        reclamation_status = "BLOCKED"
    else:
        reclamation_status = "PASS"
    reclamation_check_failures = reclamation_failures
    if reclamation_status == "INCOMPLETE":
        reclamation_check_failures = reclamation_incomplete_reasons
    checks["v2_d09_reclamation"] = _check_result(
        reclamation_status,
        reclamation_check_failures,
        violations=reclamation_failures,
        incomplete_reasons=reclamation_incomplete_reasons,
        blocked=reclamation_blocked,
    )
    # 6. Physical ratio check (D08 30% allocated ceiling).
    stage_ratios = {}
    any_missing = False
    for stage in STAGES:
        baseline_entry = stages.get(stage, {}).get("baseline")
        archive_entry = stages.get(stage, {}).get("archive")
        if not isinstance(baseline_entry, dict) or not isinstance(archive_entry, dict):
            any_missing = True
            physical_failures.append(f"{stage}: baseline/archive pair missing")
            continue
        baseline_inventory = fresh.get((stage, "baseline"), {}).get(
            "inventory", baseline_entry.get("inventory")
        )
        archive_inventory = fresh.get((stage, "archive"), {}).get(
            "inventory", archive_entry.get("inventory")
        )
        try:
            baseline_allocated = int(baseline_inventory["allocated_bytes"])
            archive_allocated = int(archive_inventory["allocated_bytes"])
        except (KeyError, TypeError, ValueError):
            any_missing = True
            physical_failures.append(f"{stage}: allocated bytes unavailable")
            continue
        if baseline_allocated <= 0:
            any_missing = True
            physical_failures.append(f"{stage}: baseline allocated bytes are zero")
            continue
        ratio = archive_allocated / baseline_allocated
        passed = (
            archive_allocated * D08_SIZE_DENOMINATOR
            <= baseline_allocated * D08_SIZE_NUMERATOR
        )
        stage_ratios[stage] = {
            "baseline_allocated_bytes": baseline_allocated,
            "archive_allocated_bytes": archive_allocated,
            "archive_baseline_ratio": ratio,
            "passed": passed,
        }
        if not passed:
            physical_failures.append(
                f"{stage}: archive allocation exceeds the "
                f"{D08_SIZE_NUMERATOR / D08_SIZE_DENOMINATOR:.2f} ratio ceiling "
                f"(archive={archive_allocated}, baseline={baseline_allocated}, ratio={ratio:.6f})"
            )
    if artifact_missing:
        any_missing = True
    sealed_ratio = stage_ratios.get("sealed", {})
    if any_missing and not physical_failures:
        physical_status = "BLOCKED"
    elif any_missing and stage_ratios and any(
        not info["passed"] for info in stage_ratios.values()
    ):
        physical_status = "FAIL"
    elif any_missing:
        physical_status = "BLOCKED"
    elif physical_failures:
        physical_status = "FAIL"
    else:
        physical_status = "PASS"
    checks["v2_d09_physical"] = _check_result(
        physical_status,
        physical_failures,
        archive_baseline_ratio=sealed_ratio.get("archive_baseline_ratio"),
        archive_allocated_bytes=sealed_ratio.get("archive_allocated_bytes"),
        baseline_allocated_bytes=sealed_ratio.get("baseline_allocated_bytes"),
        ceiling=D08_SIZE_NUMERATOR / D08_SIZE_DENOMINATOR,
        numerator=D08_SIZE_NUMERATOR,
        denominator=D08_SIZE_DENOMINATOR,
        passed=physical_status == "PASS",
        stages=stage_ratios,
        formula="archive_allocated_bytes * 100 <= baseline_allocated_bytes * 30",
    )

    statuses = {check["status"] for check in checks.values()}
    if "FAIL" in statuses:
        overall = "FAIL"
    elif "INCOMPLETE" in statuses:
        overall = "INCOMPLETE"
    elif "BLOCKED" in statuses:
        overall = "BLOCKED"
    else:
        overall = "PASS"
    return {
        "schema": GATE_SCHEMA,
        "status": overall,
        "checks": checks,
        "failures": [
            f"{name}: {failure}"
            for name, check in checks.items()
            for failure in check.get("failures", [])
        ],
        "artifact_root": str(artifact_root) if artifact_root is not None else None,
    }


# ---------------------------------------------------------------------------
# CLI


def _parse_stage_argument(value):
    parts = value.split("=", 2)
    if len(parts) != 3:
        raise argparse.ArgumentTypeError(
            "--stage must be STAGE=ARM=PATH"
        )
    stage, arm, path = parts
    if stage not in STAGES:
        raise argparse.ArgumentTypeError(
            f"stage must be one of {', '.join(STAGES)}"
        )
    if arm not in ARMS:
        raise argparse.ArgumentTypeError(f"arm must be one of {', '.join(ARMS)}")
    if not path:
        raise argparse.ArgumentTypeError("stage path is empty")
    return stage, arm, path


def _command_measure(args):
    stage_paths = {}
    for stage, arm, path in args.stage:
        key = (stage, arm)
        if key in stage_paths:
            raise SystemExit(f"duplicate --stage entry: {stage}={arm}")
        stage_paths[key] = path
    if ("sealed", "baseline") not in stage_paths or (
        "sealed",
        "archive",
    ) not in stage_paths:
        raise SystemExit(
            "measure requires sealed=baseline=PATH and sealed=archive=PATH"
        )
    root = Path(args.scratch_root)
    root.mkdir(parents=True, exist_ok=True)
    workroot = root / "work"
    workroot.mkdir(parents=True, exist_ok=True)
    evidence_dir = root / "reclamation-evidence"
    evidence_dir.mkdir(parents=True, exist_ok=True)

    stages = {}
    for (stage, arm), path in sorted(stage_paths.items()):
        layout = Path(path)
        measure = measure_database_layout(
            layout,
            workroot,
            candidate_sha=args.candidate_sha,
            fixture=args.fixture,
            fixture_digest=args.fixture_digest,
            arm=arm,
            database=args.database,
        )
        evidence_path = evidence_dir / f"{stage}-{arm}.json"
        reclamation = vacuum_into_copy(
            layout,
            workroot,
            evidence_path=evidence_path,
            database=args.database,
        )
        stages.setdefault(stage, {})[arm] = {
            "layout": str(layout.resolve()),
            "database": args.database,
            "inventory": measure["inventory"],
            "binding": measure["binding"],
            "attribution": measure["attribution"],
            "reconciliation": measure["reconciliation"],
            "facts": _facts_for_report(measure["facts"]),
            "reclamation": reclamation,
            "reclamation_evidence": str(evidence_path),
        }
    report = _assemble_report(
        stages,
        candidate_sha=args.candidate_sha,
        fixture=args.fixture,
        fixture_digest=args.fixture_digest,
        database=args.database,
        lifecycle=None,
    )
    report["gate"] = evaluate_accounting_evidence(report)
    _write_json(args.evidence_out, report)
    summary = {
        "schema": report["schema"],
        "evidence_out": str(args.evidence_out),
        "gate_status": report["gate"]["status"],
        "checks": {
            name: {
                "status": check["status"],
                "failures": check["failures"],
            }
            for name, check in report["gate"]["checks"].items()
        },
        "physical": {
            key: report["gate"]["checks"]["v2_d09_physical"].get(key)
            for key in (
                "archive_baseline_ratio",
                "archive_allocated_bytes",
                "baseline_allocated_bytes",
                "ceiling",
                "passed",
            )
        },
    }
    print(json.dumps(summary, indent=2, sort_keys=True))
    if report["gate"]["status"] == "PASS":
        return 0
    if report["gate"]["status"] == "BLOCKED":
        return 2
    return 1


def _command_gate(args):
    if args.evidence == "-":
        evidence_text = sys.stdin.read()
    else:
        evidence_text = Path(args.evidence).read_text(encoding="utf-8")
    report = json.loads(evidence_text)
    gate = evaluate_accounting_evidence(report, artifact_root=args.artifact_root)
    if args.output:
        _write_json(args.output, gate)
    print(json.dumps(gate, indent=2, sort_keys=True))
    if gate["status"] == "PASS":
        return 0
    if gate["status"] == "BLOCKED":
        return 2
    return 1


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)
    measure_parser = subparsers.add_parser(
        "measure", help="measure layout(s) and VACUUM INTO disposable copies"
    )
    measure_parser.add_argument(
        "--stage",
        action="append",
        type=_parse_stage_argument,
        required=True,
        metavar="STAGE=ARM=PATH",
    )
    measure_parser.add_argument("--candidate-sha", required=True)
    measure_parser.add_argument("--fixture", required=True)
    measure_parser.add_argument("--fixture-digest", required=True)
    measure_parser.add_argument("--scratch-root", required=True)
    measure_parser.add_argument("--evidence-out", required=True)
    measure_parser.add_argument("--database", default="history.sqlite")
    measure_parser.set_defaults(handler=_command_measure)

    gate_parser = subparsers.add_parser(
        "gate", help="evaluate stored D09 accounting evidence"
    )
    gate_parser.add_argument("--evidence", required=True)
    gate_parser.add_argument("--artifact-root")
    gate_parser.add_argument("--output")
    gate_parser.set_defaults(handler=_command_gate)

    args = parser.parse_args(argv)
    return args.handler(args)


if __name__ == "__main__":
    raise SystemExit(main())
