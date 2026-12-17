#!/usr/bin/env python3
"""Inspect the SQLite footprint of one explicit existing database, read-only.

The default inspection reads filesystem sizes and SQLite page-count pragmas.
Detailed page attribution is opt-in (--dbstat) and reports only aggregate
sizes by role; row values, identifiers, schema names and filesystem paths are
never emitted. Missing or unsupported measurements are null with a reason.
"""

import argparse
import json
import math
import os
from pathlib import Path
import sqlite3
import stat
import sys
import tempfile

sys.dont_write_bytecode = True

SCHEMA = "agenturm-storage-v2-profile/1"
MAX_BASELINE_BYTES = 1024 * 1024
MAX_SUPPORTED_INTEGER = (1 << 63) - 1
SNAPSHOT_CHUNK_BYTES = 1024 * 1024
DEFAULT_TIMEOUT_SECONDS = 1.0

CATEGORIES = (
    "tables",
    "indexes",
    "receipts",
    "retired_identities",
    "auxiliary_metadata",
    "other",
)

# Static labels prevent paths, database names and arbitrary schema names from
# entering output while still accounting for known Agenturm sidecars.
SIDECAR_SUFFIXES = (
    ("journal", "-journal"),
    ("workspace_ledger", ".workspace.sqlite"),
    ("workspace_ledger_wal", ".workspace.sqlite-wal"),
    ("workspace_ledger_shm", ".workspace.sqlite-shm"),
    ("workspace_ledger_journal", ".workspace.sqlite-journal"),
    ("review_ledger", ".reviews.sqlite"),
    ("review_ledger_wal", ".reviews.sqlite-wal"),
    ("review_ledger_shm", ".reviews.sqlite-shm"),
    ("review_ledger_journal", ".reviews.sqlite-journal"),
    ("desktop_attention_ledger", ".desktop-attention.sqlite"),
    ("desktop_attention_ledger_wal", ".desktop-attention.sqlite-wal"),
    ("desktop_attention_ledger_shm", ".desktop-attention.sqlite-shm"),
    ("desktop_attention_ledger_journal", ".desktop-attention.sqlite-journal"),
)

RECEIPT_TABLES = (
    "agenturm_ingest_receipts",
    "agenturm_history_batches",
    "agenturm_eval_detail_admissions",
)
RETIRED_TABLES = ("agenturm_retired_observations",)
AUXILIARY_TABLES = (
    "agenturm_store_meta",
    "agenturm_source_state",
    "agenturm_retention_state",
    "agenturm_content_grants",
    "agenturm_content_cursor_proofs",
    "agenturm_session_catalog_state",
    "agenturm_request_index",
    "agenturm_request_index_state",
    "agenturm_session_summaries",
    "agenturm_native_attention_senders",
    "agenturm_native_attention_events",
)


def _sql_string_list(values):
    return ", ".join("'" + value.replace("'", "''") + "'" for value in values)


# dbstat exposes allocation metadata only; the query joins schema names solely
# to aggregate them into fixed roles. No row payloads or object names leave SQL.
DBSTAT_QUERY = f"""
SELECT
    CASE
        WHEN d.name = 'sqlite_schema' THEN 'auxiliary_metadata'
        WHEN d.name IN ({_sql_string_list(RECEIPT_TABLES)})
             OR s.tbl_name IN ({_sql_string_list(RECEIPT_TABLES)})
            THEN 'receipts'
        WHEN d.name IN ({_sql_string_list(RETIRED_TABLES)})
             OR s.tbl_name IN ({_sql_string_list(RETIRED_TABLES)})
            THEN 'retired_identities'
        WHEN d.name IN ({_sql_string_list(AUXILIARY_TABLES)})
             OR s.tbl_name IN ({_sql_string_list(AUXILIARY_TABLES)})
            THEN 'auxiliary_metadata'
        WHEN s.type = 'index' THEN 'indexes'
        WHEN s.type = 'table' THEN 'tables'
        ELSE 'other'
    END AS category,
    COUNT(*) AS pages,
    COALESCE(SUM(d.pgsize), 0) AS bytes
FROM dbstat AS d
LEFT JOIN sqlite_schema AS s ON s.name = d.name
GROUP BY 1
ORDER BY 1
"""


