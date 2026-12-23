"""Synthetic fail-closed tests for H02 native performance qualification."""

import copy
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("storage_v2_qualification", HERE / "storage_v2_qualification.py")
qual = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qual)
bench_spec = importlib.util.spec_from_file_location("benchmark_macos_cockpit", HERE / "benchmark-macos-cockpit.py")
bench = importlib.util.module_from_spec(bench_spec)
bench_spec.loader.exec_module(bench)


def summarize_measurement(values):
    summary = bench.summarize(values)
    return {
        "samples": summary["samples"],
        "min": summary["min"],
        "median": summary["median"],
        "p50": summary["p50"],
        "p95": summary["p95"],
        "p99": summary["p99"],
        "max": summary["max"],
        "values": summary["values"],
    }


def measurement(scenario, role, arm, metric, values):
    return {
        "scenario": scenario,
        "role": role,
        "arm": arm,
        "metric": metric,
        "unit": "ms",
        **summarize_measurement(values),
    }


def percentile(values, fraction):
    ordered = sorted(values)
    return ordered[__import__("math").ceil(len(ordered) * fraction) - 1]


def timing_summary(prefix, values):
    ordered = sorted(values)
    return {
        "samples": len(values),
        "values_ms": list(values),
        f"p50_{prefix}": round(__import__("statistics").median(ordered), 3),
        f"p95_{prefix}": round(percentile(ordered, 0.95), 3),
        f"p99_{prefix}": round(percentile(ordered, 0.99), 3),
        f"max_{prefix}": round(ordered[-1], 3),
    }


def environment(platform_name, role, source_tag):
    if platform_name == "linux-x86_64":
        os_info = {
            "system": "Linux",
            "release": "6.8.0-qual",
            "version": "#1 SMP PREEMPT_DYNAMIC",
            "mac_ver": None,
            "platform": "Linux-6.8.0-qual-x86_64-with-glibc2.39",
        }
        arch = "x86_64"
        chip = "AMD EPYC 7B13"
        power = {"mode": "normal", "source": "ac", "source_command": "sysfs power_supply"}
    else:
        os_info = {
            "system": "Darwin",
            "release": "25.1.0",
            "version": "Darwin Kernel Version 25.1.0",
            "mac_ver": "26.1",
            "platform": "macOS-26.1-arm64-arm-64bit",
        }
        arch = "arm64"
        chip = "Apple M4 Pro"
        power = {
            "mode": "normal",
            "source": "ac",
            "lowpowermode": "0",
            "source_command": "pmset -g / pmset -g batt",
        }
    source_sha = {"linux-baseline": "1", "linux-candidate": "2", "macos-baseline": "3", "macos-candidate": "4"}[source_tag] * 40
    binary_sha = {"linux-baseline": "a", "linux-candidate": "b", "macos-baseline": "c", "macos-candidate": "d"}[source_tag] * 64
    return {
        "os": os_info,
        "architecture": arch,
        "chip": chip,
        "memory_bytes": 16 * 1024 * 1024 * 1024 if platform_name == "linux-x86_64" else 48 * 1024 * 1024 * 1024,
        "power": power,
        "build": {
            "binary_version": "agenturm 0.3.30",
            "binary_profile": "release",
            "binary_size_bytes": 42_000_000,
            "rustc_version": "rustc 1.100.0 (test)",
            "binary_sha256": binary_sha,
            "plugin_host_sha256": "e" * 64,
            "pi_adapter_sha256": "9" * 64,
            "git_sha": source_sha,
            "git_dirty": False,
            "rustflags": "-C target-cpu=native",
            "cargo_profile_release": {"CARGO_PROFILE_RELEASE_LTO": "thin"},
            "build_flags_note": "Synthetic test build metadata.",
        },
        "fixture": {
            "seed": 35035,
            "observations_requested": 20000,
            "observations_retained": 20000,
            "sessions_retained": 201,
            "expected_roster_sessions": 201,
            "pi_source_bytes": 4096,
            "adapter_source_bytes": 2048,
            "history_db_bytes": 5_000_000,
            "state_artifacts_bytes": 1024,
            "state_artifacts_files": 3,
            "fixture_digest": "f" * 64,
            "seed_exit_code": 0,
        },
    }


