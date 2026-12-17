"""Focused tests for the A05 storage engine and compression layout comparison.

All fixtures are deterministic synthetic records under disposable temporary
directories. No operator or provider data is read or written.
"""

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
SCRIPT = Path(__file__).with_name("storage_v2_compare.py")
spec = importlib.util.spec_from_file_location("storage_v2_compare", SCRIPT)
compare = importlib.util.module_from_spec(spec)
spec.loader.exec_module(compare)


def _temporary_directory():
    root = Path("/tmp/opencode")
    return tempfile.TemporaryDirectory(dir=root if root.is_dir() else None)


def _base_report(engine, fixture, checks=None, bytes_total=1000, measurements=None,
                 production_ready=True):
    measurement_defaults = {
        "ingest": 1.0,
        "random_lookup": 1.0,
        "page_order": 1.0,
        "concurrent_reader": 1.0,
        "backup": 1.0,
        "maintenance": 1.0,
    }
    if measurements is not None:
        measurement_defaults.update(measurements)
    parity_checks = {
        "random_lookup": True,
        "page_order": True,
        "replay": True,
        "concurrent_reader": True,
        "backup_restore": True,
        "maintenance_preserved": True,
    }
    if checks:
        parity_checks.update(checks)
    return {
        "schema": compare.ENGINE_SCHEMA,
        "engine": engine,
        "status": "ok",
        "reason": None,
        "fixture": {
            "name": fixture["name"],
            "seed": fixture["seed"],
            "fixture_digest": fixture["fixture_digest"],
            "logical_digest": fixture["logical_digest"],
            "row_count": fixture["row_count"],
            "batch_count": fixture["batch_count"],
        },
        "storage": compare.build_storage_accounting({
            "status": "ok",
            "reason": None,
            "files": [{"path": "history.sqlite", "role": "main", "bytes": bytes_total,
                       "allocated_bytes": bytes_total, "sha256": "0" * 64}],
            "raw_bytes": bytes_total,
            "allocated_bytes": bytes_total,
            "roles": {"main": {"files": 1, "bytes": bytes_total,
                               "allocated_bytes": bytes_total}},
            "included_once": True,
            "double_counted": False,
        }),
        "measurements_ms": measurement_defaults,
        "checks": parity_checks,
        "production_ready": production_ready,
        "production_reason": None,
    }


class MismatchTests(unittest.TestCase):
    def test_v2_a05_mismatch(self):
        fixture_a = compare.build_fixture("tiny-smoke", 35035)
        fixture_b = compare.build_fixture("tiny-smoke", 35036)
        self.assertNotEqual(fixture_a["fixture_digest"], fixture_b["fixture_digest"])
        self.assertNotEqual(fixture_a["logical_digest"], fixture_b["logical_digest"])

        with _temporary_directory() as tmp:
            path = Path(tmp) / "fixture.json"
            compare.write_fixture(fixture_a, path)
            # A fixture whose declared digest was swapped for another seed's
            # digest must be rejected, even though its JSON is well formed.
            tampered = json.loads(path.read_text(encoding="utf-8"))
            tampered["fixture_digest"] = fixture_b["fixture_digest"]
            path.write_text(json.dumps(tampered), encoding="utf-8")
            with self.assertRaises(compare.FixtureDigestMismatch):
                compare.load_fixture_file(path)

            # A different seed's row payload under the original manifest is
            # also rejected by recomputation.
            swapped = json.loads(compare.write_fixture(
                fixture_b, Path(tmp) / "swap.json"
            ).read_text(encoding="utf-8"))
            swapped["fixture_digest"] = fixture_a["fixture_digest"]
            (Path(tmp) / "swap.json").write_text(json.dumps(swapped), encoding="utf-8")
            with self.assertRaises(compare.FixtureDigestMismatch):
                compare.load_fixture_file(Path(tmp) / "swap.json")

        with self.assertRaises(compare.FixtureDigestMismatch):
            compare.require_fixture_digest(fixture_a, fixture_b["fixture_digest"])
        # Positive control: the same valid fixture round-trips and matches its
        # own digest.
        with _temporary_directory() as tmp:
            path = compare.write_fixture(fixture_a, Path(tmp) / "valid.json")
            loaded = compare.load_fixture_file(path)
            self.assertEqual(loaded, fixture_a)
            compare.require_fixture_digest(loaded, fixture_a["fixture_digest"])
            # Malformed rows are rejected as digest mismatches, not raw crashes.
            bad = json.loads(path.read_text(encoding="utf-8"))
            del bad["rows"][0]["event_id"]
            path.write_text(json.dumps(bad), encoding="utf-8")
            with self.assertRaises(compare.FixtureDigestMismatch):
                compare.load_fixture_file(path)

        report_a = compare.apply_parity(
            _base_report("sqlite-current", fixture_a),
            fixture_a["fixture_digest"], fixture_a["logical_digest"],
        )
        report_b = compare.apply_parity(
            _base_report("sqlite-compact", fixture_b),
            fixture_b["fixture_digest"], fixture_b["logical_digest"],
        )
        with self.assertRaises(compare.FixtureDigestMismatch):
            compare.compare_reports(
                [report_a, report_b],
                fixture_a["fixture_digest"], fixture_a["logical_digest"],
            )

        with _temporary_directory() as tmp:
            work = Path(tmp) / "work"
            with self.assertRaises(compare.FixtureDigestMismatch):
                compare.run_engine(
                    "sqlite-current", fixture_a, work,
                    expected_fixture_digest=fixture_b["fixture_digest"],
                )
            self.assertFalse(work.exists())