def _disk_allocation(info):
    blocks = getattr(info, "st_blocks", None)
    if blocks is None:
        return None, "disk allocation is unavailable on this platform"
    return blocks * 512, None


def _sidecar_snapshot(path):
    try:
        info = os.lstat(path)
    except FileNotFoundError:
        return {"present": False, "bytes": 0, "allocated_bytes": 0, "reason": None}
    except OSError:
        return {
            "present": None,
            "bytes": None,
            "allocated_bytes": None,
            "reason": "known sidecar could not be inspected",
        }
    if not stat.S_ISREG(info.st_mode):
        return {
            "present": True,
            "bytes": None,
            "allocated_bytes": None,
            "reason": "known sidecar is not a regular file",
        }
    allocated, reason = _disk_allocation(info)
    return {
        "present": True,
        "bytes": info.st_size,
        "allocated_bytes": allocated,
        "reason": reason,
    }


def _main_snapshot(path):
    try:
        info = os.lstat(path)
    except FileNotFoundError:
        return {
            "present": False,
            "bytes": None,
            "allocated_bytes": None,
            "reason": "database path does not exist",
        }, "missing"
    except OSError:
        return {
            "present": None,
            "bytes": None,
            "allocated_bytes": None,
            "reason": "database path could not be inspected",
        }, "error"
    if not stat.S_ISREG(info.st_mode):
        return {
            "present": False,
            "bytes": None,
            "allocated_bytes": None,
            "reason": "database path is not a regular file",
        }, "error"
    allocated, reason = _disk_allocation(info)
    return {
        "present": True,
        "bytes": info.st_size,
        "allocated_bytes": allocated,
        "reason": reason,
    }, "ok"


def _file_snapshots(db_path):
    main, state = _main_snapshot(db_path)
    raw = os.fspath(db_path)
    wal = _sidecar_snapshot(raw + "-wal")
    shm = _sidecar_snapshot(raw + "-shm")
    sidecars = {
        label: _sidecar_snapshot(raw + suffix)
        for label, suffix in SIDECAR_SUFFIXES
    }
    files = {
        "main": main,
        "wal": wal,
        "shm": shm,
        "sidecars": sidecars,
    }
    return files, state


class SnapshotError(Exception):
    """The caller's files could not be copied consistently without opening them in SQLite."""


def _file_identity(info):
    mtime_ns = getattr(info, "st_mtime_ns", None)
    if mtime_ns is None:
        mtime_ns = int(info.st_mtime * 1_000_000_000)
    return info.st_dev, info.st_ino, info.st_size, mtime_ns


def _copy_snapshot_file(source, destination, expected_info):
    read_flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    try:
        source_fd = os.open(source, read_flags)
    except OSError as error:
        raise SnapshotError from error
    try:
        before = os.fstat(source_fd)
        if not stat.S_ISREG(before.st_mode):
            raise SnapshotError
        if _file_identity(before) != _file_identity(expected_info):
            raise SnapshotError
        write_flags = (
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
        )
        try:
            output_fd = os.open(destination, write_flags, 0o600)
        except OSError as error:
            raise SnapshotError from error
        try:
            with os.fdopen(output_fd, "wb") as output:
                while True:
                    chunk = os.read(source_fd, SNAPSHOT_CHUNK_BYTES)
                    if not chunk:
                        break
                    output.write(chunk)
        except OSError as error:
            raise SnapshotError from error
        after = os.fstat(source_fd)
        if _file_identity(after) != _file_identity(before):
            raise SnapshotError
        try:
            current = os.lstat(source)
        except OSError as error:
            raise SnapshotError from error
        if _file_identity(current) != _file_identity(before):
            raise SnapshotError
    finally:
        os.close(source_fd)


