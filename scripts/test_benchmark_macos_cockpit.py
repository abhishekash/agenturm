"""Local tests for the D-035 macOS benchmark harness (standard library only)."""

import importlib.util
import json
from pathlib import Path
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
import unittest

sys.dont_write_bytecode = True
SCRIPT = Path(__file__).with_name("benchmark-macos-cockpit.py")
spec = importlib.util.spec_from_file_location("benchmark_macos_cockpit", SCRIPT)
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)


class SummaryTests(unittest.TestCase):
    def test_sample_summary_reports_tail_only_with_enough_samples(self):
        one = bench.summarize([12.5])
        self.assertEqual(one["samples"], 1)
        self.assertEqual(one["median"], 12.5)
        self.assertIsNone(one["p95"])
        many = bench.summarize(list(range(1, 21)))
        self.assertEqual(many["samples"], 20)
        self.assertEqual(many["median"], 10.5)
        self.assertEqual(many["p95"], 19)
        self.assertEqual(many["max"], 20)

    def test_resource_summary_distinguishes_counters_and_leak_check(self):
        samples = [
            {
                "cpu_s": 1.0,
                "rss_bytes": 1000,
                "disk_read_bytes": 100,
                "wakeups": 10,
                "open_fds": 8,
                "threads": 2,
                "wakeups_source": "proxy",
                "disk_source": "proc",
                "unavailable": [],
            },
            {
                "cpu_s": 1.5,
                "rss_bytes": 1200,
                "disk_read_bytes": 140,
                "wakeups": 16,
                "open_fds": 9,
                "threads": 2,
                "wakeups_source": "proxy",
                "disk_source": "proc",
                "unavailable": [],
            },
        ]
        summary = bench.summarize_resources(samples, 2.0, "idle", "ui", "idle")
        self.assertEqual(summary["samples"], 2)
        self.assertEqual(summary["cpu_percent"], 25.0)
        self.assertEqual(summary["rss_peak_bytes"], 1200)
        self.assertEqual(summary["disk_read_bytes"], 40)
        self.assertEqual(summary["disk_read_bytes_per_s"], 20.0)
        self.assertEqual(summary["wakeups"], 6)
        self.assertEqual(summary["open_fds_max"], 9)
        self.assertEqual(summary["open_fds_delta"], 1)
        self.assertTrue(summary["leak_ok"])
        # Unsupported metrics stay absent rather than fabricated.
        unknown = bench.summarize_resources(
            [{"unavailable": ["unsupported platform"]}], 1.0, "idle", "ui", "idle"
        )
        self.assertIsNone(unknown["cpu_percent"])
        self.assertIsNone(unknown["open_fds_max"])
        self.assertEqual(unknown["unavailable"], ["unsupported platform"])