class OverheadTests(unittest.TestCase):
    def _write(self, root, relative, size, fill):
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(fill * size)
        return path

    def test_v2_a05_overhead(self):
        with _temporary_directory() as tmp:
            root = Path(tmp) / "layout"
            root.mkdir()
            files = {
                "history.sqlite": 1000,
                "history.sqlite-wal": 200,
                "history.sqlite-shm": 64,
                "history.sqlite-journal": 32,
                "history.sqlite.workspace.sqlite": 50,
                "locators.idx": 20,
                "index.bin": 10,
                "extra.dat": 7,
            }
            for index, (name, size) in enumerate(files.items()):
                self._write(root, name, size, bytes([65 + index]))
            inventory = compare.inventory_layout(root)
            self.assertEqual(inventory["status"], "ok")
            self.assertEqual(inventory["raw_bytes"], sum(files.values()))
            self.assertTrue(inventory["included_once"])
            self.assertFalse(inventory["double_counted"])
            listed = [entry["path"] for entry in inventory["files"]]
            self.assertEqual(sorted(listed), sorted(files))
            self.assertEqual(len(listed), len(set(listed)))
            role_total = sum(role["bytes"] for role in inventory["roles"].values())
            self.assertEqual(role_total, sum(files.values()))
            by_path = {entry["path"]: entry for entry in inventory["files"]}
            self.assertEqual(by_path["history.sqlite"]["role"], "main")
            self.assertEqual(by_path["history.sqlite-wal"]["role"], "wal")
            self.assertEqual(by_path["history.sqlite-shm"]["role"], "shm")
            self.assertEqual(by_path["history.sqlite-journal"]["role"], "journal")
            self.assertEqual(by_path["history.sqlite.workspace.sqlite"]["role"], "sidecar")
            self.assertEqual(by_path["locators.idx"]["role"], "locator")
            self.assertEqual(by_path["index.bin"]["role"], "index")
            self.assertEqual(by_path["extra.dat"]["role"], "other")
            self.assertEqual(
                by_path["history.sqlite"]["sha256"],
                hashlib.sha256(b"A" * 1000).hexdigest(),
            )

            # dbstat-like breakdown is a subset of main and is never added a
            # second time to raw allocation.
            breakdown = {
                "main_table_bytes": 400,
                "index_bytes": 300,
                "replay_bytes": 100,
                "locator_bytes": 100,
                "free_page_bytes": 100,
            }
            accounting = compare.build_storage_accounting(inventory, breakdown)
            self.assertEqual(accounting["raw_allocation_bytes"], sum(files.values()))
            self.assertTrue(accounting["dbstat_subset_of_main"])
            self.assertTrue(accounting["included_once"])
            self.assertFalse(accounting["double_counted"])
            self.assertNotEqual(
                accounting["raw_allocation_bytes"],
                sum(files.values()) + sum(breakdown.values()),
            )

            # Missing layouts are unknown, never zero bytes.
            missing = compare.inventory_layout(Path(tmp) / "absent")
            self.assertEqual(missing["status"], "missing")
            self.assertIsNone(missing["raw_bytes"])
            missing_accounting = compare.build_storage_accounting(missing)
            self.assertIsNone(missing_accounting["raw_allocation_bytes"])
            self.assertTrue(missing_accounting["raw_allocation_reason"])
            self.assertNotEqual(missing_accounting["raw_allocation_bytes"], 0)

            # A symlink cannot smuggle the same inode in twice.
            link = root / "alias-idx"
            link.symlink_to(root / "index.bin")
            with self.assertRaises(compare.LayoutError):
                compare.inventory_layout(root)
            link.unlink()

            # A hard link alias is rejected for the same exact-once reason.
            hard = root / "alias-hard"
            os.link(root / "index.bin", hard)
            with self.assertRaises(compare.LayoutError):
                compare.inventory_layout(root)
            hard.unlink()

            # A dangling layout symlink is an error, not a missing layout.
            broken = Path(tmp) / "broken-layout"
            broken.symlink_to(Path(tmp) / "absent-target")
            with self.assertRaises(compare.LayoutError):
                compare.inventory_layout(broken)

    def test_v2_a05_overhead_zstd_blocks(self):
        fixture = compare.build_fixture("tiny-smoke", 35035)
        with _temporary_directory() as tmp:
            work = Path(tmp) / "zstd"
            report = compare.run_engine("sqlite-zstd-blocks", fixture, work)
            self.assertEqual(report["status"], "ok", report.get("reason"))
            storage = report["storage"]
            inventory = compare.inventory_layout(report["_layout_dir"])
            self.assertEqual(storage["raw_allocation_bytes"], inventory["raw_bytes"])
            self.assertFalse(storage["double_counted"])
            self.assertTrue(storage["dbstat_subset_of_main"])
            breakdown = storage["dbstat_breakdown"]
            self.assertGreater(breakdown["compressed_blocks_bytes"], 0)
            self.assertGreater(breakdown["locator_bytes"], 0)
            self.assertGreater(breakdown["replay_bytes"], 0)
            self.assertGreater(breakdown["index_bytes"], 0)
            subset = sum(breakdown.values())
            self.assertLessEqual(subset, storage["raw_allocation_bytes"])
            self.assertTrue(storage["included_once"])
            self.assertTrue(all(report["checks"][key] is True
                                for key in compare.REQUIRED_PARITY_CHECKS))
            self.assertTrue(report["parity"]["complete"])
            self.assertEqual(report["parity"]["classification"], "exploratory")
            self.assertFalse(report["production_ready"])
            for value in report["measurements_ms"].values():
                self.assertIsNotNone(value)
                self.assertGreater(value, 0)
            self.assertTrue(report["fresh_processes"])
            self.assertTrue(all(item["fresh_process"]
                                for item in report["fresh_processes"]))
            self.assertTrue(all(item["pid"] for item in report["fresh_processes"]))
            self.assertIn("history.sqlite", [item["path"] for item in report["layout_files"]])

    def test_v2_a05_compact_parity(self):
        fixture = compare.build_fixture("tiny-smoke", 35035)
        with _temporary_directory() as tmp:
            report = compare.run_engine(
                "sqlite-compact", fixture, Path(tmp) / "compact"
            )
            self.assertEqual(report["status"], "ok", report.get("reason"))
            self.assertTrue(all(report["checks"][key] is True
                                for key in compare.REQUIRED_PARITY_CHECKS))
            self.assertTrue(report["parity"]["complete"])
            self.assertEqual(report["parity"]["classification"], "exploratory")
            self.assertFalse(report["production_ready"])
            self.assertGreater(report["storage"]["raw_allocation_bytes"], 0)
            self.assertTrue(report["storage"]["included_once"])
            self.assertFalse(report["storage"]["double_counted"])
            self.assertTrue(report["storage"]["dbstat_subset_of_main"])
            for value in report["measurements_ms"].values():
                self.assertIsNotNone(value)
                self.assertGreater(value, 0)