def _copy_snapshot(db_path, files, target_dir):
    raw = os.fspath(db_path)
    snapshot = Path(target_dir) / "snapshot.sqlite"
    try:
        main_info = os.lstat(db_path)
    except OSError as error:
        raise SnapshotError from error
    if not stat.S_ISREG(main_info.st_mode):
        raise SnapshotError
    if main_info.st_size != files["main"]["bytes"]:
        raise SnapshotError
    copied = ["main"]
    expected_identities = {"main": _file_identity(main_info)}
    _copy_snapshot_file(db_path, snapshot, main_info)
    for label, suffix, recorded in (
        ("wal", "-wal", files["wal"]),
        ("journal", "-journal", files["sidecars"]["journal"]),
    ):
        if recorded["present"] is False:
            expected_identities[label] = None
            continue
        if recorded["present"] is not True or recorded["bytes"] is None:
            raise SnapshotError
        source = raw + suffix
        try:
            info = os.lstat(source)
        except OSError as error:
            raise SnapshotError from error
        if not stat.S_ISREG(info.st_mode) or info.st_size != recorded["bytes"]:
            raise SnapshotError
        expected_identities[label] = _file_identity(info)
        _copy_snapshot_file(source, Path(str(snapshot) + suffix), info)
        copied.append(label)
    # Verify no required source file changed or appeared while later files
    # were copied; otherwise the copy could mix two WAL positions.
    for label, suffix in (("main", ""), ("wal", "-wal"), ("journal", "-journal")):
        source = raw + suffix
        expected = expected_identities[label]
        try:
            current = os.lstat(source)
        except FileNotFoundError:
            if expected is None:
                continue
            raise SnapshotError from None
        except OSError as error:
            raise SnapshotError from error
        if expected is None or _file_identity(current) != expected:
            raise SnapshotError
    # SHM is a transient lock/read-mark file; SQLite can reconstruct or use a
    # heap wal-index on the private copy without touching the caller's SHM.
    return snapshot, copied


def _connect_read_only(uri, timeout):
    return sqlite3.connect(
        uri, uri=True, timeout=timeout, isolation_level=None
    )


def _dbstat_unavailable_reason(error):
    message = str(error).lower()
    if ("no such table: dbstat" in message
            or "no such module: dbstat" in message
            or ("no such vtab" in message and "dbstat" in message)):
        return "dbstat accounting is unavailable in this SQLite build"
    return "dbstat accounting could not be queried"


def _collect_dbstat(connection):
    categories = {
        name: {"pages": 0, "bytes": 0} for name in CATEGORIES
    }
    rows = connection.execute(DBSTAT_QUERY).fetchall()
    for category, pages, page_bytes in rows:
        if category not in categories:
            category = "other"
        categories[category] = {"pages": int(pages), "bytes": int(page_bytes)}
    attributed_pages = sum(value["pages"] for value in categories.values())
    attributed_bytes = sum(value["bytes"] for value in categories.values())
    return categories, attributed_pages, attributed_bytes


def _dbstat_unknown(reason, requested):
    return {
        "requested": requested,
        "available": None if not requested else False,
        "reason": reason,
        "attributed_pages": None,
        "attributed_bytes": None,
        "coverage": {
            "allocated_pages": None,
            "free_pages": None,
            "used_pages": None,
            "attributed_pages": None,
            "unattributed_pages": None,
            "unattributed_bytes": None,
            "complete": False,
            "reason": reason,
        },
        "categories": {
            name: {"pages": None, "bytes": None, "reason": reason}
            for name in CATEGORIES
        },
    }


def _dbstat_available(categories, attributed_pages, attributed_bytes,
                      page_count, free_pages, page_size):
    used_pages = None
    used_reason = None
    if page_count is not None and free_pages is not None:
        if 0 <= free_pages <= page_count:
            used_pages = page_count - free_pages
        else:
            used_reason = "free page count is outside the allocated page range"
    else:
        used_reason = "allocated or free page count is unavailable"

    if used_pages is None:
        unattributed_pages = None
        unattributed_bytes = None
        complete = False
        reason = used_reason
    else:
        unattributed_pages = used_pages - attributed_pages
        if unattributed_pages == 0:
            unattributed_bytes = 0
            complete = True
            reason = None
        elif unattributed_pages > 0:
            unattributed_bytes = unattributed_pages * page_size
            complete = False
            reason = "dbstat attributed only part of the allocated pages"
        else:
            unattributed_pages = None
            unattributed_bytes = None
            complete = False
            reason = "dbstat attributed more pages than are allocated"

    return {
        "requested": True,
        "available": True,
        "reason": None,
        "attributed_pages": attributed_pages,
        "attributed_bytes": attributed_bytes,
        "coverage": {
            "allocated_pages": page_count,
            "free_pages": free_pages,
            "used_pages": used_pages,
            "attributed_pages": attributed_pages,
            "unattributed_pages": unattributed_pages,
            "unattributed_bytes": unattributed_bytes,
            "complete": complete,
            "reason": reason,
        },
        "categories": {
            name: {
                "pages": categories.get(name, {}).get("pages", 0),
                "bytes": categories.get(name, {}).get("bytes", 0),
                "reason": None,
            }
            for name in CATEGORIES
        },
    }