def resource(platform_name, scenario, role, arm, *, cpu=0.5):
    if platform_name == "linux-x86_64":
        wakeups_source = "proc status context_switches proxy"
        disk_source = "proc pid io read_bytes"
    else:
        wakeups_source = "proc_pid_rusage packet+interrupt wakeups"
        disk_source = "proc_pid_rusage diskio_bytesread"
    duration = 60.0
    disk_bytes = 600
    wakeups = 60
    return {
        "scenario": scenario,
        "role": role,
        "arm": arm,
        "samples": 240,
        "duration_s": duration,
        "cpu_percent": cpu,
        "cpu_percent_first_half": cpu,
        "cpu_percent_second_half": cpu,
        "rss_peak_bytes": 50_000_000,
        "rss_median_bytes": 45_000_000,
        "disk_read_bytes": disk_bytes,
        "disk_read_bytes_per_s": disk_bytes / duration,
        "wakeups": wakeups,
        "wakeups_per_s": wakeups / duration,
        "wakeups_source": wakeups_source,
        "disk_source": disk_source,
        "open_fds_first": 20,
        "open_fds_last": 20,
        "open_fds_max": 20,
        "open_fds_delta": 0,
        "leak_ok": True,
        "threads_peak": 8,
        "unavailable": [],
    }


def drain(platform_name, scenario, role, arm, expected, **extra):
    return {
        "scenario": scenario,
        "role": role,
        "arm": arm,
        "source_id": "synthetic-source",
        "expected_events": expected,
        "observed_events": expected,
        "distinct_events": expected,
        "final_cursor": str(expected),
        "duplicates": 0,
        "missed_events": 0,
        "drain_ms": 30.0,
        "passed": True,
        **extra,
    }


def report(platform_name, role, source_tag):
    env = environment(platform_name, role, source_tag)
    values = {
        "selection": [1.0 + (index % 5) * 0.1 for index in range(200)],
        "reader": [0.5 + (index % 3) * 0.1 for index in range(200)],
        "reveal": [20.0 + (index % 5) * 0.2 for index in range(200)],
        "page": [10.0 + (index % 5) * 0.3 for index in range(200)],
        "back": [1.0 + (index % 4) * 0.1 for index in range(200)],
        "warm": [100.0 + index * 0.1 for index in range(12)],
        "rename": [20.0 + index * 0.1 for index in range(12)],
        "million_event": [450.0 + index * 5.0 for index in range(12)],
    }
    measurements = [
        measurement("large-history", "ui", "cold", "first_roster_cold_ms", [40.0]),
        measurement("large-history", "ui", "warm", "first_roster_warm_ms", values["warm"]),
        measurement("prompt-rename", "ui", "warm", "roster_selection_ms", values["selection"]),
        measurement("prompt-rename", "ui", "warm", "prompt_reader_ms", values["reader"]),
        measurement("prompt-rename", "ui", "warm", "prompt_reveal_ms", values["reveal"]),
        measurement("prompt-rename", "ui", "warm", "prompt_page_ms", values["page"]),
        measurement("prompt-rename", "ui", "warm", "prompt_back_ms", values["back"]),
        measurement("prompt-rename", "ui", "warm", "rename_refresh_ms", values["rename"]),
        measurement(
            qual.MILLION_EVENT_SCENARIO,
            "ui",
            "warm",
            qual.MILLION_EVENT_METRIC,
            values["million_event"],
        ),
        measurement("idle", "ui", "idle", "idle_post_wake_selection_ms", [2.0]),
        measurement("missing-source", "ui", "warm", "prompt_missing_source_ms", [15.0]),
        measurement("high-rate", "collector", "event", "drain_ms", [30.0]),
        measurement("missing-source", "collector", "event", "drain_ms", [30.0]),
        measurement("sleep-resume", "collector", "after-resume", "drain_ms", [25.0]),
        measurement("watch-modes", "collector", "event", "drain_ms", [30.0]),
        measurement("watch-modes", "collector", "fallback", "drain_ms", [30.0]),
    ]
    resources = [
        resource(platform_name, "idle", "ui", "idle", cpu=0.2),
        resource(platform_name, "idle", "collector", "idle", cpu=0.1),
        resource(platform_name, "high-rate", "collector", "event", cpu=1.0),
        resource(platform_name, "missing-source", "collector", "event", cpu=0.120),
        resource(platform_name, "sleep-resume", "collector", "after-resume", cpu=0.5),
        resource(platform_name, "watch-modes", "collector", "event", cpu=0.4),
        resource(platform_name, "watch-modes", "collector", "fallback", cpu=0.4),
    ]
    event_backend = "event" if platform_name == "macos-arm64" else "fallback-no-native-backend"
    drains = [
        drain(platform_name, "high-rate", "collector", "event", 400),
        drain(platform_name, "missing-source", "collector", "event", 100, missing_root_initial_rows=0),
        drain(platform_name, "sleep-resume", "collector", "before-pause", 10),
        drain(
            platform_name,
            "sleep-resume",
            "collector",
            "after-resume",
            30,
            resume_mode="SIGSTOP/SIGCONT process suspension proxy; not OS sleep",
            events_during_pause=20,
        ),
        drain(
            platform_name,
            "watch-modes",
            "collector",
            "event",
            64,
            requested_mode="event",
            effective_backend=event_backend,
        ),
        drain(
            platform_name,
            "watch-modes",
            "collector",
            "fallback",
            64,
            requested_mode="fallback",
            effective_backend="fallback",
        ),
    ]
    lifecycles = [
        {"scenario": scenario, "role": role_name, "arm": arm, "stop_ms": 5.0, "exit_code": 0}
        for scenario, role_name, arm in qual.REQUIRED_LIFECYCLES
    ]
    return {
        "schema": bench_schema(),
        "measurements": measurements,
        "resources": resources,
        "drains": drains,
        "process_lifecycle": lifecycles,
        "budget_decisions": [],
        "regressions": [],
        "blocker_target": None,
        "metadata": {
            "generated_at": "2026-12-23T00:00:00Z",
            "environment": env,
            "parameters": {
                "scenario_list": list(qual.REQUIRED_SCENARIOS),
                "seed": qual.REQUIRED_SEED,
                "observations": qual.REQUIRED_OBSERVATIONS,
                "runs": 12,
                "duration_s": 60.0,
                "burst_rate": 200.0,
                "burst_seconds": 2.0,
                "collector_interval_ms": 250,
                "mode_interval_ms": 2000,
                "mode_repeats": 1,
                "sample_interval_s": 0.25,
                "width": 120,
                "height": 32,
            },
            "million_event": {
                "seed": qual.REQUIRED_SEED,
                "observations_requested": qual.MILLION_EVENT_OBSERVATIONS,
                "observations_retained": qual.MILLION_EVENT_OBSERVATIONS,
                "sessions_retained": 1001,
                "fixture_digest": "1" * 64,
                "seed_exit_code": 0,
            },
            "limitations": [
                "sleep-resume uses SIGSTOP/SIGCONT process suspension as a proxy, not OS sleep.",
                "Linux event mode is fallback-no-native-backend and is not macOS evidence.",
            ],
        },
    }