class ParityTests(unittest.TestCase):
    def test_v2_a05_parity(self):
        fixture = compare.build_fixture("tiny-smoke", 35035)
        current = compare.apply_parity(
            _base_report("sqlite-current", fixture, bytes_total=4000),
            fixture["fixture_digest"], fixture["logical_digest"],
        )
        self.assertTrue(current["parity"]["complete"])
        self.assertEqual(current["parity"]["classification"], "equivalent")

        # A faster, smaller candidate with failed parity or exploratory status
        # must never win over the equivalent baseline.
        for label, checks, production_ready in (
            ("failed-page-order", {"page_order": False}, True),
            ("failed-replay", {"replay": False}, True),
            ("failed-lookup", {"random_lookup": False}, True),
            ("prototype-only", None, False),
            ("missing-measurement", None, True),
        ):
            measurements = {"backup": None} if label == "missing-measurement" else None
            candidate = compare.apply_parity(
                _base_report(
                    f"candidate-{label}", fixture, checks=checks,
                    bytes_total=100, measurements=measurements,
                    production_ready=production_ready,
                ),
                fixture["fixture_digest"], fixture["logical_digest"],
            )
            with self.subTest(label=label):
                self.assertFalse(
                    candidate["parity"]["complete"]
                    and candidate["parity"]["classification"] == "equivalent"
                )
                if label == "missing-measurement":
                    self.assertEqual(candidate["parity"]["classification"], "incomplete")
                if label == "prototype-only":
                    self.assertEqual(candidate["parity"]["classification"], "exploratory")
                result = compare.compare_reports(
                    [current, candidate],
                    fixture["fixture_digest"], fixture["logical_digest"],
                )
                self.assertEqual(result["status"], "ok")
                self.assertEqual(result["recommendation"]["engine"], "sqlite-current")
                excluded = {row["engine"]: row["reason"] for row in result["excluded"]}
                self.assertIn(candidate["engine"], excluded)

        # A fast candidate whose storage accounting is not exact-once cannot
        # win even when parity checks all pass.
        bad_storage = _base_report("candidate-bad-storage", fixture, bytes_total=10)
        bad_storage["storage"]["included_once"] = False
        bad_storage = compare.apply_parity(
            bad_storage, fixture["fixture_digest"], fixture["logical_digest"],
        )
        result = compare.compare_reports(
            [current, bad_storage], fixture["fixture_digest"],
            fixture["logical_digest"],
        )
        self.assertEqual(result["recommendation"]["engine"], "sqlite-current")
        self.assertIn(
            "candidate-bad-storage",
            {row["engine"] for row in result["excluded"]},
        )

        # A wrong logical digest is never equivalent even if every operation
        # reports success.
        wrong_digest = _base_report("candidate-wrong-digest", fixture, bytes_total=50)
        wrong_digest["fixture"]["logical_digest"] = "f" * 64
        wrong_digest = compare.apply_parity(
            wrong_digest, fixture["fixture_digest"], fixture["logical_digest"],
        )
        self.assertFalse(wrong_digest["parity"]["checks"]["logical_digest_match"])
        self.assertEqual(wrong_digest["parity"]["classification"], "exploratory")

        # Positive control: a fresh, production-ready candidate with full
        # parity and smaller counted bytes may win.
        better = compare.apply_parity(
            _base_report("candidate-equivalent", fixture, bytes_total=900),
            fixture["fixture_digest"], fixture["logical_digest"],
        )
        result = compare.compare_reports(
            [current, wrong_digest, better],
            fixture["fixture_digest"], fixture["logical_digest"],
        )
        self.assertEqual(result["recommendation"]["engine"], "candidate-equivalent")
        # If no candidate has full production parity, no recommendation is
        # produced.
        no_winner = compare.compare_reports(
            [wrong_digest], fixture["fixture_digest"], fixture["logical_digest"],
        )
        self.assertEqual(no_winner["status"], "no_recommendation")
        self.assertIsNone(no_winner["recommendation"])