def _load_baseline(baseline):
    result = {
        "supplied": False,
        "valid": False,
        "schema": None,
        "raw_allocation_bytes": None,
        "observations": None,
        "turns": None,
        "reason": None,
    }
    if baseline is None:
        result["reason"] = "no baseline was supplied"
        return result
    result["supplied"] = True
    path = Path(baseline)
    try:
        info = os.lstat(path)
    except FileNotFoundError:
        result["reason"] = "baseline file does not exist"
        return result
    except OSError:
        result["reason"] = "baseline file could not be inspected"
        return result
    if not stat.S_ISREG(info.st_mode):
        result["reason"] = "baseline path is not a regular file"
        return result
    if info.st_size > MAX_BASELINE_BYTES:
        result["reason"] = "baseline file exceeds the size limit"
        return result
    try:
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
        with os.fdopen(fd, "rb") as stream:
            raw = stream.read(MAX_BASELINE_BYTES + 1)
    except OSError:
        result["reason"] = "baseline file could not be read"
        return result
    if len(raw) > MAX_BASELINE_BYTES:
        result["reason"] = "baseline file exceeds the size limit"
        return result
    try:
        value = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError, RecursionError, OverflowError):
        result["reason"] = "baseline file is not valid JSON"
        return result
    if not isinstance(value, dict):
        result["reason"] = "baseline profile is not a JSON object"
        return result
    if value.get("schema") != SCHEMA:
        result["reason"] = "baseline schema is not supported"
        return result
    result["schema"] = SCHEMA
    footprint = value.get("footprint")
    if not isinstance(footprint, dict):
        result["reason"] = "baseline footprint is missing"
        return result
    raw_bytes = footprint.get("raw_allocation_bytes")
    if isinstance(raw_bytes, bool) or not isinstance(raw_bytes, int) or raw_bytes < 0:
        result["reason"] = "baseline raw allocation is missing"
        return result
    if raw_bytes > MAX_SUPPORTED_INTEGER:
        result["reason"] = "baseline raw allocation exceeds the supported range"
        return result
    result["raw_allocation_bytes"] = raw_bytes
    workload = value.get("workload")
    if not isinstance(workload, dict):
        result["reason"] = "baseline workload is missing"
        return result
    for key in ("observations", "turns"):
        count = workload.get(key)
        if count is None:
            continue
        if isinstance(count, bool) or not isinstance(count, int) or count < 0:
            result["reason"] = "baseline workload count is invalid"
            return result
        if count > MAX_SUPPORTED_INTEGER:
            result["reason"] = "baseline workload count exceeds the supported range"
            return result
        result[key] = count
    result["valid"] = True
    result["reason"] = None
    return result


def _bounded_ratio(numerator, denominator, scale=1):
    try:
        value = (numerator / denominator) * scale
    except (OverflowError, ZeroDivisionError):
        return None
    if not math.isfinite(value):
        return None
    return value