def bench_schema():
    return "agenturm-macos-benchmark/1"


def storage(platform_name, role):
    logical_components = {
        "main": 900_000,
        "wal": 0,
        "shm": 32_768,
        "sidecars": 47_232,
    }
    physical_components = {
        "main": 900_000,
        "wal": 0,
        "shm": 32_768,
        "sidecars": 67_232,
    }
    components = {
        name: {
            "logical_bytes": logical_components[name],
            "physical_bytes": physical_components[name],
        }
        for name in qual.REQUIRED_COMPONENTS
    }
    stall_values = [1.0 + index * 0.01 for index in range(20)]
    return {
        "fixture_digest": "f" * 64,
        "accounting": {
            "schema": qual.ACCOUNTING_SCHEMA,
            "method": "recursive-file-inventory",
            "includes_wal": True,
            "includes_shm": True,
            "includes_sidecars": True,
            "allocation_unit_bytes": 4096,
            "journal_quiescent": True,
        },
        "journal": {
            "mode": "wal",
            "state": "checkpointed",
            "checkpoint": "TRUNCATE",
            "busy": 0,
            "wal_bytes": 0,
            "uncheckpointed_frames": 0,
        },
        "whole_store": {
            "whole_store_bytes": sum(physical_components.values()),
            "logical_bytes": sum(logical_components.values()),
            "physical_bytes": sum(physical_components.values()),
            "components": components,
        },
        "io": {
            "logical_read_bytes": 10_000_000,
            "logical_write_bytes": 2_000_000,
            "physical_read_bytes": 5_000_000,
            "physical_write_bytes": 1_000_000,
        },
        "maintenance_stalls": {
            "samples": len(stall_values),
            "values_ms": stall_values,
            "p50_ms": round(__import__("statistics").median(stall_values), 3),
            "p95_ms": round(percentile(stall_values, 0.95), 3),
            "p99_ms": round(percentile(stall_values, 0.99), 3),
            "max_ms": round(max(stall_values), 3),
        },
        "simulated_days": [
            {
                "days": day,
                "whole_store_bytes": 1_000_000 + day * 1_000,
                "logical_bytes": 980_000 + day * 900,
                "physical_bytes": 1_000_000 + day * 1_000,
                "wal_bytes": 0,
                "retained_observations": 20_000 + day * 100,
                "maintenance_stall_count": 0,
                "journal_state": "checkpointed",
                "checkpoint_ok": True,
            }
            for day in qual.SIMULATED_DAYS
        ],
    }


