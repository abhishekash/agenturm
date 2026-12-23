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
from unittest import mock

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
        self.assertIsNone(one["p99"])
        many = bench.summarize(list(range(1, 21)))
        self.assertEqual(many["samples"], 20)
        self.assertEqual(many["median"], 10.5)
        self.assertEqual(many["p95"], 19)
        self.assertEqual(many["p99"], 20)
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


class DarwinResourceTests(unittest.TestCase):
    def test_macos_rusage_v2_unpacks_synthetic_bytes(self):
        data = bytearray(160)
        struct.pack_into("<QQQQ", data, 16, 2_500_000_000, 1_500_000_000, 3, 4)
        struct.pack_into("<QQ", data, 64, 123_456, 999_999)
        struct.pack_into("<QQ", data, 144, 40_960, 8_192)
        parsed = bench.parse_macos_rusage_v2(bytes(data))
        self.assertEqual(
            parsed,
            {
                "cpu_s": 4.0,
                "rss_bytes": 123_456,
                "disk_read_bytes": 40_960,
                "disk_write_bytes": 8_192,
                "wakeups": 7,
            },
        )
        self.assertIsNone(bench.parse_macos_rusage_v2(b"short"))

    def test_darwin_snapshot_wires_rusage_fds_and_threads(self):
        sampler = bench.ResourceSampler(4242)
        sampler.system = "Darwin"
        sampler._macos_open_fds = lambda: 9
        sampler._macos_rusage = lambda: {
            "cpu_s": 1.5,
            "rss_bytes": 2048,
            "disk_read_bytes": 512,
            "wakeups": 3,
        }
        with mock.patch.object(bench.subprocess, "check_output", return_value="5\n"):
            snapshot = sampler.snapshot()
        self.assertEqual(snapshot["cpu_s"], 1.5)
        self.assertEqual(snapshot["rss_bytes"], 2048)
        self.assertEqual(snapshot["disk_read_bytes"], 512)
        self.assertEqual(snapshot["wakeups"], 3)
        self.assertEqual(snapshot["open_fds"], 9)
        self.assertEqual(snapshot["threads"], 5)
        self.assertEqual(snapshot["unavailable"], [])

    def test_darwin_snapshot_marks_unavailable_counters(self):
        sampler = bench.ResourceSampler(4242)
        sampler.system = "Darwin"
        sampler._macos_open_fds = lambda: None
        sampler._macos_rusage = lambda: None
        with mock.patch.object(
            bench.subprocess, "check_output", side_effect=OSError("missing")
        ):
            snapshot = sampler.snapshot()
        self.assertIsNone(snapshot["cpu_s"])
        self.assertEqual(snapshot["unavailable"], ["proc_pid_rusage", "ps threads"])

    def test_macos_rusage_call_path_parses_ctypes_buffer(self):
        payload = bytearray(160)
        struct.pack_into("<QQQQ", payload, 16, 1_000_000_000, 2_000_000_000, 5, 6)
        struct.pack_into("<QQ", payload, 64, 4096, 4097)
        struct.pack_into("<QQ", payload, 144, 8192, 8193)
        calls = []

        class FakeFunction:
            argtypes = None
            restype = None

            def __call__(self, pid, flavor, buffer_ptr):
                calls.append((pid, flavor))
                bench.ctypes.memmove(buffer_ptr, bytes(payload), len(payload))
                return 0

        class FakeLibrary:
            proc_pid_rusage = FakeFunction()

        sampler = bench.ResourceSampler(777)
        with mock.patch.object(bench.ctypes, "CDLL", return_value=FakeLibrary()):
            with mock.patch.object(bench.ctypes.util, "find_library", return_value=None):
                parsed = sampler._macos_rusage()
        self.assertEqual(calls, [(777, 2)])
        self.assertEqual(
            parsed,
            {
                "cpu_s": 3.0,
                "rss_bytes": 4096,
                "disk_read_bytes": 8192,
                "disk_write_bytes": 8193,
                "wakeups": 11,
            },
        )

    def test_environment_metadata_darwin_path_parses_tools(self):
        with tempfile.TemporaryDirectory(prefix="agenturm-d035-test-") as directory:
            binary_dir = Path(directory)
            for name in ("agenturm", "agenturm-plugin-host", "agenturm-pi-harness"):
                (binary_dir / name).write_text(name, encoding="utf-8")
            args = type(
                "Args",
                (),
                {
                    "binary_dir": binary_dir,
                    "agenturm": binary_dir / "agenturm",
                },
            )()

            def fake_output(command, **kwargs):
                name = Path(command[0]).name
                if name == "sysctl":
                    if "machdep.cpu.brand_string" in command:
                        return "Apple M4\n"
                    return "17179869184\n"
                if name == "pmset":
                    if "batt" in command:
                        return "Now drawing from 'AC Power'\n"
                    return "Currently drawing from 'AC Power'\n lowpowermode         0\n"
                if name == "rustc":
                    return "rustc 1.100.0\n"
                if name == "git":
                    return "abc123\n" if command[1] == "rev-parse" else ""
                raise OSError(name)

            fixture = {"binary_version": "agenturm 0.3.29", "manifest": {"seed": 35035}}
            with mock.patch.object(bench.platform, "system", return_value="Darwin"):
                with mock.patch.object(
                    bench.platform, "mac_ver", return_value=("15.8.3", ("", "", ""), "arm64")
                ):
                    with mock.patch.object(bench.platform, "machine", return_value="arm64"):
                        with mock.patch.object(
                            bench.subprocess, "check_output", side_effect=fake_output
                        ):
                            metadata = bench.environment_metadata(args, fixture)
            self.assertEqual(metadata["os"]["system"], "Darwin")
            self.assertEqual(metadata["os"]["mac_ver"], "15.8.3")
            self.assertEqual(metadata["chip"], "Apple M4")
            self.assertEqual(metadata["memory_bytes"], 17_179_869_184)
            self.assertEqual(metadata["power"]["mode"], "normal")
            self.assertEqual(metadata["power"]["source"], "ac")
            self.assertEqual(metadata["power"]["lowpowermode"], "0")
            self.assertEqual(metadata["build"]["git_sha"], "abc123")
            self.assertFalse(metadata["build"]["git_dirty"])

    def test_pmset_parser_handles_spacing_malformed_and_battery(self):
        low_power = bench.parse_pmset_state(
            "Currently drawing from 'Battery Power'\n lowpowermode         1\n",
            "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1) 90%; discharging;",
        )
        self.assertEqual(low_power["mode"], "low-power")
        self.assertEqual(low_power["source"], "battery")
        self.assertEqual(low_power["lowpowermode"], "1")
        ac = bench.parse_pmset_state(
            " lowpowermode 0\n", "Now drawing from 'AC Power'\n"
        )
        self.assertEqual(ac["mode"], "normal")
        self.assertEqual(ac["source"], "ac")
        malformed = bench.parse_pmset_state("lowpowermode\n", "")
        self.assertEqual(malformed["mode"], "unknown")
        self.assertEqual(malformed["source"], "unknown")
        self.assertIsNone(malformed["lowpowermode"])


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