def _ratios(footprint, workload, baseline):
    raw_bytes = footprint.get("raw_allocation_bytes")
    observations = workload.get("observations")
    turns = workload.get("turns")

    if raw_bytes is None:
        per_obs_reason = "raw allocation is unavailable"
        per_obs_value = None
    elif observations is None:
        per_obs_reason = "observation count was not supplied"
        per_obs_value = None
    elif observations == 0:
        per_obs_reason = "observation count is zero"
        per_obs_value = None
    else:
        per_obs_value = _bounded_ratio(raw_bytes, observations)
        per_obs_reason = (
            None if per_obs_value is not None
            else "bytes per observation exceeds the numeric range"
        )

    growth = {
        "value": None,
        "unit": "bytes/1000 turns",
        "delta_bytes": None,
        "delta_turns": None,
        "current_raw_allocation_bytes": raw_bytes,
        "baseline_raw_allocation_bytes": baseline.get("raw_allocation_bytes"),
        "reason": None,
    }
    if not baseline.get("supplied"):
        growth["reason"] = "no baseline was supplied"
    elif not baseline.get("valid"):
        growth["reason"] = baseline.get("reason") or "baseline profile is invalid"
    elif baseline.get("raw_allocation_bytes") is None or raw_bytes is None:
        growth["reason"] = "raw allocation is unavailable for the comparison"
    elif turns is None or baseline.get("turns") is None:
        growth["reason"] = "turn count was not supplied for both profiles"
    else:
        delta_turns = turns - baseline["turns"]
        delta_bytes = raw_bytes - baseline["raw_allocation_bytes"]
        growth["delta_bytes"] = delta_bytes
        growth["delta_turns"] = delta_turns
        if delta_turns == 0:
            growth["reason"] = "turn count does not exceed baseline turns"
        elif delta_turns < 0:
            growth["reason"] = "baseline has more turns than the current profile"
        else:
            growth["value"] = _bounded_ratio(delta_bytes, delta_turns, 1000)
            if growth["value"] is None:
                growth["reason"] = "growth ratio exceeds the numeric range"

    return {
        "bytes_per_observation": {
            "value": per_obs_value,
            "unit": "bytes/observation",
            "numerator_bytes": raw_bytes,
            "observations": observations,
            "reason": per_obs_reason,
        },
        "baseline_growth_per_1000_turns": growth,
    }


def _build_footprint(files, page_count=None, free_pages=None, page_size=None,
                     journal_mode=None):
    main_bytes = files["main"]["bytes"]
    wal_bytes = files["wal"]["bytes"]
    shm_bytes = files["shm"]["bytes"]
    sidecar_values = list(files["sidecars"].values())
    if main_bytes is None:
        raw_bytes = None
        raw_reason = files["main"]["reason"] or "main database size is unavailable"
    elif any(value["bytes"] is None for value in (files["wal"], files["shm"], *sidecar_values)):
        raw_bytes = None
        raw_reason = "one or more known file sizes are unavailable"
    else:
        raw_bytes = main_bytes + wal_bytes + shm_bytes + sum(
            value["bytes"] for value in sidecar_values
        )
        raw_reason = None

    allocations = [files["main"], files["wal"], files["shm"], *sidecar_values]
    if any(value["allocated_bytes"] is None for value in allocations):
        disk_bytes = None
        disk_reason = "disk allocation is unavailable for one or more files"
    else:
        disk_bytes = sum(value["allocated_bytes"] for value in allocations)
        disk_reason = None

    sqlite_page_bytes = None
    free_page_bytes = None
    used_page_bytes = None
    page_reason = None
    if None in (page_count, free_pages, page_size):
        page_reason = "SQLite page measurements are unavailable"
    elif free_pages < 0 or free_pages > page_count:
        page_reason = "free page count is outside the allocated page range"
    else:
        sqlite_page_bytes = page_count * page_size
        free_page_bytes = free_pages * page_size
        used_page_bytes = (page_count - free_pages) * page_size

    return {
        "raw_allocation_bytes": raw_bytes,
        "raw_allocation_reason": raw_reason,
        "raw_allocation_includes": ["main", "wal", "shm", "known_sidecars"],
        "disk_allocated_bytes": disk_bytes,
        "disk_allocated_reason": disk_reason,
        "main_file_bytes": main_bytes,
        "wal_file_bytes": wal_bytes,
        "shm_file_bytes": shm_bytes,
        "sidecar_bytes": (
            sum(value["bytes"] for value in sidecar_values)
            if all(value["bytes"] is not None for value in sidecar_values)
            else None
        ),
        "sqlite_page_bytes": sqlite_page_bytes,
        "used_page_bytes": used_page_bytes,
        "free_page_bytes": free_page_bytes,
        "page_reason": page_reason,
        "physical_savings_bytes": None,
        "physical_savings_reason": (
            "free pages are reusable without an explicit compaction; "
            "profiling does not reclaim them"
        ),
        "wal_accounting": {
            "journal_mode": journal_mode,
            "wal_bytes_in_raw_allocation": files["wal"]["present"] is not False,
            "wal_frames_in_sqlite_page_count": bool(
                journal_mode == "wal"
                and files["wal"]["present"] is True
                and isinstance(files["wal"]["bytes"], int)
                and files["wal"]["bytes"] > 0
            ),
            "double_counted": False,
            "reason": None,
        },
    }


