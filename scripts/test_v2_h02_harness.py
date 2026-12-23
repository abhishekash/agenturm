"""Machine-independent tests for H02 benchmark harness evidence generation."""

import copy
import contextlib
import importlib.util
import io
from pathlib import Path
import sqlite3
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent


def load_module(name, filename):
    spec = importlib.util.spec_from_file_location(name, HERE / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


bench = load_module("benchmark_macos_cockpit", "benchmark-macos-cockpit.py")
qual = load_module("storage_v2_qualification", "storage_v2_qualification.py")
fixtures = load_module("h02_qualification_fixtures", "test_v2_h02_qualification.py")


def synthetic_resource(platform_name, scenario, role, arm, cpu_percent):
    if platform_name == "linux-x86_64":
        wakeups_source = "proc status context_switches proxy"
        disk_source = "proc pid io read_bytes/write_bytes"
    else:
        wakeups_source = "proc_pid_rusage packet+interrupt wakeups"
        disk_source = "proc_pid_rusage diskio_bytesread/written"
    duration = 60.0
    count = 240
    fraction = cpu_percent / 100.0
    samples = []
    for index in range(count):
        elapsed = duration * index / (count - 1)
        samples.append(
            {
                "cpu_s": fraction * elapsed,
                "rss_bytes": 45_000_000 + (index % 16) * 1024,
                "disk_read_bytes": index * 2,
                "wakeups": index,
                "open_fds": 20,
                "threads": 8,
                "wakeups_source": wakeups_source,
                "disk_source": disk_source,
                "unavailable": [],
            }
        )
    return bench.summarize_resources(samples, duration, scenario, role, arm)


def synthetic_results(platform_name):
    prefix = "linux" if platform_name == "linux-x86_64" else "macos"
    fixture_report = fixtures.report(platform_name, "baseline", f"{prefix}-baseline")
    results = {
        "schema": "agenturm-macos-benchmark/1",
        "measurements": [],
        "resources": [],
        "drains": copy.deepcopy(fixture_report["drains"]),
        "process_lifecycle": copy.deepcopy(fixture_report["process_lifecycle"]),
    }
    for item in fixture_report["measurements"]:
        bench.add_measurement(
            results["measurements"],
            item["scenario"],
            item["role"],
            item["arm"],
            item["metric"],
            item["unit"],
            item["values"],
        )
    for summary in fixture_report["resources"]:
        results["resources"].append(
            synthetic_resource(
                platform_name,
                summary["scenario"],
                summary["role"],
                summary["arm"],
                summary["cpu_percent"],
            )
        )
    return results, fixture_report["metadata"]["million_event"]


def default_args():
    args = bench.build_parser().parse_args([])
    args.scenario_list = list(qual.REQUIRED_SCENARIOS)
    args.simulated_days = list(bench.SIMULATED_DAYS)
    return args


def generated_report(platform_name, role, environment):
    results, million_event = synthetic_results(platform_name)
    storage = fixtures.storage(platform_name, role)
    recovery = fixtures.recovery(platform_name, role)
    return bench.build_report(
        default_args(),
        {"manifest": environment["fixture"]},
        results,
        storage=storage,
        recovery=recovery,
        environment=environment,
        million_event=million_event,
        generated_at="2026-12-23T00:00:00Z",
    )


def generated_evidence():
    platforms = {}
    for platform_name in qual.REQUIRED_PLATFORMS:
        prefix = "linux" if platform_name == "linux-x86_64" else "macos"
        platforms[platform_name] = {}
        for role in qual.ROLES:
            source_tag = f"{prefix}-{role}"
            environment = fixtures.environment(platform_name, role, source_tag)
            platforms[platform_name][role] = {
                "report": generated_report(platform_name, role, environment),
                "storage": fixtures.storage(platform_name, role),
                "recovery": fixtures.recovery(platform_name, role),
            }
    return {"schema": qual.SCHEMA, "platforms": platforms}


def resummarize(record, values):
    record.update(bench.summarize(values))


class H02HarnessReportTests(unittest.TestCase):
    def test_defaults_require_h02_sample_idle_and_simulated_days(self):
        args = bench.build_parser().parse_args([])
        self.assertEqual(args.runs, 12)
        self.assertEqual(args.duration, 60.0)
        self.assertEqual(args.post_warmup_interactions, 200)
        self.assertEqual(bench.parse_simulated_days(args.simulated_days), [1, 7, 30, 90])
        self.assertEqual(args.observations, 20000)
        self.assertEqual(args.seed, 35035)
        self.assertIn("million-event", bench.ALL_SCENARIOS)
        self.assertIn("million_event_roster_refresh_ms", bench.HARD_BUDGETS_MS)
        self.assertEqual(bench.MILLION_EVENT_OBSERVATIONS, 1_000_000)
        self.assertGreaterEqual(bench.MILLION_EVENT_MIN_SESSIONS, 201)

    def test_generated_report_passes_validator_when_requirements_are_met(self):
        result = qual.evaluate_evidence(generated_evidence())
        self.assertEqual(result["status"], "PASS", result)
        self.assertTrue(result["qualified"])
        self.assertEqual(result["failures"], [])

    def test_generated_report_fails_when_post_warmup_samples_are_missing(self):
        evidence = generated_evidence()
        report = evidence["platforms"]["linux-x86_64"]["baseline"]["report"]
        record = next(
            item
            for item in report["measurements"]
            if item["metric"] == "roster_selection_ms"
        )
        resummarize(record, record["values"][:100])
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertTrue(
            any("samples" in failure for failure in result["failures"]), result
        )

    def test_generated_report_fails_when_warm_launch_samples_are_missing(self):
        evidence = generated_evidence()
        report = evidence["platforms"]["macos-arm64"]["candidate"]["report"]
        record = next(
            item
            for item in report["measurements"]
            if item["metric"] == "first_roster_warm_ms"
        )
        resummarize(record, record["values"][:6])
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertTrue(
            any("samples" in failure for failure in result["failures"]), result
        )

    def test_generated_report_fails_when_idle_sampling_is_missing(self):
        evidence = generated_evidence()
        report = evidence["platforms"]["linux-x86_64"]["candidate"]["report"]
        report["resources"] = [
            item
            for item in report["resources"]
            if not (
                item["scenario"] == "idle"
                and item["role"] == "ui"
                and item["arm"] == "idle"
            )
        ]
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertTrue(
            any("idle" in failure for failure in result["failures"]), result
        )

    def test_generated_report_fails_when_idle_duration_is_short(self):
        evidence = generated_evidence()
        report = evidence["platforms"]["macos-arm64"]["baseline"]["report"]
        idle = next(
            item
            for item in report["resources"]
            if item["scenario"] == "idle"
            and item["role"] == "ui"
            and item["arm"] == "idle"
        )
        idle["duration_s"] = 5.0
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertTrue(
            any("idle" in failure or "duration" in failure for failure in result["failures"]),
            result,
        )

    def test_generated_report_fails_when_million_event_manifest_is_missing(self):
        evidence = generated_evidence()
        report = evidence["platforms"]["linux-x86_64"]["baseline"]["report"]
        report["metadata"]["million_event"] = None
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertTrue(
            any("million" in failure for failure in result["failures"]), result
        )

    def test_generated_report_fails_when_million_event_measurement_is_missing(self):
        evidence = generated_evidence()
        report = evidence["platforms"]["macos-arm64"]["candidate"]["report"]
        report["measurements"] = [
            item
            for item in report["measurements"]
            if item["metric"] != qual.MILLION_EVENT_METRIC
        ]
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertTrue(
            any("million" in failure for failure in result["failures"]), result
        )


class FakeMillionCockpit:
    def __init__(self, source_root, state):
        self.source_root = Path(source_root)
        self.state = state
        self.started = state["clock"]
        self.screen = SimpleNamespace(
            display=[
                "│ › Agenturm session 0 · prompt",
                "│   Agenturm session 1 · prompt",
                "│ 200 shown · 2 folded · recorded states",
            ]
        )
        self.stream = mock.Mock()
        self.process = mock.Mock()
        self.process.poll.return_value = None
        self.process.wait.return_value = 0
        self._d035_closed = False

    def selected_roster_row(self):
        for index, row in enumerate(self.screen.display):
            if row.lstrip(" │").startswith("› "):
                return index
        return None

    def expect(self, name, token, started):
        deadline = started + 1_000_000_000
        while not token():
            if self.state["clock"] >= deadline:
                raise TimeoutError(name)
            chunk = self.read(0.05)
            if chunk:
                self.stream.feed(chunk)
        return (self.state["clock"] - started) / 1_000_000, self.state["clock"]

    def drain(self):
        pass

    def read(self, timeout):
        count = int((self.source_root / "count").read_text(encoding="utf-8").strip())
        if count > self.state["seen"]:
            self.state["seen"] = count
            self.screen.display[0] = f"│ › Agenturm session {count} · prompt"
            self.state["clock"] += 42_000_000
            self.state["events"].append(("refresh", count))
            return b"refresh"
        self.state["clock"] += 1_000_000
        return b"idle"

    def send(self, key):
        self.state["keys"].append(key)
        self.state["events"].append(("send", key))
        return self.state["clock"]

    def close(self):
        self.state["closed"] += 1


class FakeMillionCollector:
    def __init__(self, state):
        self.state = state

    def terminate(self):
        self.state["collector_terminated"] += 1
        self.state["events"].append(("collector_terminate",))


class H02HarnessMillionEventTests(unittest.TestCase):
    def test_million_event_times_append_and_roster_refresh(self):
        args = bench.build_parser().parse_args([])
        args.runs = 2
        args.timeout = 0.5
        with tempfile.TemporaryDirectory(prefix="agenturm-h02-million-") as directory:
            root = Path(directory)
            source_root = root / "collector-source"
            bench.write_source_state(source_root, bench.MILLION_EVENT_OBSERVATIONS, 201)
            fixture = {
                "source_root": source_root,
                "db": root / "history.sqlite",
                "work": root,
                "home": root,
            }
            state = {
                "clock": 0,
                "seen": bench.MILLION_EVENT_OBSERVATIONS,
                "events": [],
                "keys": [],
                "collector_terminated": 0,
                "closed": 0,
            }

            def start_collector(*call_args, **kwargs):
                self.assertEqual(kwargs.get("watch_mode"), "event")
                state["events"].append(("collector_start",))
                return FakeMillionCollector(state)

            def open_cockpit(*call_args):
                count = int(
                    (source_root / "count").read_text(encoding="utf-8").strip()
                )
                state["events"].append(("open", count))
                return FakeMillionCockpit(source_root, state)

            clock = SimpleNamespace(monotonic_ns=lambda: state["clock"])
            results = {"measurements": []}
            with (
                mock.patch.object(bench, "require_pyte", lambda: None),
                mock.patch.object(bench, "start_collector", side_effect=start_collector),
                mock.patch.object(bench, "open_cockpit", side_effect=open_cockpit),
                mock.patch.object(bench, "time", clock),
            ):
                bench.run_million_event(args, fixture, fixture, results)

            final_count = int(
                (source_root / "count").read_text(encoding="utf-8").strip()
            )
            self.assertEqual(
                final_count, bench.MILLION_EVENT_OBSERVATIONS + 1 + args.runs
            )
            self.assertEqual(state["collector_terminated"], 1)
            self.assertEqual(state["closed"], args.runs + 1)
            self.assertEqual(state["keys"], [b"q"] * (args.runs + 1))
            self.assertEqual(
                state["events"],
                [
                    ("collector_start",),
                    ("open", bench.MILLION_EVENT_OBSERVATIONS),
                    ("refresh", bench.MILLION_EVENT_OBSERVATIONS + 1),
                    ("send", b"q"),
                    ("open", bench.MILLION_EVENT_OBSERVATIONS + 1),
                    ("refresh", bench.MILLION_EVENT_OBSERVATIONS + 2),
                    ("send", b"q"),
                    ("open", bench.MILLION_EVENT_OBSERVATIONS + 2),
                    ("refresh", bench.MILLION_EVENT_OBSERVATIONS + 3),
                    ("send", b"q"),
                    ("collector_terminate",),
                ],
            )
            self.assertEqual(len(results["measurements"]), 1)
            measurement = results["measurements"][0]
            self.assertEqual(measurement["scenario"], bench.MILLION_EVENT_SCENARIO)
            self.assertEqual(measurement["metric"], bench.MILLION_EVENT_METRIC)
            self.assertEqual(measurement["samples"], args.runs)
            self.assertEqual(measurement["median"], 42.0)
            self.assertEqual(measurement["min"], 42.0)


class H02HarnessHelperTests(unittest.TestCase):
    def test_timing_summary_reports_h02_percentiles(self):
        summary = bench.timing_summary_ms([1.0, 2.0, 3.0, 4.0, 5.0])
        self.assertEqual(summary["samples"], 5)
        self.assertEqual(summary["values_ms"], [1.0, 2.0, 3.0, 4.0, 5.0])
        self.assertEqual(summary["p50_ms"], 3.0)
        self.assertEqual(summary["p95_ms"], 5.0)
        self.assertEqual(summary["p99_ms"], 5.0)
        self.assertEqual(summary["max_ms"], 5.0)
        self.assertIsNone(bench.timing_summary_ms([])["p95_ms"])

    def test_whole_store_summary_accounts_logical_and_physical_components(self):
        with tempfile.TemporaryDirectory(prefix="agenturm-h02-accounting-") as directory:
            root = Path(directory)
            for name, payload in (
                ("history.sqlite", b"m" * 100),
                ("history.sqlite-wal", b"w" * 10),
                ("history.sqlite-shm", b"s" * 20),
                ("manifest.json", b"x" * 30),
            ):
                (root / name).write_bytes(payload)
            summary = bench.whole_store_summary(root)
            components = summary["components"]
            self.assertEqual(set(components), set(bench.REQUIRED_COMPONENTS))
            self.assertEqual(components["main"]["logical_bytes"], 100)
            self.assertEqual(components["wal"]["logical_bytes"], 10)
            self.assertEqual(components["shm"]["logical_bytes"], 20)
            self.assertEqual(components["sidecars"]["logical_bytes"], 30)
            self.assertEqual(summary["logical_bytes"], 160)
            self.assertEqual(
                summary["physical_bytes"],
                sum(item["physical_bytes"] for item in components.values()),
            )
            self.assertEqual(summary["whole_store_bytes"], summary["physical_bytes"])

    def test_journal_summary_checkpoints_wal_truncate(self):
        with tempfile.TemporaryDirectory(prefix="agenturm-h02-journal-") as directory:
            db = Path(directory) / "history.sqlite"
            connection = sqlite3.connect(db)
            connection.execute("PRAGMA journal_mode=WAL")
            connection.execute("CREATE TABLE sample(value TEXT)")
            connection.execute("INSERT INTO sample VALUES('wal')")
            connection.commit()
            connection.close()
            summary = bench.journal_summary(db)
            self.assertEqual(summary["mode"], "wal")
            self.assertEqual(summary["state"], "checkpointed")
            self.assertEqual(summary["checkpoint"], "TRUNCATE")
            self.assertEqual(summary["busy"], 0)
            self.assertEqual(summary["wal_bytes"], 0)
            self.assertEqual(summary["uncheckpointed_frames"], 0)

    def test_restore_and_verify_recovers_checkpoint_state(self):
        with tempfile.TemporaryDirectory(prefix="agenturm-h02-recovery-") as directory:
            root = Path(directory)
            db = root / "history.sqlite"
            connection = sqlite3.connect(db)
            connection.execute("PRAGMA journal_mode=WAL")
            connection.execute(
                "CREATE TABLE agenturm_observations(source_id TEXT, event_id TEXT)"
            )
            connection.execute(
                "CREATE TABLE agenturm_source_state(source_id TEXT, cursor TEXT)"
            )
            connection.executemany(
                "INSERT INTO agenturm_observations VALUES(?, ?)",
                [(bench.FIXTURE_SOURCE_ID, f"e{index}") for index in range(5)],
            )
            connection.execute(
                "INSERT INTO agenturm_source_state VALUES(?, ?)",
                (bench.FIXTURE_SOURCE_ID, "5"),
            )
            connection.commit()
            connection.close()
            snapshot = bench.snapshot_db(db, root / "snapshots" / "accepted.sqlite")
            restore = bench.restore_and_verify(
                snapshot, root / "restore" / "history.sqlite", 5
            )
            self.assertTrue(restore["recovered"])
            self.assertTrue(restore["integrity_ok"])
            self.assertTrue(restore["state_matches"])
            self.assertEqual(restore["journal_state"], "checkpointed")
            self.assertEqual(restore["wal_bytes"], 0)

    def test_validate_args_enforces_h02_minimums(self):
        with tempfile.TemporaryDirectory(prefix="agenturm-h02-args-") as directory:
            root = Path(directory)
            binary_dir = root / "bin"
            binary_dir.mkdir()
            for name in ("agenturm", "agenturm-plugin-host", "agenturm-pi-harness"):
                path = binary_dir / name
                path.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
                path.chmod(0o700)
            work_dir = root / "work"
            work_dir.mkdir()
            parser = bench.build_parser()
            args = parser.parse_args(
                ["--binary-dir", str(binary_dir), "--work-dir", str(work_dir)]
            )
            bench.validate_args(args, parser)
            self.assertEqual(args.runs, 12)
            self.assertEqual(args.duration, 60.0)
            self.assertEqual(args.post_warmup_interactions, 200)
            self.assertEqual(args.simulated_days, [1, 7, 30, 90])
            for flag, value in (
                ("--runs", "11"),
                ("--duration", "59"),
                ("--post-warmup-interactions", "199"),
            ):
                bad = parser.parse_args(
                    [
                        "--binary-dir",
                        str(binary_dir),
                        "--work-dir",
                        str(work_dir),
                        flag,
                        value,
                    ]
                )
                with contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(SystemExit):
                        bench.validate_args(bad, parser)

    def test_parse_simulated_days_rejects_invalid_input(self):
        self.assertEqual(bench.parse_simulated_days("90,7,1,30"), [1, 7, 30, 90])
        self.assertEqual(bench.parse_simulated_days([30, 1]), [1, 30])
        for raw in ("", "0,7", "-1", "7,7", "seven"):
            with self.assertRaises(ValueError):
                bench.parse_simulated_days(raw)


if __name__ == "__main__":
    unittest.main()