def recovery(platform_name, role):
    timing_values = [5.0 + index * 0.1 for index in range(20)]
    return {
        "checkpoint_mode": "wal-truncate",
        "checkpoints": [
            {"checkpoint_id": "ckpt-1", "disposition": "accepted", "applied": True},
            {"checkpoint_id": "ckpt-2", "disposition": "rejected", "applied": False},
        ],
        "accepted_checkpoint_ids": ["ckpt-1"],
        "rejected_checkpoint_ids": ["ckpt-2"],
        "applied_checkpoint_ids": ["ckpt-1"],
        "actions": [
            {
                "action_id": "ingest-batch",
                "expected": 10,
                "applied": 10,
                "duplicates": 0,
                "missed": 0,
                "passed": True,
            },
            {
                "action_id": "checkpoint",
                "expected": 1,
                "applied": 1,
                "duplicates": 0,
                "missed": 0,
                "passed": True,
            },
        ],
        "events": {
            "expected": 100,
            "observed": 100,
            "distinct": 100,
            "duplicates": 0,
            "missed": 0,
            "passed": True,
        },
        "recovered": True,
        "integrity_ok": True,
        "state_matches": True,
        "journal_state_after_recovery": "checkpointed",
        "wal_after_recovery_bytes": 0,
        "recovery_timing": timing_summary("ms", timing_values),
    }


def arm(platform_name, role, source_tag):
    return {
        "report": report(platform_name, role, source_tag),
        "storage": storage(platform_name, role),
        "recovery": recovery(platform_name, role),
    }


def valid_evidence():
    return {
        "schema": qual.SCHEMA,
        "platforms": {
            "linux-x86_64": {
                "baseline": arm("linux-x86_64", "baseline", "linux-baseline"),
                "candidate": arm("linux-x86_64", "candidate", "linux-candidate"),
            },
            "macos-arm64": {
                "baseline": arm("macos-arm64", "baseline", "macos-baseline"),
                "candidate": arm("macos-arm64", "candidate", "macos-candidate"),
            },
        },
    }


def arm_of(evidence, platform_name, role):
    return evidence["platforms"][platform_name][role]