def _workload(observations, turns):
    def checked(value, label):
        if value is None:
            return None, f"{label} count was not supplied"
        if isinstance(value, bool) or not isinstance(value, int) or value < 0:
            return None, f"{label} count is invalid"
        if value > MAX_SUPPORTED_INTEGER:
            return None, f"{label} count exceeds the supported range"
        return value, None

    observations, observation_reason = checked(observations, "observation")
    turns, turn_reason = checked(turns, "turn")
    return {
        "observations": observations,
        "turns": turns,
        "observation_reason": observation_reason,
        "turn_reason": turn_reason,
    }


def _non_ok_report(status, reason, files, baseline_info, observations, turns,
                   include_dbstat=False):
    workload = _workload(observations, turns)
    footprint = {
        "raw_allocation_bytes": None,
        "raw_allocation_reason": reason,
        "disk_allocated_bytes": None,
        "disk_allocated_reason": reason,
        "main_file_bytes": files["main"]["bytes"],
        "wal_file_bytes": files["wal"]["bytes"],
        "shm_file_bytes": files["shm"]["bytes"],
        "sidecar_bytes": None,
        "sqlite_page_bytes": None,
        "used_page_bytes": None,
        "free_page_bytes": None,
        "page_reason": reason,
        "physical_savings_bytes": None,
        "physical_savings_reason": reason,
        "wal_accounting": {
            "journal_mode": None,
            "wal_bytes_in_raw_allocation": None,
            "wal_frames_in_sqlite_page_count": None,
            "double_counted": False,
            "reason": reason,
        },
    }
    dbstat = _dbstat_unknown(reason, requested=bool(include_dbstat))
    ratios = _ratios(footprint, workload, baseline_info)
    return {
        "schema": SCHEMA,
        "status": status,
        "reason": reason,
        "database": {
            "present": files["main"]["present"],
            "read_only": None,
            "user_version": None,
            "journal_mode": None,
            "page_size": None,
            "page_count": None,
            "free_pages": None,
            "used_pages": None,
            "sqlite_page_bytes": None,
            "reason": reason,
        },
        "files": files,
        "footprint": footprint,
        "dbstat": dbstat,
        "workload": workload,
        "ratios": ratios,
        "baseline": baseline_info,
    }


