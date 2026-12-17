"""Focused tests for the A02 SQLite footprint profiler.

All databases are disposable synthetic fixtures under a temporary directory.
No test opens an operator store or inspects private row content.
"""

import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

sys.dont_write_bytecode = True
SCRIPT = Path(__file__).with_name("storage_v2_profile.py")
spec = importlib.util.spec_from_file_location("storage_v2_profile", SCRIPT)
profile = importlib.util.module_from_spec(spec)
spec.loader.exec_module(profile)


def _temporary_directory():
    root = Path("/tmp/opencode")
    return tempfile.TemporaryDirectory(dir=root if root.is_dir() else None)


def _digest_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _snapshot(directory):
    result = {}
    for entry in sorted(Path(directory).iterdir(), key=lambda item: item.name):
        info = entry.lstat()
        if entry.is_file() and not entry.is_symlink():
            result[entry.name] = (info.st_size, _digest_file(entry))
    return result


def _make_plain_db(path, rows=120, payload_bytes=400):
    connection = sqlite3.connect(path)
    try:
        connection.execute("PRAGMA page_size=4096")
        connection.execute(
            "CREATE TABLE agenturm_observations ("
            "id INTEGER PRIMARY KEY, event_id TEXT NOT NULL, payload TEXT NOT NULL)"
        )
        connection.executemany(
            "INSERT INTO agenturm_observations(event_id, payload) VALUES (?, ?)",
            [(f"fixture-event-{index:06d}", "synthetic-" + "x" * payload_bytes)
             for index in range(rows)],
        )
        connection.commit()
    finally:
        connection.close()
    return path


def _make_live_wal_db(path, rows=400):
    connection = sqlite3.connect(path)
    connection.execute("PRAGMA journal_mode=WAL")
    connection.execute("PRAGMA wal_autocheckpoint=0")
    connection.execute(
        "CREATE TABLE agenturm_observations ("
        "id INTEGER PRIMARY KEY, event_id TEXT, payload TEXT)"
    )
    connection.executemany(
        "INSERT INTO agenturm_observations(event_id, payload) VALUES (?, ?)",
        [(f"event-{index}", "p" * 300) for index in range(rows)],
    )
    connection.commit()
    return connection


def _make_wal_only_fixture(tmp, rows=400):
    source_dir = Path(tmp) / "wal-source"
    source_dir.mkdir()
    source_db = source_dir / "history.sqlite"
    connection = _make_live_wal_db(source_db, rows=rows)
    try:
        wal = Path(str(source_db) + "-wal")
        shm = Path(str(source_db) + "-shm")
        if not wal.is_file() or not shm.is_file():
            raise AssertionError("live WAL fixture missing sidecars")
        dest_dir = Path(tmp) / "wal-only"
        dest_dir.mkdir()
        dest_db = dest_dir / "history.sqlite"
        shutil.copyfile(source_db, dest_db)
        shutil.copyfile(wal, Path(str(dest_db) + "-wal"))
    finally:
        connection.close()
    return dest_dir, dest_db


def _write_baseline(path, *, raw_bytes, observations, turns, schema=profile.SCHEMA, extra=None):
    value = {
        "schema": schema,
        "status": "ok",
        "footprint": {"raw_allocation_bytes": raw_bytes},
        "workload": {"observations": observations, "turns": turns},
    }
    if extra:
        value.update(extra)
    path.write_text(json.dumps(value), encoding="utf-8")
    return path