class QualificationTests(unittest.TestCase):
    def test_valid_evidence_qualifies_all_named_cases(self):
        result = qual.evaluate_evidence(valid_evidence())
        self.assertEqual(result["status"], "PASS", result)
        self.assertTrue(result["qualified"])
        self.assertEqual(set(result["checks"]), set(qual.CHECK_NAMES))
        for name in qual.CHECK_NAMES:
            self.assertEqual(result["checks"][name]["status"], "PASS", (name, result["checks"][name]))
        self.assertEqual(result["failures"], [])
        self.assertEqual(result["missing"], [])

    def test_v2_h02_identity_rejects_same_executable_digest_and_missing_build_identity(self):
        evidence = valid_evidence()
        baseline = arm_of(evidence, "linux-x86_64", "baseline")["report"]["metadata"]["environment"]["build"]
        candidate = arm_of(evidence, "linux-x86_64", "candidate")["report"]["metadata"]["environment"]["build"]
        candidate["binary_sha256"] = baseline["binary_sha256"]
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertEqual(result["checks"]["v2_h02_identity"]["status"], "FAIL")
        self.assertTrue(any("executable digests are identical" in message for message in result["checks"]["v2_h02_identity"]["failures"]))

        evidence = valid_evidence()
        build = arm_of(evidence, "macos-arm64", "candidate")["report"]["metadata"]["environment"]["build"]
        del build["binary_sha256"]
        build["binary_profile"] = "debug"
        build["rustc_version"] = None
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_identity"]["status"], "FAIL")
        identity = result["checks"]["v2_h02_identity"]
        self.assertTrue(any("binary_sha256" in message for message in identity["missing"]))
        self.assertTrue(any("binary_profile" in message for message in identity["failures"]))
        self.assertTrue(any("rustc_version" in message for message in identity["missing"]))

    def test_v2_h02_platform_rejects_linux_proxy_for_macos_gate(self):
        evidence = valid_evidence()
        linux_candidate = arm_of(evidence, "linux-x86_64", "candidate")
        linux_env = linux_candidate["report"]["metadata"]["environment"]
        mac_arm = arm_of(evidence, "macos-arm64", "candidate")
        mac_arm["report"]["metadata"]["environment"] = copy.deepcopy(linux_env)
        # Keep a distinct digest to isolate platform rejection from identity rejection.
        mac_arm["report"]["metadata"]["environment"]["build"]["binary_sha256"] = "d" * 64
        mac_arm["report"]["metadata"]["environment"]["build"]["git_sha"] = "4" * 40
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertEqual(result["checks"]["v2_h02_platform"]["status"], "FAIL")
        failures = result["checks"]["v2_h02_platform"]["failures"]
        self.assertTrue(any("Darwin" in message for message in failures))
        self.assertTrue(any("arm64" in message for message in failures))
        self.assertTrue(any("Apple Silicon" in message for message in failures))

        evidence = valid_evidence()
        params = arm_of(evidence, "macos-arm64", "candidate")["report"]["metadata"]["parameters"]
        params["duration_s"] = 61.0
        params["burst_rate"] = 250.0
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertEqual(result["checks"]["v2_h02_platform"]["status"], "FAIL")
        failures = result["checks"]["v2_h02_platform"]["failures"]
        self.assertTrue(any("parameters evidence must match" in message for message in failures))

        evidence = valid_evidence()
        manifest = arm_of(evidence, "linux-x86_64", "candidate")["report"]["metadata"]["million_event"]
        manifest["fixture_digest"] = "9" * 64
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_platform"]["status"], "FAIL")
        failures = result["checks"]["v2_h02_platform"]["failures"]
        self.assertTrue(any("million_event evidence must match" in message for message in failures))

        evidence = valid_evidence()
        del evidence["platforms"]["macos-arm64"]
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "BLOCKED")
        self.assertEqual(result["checks"]["v2_h02_platform"]["status"], "BLOCKED")
        self.assertTrue(result["checks"]["v2_h02_platform"]["missing"])

    def test_v2_h02_samples_rejects_insufficient_interactions_and_samples(self):
        evidence = valid_evidence()
        report_obj = arm_of(evidence, "linux-x86_64", "candidate")["report"]
        for item in report_obj["measurements"]:
            if item["metric"] == "roster_selection_ms":
                item["values"] = item["values"][:199]
                item.update(summarize_measurement(item["values"]))
                break
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertEqual(result["checks"]["v2_h02_samples"]["status"], "FAIL")
        self.assertTrue(any("200 post-warmup interactions" in message for message in result["checks"]["v2_h02_samples"]["failures"]))

        evidence = valid_evidence()
        report_obj = arm_of(evidence, "macos-arm64", "candidate")["report"]
        report_obj["measurements"] = [
            item for item in report_obj["measurements"] if item["metric"] != "prompt_page_ms"
        ]
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertEqual(result["checks"]["v2_h02_samples"]["status"], "FAIL")
        self.assertTrue(
            any(
                "missing required interaction measurement prompt_page_ms" in message
                for message in result["checks"]["v2_h02_samples"]["failures"]
            )
        )
        metrics_failures = result["checks"]["v2_h02_metrics"]["failures"]
        self.assertTrue(any("missing required measurement" in message and "prompt_page_ms" in message for message in metrics_failures))

        evidence = valid_evidence()
        report_obj = arm_of(evidence, "linux-x86_64", "candidate")["report"]
        report_obj["measurements"] = [
            item for item in report_obj["measurements"] if item["metric"] != qual.MILLION_EVENT_METRIC
        ]
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertEqual(result["checks"]["v2_h02_metrics"]["status"], "FAIL")
        metrics_failures = result["checks"]["v2_h02_metrics"]["failures"]
        self.assertTrue(any("missing required measurement" in message and qual.MILLION_EVENT_METRIC in message for message in metrics_failures))
        self.assertTrue(any(qual.MILLION_EVENT_METRIC in message for message in result["checks"]["v2_h02_samples"]["missing"]))

        evidence = valid_evidence()
        report_obj = arm_of(evidence, "macos-arm64", "candidate")["report"]
        report_obj["metadata"]["million_event"]["observations_retained"] = 20000
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "FAIL")
        self.assertEqual(result["checks"]["v2_h02_samples"]["status"], "FAIL")
        self.assertTrue(
            any(
                "observations_retained must be 1000000" in message
                for message in result["checks"]["v2_h02_samples"]["failures"]
            )
        )
        self.assertEqual(result["checks"]["v2_h02_platform"]["status"], "FAIL")

        evidence = valid_evidence()
        report_obj = arm_of(evidence, "macos-arm64", "baseline")["report"]
        report_obj["metadata"]["parameters"]["runs"] = 11
        report_obj["metadata"]["parameters"]["duration_s"] = 5.0
        for item in report_obj["measurements"]:
            if item["metric"] == "first_roster_warm_ms":
                item["values"] = item["values"][:11]
                item.update(summarize_measurement(item["values"]))
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_samples"]["status"], "FAIL")
        failures = result["checks"]["v2_h02_samples"]["failures"]
        self.assertTrue(any("runs must be at least 12" in message for message in failures))
        self.assertTrue(any("at least 60s" in message for message in failures))
        self.assertTrue(any("first_roster_warm_ms must have at least 12" in message for message in failures))

        evidence = valid_evidence()
        report_obj = arm_of(evidence, "linux-x86_64", "baseline")["report"]
        report_obj["resources"] = [entry for entry in report_obj["resources"] if entry["scenario"] != "idle"]
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_samples"]["status"], "BLOCKED")
        self.assertTrue(result["checks"]["v2_h02_samples"]["missing"])
        self.assertFalse(result["qualified"])

    def test_v2_h02_metrics_rejects_over_budget_p95_and_missing_resource_evidence(self):
        evidence = valid_evidence()
        report_obj = arm_of(evidence, "linux-x86_64", "candidate")["report"]
        for item in report_obj["measurements"]:
            if item["metric"] == "first_roster_warm_ms":
                # Median stays below 500ms while p95 exceeds the documented budget.
                item["values"] = [100.0] * 11 + [600.0]
                item.update(summarize_measurement(item["values"]))
                self.assertLess(item["median"], 500.0)
                self.assertGreater(item["p95"], 500.0)
                break
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_metrics"]["status"], "FAIL")
        self.assertTrue(any("exceeds budget 500.0" in message for message in result["checks"]["v2_h02_metrics"]["failures"]))

        evidence = valid_evidence()
        report_obj = arm_of(evidence, "macos-arm64", "candidate")["report"]
        for entry in report_obj["resources"]:
            if entry["scenario"] == "idle" and entry["role"] == "ui":
                del entry["rss_peak_bytes"]
                break
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_metrics"]["status"], "FAIL")
        self.assertTrue(any("rss_peak_bytes" in message for message in result["checks"]["v2_h02_metrics"]["failures"]))
        self.assertTrue(any("rss_peak_bytes" in message for message in result["checks"]["v2_h02_metrics"]["missing"]))

        evidence = valid_evidence()
        report_obj = arm_of(evidence, "linux-x86_64", "candidate")["report"]
        for item in report_obj["measurements"]:
            if item["metric"] == "prompt_reveal_ms":
                del item["p99"]
                break
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_metrics"]["status"], "FAIL")
        self.assertTrue(any("p99" in message for message in result["checks"]["v2_h02_metrics"]["missing"]))

        evidence = valid_evidence()
        report_obj = arm_of(evidence, "macos-arm64", "candidate")["report"]
        for item in report_obj["measurements"]:
            if item["metric"] == qual.MILLION_EVENT_METRIC:
                item["values"] = [400.0] * 11 + [1001.0]
                item.update(summarize_measurement(item["values"]))
                self.assertLess(item["median"], 1000.0)
                self.assertGreater(item["p95"], 1000.0)
                break
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_metrics"]["status"], "FAIL")
        self.assertTrue(any("exceeds budget 1000.0" in message for message in result["checks"]["v2_h02_metrics"]["failures"]))

        evidence = valid_evidence()
        for platform_name in qual.REQUIRED_PLATFORMS:
            report_obj = arm_of(evidence, platform_name, "candidate")["report"]
            for entry in report_obj["resources"]:
                if entry["scenario"] == "idle" and entry["role"] == "ui":
                    entry["cpu_percent"] = 5.0
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_metrics"]["status"], "FAIL")
        self.assertTrue(any("cpu_percent" in message for message in result["checks"]["v2_h02_metrics"]["failures"]))

    def test_v2_h02_metrics_enforces_absolute_idle_cpu_budget(self):
        evidence = valid_evidence()
        for platform_name in qual.REQUIRED_PLATFORMS:
            for role in qual.ROLES:
                report_obj = arm_of(evidence, platform_name, role)["report"]
                for entry in report_obj["resources"]:
                    if entry["scenario"] == "idle":
                        entry["cpu_percent"] = qual.IDLE_CPU_MAX_PERCENT
                        entry["cpu_percent_first_half"] = qual.IDLE_CPU_MAX_PERCENT
                        entry["cpu_percent_second_half"] = qual.IDLE_CPU_MAX_PERCENT
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["status"], "PASS", result)

        for process_role in ("ui", "collector"):
            evidence = valid_evidence()
            report_obj = arm_of(evidence, "linux-x86_64", "candidate")["report"]
            matches = [
                entry
                for entry in report_obj["resources"]
                if entry["scenario"] == "idle" and entry["role"] == process_role
            ]
            self.assertTrue(matches)
            for entry in matches:
                entry["cpu_percent"] = qual.IDLE_CPU_MAX_PERCENT + 0.01
                entry["cpu_percent_first_half"] = qual.IDLE_CPU_MAX_PERCENT + 0.01
                entry["cpu_percent_second_half"] = qual.IDLE_CPU_MAX_PERCENT + 0.01
            result = qual.evaluate_evidence(evidence)
            self.assertEqual(result["checks"]["v2_h02_metrics"]["status"], "FAIL")
            self.assertTrue(
                any(
                    "idle CPU" in message
                    for message in result["checks"]["v2_h02_metrics"]["failures"]
                )
            )

    def test_v2_h02_storage_rejects_non_equivalent_accounting_and_missing_days(self):
        evidence = valid_evidence()
        storage_obj = arm_of(evidence, "linux-x86_64", "candidate")["storage"]
        storage_obj["accounting"]["method"] = "logical-only-inventory"
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_storage"]["status"], "FAIL")
        self.assertTrue(any("accounting metadata differ" in message for message in result["checks"]["v2_h02_storage"]["failures"]))

        evidence = valid_evidence()
        storage_obj = arm_of(evidence, "macos-arm64", "candidate")["storage"]
        del storage_obj["whole_store"]["components"]["wal"]
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_storage"]["status"], "FAIL")
        self.assertTrue(any("components.wal" in message for message in result["checks"]["v2_h02_storage"]["missing"]))

        evidence = valid_evidence()
        storage_obj = arm_of(evidence, "linux-x86_64", "baseline")["storage"]
        storage_obj["whole_store"]["whole_store_bytes"] += 4096
        storage_obj["journal"]["wal_bytes"] = 4096
        storage_obj["journal"]["state"] = "active-wal"
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_storage"]["status"], "FAIL")
        failures = result["checks"]["v2_h02_storage"]["failures"]
        self.assertTrue(any("physical allocation total" in message for message in failures))
        self.assertTrue(any("wal_bytes" in message for message in failures))
        self.assertTrue(any("journal.state" in message for message in failures))

        evidence = valid_evidence()
        storage_obj = arm_of(evidence, "macos-arm64", "baseline")["storage"]
        storage_obj["simulated_days"] = [
            day for day in storage_obj["simulated_days"] if day["days"] != 90
        ]
        del storage_obj["maintenance_stalls"]
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_storage"]["status"], "FAIL")
        failures = result["checks"]["v2_h02_storage"]["failures"]
        missing = result["checks"]["v2_h02_storage"]["missing"]
        self.assertTrue(any("1, 7, 30 and 90" in message for message in failures))
        self.assertTrue(any("maintenance_stalls" in message for message in missing))

        evidence = valid_evidence()
        storage_obj = arm_of(evidence, "linux-x86_64", "candidate")["storage"]
        del storage_obj["io"]["physical_write_bytes"]
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_storage"]["status"], "FAIL")
        self.assertTrue(any("physical_write_bytes" in message for message in result["checks"]["v2_h02_storage"]["failures"]))

    def test_v2_h02_recovery_rejects_missed_duplicate_and_rejected_checkpoint_acceptance(self):
        evidence = valid_evidence()
        report_obj = arm_of(evidence, "linux-x86_64", "candidate")["report"]
        for entry in report_obj["drains"]:
            if entry["scenario"] == "high-rate":
                entry["observed_events"] = 399
                entry["distinct_events"] = 399
                entry["missed_events"] = 1
                entry["passed"] = True
                break
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_recovery"]["status"], "FAIL")
        self.assertTrue(any("missed or extra events" in message for message in result["checks"]["v2_h02_recovery"]["failures"]))

        evidence = valid_evidence()
        recovery_obj = arm_of(evidence, "macos-arm64", "candidate")["recovery"]
        recovery_obj["actions"][0]["duplicates"] = 2
        recovery_obj["actions"][1]["applied"] = 0
        recovery_obj["actions"].append(copy.deepcopy(recovery_obj["actions"][0]))
        result = qual.evaluate_evidence(evidence)
        failures = result["checks"]["v2_h02_recovery"]["failures"]
        self.assertTrue(any("duplicate action" in message for message in failures))
        self.assertTrue(any("duplicated actions" in message for message in failures))
        self.assertTrue(any("missed or extra actions" in message for message in failures))

        evidence = valid_evidence()
        recovery_obj = arm_of(evidence, "linux-x86_64", "candidate")["recovery"]
        recovery_obj["checkpoints"][1]["applied"] = True
        recovery_obj["applied_checkpoint_ids"] = ["ckpt-1", "ckpt-2"]
        result = qual.evaluate_evidence(evidence)
        failures = result["checks"]["v2_h02_recovery"]["failures"]
        self.assertTrue(any("rejected checkpoint" in message for message in failures))
        self.assertTrue(any("rejected checkpoint was applied" in message for message in failures))

        evidence = valid_evidence()
        recovery_obj = arm_of(evidence, "macos-arm64", "candidate")["recovery"]
        recovery_obj["checkpoints"] = []
        recovery_obj["accepted_checkpoint_ids"] = []
        recovery_obj["rejected_checkpoint_ids"] = []
        recovery_obj["applied_checkpoint_ids"] = []
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_recovery"]["status"], "FAIL")
        self.assertTrue(
            any(
                "must record accepted and rejected checkpoints" in message
                for message in result["checks"]["v2_h02_recovery"]["failures"]
            )
        )

        evidence = valid_evidence()
        recovery_obj = arm_of(evidence, "linux-x86_64", "candidate")["recovery"]
        recovery_obj["checkpoints"] = [recovery_obj["checkpoints"][0]]
        recovery_obj["accepted_checkpoint_ids"] = ["ckpt-1"]
        recovery_obj["rejected_checkpoint_ids"] = []
        recovery_obj["applied_checkpoint_ids"] = ["ckpt-1"]
        result = qual.evaluate_evidence(evidence)
        self.assertEqual(result["checks"]["v2_h02_recovery"]["status"], "FAIL")
        self.assertTrue(
            any(
                "must include at least one rejected checkpoint" in message
                for message in result["checks"]["v2_h02_recovery"]["failures"]
            )
        )

        evidence = valid_evidence()
        report_obj = arm_of(evidence, "macos-arm64", "baseline")["report"]
        for entry in report_obj["process_lifecycle"]:
            if entry["scenario"] == "idle":
                entry["exit_code"] = 1
                break
        recovery_obj = arm_of(evidence, "macos-arm64", "baseline")["recovery"]
        del recovery_obj["recovery_timing"]["p99_ms"]
        result = qual.evaluate_evidence(evidence)
        failures = result["checks"]["v2_h02_recovery"]["failures"]
        self.assertTrue(any("exit_code must be 0" in message for message in failures))
        self.assertTrue(any("recovery_timing.p99_ms" in message for message in failures))

    def test_cli_is_fail_closed_and_reports_structured_status(self):
        with tempfile.TemporaryDirectory(prefix="agenturm-h02-test-") as directory:
            path = Path(directory) / "evidence.json"
            path.write_text(json.dumps(valid_evidence()), encoding="utf-8")
            completed = subprocess.run(
                [sys.executable, str(HERE / "storage_v2_qualification.py"), "--evidence", str(path)],
                text=True,
                capture_output=True,
                check=False,
            )
            self.assertEqual(completed.returncode, 0, completed.stderr)
            payload = json.loads(completed.stdout)
            self.assertEqual(payload["status"], "PASS")
            path.write_text("{not json", encoding="utf-8")
            blocked = subprocess.run(
                [sys.executable, str(HERE / "storage_v2_qualification.py"), "--evidence", str(path)],
                text=True,
                capture_output=True,
                check=False,
            )
            self.assertEqual(blocked.returncode, 2)
            self.assertEqual(json.loads(blocked.stdout)["status"], "BLOCKED")


if __name__ == "__main__":
    unittest.main()