class FixtureTests(unittest.TestCase):
    def test_pi_fixture_is_deterministic_and_seed_scoped(self):
        with tempfile.TemporaryDirectory(prefix="agenturm-d035-test-") as directory:
            root = Path(directory)
            first = bench.write_pi_fixture(root / "first.jsonl", 35035)
            second = bench.write_pi_fixture(root / "second.jsonl", 35035)
            other = bench.write_pi_fixture(root / "other.jsonl", 35036)
            self.assertEqual(first.read_bytes(), second.read_bytes())
            self.assertNotEqual(first.read_bytes(), other.read_bytes())
            text = first.read_text(encoding="utf-8")
            self.assertIn("Prompt beta 5035", text)
            self.assertNotIn("ghp_", text)

    def test_source_state_and_collection_config_are_synthetic_and_bounded(self):
        with tempfile.TemporaryDirectory(prefix="agenturm-d035-test-") as directory:
            root = Path(directory)
            source = root / "source"
            bench.write_source_state(source, 5, 2)
            self.assertEqual((source / "count").read_text(), "5\n")
            self.assertEqual((source / "sessions").read_text(), "2\n")
            false_bin = root / "bin"
            false_bin.mkdir()
            for name in ("agenturm-plugin-host", "agenturm-pi-harness"):
                path = false_bin / name
                path.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
                path.chmod(0o700)
            adapter = root / "adapter.py"
            adapter.write_text("#!/usr/bin/env python3\n", encoding="utf-8")
            adapter.chmod(0o700)
            config = bench.write_collection_config(
                root / "state",
                false_bin,
                adapter,
                source_root=source,
            )
            payload = json.loads(config.read_text(encoding="utf-8"))
            self.assertEqual(payload["version"], 2)
            self.assertEqual(len(payload["sources"]), 1)
            self.assertEqual(payload["sources"][0]["source_id"], bench.FIXTURE_SOURCE_ID)
            plugin = json.loads((root / "state" / "plugins.json").read_text(encoding="utf-8"))
            self.assertEqual(plugin["plugins"][0]["plugin_id"], bench.FIXTURE_ADAPTER_PLUGIN)

    def test_synthetic_adapter_protocol_is_deterministic_and_missing_root_safe(self):
        with tempfile.TemporaryDirectory(prefix="agenturm-d035-test-") as directory:
            root = Path(directory)
            source = root / "source"
            bench.write_source_state(source, 3, 2)
            adapter = Path(__file__).with_name("benchmark_macos_source.py")
            env = {
                "PATH": "/usr/bin:/bin",
                "AGENTURM_PLUGIN_SOURCE_ROOT": str(source),
            }
            process = subprocess.Popen(
                [sys.executable, str(adapter)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                env=env,
            )

            def send(value):
                payload = json.dumps(value).encode()
                process.stdin.write(struct.pack(">I", len(payload)) + payload)
                process.stdin.flush()

            def request(value):
                send(value)
                prefix = process.stdout.read(4)
                length = struct.unpack(">I", prefix)[0]
                return json.loads(process.stdout.read(length))

            try:
                hello = request({"type": "hello"})
                self.assertEqual(hello["plugin_id"], bench.FIXTURE_ADAPTER_PLUGIN)
                first = request(
                    {"type": "poll", "source_id": "s", "cursor": "", "max_records": 2}
                )
                self.assertEqual(first["cursor"], "2")
                self.assertEqual([r["event_id"] for r in first["records"]],
                                 ["bench-event-1", "bench-event-2"])
                self.assertEqual(first["records"][0]["identity"]["session_id"], "bench-000")
                self.assertEqual(first["records"][1]["identity"]["session_id"], "bench-001")
                send({"type": "ack", "source_id": "s", "cursor": "2"})
                rest = request({"type": "poll", "source_id": "s", "cursor": "2", "max_records": 2})
                self.assertEqual(rest["cursor"], "3")
                self.assertEqual(len(rest["records"]), 1)
                (source / "count").unlink()
                missing = request({"type": "poll", "source_id": "s", "cursor": "3", "max_records": 2})
                self.assertEqual(missing["cursor"], "3")
                self.assertEqual(missing["records"], [])
            finally:
                try:
                    payload = json.dumps({"type": "stop"}).encode()
                    process.stdin.write(struct.pack(">I", len(payload)) + payload)
                    process.stdin.flush()
                except (BrokenPipeError, OSError):
                    pass
                process.stdin.close()
                process.wait(timeout=5)
                process.stdout.close()

    def test_scenarios_and_work_dir_reject_unsafe_inputs(self):
        self.assertEqual(bench.parse_scenarios("idle,high-rate"), ["idle", "high-rate"])
        self.assertEqual(bench.parse_scenarios("all"), list(bench.ALL_SCENARIOS))
        with self.assertRaises(ValueError):
            bench.parse_scenarios("unknown")
        with tempfile.TemporaryDirectory(prefix="agenturm-d035-test-") as directory:
            root = Path(directory)
            (root / "occupied").write_text("keep", encoding="utf-8")
            with self.assertRaises(ValueError):
                bench.validate_work_dir(root)

    def test_sqlite_drain_invariants_detect_duplicates_and_misses(self):
        with tempfile.TemporaryDirectory(prefix="agenturm-d035-test-") as directory:
            db = Path(directory) / "history.sqlite"
            connection = sqlite3.connect(db)
            connection.execute(
                "CREATE TABLE agenturm_observations(source_id TEXT, event_id TEXT)"
            )
            connection.execute(
                "CREATE TABLE agenturm_source_state(source_id TEXT PRIMARY KEY, cursor TEXT)"
            )
            connection.executemany(
                "INSERT INTO agenturm_observations VALUES(?, ?)",
                [("s", "e1"), ("s", "e2"), ("s", "e2")],
            )
            connection.execute(
                "INSERT INTO agenturm_source_state VALUES('s', '3')"
            )
            connection.commit()
            connection.close()
            state = bench.source_state(db, "s")
            self.assertEqual(state, {"rows": 3, "distinct": 2, "cursor": "3"})
            self.assertEqual(bench.history_counts(db)["observations"], 0)


class BudgetTests(unittest.TestCase):
    def sample_report(self, value):
        return {
            "measurements": [
                {
                    "scenario": "large-history",
                    "role": "ui",
                    "arm": "warm",
                    "metric": "first_roster_warm_ms",
                    "unit": "ms",
                    "samples": 12,
                    "min": value,
                    "median": value,
                    "p95": value,
                    "max": value,
                    "values": [value] * 12,
                },
                {
                    "scenario": "prompt-rename",
                    "role": "ui",
                    "arm": "warm",
                    "metric": "rename_refresh_ms",
                    "unit": "ms",
                    "samples": 12,
                    "min": value,
                    "median": value,
                    "p95": value,
                    "max": value,
                    "values": [value] * 12,
                },
            ],
            "resources": [],
            "drains": [{"scenario": "high-rate", "role": "collector", "arm": "event", "passed": True}],
            "process_lifecycle": [],
        }

    def test_budget_pass_and_fail(self):
        passed = bench.evaluate_report(self.sample_report(100.0), None)
        self.assertEqual(passed["regressions"], [])
        self.assertIsNone(passed["blocker_target"])
        failed = bench.evaluate_report(self.sample_report(600.0), None)
        self.assertTrue(failed["regressions"])
        self.assertEqual(failed["blocker_target"], "D-036")

    def test_baseline_tolerance_and_drain_binding(self):
        baseline = self.sample_report(100.0)
        candidate = self.sample_report(120.0)
        report = bench.evaluate_report(candidate, baseline)
        self.assertEqual(report["regressions"], [])
        decisions = {
            (item["scenario"], item["metric"]): item["decision"]
            for item in report["budget_decisions"]
        }
        self.assertEqual(decisions[("prompt-rename", "rename_refresh_ms")], "pass")
        worse = bench.evaluate_report(self.sample_report(160.0), baseline)
        self.assertTrue(any(item["metric"] == "rename_refresh_ms" for item in worse["regressions"]))
        broken = self.sample_report(100.0)
        broken["drains"][0]["passed"] = False
        report = bench.evaluate_report(broken, baseline)
        self.assertEqual(report["blocker_target"], "D-036")
        self.assertTrue(any(item["metric"] == "drain" for item in report["regressions"]))

    def test_report_strip_guard_rejects_prompt_text_and_paths(self):
        bench.assert_report_stripped({"ok": True}, "/tmp/example-work")
        with self.assertRaises(RuntimeError):
            bench.assert_report_stripped({"prompt": "Prompt beta 5035"}, "/tmp/example-work")
        with self.assertRaises(RuntimeError):
            bench.assert_report_stripped({"path": "/tmp/example-work/file"}, "/tmp/example-work")

    def test_resource_sampler_reads_live_linux_process(self):
        process = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(0.4)"]
        )
        try:
            sampler = bench.ResourceSampler(process.pid)
            first = sampler.sample()
            time.sleep(0.15)
            second = sampler.sample()
            if sys.platform.startswith("linux"):
                self.assertIsNotNone(first["cpu_s"])
                self.assertIsNotNone(first["open_fds"])
                self.assertGreaterEqual(second["cpu_s"], first["cpu_s"])
        finally:
            process.wait(timeout=5)
            process.kill()


if __name__ == "__main__":
    unittest.main()