class MissingTests(unittest.TestCase):
    def test_v2_a05_missing(self):
        fixture = compare.build_fixture("tiny-smoke", 35035)

        def missing_duckdb():
            raise ImportError("synthetic missing duckdb")

        with _temporary_directory() as tmp:
            work = Path(tmp) / "duckdb"
            report = compare.run_engine(
                "duckdb-parquet", fixture, work, duckdb_loader=missing_duckdb,
            )
            self.assertEqual(report["status"], "unsupported")
            self.assertTrue(report["reason"])
            self.assertIsNone(report["storage"]["raw_allocation_bytes"])
            self.assertIsNone(report["storage"]["disk_allocated_bytes"])
            for key in ("ingest", "random_lookup", "page_order",
                        "concurrent_reader", "backup", "maintenance"):
                self.assertIsNone(report["measurements_ms"][key], key)
            self.assertFalse(report["parity"]["complete"])
            self.assertEqual(report["parity"]["classification"], "unsupported")
            json.dumps(report, allow_nan=False)

            redb_work = Path(tmp) / "redb"
            redb_report = compare.run_engine(
                "redb", fixture, redb_work, redb_tool=None,
            )
            self.assertEqual(redb_report["status"], "unsupported")
            self.assertTrue(redb_report["reason"])
            self.assertIsNone(redb_report["storage"]["raw_allocation_bytes"])
            for value in redb_report["measurements_ms"].values():
                self.assertIsNone(value)
            self.assertFalse(redb_report["parity"]["complete"])

            # An unsupported engine is excluded from recommendations and is
            # never confused with a zero-byte or zero-time result.
            current = compare.apply_parity(
                _base_report("sqlite-current", fixture), fixture["fixture_digest"],
                fixture["logical_digest"],
            )
            result = compare.compare_reports(
                [current, report, redb_report],
                fixture["fixture_digest"], fixture["logical_digest"],
            )
            self.assertEqual(result["recommendation"]["engine"], "sqlite-current")
            for missing in (report, redb_report):
                self.assertIsNone(missing["measurements_ms"]["ingest"])
                self.assertIsNone(missing["storage"]["raw_allocation_bytes"])
            excluded = {row["engine"]: row for row in result["excluded"]}
            self.assertIn("duckdb-parquet", excluded)
            self.assertIn("redb", excluded)

            dolt = compare.assess_dolt(Path(tmp) / "no-such-dolt")
            self.assertEqual(dolt["status"], "unsupported")
            self.assertFalse(dolt["benchmarked"])
            self.assertTrue(dolt["reason"])
            self.assertIsNone(dolt["measurements"]["ingest_ms"])
            self.assertIsNotNone(dolt["assessment"])
            json.dumps(dolt, allow_nan=False)

            # Loader returning no module and a missing explicit tool path are
            # unsupported, with every measurement null.
            for loader in (lambda: None,):
                missing_module = compare.run_engine(
                    "duckdb-parquet", fixture, Path(tmp) / "duckdb-none",
                    duckdb_loader=loader,
                )
                self.assertEqual(missing_module["status"], "unsupported")
                self.assertTrue(missing_module["reason"])
                self.assertTrue(all(value is None for value in
                                    missing_module["measurements_ms"].values()))
                self.assertIsNone(missing_module["storage"]["raw_allocation_bytes"])

            missing_tool = compare.run_engine(
                "redb", fixture, Path(tmp) / "redb-missing-tool",
                redb_tool=Path(tmp) / "not-a-real-redb",
            )
            self.assertEqual(missing_tool["status"], "unsupported")
            self.assertTrue(all(value is None for value in
                                missing_tool["measurements_ms"].values()))

            # Separate Dolt evaluation checks availability but never invents
            # measurements or zero values.
            fake_dolt = Path(tmp) / "fake-dolt"
            fake_dolt.write_text("#!/bin/sh\necho 'dolt version 9.9.9'\n", encoding="utf-8")
            fake_dolt.chmod(0o700)
            assessed = compare.assess_dolt(fake_dolt)
            self.assertFalse(assessed["benchmarked"])
            self.assertEqual(assessed["status"], "not_benchmarked")
            self.assertTrue(all(value is None for value in
                                assessed["measurements"].values()))
            self.assertTrue(assessed["assessment"])


if __name__ == "__main__":
    unittest.main()