class FootprintTests(unittest.TestCase):
    def _assert_dbstat_unavailable(self, report):
        dbstat = report["dbstat"]
        self.assertFalse(dbstat["available"])
        self.assertFalse(dbstat["coverage"]["complete"])
        self.assertIsNone(dbstat["attributed_pages"])
        self.assertIsNone(dbstat["attributed_bytes"])
        self.assertTrue(dbstat["reason"])
        for category in dbstat["categories"].values():
            self.assertIsNone(category["pages"])
            self.assertIsNone(category["bytes"])
            self.assertTrue(category["reason"])

    def test_v2_a02_empty(self):
        with _temporary_directory() as tmp:
            db = Path(tmp) / "history.sqlite"
            connection = sqlite3.connect(db)
            try:
                connection.execute(
                    "CREATE TABLE agenturm_observations ("
                    "source_id TEXT, event_id TEXT, payload TEXT)"
                )
                connection.execute(
                    "CREATE INDEX agenturm_observations_by_time "
                    "ON agenturm_observations(event_id)"
                )
                # A supported marker and no rows: an empty store, not a broken DB.
                connection.execute("PRAGMA user_version=35")
                connection.commit()
            finally:
                connection.close()

            report = profile.profile_database(
                db, include_dbstat=True, observations=0, turns=0
            )
            self.assertEqual(report["schema"], profile.SCHEMA)
            self.assertEqual(report["status"], "ok")
            self.assertEqual(report["database"]["present"], True)
            self.assertGreaterEqual(report["database"]["page_count"], 1)
            self.assertGreater(report["database"]["page_size"], 0)
            self.assertEqual(report["database"]["free_pages"], 0)
            self.assertFalse(
                report["footprint"]["wal_accounting"]
                ["wal_frames_in_sqlite_page_count"]
            )
            self.assertNotEqual(report["database"]["journal_mode"], "wal")
            per_observation = report["ratios"]["bytes_per_observation"]
            self.assertIsNone(per_observation["value"])
            self.assertTrue(per_observation["reason"])
            growth = report["ratios"]["baseline_growth_per_1000_turns"]
            self.assertIsNone(growth["value"])
            self.assertTrue(growth["reason"])
            # Unknown dbstat categories are never guessed as zero when omitted.
            omitted = profile.profile_database(db, observations=0, turns=0)
            self.assertEqual(omitted["dbstat"]["requested"], False)
            self.assertIsNone(omitted["dbstat"]["categories"]["tables"]["bytes"])
            self.assertTrue(omitted["dbstat"]["categories"]["tables"]["reason"])

            # Positive control: an explicit non-zero count produces a ratio.
            nonempty = profile.profile_database(
                db, include_dbstat=True, observations=10, turns=5
            )
            self.assertEqual(
                nonempty["ratios"]["bytes_per_observation"]["value"],
                nonempty["footprint"]["raw_allocation_bytes"] / 10,
            )
            baseline = _write_baseline(
                Path(tmp) / "baseline.json",
                raw_bytes=0,
                observations=0,
                turns=0,
            )
            compared = profile.profile_database(
                db, observations=10, turns=5, baseline=baseline
            )
            self.assertEqual(
                compared["ratios"]["baseline_growth_per_1000_turns"]["value"],
                nonempty["footprint"]["raw_allocation_bytes"] / 5 * 1000,
            )

    def test_v2_a02_wal(self):
        with _temporary_directory() as tmp:
            db = Path(tmp) / "history.sqlite"
            connection = _make_live_wal_db(db, rows=400)
            try:
                wal = Path(str(db) + "-wal")
                shm = Path(str(db) + "-shm")
                self.assertTrue(wal.is_file())
                self.assertTrue(shm.is_file())
                before = {
                    "main": db.stat().st_size,
                    "wal": wal.stat().st_size,
                    "shm": shm.stat().st_size,
                }
                self.assertGreater(before["wal"], 0)
                before_state = _snapshot(tmp)

                real_connect = sqlite3.connect
                seen_uris = []
                snapshot_paths = []
                real_temporary_directory = profile.tempfile.TemporaryDirectory

                def recording_connect(*args, **kwargs):
                    seen_uris.append(str(args[0]))
                    return real_connect(*args, **kwargs)

                def recording_temporary_directory(*args, **kwargs):
                    directory = real_temporary_directory(*args, **kwargs)
                    snapshot_paths.append(directory.name)
                    return directory

                with mock.patch.object(profile.sqlite3, "connect",
                                       side_effect=recording_connect), \
                        mock.patch.object(
                            profile.tempfile, "TemporaryDirectory",
                            side_effect=recording_temporary_directory,
                        ):
                    first = profile.profile_database(
                        db, include_dbstat=True, observations=400, turns=200
                    )
                self.assertTrue(any("mode=ro" in uri for uri in seen_uris))
                self.assertFalse(any("immutable=1" in uri for uri in seen_uris))
                self.assertEqual(first["status"], "ok")
                self.assertTrue(snapshot_paths)
                for snapshot_path in snapshot_paths:
                    self.assertFalse(Path(snapshot_path).exists())
                    self.assertNotIn(snapshot_path, json.dumps(first))
                # A read-only inspection neither checkpoints nor rewrites the
                # caller's main DB, live WAL or SHM read marks.
                self.assertEqual(_snapshot(tmp), before_state)
                self.assertEqual(first["inspection"]["snapshot_copy"], True)
                self.assertEqual(first["inspection"]["immutable_used"], False)
                self.assertEqual(first["database"]["journal_mode"], "wal")
                self.assertTrue(
                    first["footprint"]["wal_accounting"]
                    ["wal_frames_in_sqlite_page_count"]
                )
                self.assertEqual(first["files"]["wal"]["bytes"], before["wal"])
                self.assertEqual(first["files"]["shm"]["bytes"], before["shm"])
                raw = first["footprint"]["raw_allocation_bytes"]
                self.assertEqual(raw, before["main"] + before["wal"] + before["shm"])
                self.assertNotEqual(
                    raw,
                    before["main"] + before["wal"] + before["shm"]
                    + first["database"]["sqlite_page_bytes"],
                )
                self.assertEqual(
                    first["database"]["sqlite_page_bytes"],
                    first["database"]["page_count"] * first["database"]["page_size"],
                )
                # Page_count is logical and includes WAL frames; never sum it with WAL.
                self.assertGreater(
                    first["database"]["sqlite_page_bytes"], before["main"]
                )

                connection.executemany(
                    "INSERT INTO agenturm_observations(event_id, payload) VALUES (?, ?)",
                    [(f"event-extra-{index}", "p" * 300) for index in range(400)],
                )
                connection.commit()
                wal_grown = wal.stat().st_size
                self.assertGreater(wal_grown, before["wal"])
                main_after = db.stat().st_size
                shm_after = shm.stat().st_size
                grown_state = _snapshot(tmp)
                second = profile.profile_database(
                    db, include_dbstat=True, observations=800, turns=400
                )
                self.assertEqual(_snapshot(tmp), grown_state)
                self.assertEqual(second["files"]["wal"]["bytes"], wal_grown)
                delta_raw = (
                    second["footprint"]["raw_allocation_bytes"]
                    - first["footprint"]["raw_allocation_bytes"]
                )
                self.assertEqual(delta_raw, wal_grown - before["wal"])
                self.assertNotEqual(delta_raw, 2 * (wal_grown - before["wal"]))
                self.assertEqual(
                    second["footprint"]["raw_allocation_bytes"],
                    main_after + wal_grown + shm_after,
                )
                self.assertEqual(wal.stat().st_size, wal_grown)
            finally:
                connection.close()

    def test_v2_a02_wal_without_shm(self):
        with _temporary_directory() as tmp:
            dest_dir, db = _make_wal_only_fixture(tmp, rows=300)
            wal = Path(str(db) + "-wal")
            self.assertFalse(Path(str(db) + "-shm").exists())
            before_state = _snapshot(dest_dir)
            report = profile.profile_database(
                db, include_dbstat=True, observations=300, turns=150
            )
            self.assertEqual(report["status"], "ok")
            self.assertEqual(_snapshot(dest_dir), before_state)
            self.assertFalse(Path(str(db) + "-shm").exists())
            self.assertEqual(report["inspection"]["snapshot_copy"], True)
            self.assertEqual(report["files"]["shm"]["present"], False)
            self.assertEqual(report["files"]["shm"]["bytes"], 0)
            self.assertEqual(report["files"]["wal"]["bytes"], wal.stat().st_size)
            self.assertGreater(report["database"]["page_count"], 1)
            self.assertEqual(
                report["footprint"]["raw_allocation_bytes"],
                db.stat().st_size + wal.stat().st_size,
            )
            self.assertEqual(report["database"]["journal_mode"], "wal")
            self.assertTrue(
                report["footprint"]["wal_accounting"]
                ["wal_frames_in_sqlite_page_count"]
            )
            if report["dbstat"]["available"]:
                self.assertTrue(report["dbstat"]["coverage"]["complete"])
            else:
                self._assert_dbstat_unavailable(report)

    def test_v2_a02_read_only_directory(self):
        with _temporary_directory() as tmp:
            dest_dir, db = _make_wal_only_fixture(tmp, rows=120)
            wal = Path(str(db) + "-wal")
            before_state = _snapshot(dest_dir)
            for path in (db, wal):
                os.chmod(path, 0o444)
            os.chmod(dest_dir, 0o555)
            try:
                report = profile.profile_database(
                    db, include_dbstat=True, observations=120, turns=60
                )
                self.assertEqual(report["status"], "ok")
                self.assertEqual(_snapshot(dest_dir), before_state)
                self.assertFalse(Path(str(db) + "-shm").exists())
                self.assertEqual(report["files"]["wal"]["bytes"], wal.stat().st_size)
                self.assertEqual(
                    report["footprint"]["raw_allocation_bytes"],
                    db.stat().st_size + wal.stat().st_size,
                )
            finally:
                os.chmod(dest_dir, 0o700)
                for path in (db, wal):
                    os.chmod(path, 0o600)

    def test_v2_a02_free(self):
        with _temporary_directory() as tmp:
            db = _make_plain_db(Path(tmp) / "history.sqlite", rows=600, payload_bytes=600)
            before = profile.profile_database(db, include_dbstat=True)
            before_delete_size = db.stat().st_size
            connection = sqlite3.connect(db)
            try:
                connection.execute("DELETE FROM agenturm_observations")
                connection.commit()
            finally:
                connection.close()
            after_delete_size = db.stat().st_size
            self.assertEqual(after_delete_size, before_delete_size)
            report = profile.profile_database(
                db, include_dbstat=True, observations=600, turns=300
            )
            self.assertEqual(report["status"], "ok")
            page_size = report["database"]["page_size"]
            free_pages = report["database"]["free_pages"]
            self.assertGreater(free_pages, 0)
            self.assertEqual(report["footprint"]["free_page_bytes"], free_pages * page_size)
            self.assertEqual(
                report["footprint"]["used_page_bytes"],
                (report["database"]["page_count"] - free_pages) * page_size,
            )
            # Deletion created reusable pages but did not reduce raw allocation.
            self.assertEqual(report["files"]["main"]["bytes"], after_delete_size)
            self.assertEqual(report["footprint"]["raw_allocation_bytes"], after_delete_size)
            self.assertLess(
                report["footprint"]["used_page_bytes"],
                report["footprint"]["raw_allocation_bytes"],
            )
            self.assertEqual(
                before["footprint"]["raw_allocation_bytes"],
                report["footprint"]["raw_allocation_bytes"],
            )
            self.assertIsNone(report["footprint"]["physical_savings_bytes"])
            self.assertIn("reusable", report["footprint"]["physical_savings_reason"])
            self.assertNotEqual(report["database"]["journal_mode"], "wal")
            self.assertFalse(
                report["footprint"]["wal_accounting"]
                ["wal_frames_in_sqlite_page_count"]
            )
            if report["dbstat"]["available"]:
                self.assertTrue(report["dbstat"]["coverage"]["complete"])
                self.assertEqual(
                    report["dbstat"]["attributed_pages"],
                    report["database"]["page_count"] - free_pages,
                )
            else:
                self._assert_dbstat_unavailable(report)
            # The free pages are reusable by later inserts without file growth.
            connection = sqlite3.connect(db)
            try:
                connection.executemany(
                    "INSERT INTO agenturm_observations(event_id, payload) VALUES (?, ?)",
                    [(f"refill-{index}", "y" * 600) for index in range(600)],
                )
                connection.commit()
                refill = profile.profile_database(db, include_dbstat=True)
            finally:
                connection.close()
            self.assertLessEqual(db.stat().st_size, after_delete_size)
            self.assertLess(refill["database"]["free_pages"], free_pages)

    def test_v2_a02_missing(self):
        with _temporary_directory() as tmp:
            missing = Path(tmp) / "absent.sqlite"
            before_entries = sorted(path.name for path in Path(tmp).iterdir())
            result = subprocess.run(
                [sys.executable, "-B", str(SCRIPT), "--db", str(missing)],
                capture_output=True, text=True, timeout=10,
            )
            self.assertNotEqual(result.returncode, 0)
            report = json.loads(result.stdout)
            self.assertEqual(report["schema"], profile.SCHEMA)
            self.assertEqual(report["status"], "missing")
            self.assertEqual(report["database"]["present"], False)
            self.assertIsNone(report["database"]["page_count"])
            self.assertIsNone(report["database"]["page_size"])
            self.assertIsNone(report["database"]["free_pages"])
            self.assertIsNone(report["ratios"]["bytes_per_observation"]["value"])
            self.assertTrue(report["ratios"]["bytes_per_observation"]["reason"])
            self.assertEqual(report["dbstat"]["requested"], False)
            self.assertFalse(missing.exists())
            self.assertEqual(sorted(path.name for path in Path(tmp).iterdir()),
                             before_entries)

            missing_requested = profile.profile_database(
                missing, include_dbstat=True
            )
            self.assertEqual(missing_requested["status"], "missing")
            self.assertEqual(missing_requested["dbstat"]["requested"], True)
            self.assertFalse(missing_requested["dbstat"]["available"])
            self._assert_dbstat_unavailable(missing_requested)

            existing = _make_plain_db(Path(tmp) / "existing.sqlite", rows=30)
            with mock.patch.object(
                profile,
                "_collect_dbstat",
                side_effect=sqlite3.OperationalError("no such table: dbstat"),
            ):
                partial = profile.profile_database(
                    existing, include_dbstat=True, observations=30, turns=15
                )
            self.assertEqual(partial["status"], "ok")
            self.assertIsInstance(partial["database"]["page_count"], int)
            self.assertIsInstance(partial["database"]["free_pages"], int)
            self.assertEqual(partial["dbstat"]["available"], False)
            self.assertIn("unavailable", partial["dbstat"]["reason"])
            self.assertFalse(partial["dbstat"]["coverage"]["complete"])
            self.assertIsNone(partial["dbstat"]["coverage"]["attributed_pages"])
            self.assertIsNone(partial["dbstat"]["attributed_pages"])
            while partial["dbstat"]["categories"]:
                category = partial["dbstat"]["categories"].popitem()[1]
                self.assertIsNone(category["pages"])
                self.assertIsNone(category["bytes"])
                self.assertTrue(category["reason"])
            self.assertIsInstance(
                partial["ratios"]["bytes_per_observation"]["value"], float
            )

            # An arbitrary SQL failure is not misreported as a SQLite build
            # lacking dbstat; it gets its own honest fixed reason.
            with mock.patch.object(
                profile,
                "_collect_dbstat",
                side_effect=sqlite3.OperationalError("synthetic SQL failure"),
            ):
                sql_error = profile.profile_database(
                    existing, include_dbstat=True, observations=30, turns=15
                )
            self.assertEqual(sql_error["status"], "ok")
            self.assertTrue(sql_error["dbstat"]["requested"])
            self.assertFalse(sql_error["dbstat"]["available"])
            self.assertNotIn(
                "unavailable in this SQLite build", sql_error["dbstat"]["reason"]
            )
            self.assertTrue(sql_error["dbstat"]["reason"])
            self._assert_dbstat_unavailable(sql_error)

            # Partial attribution: available dbstat that omits pages is
            # reported as incomplete coverage, never as full or zero.
            with mock.patch.object(
                profile,
                "_collect_dbstat",
                return_value=(
                    {"tables": {"pages": 1, "bytes": 4096}},
                    1,
                    4096,
                ),
            ):
                partial_coverage = profile.profile_database(
                    existing, include_dbstat=True, observations=30, turns=15
                )
            coverage = partial_coverage["dbstat"]["coverage"]
            self.assertTrue(partial_coverage["dbstat"]["available"])
            self.assertFalse(coverage["complete"])
            self.assertEqual(coverage["attributed_pages"], 1)
            self.assertEqual(
                coverage["unattributed_pages"], coverage["used_pages"] - 1
            )
            self.assertTrue(coverage["unattributed_bytes"] > 0)
            self.assertIn("part", coverage["reason"])
            self.assertEqual(
                partial_coverage["dbstat"]["categories"]["tables"]["pages"], 1
            )

    def test_v2_a02_privacy(self):
        sentinel_path = "SENTINEL-PATH-7f31"
        sentinel_id = "SENTINEL-ID-9a42"
        sentinel_content = "SENTINEL-CONTENT-c8d3"
        with _temporary_directory() as tmp:
            root = Path(tmp) / f"dir-{sentinel_path}"
            root.mkdir(mode=0o700)
            db = root / f"{sentinel_path}.sqlite"
            connection = sqlite3.connect(db)
            try:
                connection.execute(
                    "CREATE TABLE agenturm_observations "
                    "(event_id TEXT, session_id TEXT, kind_json TEXT, payload TEXT)"
                )
                connection.execute(
                    "INSERT INTO agenturm_observations VALUES (?, ?, ?, ?)",
                    (sentinel_id, sentinel_id + "-session", sentinel_content,
                     sentinel_content * 2),
                )
                safe_table = sentinel_id.replace("-", "_")
                connection.execute(
                    f'CREATE TABLE "{safe_table}" (payload TEXT)'
                )
                connection.execute(
                    f'INSERT INTO "{safe_table}" VALUES (?)', (sentinel_content,)
                )
                connection.commit()
            finally:
                connection.close()
            (Path(str(db) + ".workspace.sqlite")).write_bytes(sentinel_content.encode())
            baseline = root / f"baseline-{sentinel_path}.json"
            _write_baseline(
                baseline,
                raw_bytes=1,
                observations=1,
                turns=1,
                extra={"note": sentinel_content},
            )
            result = subprocess.run(
                [sys.executable, "-B", str(SCRIPT), "--db", str(db), "--dbstat",
                 "--observations", "1", "--turns", "2", "--baseline", str(baseline)],
                capture_output=True, text=True, timeout=10,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            output = result.stdout + result.stderr
            for sentinel in (sentinel_path, sentinel_id, sentinel_content, str(db),
                             str(baseline)):
                self.assertNotIn(sentinel, output)
            report = json.loads(result.stdout)
            self.assertEqual(report["status"], "ok")
            if report["dbstat"]["available"]:
                self.assertTrue(report["dbstat"]["coverage"]["complete"])
            else:
                self._assert_dbstat_unavailable(report)
            self.assertEqual(report["files"]["sidecars"]["workspace_ledger"]["bytes"],
                             len(sentinel_content.encode()))

    def test_v2_a02_baseline_controls(self):
        with _temporary_directory() as tmp:
            db = _make_plain_db(Path(tmp) / "history.sqlite", rows=50)
            current = profile.profile_database(db, observations=50, turns=25)
            raw = current["footprint"]["raw_allocation_bytes"]
            self.assertEqual(
                current["ratios"]["bytes_per_observation"]["value"], raw / 50
            )
            baseline = _write_baseline(
                Path(tmp) / "baseline.json",
                raw_bytes=raw // 2,
                observations=25,
                turns=10,
            )
            report = profile.profile_database(
                db, observations=50, turns=25, baseline=baseline
            )
            growth = report["ratios"]["baseline_growth_per_1000_turns"]
            self.assertAlmostEqual(
                growth["value"], (raw - raw // 2) / (25 - 10) * 1000
            )
            self.assertEqual(growth["delta_turns"], 15)
            self.assertEqual(growth["delta_bytes"], raw - raw // 2)

            # Deliberate negative controls: no turn delta, unsupported baseline.
            same = _write_baseline(
                Path(tmp) / "same.json",
                raw_bytes=raw,
                observations=50,
                turns=25,
            )
            no_delta = profile.profile_database(
                db, observations=50, turns=25, baseline=same
            )["ratios"]["baseline_growth_per_1000_turns"]
            self.assertIsNone(no_delta["value"])
            self.assertIn("does not exceed", no_delta["reason"])

            unsupported = _write_baseline(
                Path(tmp) / "old.json",
                raw_bytes=raw,
                observations=50,
                turns=10,
                schema="agenturm-storage-v2-profile/0",
            )
            rejected = profile.profile_database(
                db, observations=50, turns=25, baseline=unsupported
            )
            rejected_growth = rejected["ratios"]["baseline_growth_per_1000_turns"]
            self.assertIsNone(rejected_growth["value"])
            self.assertEqual(rejected["baseline"]["valid"], False)
            self.assertIn("schema", rejected_growth["reason"])

    def test_v2_a02_baseline_hostile(self):
        with _temporary_directory() as tmp:
            db = _make_plain_db(Path(tmp) / "history.sqlite", rows=30)
            raw = profile.profile_database(db)["footprint"]["raw_allocation_bytes"]

            # Python's integer string limit rejects 5,000 digits during
            # parsing; this must become a structured invalid baseline.
            digits = Path(tmp) / "digits.json"
            digits.write_text(
                '{"schema":"%s","footprint":{"raw_allocation_bytes":%s},'
                '"workload":{"observations":30,"turns":20}}'
                % (profile.SCHEMA, "9" * 5000),
                encoding="utf-8",
            )
            report = profile.profile_database(
                db, observations=30, turns=20, baseline=digits
            )
            self.assertEqual(report["status"], "ok")
            self.assertEqual(report["baseline"]["supplied"], True)
            self.assertEqual(report["baseline"]["valid"], False)
            self.assertTrue(report["baseline"]["reason"])
            self.assertIsNone(report["baseline"]["raw_allocation_bytes"])
            growth = report["ratios"]["baseline_growth_per_1000_turns"]
            self.assertIsNone(growth["value"])
            self.assertTrue(growth["reason"])
            result = subprocess.run(
                [sys.executable, "-B", str(SCRIPT), "--db", str(db),
                 "--observations", "30", "--turns", "20", "--baseline", str(digits)],
                capture_output=True, text=True, timeout=10,
            )
            self.assertEqual(result.returncode, 0)
            parsed = json.loads(result.stdout)
            self.assertEqual(parsed["baseline"]["valid"], False)
            self.assertNotIn("Traceback", result.stdout + result.stderr)

            # Deeply nested JSON raises RecursionError in json.loads.
            nested = Path(tmp) / "nested.json"
            nested.write_text("[" * 4000 + "]" * 4000, encoding="utf-8")
            nested_report = profile.profile_database(
                db, observations=30, turns=20, baseline=nested
            )
            self.assertEqual(nested_report["baseline"]["valid"], False)
            self.assertTrue(nested_report["baseline"]["reason"])
            self.assertIsNone(
                nested_report["ratios"]["baseline_growth_per_1000_turns"]["value"]
            )

            # A 4,001-digit integer parses under the digit limit but must be
            # rejected before overflow-prone arithmetic.
            enormous = Path(tmp) / "enormous.json"
            enormous.write_text(
                '{"schema":"%s","footprint":{"raw_allocation_bytes":%s},'
                '"workload":{"observations":30,"turns":20}}'
                % (profile.SCHEMA, "1" + "0" * 4000),
                encoding="utf-8",
            )
            enormous_report = profile.profile_database(
                db, observations=30, turns=20, baseline=enormous
            )
            self.assertEqual(enormous_report["baseline"]["valid"], False)
            self.assertTrue(enormous_report["baseline"]["reason"])
            self.assertIsNone(
                enormous_report["ratios"]["baseline_growth_per_1000_turns"]["value"]
            )
            json.dumps(enormous_report, allow_nan=False)

            # Largest supported signed-64-bit counts still yield finite,
            # serializable ratios rather than overflow.
            max_integer = 2**63 - 1
            largest = _write_baseline(
                Path(tmp) / "largest.json",
                raw_bytes=max_integer,
                observations=max_integer,
                turns=max_integer - 1,
            )
            largest_report = profile.profile_database(
                db,
                observations=max_integer,
                turns=max_integer,
                baseline=largest,
            )
            largest_growth = largest_report["ratios"][
                "baseline_growth_per_1000_turns"
            ]
            self.assertEqual(largest_growth["delta_turns"], 1)
            self.assertEqual(largest_growth["delta_bytes"], raw - max_integer)
            self.assertTrue(math.isfinite(largest_growth["value"]))
            per_observation = largest_report["ratios"]["bytes_per_observation"]
            self.assertTrue(math.isfinite(per_observation["value"]))
            json.dumps(largest_report, allow_nan=False)

    def test_v2_a02_read_only_and_categories(self):
        with _temporary_directory() as tmp:
            db = Path(tmp) / "history.sqlite"
            connection = sqlite3.connect(db)
            try:
                connection.execute("PRAGMA page_size=4096")
                connection.executescript(
                    """
                    CREATE TABLE agenturm_observations (
                        source_id TEXT, event_id TEXT, revision INTEGER,
                        payload TEXT, kind_json TEXT,
                        PRIMARY KEY(source_id, event_id, revision)
                    );
                    CREATE INDEX agenturm_observations_by_time
                        ON agenturm_observations(event_id, revision);
                    CREATE TABLE agenturm_ingest_receipts (
                        request_id TEXT PRIMARY KEY, source_id TEXT
                    );
                    CREATE TABLE agenturm_history_batches (
                        sequence INTEGER PRIMARY KEY, request_id TEXT UNIQUE
                    );
                    CREATE TABLE agenturm_retired_observations (
                        source_id TEXT, event_id TEXT, revision INTEGER,
                        PRIMARY KEY(source_id, event_id, revision)
                    );
                    CREATE TABLE agenturm_store_meta (key TEXT PRIMARY KEY, value TEXT);
                    CREATE TABLE unrelated_fixture (value TEXT);
                    """
                )
                connection.executemany(
                    "INSERT INTO agenturm_observations VALUES (?, ?, ?, ?, ?)",
                    [("fixture.source", f"event-{index}", 0, "p" * 80,
                      '{"kind":"usage"}') for index in range(120)],
                )
                connection.executemany(
                    "INSERT INTO agenturm_ingest_receipts VALUES (?, ?)",
                    [(f"request-{index}", "fixture.source") for index in range(20)],
                )
                connection.executemany(
                    "INSERT INTO agenturm_history_batches(request_id) VALUES (?)",
                    [(f"request-{index}",) for index in range(20)],
                )
                connection.execute(
                    "INSERT INTO agenturm_retired_observations VALUES (?, ?, ?)",
                    ("fixture.source", "old-event", 0),
                )
                connection.execute(
                    "INSERT INTO agenturm_store_meta VALUES ('format', 'fixture')"
                )
                connection.execute(
                    "INSERT INTO unrelated_fixture VALUES (?)", ("x" * 50,)
                )
                connection.commit()
            finally:
                connection.close()
            before = _snapshot(tmp)
            report = profile.profile_database(
                db, include_dbstat=True, observations=120, turns=60
            )
            self.assertEqual(_snapshot(tmp), before)
            self.assertEqual(report["inspection"]["snapshot_copy"], True)
            if report["dbstat"]["available"]:
                self.assertTrue(report["dbstat"]["coverage"]["complete"])
                categories = report["dbstat"]["categories"]
                for name in ("tables", "indexes", "receipts", "retired_identities",
                             "auxiliary_metadata", "other"):
                    self.assertIn(name, categories)
                    self.assertIsInstance(categories[name]["pages"], int)
                    self.assertIsInstance(categories[name]["bytes"], int)
                for name in ("tables", "indexes", "receipts", "retired_identities",
                             "auxiliary_metadata"):
                    self.assertGreater(categories[name]["bytes"], 0, name)
                self.assertEqual(
                    sum(category["pages"] for category in categories.values()),
                    report["database"]["page_count"] - report["database"]["free_pages"],
                )
            else:
                self._assert_dbstat_unavailable(report)

            # A clean WAL-format store with no sidecars stays sidecar-free.
            wal_db = Path(tmp) / "offline-wal.sqlite"
            connection = sqlite3.connect(wal_db)
            try:
                connection.execute("PRAGMA journal_mode=WAL")
                connection.execute("CREATE TABLE fixture (value TEXT)")
                connection.execute("INSERT INTO fixture VALUES ('synthetic')")
                connection.commit()
            finally:
                connection.close()
            for suffix in ("-wal", "-shm"):
                sidecar = Path(str(wal_db) + suffix)
                if sidecar.exists():
                    sidecar.unlink()
            entries = sorted(path.name for path in Path(tmp).iterdir())
            offline = profile.profile_database(wal_db, include_dbstat=True)
            self.assertEqual(offline["status"], "ok")
            self.assertEqual(
                sorted(path.name for path in Path(tmp).iterdir()), entries
            )


if __name__ == "__main__":
    unittest.main()