def profile_database(db_path, *, include_dbstat=False, observations=None,
                     turns=None, baseline=None, timeout=DEFAULT_TIMEOUT_SECONDS):
    """Profile one explicit existing SQLite database without modifying it.

    Only a private temporary snapshot copy is opened by SQLite. The caller's
    main file, WAL, SHM, journals and directory are never opened as a SQLite
    database and are never checkpointed or written.
    """
    path = Path(os.fspath(db_path))
    files, state = _file_snapshots(path)
    baseline_info = _load_baseline(baseline)
    workload = _workload(observations, turns)

    if state == "missing":
        return _non_ok_report(
            "missing", "database path does not exist", files,
            baseline_info, observations, turns, include_dbstat,
        )
    if state == "error":
        return _non_ok_report(
            "error", files["main"]["reason"] or "database path is not readable",
            files, baseline_info, observations, turns, include_dbstat,
        )

    try:
        with tempfile.TemporaryDirectory(prefix="agenturm-profile-") as snapshot_dir:
            try:
                snapshot_db, copied_labels = _copy_snapshot(
                    path, files, Path(snapshot_dir)
                )
            except (SnapshotError, OSError):
                return _non_ok_report(
                    "error", "database snapshot could not be created", files,
                    baseline_info, observations, turns, include_dbstat,
                )
            uri = snapshot_db.absolute().as_uri() + "?mode=ro"
            connection = None
            try:
                connection = _connect_read_only(uri, timeout)
                connection.execute("PRAGMA query_only=ON")
                connection.execute("BEGIN")
                try:
                    user_version = connection.execute(
                        "PRAGMA user_version"
                    ).fetchone()[0]
                    journal_mode = connection.execute(
                        "PRAGMA journal_mode"
                    ).fetchone()[0]
                    page_size = connection.execute("PRAGMA page_size").fetchone()[0]
                    page_count = connection.execute("PRAGMA page_count").fetchone()[0]
                    free_pages = connection.execute(
                        "PRAGMA freelist_count"
                    ).fetchone()[0]
                    values = (user_version, page_size, page_count, free_pages)
                    if any(
                        isinstance(value, bool)
                        or not isinstance(value, int)
                        or value < 0
                        for value in values
                    ):
                        raise sqlite3.DatabaseError("non-integer pragma result")
                    if page_size == 0:
                        raise sqlite3.DatabaseError("zero page size")
                    if (
                        not isinstance(journal_mode, str)
                        or not journal_mode.isascii()
                        or len(journal_mode) > 32
                    ):
                        raise sqlite3.DatabaseError("invalid journal mode result")
                    journal_mode = journal_mode.lower()
                    if include_dbstat:
                        try:
                            (
                                categories,
                                attributed_pages,
                                attributed_bytes,
                            ) = _collect_dbstat(connection)
                        except sqlite3.Error as error:
                            dbstat = _dbstat_unknown(
                                _dbstat_unavailable_reason(error),
                                requested=True,
                            )
                        else:
                            dbstat = _dbstat_available(
                                categories, attributed_pages, attributed_bytes,
                                page_count, free_pages, page_size,
                            )
                    else:
                        dbstat = _dbstat_unknown(
                            "dbstat accounting was not requested; pass --dbstat",
                            requested=False,
                        )
                finally:
                    try:
                        connection.execute("ROLLBACK")
                    except sqlite3.Error:
                        pass
            except (sqlite3.Error, OSError):
                return _non_ok_report(
                    "error", "database could not be read in read-only mode", files,
                    baseline_info, observations, turns, include_dbstat,
                )
            finally:
                if connection is not None:
                    connection.close()

            footprint = _build_footprint(
                files, page_count, free_pages, page_size, journal_mode
            )
            return {
                "schema": SCHEMA,
                "status": "ok",
                "reason": None,
                "database": {
                    "present": True,
                    "read_only": True,
                    "user_version": user_version,
                    "journal_mode": journal_mode,
                    "page_size": page_size,
                    "page_count": page_count,
                    "free_pages": free_pages,
                    "used_pages": page_count - free_pages,
                    "sqlite_page_bytes": page_count * page_size,
                    "reason": None,
                },
                "files": files,
                "footprint": footprint,
                "dbstat": dbstat,
                "workload": workload,
                "ratios": _ratios(footprint, workload, baseline_info),
                "baseline": baseline_info,
                "inspection": {
                    "read_only": True,
                    "snapshot_copy": True,
                    "snapshot_sidecars_copied": copied_labels,
                    "caller_opened_by_sqlite": False,
                    "uri_query": "mode=ro",
                    "immutable_used": False,
                    "dbstat_requested": include_dbstat,
                    "created_paths": False,
                },
            }
    except OSError:
        return _non_ok_report(
            "error", "database snapshot could not be created", files,
            baseline_info, observations, turns, include_dbstat,
        )


def _nonnegative_int(text):
    try:
        value = int(text, 10)
    except ValueError:
        raise argparse.ArgumentTypeError("expected a non-negative integer") from None
    if value < 0:
        raise argparse.ArgumentTypeError("expected a non-negative integer")
    return value


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", required=True, help="explicit existing SQLite database")
    parser.add_argument(
        "--dbstat",
        action="store_true",
        help="opt in to aggregate dbstat page attribution (never row values)",
    )
    parser.add_argument("--observations", type=_nonnegative_int, default=None)
    parser.add_argument("--turns", type=_nonnegative_int, default=None)
    parser.add_argument("--baseline", default=None, help="explicit baseline profile JSON")
    parser.add_argument("--pretty", action="store_true")
    args = parser.parse_args(argv)
    report = profile_database(
        args.db,
        include_dbstat=args.dbstat,
        observations=args.observations,
        turns=args.turns,
        baseline=args.baseline,
    )
    print(json.dumps(
        report,
        sort_keys=True,
        indent=2 if args.pretty else None,
        separators=None if args.pretty else (",", ":"),
        allow_nan=False,
    ))
    return 0 if report["status"] == "ok" else 2


if __name__ == "__main__":
    sys.exit(main())
