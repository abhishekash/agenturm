#!/usr/bin/env python3
"""Focused parity and honesty checks for scripts/usability/decision_load.py.

Pure checks run with the Python standard library. When --binary (or the
AGENTURM_DECISION_LOAD_BINARY environment variable) is supplied under
`UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python`, disposable
smoke runs also verify:

* the stock usage-only aggregate path reports the legitimate
  capture-attention no-selectable-row state as `no_selectable_rows` without
  waiting for the scenario timeout or inventing rows/timings;
* the matched decision-bearing workload produces identical fixture digest,
  observation and session counts across two independent fixture builds;
* report/help/docstring record both workload definitions, unchanged sample
  sizes, thresholds and reproducible commands;
* generated reports contain no raw secrets.

Usage:
  python3 -B scripts/usability/decision_load_parity.py --self-check

  UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
    scripts/usability/decision_load_parity.py --self-check \
      --binary /tmp/opencode/agenturm-8gr-target-integration/debug/agenturm
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace


SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))
import decision_load as dl  # noqa: E402


EXPECTED_PRE_REGISTERED_GATES = {
    "no_input_thread_reads": {
        "statement": (
            "During scrolling, the cockpit main/input thread performs zero "
            "read/pread syscalls on history database, WAL/SHM/sidecars, "
            "configured source files, collection config or other non-terminal "
            "files. Terminal input reads on stdin/tty are excluded."
        ),
        "measurement": (
            "strace -ff -ttt -yy over a scrolling window on an isolated archive; "
            "main-thread trace file identified by its execve line; timestamps "
            "bounded by roster-visible and post-key wall clock."
        ),
        "threshold_non_terminal_reads": 0,
    },
    "p95_key_to_paint_ms": {
        "statement": (
            "p95 key-to-paint (visible selected rostered row change after a "
            "Down/Up key) is under 100 ms while scrolling under active ingestion "
            "and while the separate collector process is paused."
        ),
        "threshold_ms": 100.0,
        "scenarios": ["scroll_ingest", "scroll_paused_collector"],
        "minimum_samples": 20,
    },
    "startup_rss_regression": {
        "statement": (
            "Candidate startup and RSS regress by no more than 10% versus a "
            "comparable baseline run; a larger regression must be explained and "
            "resolved."
        ),
        "relative_max": 0.10,
        "warm_metrics": {
            "startup_p95_ms": "start_warm timing p95",
            "rss_peak_p95_bytes": "start_warm per-launch VmHWM p95",
        },
        "cold_metrics": {
            "startup_median_ms": "start_cold timing median over evicted history",
            "rss_peak_median_bytes": "start_cold VmHWM median over evicted history",
        },
        "comparability": (
            "Same host/kernel/CPU, workload sizes/seed, terminal geometry, "
            "collector interval, cache class, scenario parameters and both "
            "non-smoke release builds."
        ),
    },
}
EXPECTED_DEFAULT_WORKLOADS = {
    "small": {"observations": 20_000, "sessions": 200, "sources": 4},
    "large": {"observations": 1_000_000, "sessions": 400, "sources": 16},
}
EXPECTED_SMOKE_WORKLOADS = {
    "small": {"observations": 120, "sessions": 16, "sources": 2},
    "large": {"observations": 240, "sessions": 24, "sources": 4},
}
EXPECTED_SCENARIOS = (
    "start_cold",
    "start_warm",
    "idle_archive",
    "idle_collector",
    "scroll_ingest",
    "scroll_paused_collector",
    "input_thread_probe",
)
SECRET_PATTERNS = (
    re.compile(r"sk-[A-Za-z0-9_-]{16,}"),
    re.compile(r"gh[pousr]_[A-Za-z0-9]{20,}"),
    re.compile(r"AKIA[0-9A-Z]{16}"),
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
    re.compile(r"(?i)bearer\s+[A-Za-z0-9._-]{16,}"),
    re.compile(r"(?i)(?:api[_-]?key|password|secret)\s*[:=]\s*['\"]?[A-Za-z0-9._/-]{12,}"),
)
BANNER_LINE = (
    "  Capture attention · 18 items · existing review view · 0 show all runs         "
)
ROW_LINE = "  ›   Agent session 12                                      —          <1m ago  "


class FakeCockpit:
    def __init__(self, lines, updates=None):
        self.screen = SimpleNamespace(display=list(lines))
        self.started = time.monotonic_ns()
        self.updates = [list(item) for item in (updates or [])]
        self.reads = 0

    def selected_row_index(self):
        for index, row in enumerate(self.screen.display):
            if row.lstrip(" │").startswith("› "):
                return index
        return None

    def read(self, timeout):
        self.reads += 1
        if self.updates:
            self.screen.display = self.updates.pop(0)
        time.sleep(min(timeout, 0.005))
        return None


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def check_no_secret_leaks(text, label):
    for pattern in SECRET_PATTERNS:
        match = pattern.search(text)
        check(match is None, f"{label}: leaked secret-like value matching {pattern.pattern!r}")
    for key, value in os.environ.items():
        if len(value) < 12:
            continue
        upper = key.upper()
        if any(token in upper for token in ("SECRET", "API_KEY", "ACCESS_TOKEN", "AUTH_TOKEN")):
            check(value not in text, f"{label}: leaked environment value from {key}")


def pure_thresholds_and_samples():
    check(
        dl.PRE_REGISTERED_GATES == EXPECTED_PRE_REGISTERED_GATES,
        "pre-registered gates/thresholds changed",
    )
    check(dl.DEFAULT_WORKLOADS == EXPECTED_DEFAULT_WORKLOADS, "default workloads/sample sizes changed")
    check(dl.SMOKE_WORKLOADS == EXPECTED_SMOKE_WORKLOADS, "smoke workloads/sample sizes changed")
    check(tuple(dl.SCENARIOS) == EXPECTED_SCENARIOS, "scenario names/order changed")
    check(dl.DEFAULT_SEED == 35035, "default seed changed")
    check(dl.DEFAULT_KEYS == 40, "default scroll keys changed")
    check(
        dl.NO_SELECTABLE_STATUS == "no_selectable_rows",
        "no-selectable status constant changed",
    )
    defaults = vars(dl.build_parser().parse_args([]))
    check(defaults["workload_definition"] == "usage-only", "default workload definition must stay usage-only")
    check(defaults["seed_timeout_s"] == 1200.0, "default fixture seeding timeout changed")
    check(defaults["width"] == 80 and defaults["height"] == 24, "default terminal geometry changed")
    check(defaults["timeout"] == 60.0, "default timeout changed")
    check(defaults["collector_interval_ms"] is None, "collector interval default moved unexpectedly")
    for definition in dl.WORKLOAD_DEFINITIONS:
        args = SimpleNamespace(
            smoke=False,
            size_list=["small", "large"],
            workload_definition=definition,
            small_observations=None,
            small_sessions=None,
            small_sources=None,
            large_observations=None,
            large_sessions=None,
            large_sources=None,
        )
        workloads = dl.build_workloads(args)
        check(
            [(item["name"], item["observations"], item["sessions"], item["sources"]) for item in workloads]
            == [
                ("small", 20_000, 200, 4),
                ("large", 1_000_000, 400, 16),
            ],
            f"{definition}: default sample sizes changed",
        )
        smoke_args = SimpleNamespace(**{**vars(args), "smoke": True})
        smoke_workloads = dl.build_workloads(smoke_args)
        check(
            [(item["name"], item["observations"], item["sessions"], item["sources"]) for item in smoke_workloads]
            == [("small", 120, 16, 2), ("large", 240, 24, 4)],
            f"{definition}: smoke sample sizes changed",
        )


def pure_no_selectable_state():
    fake = FakeCockpit([BANNER_LINE, " " * 80])
    started = time.monotonic()
    state = dl.wait_roster_state(fake, timeout=2.0, settle_s=0.05)
    elapsed = time.monotonic() - started
    check(state["state"] == "no_selectable_rows", "banner was not classified as no_selectable_rows")
    check(state["selectable_row"] is False, "no-selectable state must not claim a selectable row")
    check("Capture attention · 18 items" in state["banner"], "banner evidence missing")
    check(elapsed < 1.0, f"no-selectable state took too long to report: {elapsed:.3f}s")
    check(fake.selected_row_index() is None, "fake cockpit must still have no row")

    # A transient banner followed by a real row must not be misclassified.
    transient = FakeCockpit([BANNER_LINE], updates=[[ROW_LINE]])
    transient_state = dl.wait_roster_state(transient, timeout=1.0, settle_s=0.25)
    check(
        transient_state["state"] == "selectable_row",
        "transient banner hid a selectable roster row",
    )

    # Unrecognized blank screens still wait and time out honestly.
    blank = FakeCockpit([" " * 80 for _ in range(24)])
    timed_out = False
    try:
        dl.wait_roster_state(blank, timeout=0.05, settle_s=0.01)
    except TimeoutError:
        timed_out = True
    check(timed_out, "blank/unrecognized screen was silently accepted as an empty roster")

    # wait_roster keeps tuple semantics for selectable rows and raises a fast
    # typed state error (not a hang) for the legitimate empty state.
    selectable = FakeCockpit([BANNER_LINE], updates=[[ROW_LINE]])
    latency, _ = dl.wait_roster(selectable, timeout=1.0)
    check(latency >= 0, "wait_roster selectable latency invalid")
    banner_only = FakeCockpit([BANNER_LINE])
    raised = False
    try:
        dl.wait_roster(banner_only, timeout=1.0)
    except dl.NoSelectableRowsState as error:
        raised = True
        check(error.state["state"] == "no_selectable_rows", "typed state missing")
    check(raised, "wait_roster did not surface the legitimate no-selectable state")


def minimal_report(*, profile="release", smoke=False, workload_definition="decision-bearing", scenarios=None):
    return {
        "schema": dl.SCHEMA,
        "metadata": {
            "smoke": smoke,
            "binary": {"profile": profile},
            "host": {
                "cpu_model": "test-cpu",
                "kernel": "test-kernel",
                "machine": "x86_64",
                "cpu_count": 8,
            },
            "parameters": {
                "width": 80,
                "height": 24,
                "collector_interval_ms": 100,
                "seed": dl.DEFAULT_SEED,
                "workload_definition": workload_definition,
            },
        },
        "workloads": [
            {
                "name": "small",
                "workload_definition": workload_definition,
                "observations_requested": 20_000,
                "sessions_requested": 200,
                "sources": 4,
                "fixture_digest": f"digest-{workload_definition}",
            }
        ],
        "scenarios": scenarios or [],
    }


def pure_gate_evaluator():
    selectable_scroll = {
        "scenario": "scroll_ingest",
        "history": "small",
        "status": "ok",
        "timing": {"n": 20, "p95": 12.0, "noise": None},
    }
    probe_ok = {
        "scenario": "input_thread_probe",
        "history": "small",
        "status": "ok",
        "available": True,
        "counts": {"non_terminal_reads": 0},
    }
    start_ok = {
        "scenario": "start_cold",
        "history": "small",
        "status": "ok",
        "timing": {"n": 5, "p50": 10.0, "p95": 12.0, "noise": None},
        "resources": {"vmhwm_bytes": {"p50": 1000, "p95": 1100}},
    }
    report = minimal_report(scenarios=[selectable_scroll, probe_ok, start_ok])
    gates = dl.evaluate_gates(report, None)
    p95 = [item for item in gates["evaluations"] if item["gate"] == "p95_key_to_paint_ms"]
    check(len(p95) == 1 and p95[0]["decision"] == "pass", "p95 pass behavior changed")
    probe = [item for item in gates["evaluations"] if item["gate"] == "no_input_thread_reads"]
    check(len(probe) == 1 and probe[0]["decision"] == "pass", "input-thread probe behavior changed")

    failing_scroll = {**selectable_scroll, "timing": {"n": 20, "p95": 100.5, "noise": None}}
    failing = dl.evaluate_gates(minimal_report(scenarios=[failing_scroll, probe_ok]), None)
    check(failing["overall"] == "failures_present", "failing p95 gate no longer fails overall")

    no_selectable_scenarios = [
        {
            "scenario": "start_cold",
            "history": "small",
            "status": "no_selectable_rows",
            "reason": "capture-attention banner",
            "roster_state": {"state": "no_selectable_rows", "banner": "Capture attention · 4 items"},
            "timing": {"n": 0, "p95": None},
            "resources": {},
        },
        {
            "scenario": "scroll_ingest",
            "history": "small",
            "status": "no_selectable_rows",
            "reason": "capture-attention banner",
            "roster_state": {"state": "no_selectable_rows", "banner": "Capture attention · 4 items"},
            "timing": {"n": 0, "p95": None},
        },
        {
            "scenario": "input_thread_probe",
            "history": "small",
            "status": "no_selectable_rows",
            "available": False,
            "reason": "no selectable roster row to scroll; input-thread probe not run",
            "roster_state": {"state": "no_selectable_rows"},
        },
    ]
    usage_smoke = dl.evaluate_gates(
        minimal_report(smoke=True, workload_definition="usage-only", scenarios=no_selectable_scenarios),
        None,
    )
    decisions = {item["decision"] for item in usage_smoke["evaluations"]}
    check("unmeasured" in decisions, "no-selectable scenarios must be unmeasured")
    check(
        not (decisions & {"fail", "fail_explain_or_resolve", "scenario_failed"}),
        f"legitimate no-selectable state was treated as failure: {decisions}",
    )
    check(
        usage_smoke["overall"] == "ineligible_for_candidate_claims",
        f"unexpected smoke overall: {usage_smoke['overall']}",
    )

    baseline = minimal_report(
        scenarios=[
            {
                "scenario": "start_cold",
                "history": "small",
                "status": "ok",
                "timing": {"n": 5, "p50": 10.0, "p95": 12.0, "noise": None},
                "resources": {"vmhwm_bytes": {"p50": 1000, "p95": 1100}},
            }
        ]
    )
    current = minimal_report(scenarios=[no_selectable_scenarios[0]])
    compared = dl.evaluate_gates(current, baseline)
    startup = [item for item in compared["evaluations"] if item["gate"] == "startup_rss_regression"]
    check(startup and all(item["decision"] == "unmeasured" for item in startup), "startup no-selectable not unmeasured")
    check(compared["overall"] == "incomplete", f"unexpected compared overall: {compared['overall']}")

    cross = minimal_report(workload_definition="usage-only")
    check(
        not dl.comparable_baseline(current, cross)["comparable"],
        "cross-workload baseline comparison must not be comparable",
    )


def pure_metadata_and_docs():
    doc = dl.__doc__ or ""
    check("usage-only" in doc and "decision-bearing" in doc, "docstring missing workload definitions")
    check(
        "200 sessions / 20,000 observations / 4 configured sources" in doc,
        "docstring missing small sample size",
    )
    check(
        "400 sessions / 1,000,000 observations / 16 configured sources" in doc,
        "docstring missing large sample size",
    )
    check(
        "--workload-definition usage-only" in doc and "--workload-definition decision-bearing" in doc,
        "docstring missing reproducible workload commands",
    )
    check("--seed-timeout-s" in doc, "docstring missing seeding timeout")
    metadata = dl.workload_definitions_metadata()
    check(metadata["default"] == "usage-only", "metadata default workload definition changed")
    check(
        set(metadata["definitions"]) == {"usage-only", "decision-bearing"},
        "metadata must record both workload definitions",
    )
    check(
        metadata["sample_sizes"]["default"] == EXPECTED_DEFAULT_WORKLOADS,
        "metadata default sample sizes drifted",
    )
    check(
        metadata["sample_sizes"]["smoke"] == EXPECTED_SMOKE_WORKLOADS,
        "metadata smoke sample sizes drifted",
    )
    for key in ("usage-only", "decision-bearing"):
        check(key in dl.REPRODUCIBLE_COMMANDS, f"missing reproducible command for {key}")
        command = dl.REPRODUCIBLE_COMMANDS[key]
        check(
            "UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2" in command
            and f"--workload-definition {key}" in command
            and "--report" in command,
            f"unexpected reproducible command for {key}",
        )
    help_result = subprocess.run(
        [sys.executable, "-B", str(SCRIPT_DIR / "decision_load.py"), "--help"],
        capture_output=True,
        text=True,
        timeout=15,
        check=False,
    )
    check(help_result.returncode == 0, f"--help failed: {help_result.stderr}")
    help_text = help_result.stdout
    for needle in (
        "usage-only",
        "decision-bearing",
        "200 sessions / 20,000",
        "400 sessions / 1,000,000",
        "--workload-definition {usage-only,decision-bearing}",
        "--seed-timeout-s",
        "metadata.workload_definitions",
        "metadata.reproducible_commands",
    ):
        check(needle in help_text, f"--help missing {needle!r}")
    check_no_secret_leaks(doc + "\n" + help_text, "docstring/help")

    with tempfile.TemporaryDirectory(prefix="decision-load-adapters-") as tmp:
        root = Path(tmp)
        for definition in dl.WORKLOAD_DEFINITIONS:
            spec = {
                "name": "small",
                "workload_definition": definition,
                "observations": 48,
                "sessions": 8,
                "sources": 2,
            }
            info = dl.write_workload_source_files(root / definition, spec, root / "bin")
            adapter_text = info["adapter"].read_text(encoding="utf-8")
            if definition == "usage-only":
                check(adapter_text == dl.ADAPTER_SOURCE, "usage-only adapter must stay byte-identical")
                check("lifecycle" not in adapter_text, "usage-only adapter must not inject lifecycle")
            else:
                check('"kind": "lifecycle"' in adapter_text, "decision-bearing adapter missing lifecycle")
                check('"state": "running"' in adapter_text, "decision-bearing lifecycle state missing")
                check(adapter_text != dl.ADAPTER_SOURCE, "decision-bearing adapter must differ")
                check(
                    info["adapter_sha256"] != dl.sha256_bytes(dl.ADAPTER_SOURCE.encode("utf-8")),
                    "decision-bearing adapter hash must differ",
                )


def run_cli(binary, args, env_extra=None, timeout=90):
    command = [
        sys.executable,
        "-B",
        str(SCRIPT_DIR / "decision_load.py"),
        "--binary",
        str(binary),
        *args,
    ]
    env = os.environ.copy()
    if env_extra:
        env.update(env_extra)
    started = time.monotonic()
    result = subprocess.run(
        command,
        capture_output=True,
        text=True,
        env=env,
        timeout=timeout,
        check=False,
    )
    elapsed = time.monotonic() - started
    if result.returncode != 0:
        raise AssertionError(
            f"decision_load CLI failed ({result.returncode}):\nSTDOUT:\n{result.stdout[-2000:]}\n"
            f"STDERR:\n{result.stderr[-2000:]}"
        )
    return result, elapsed


def integration_usage_only_aggregate(binary):
    secret_env = "sk-parity-sentinel-0123456789abcdef"
    with tempfile.TemporaryDirectory(prefix="decision-load-usage-parity-") as tmp:
        report_path = Path(tmp) / "usage-only.json"
        result, elapsed = run_cli(
            binary,
            [
                "--smoke",
                "--sizes",
                "small",
                "--workload-definition",
                "usage-only",
                "--scenarios",
                "start_warm,idle_archive,scroll_ingest,scroll_paused_collector,input_thread_probe",
                "--small-observations",
                "24",
                "--small-sessions",
                "4",
                "--small-sources",
                "1",
                "--timeout",
                "5",
                "--report",
                str(report_path),
            ],
            env_extra={"AGENTURM_PARITY_SECRET": secret_env},
            timeout=60,
        )
        check(elapsed < 30.0, f"usage-only aggregate smoke was too slow: {elapsed:.2f}s")
        report_text = report_path.read_text(encoding="utf-8")
        check(secret_env not in report_text, "report leaked secret-like environment value")
        check_no_secret_leaks(report_text, "usage-only report")
        report = json.loads(report_text)
        check(report["schema"] == dl.SCHEMA, "report schema changed")
        check(
            report["metadata"]["parameters"]["workload_definition"] == "usage-only",
            "report parameters missing workload definition",
        )
        check(
            set(report["metadata"]["workload_definitions"]["definitions"])
            == {"usage-only", "decision-bearing"},
            "report missing both workload definitions",
        )
        check(
            set(report["metadata"]["reproducible_commands"]) >= {"usage-only", "decision-bearing"},
            "report missing reproducible commands",
        )
        check(secret_env not in result.stdout, "stdout summary leaked secret-like value")
        workload = report["workloads"][0]
        check(workload["workload_definition"] == "usage-only", "usage-only workload definition mismatch")
        check(workload["observations_retained"] == 24, "usage-only observations changed")
        check(workload["sessions_retained"] == 4, "usage-only sessions changed")
        check(workload["observation_kind_counts"] == {"usage": 24}, "usage-only kinds mismatch")
        scenarios = {(item["scenario"], item["history"]): item for item in report["scenarios"]}
        start = scenarios[("start_warm", "small")]
        check(start["status"] == "no_selectable_rows", f"start_warm status: {start['status']}")
        check(start["timing"]["n"] == 0, "no-selectable start must not fabricate timing samples")
        check(
            start["roster_state"]["state"] == "no_selectable_rows",
            "start_warm missing no-selectable roster state",
        )
        check("Capture attention" in start["roster_state"]["banner"], "banner evidence missing")
        idle = scenarios[("idle_archive", "small")]
        check(idle["status"] == "ok", "idle_archive should still measure the banner state")
        check(idle["roster_state"]["state"] == "no_selectable_rows", "idle roster state missing")
        for name in ("scroll_ingest", "scroll_paused_collector"):
            scroll = scenarios[(name, "small")]
            check(scroll["status"] == "no_selectable_rows", f"{name} status: {scroll['status']}")
            check(scroll["timing"]["n"] == 0, f"{name} fabricated timing")
            check(scroll["samples"] == [], f"{name} fabricated scroll samples")
        probe = scenarios[("input_thread_probe", "small")]
        check(
            probe["status"] in {"no_selectable_rows", "unavailable"},
            f"input probe unexpected status: {probe['status']}",
        )
        if probe["status"] == "no_selectable_rows":
            check(probe["available"] is False, "no-selectable probe must not claim availability")
            check(probe["roster_state"]["state"] == "no_selectable_rows", "probe roster state missing")
        decisions = {item["decision"] for item in report["gates"]["evaluations"]}
        check(
            not (decisions & {"fail", "fail_explain_or_resolve", "scenario_failed"}),
            f"usage-only gates treated no-selectable state as failure: {decisions}",
        )
        check(
            report["gates"]["overall"] != "failures_present",
            "usage-only smoke reported failures_present",
        )


def integration_decision_bearing_parity(binary, baseline_binary):
    reports = {}
    with tempfile.TemporaryDirectory(prefix="decision-load-decision-parity-") as tmp:
        for role, build in (("baseline", baseline_binary), ("candidate", binary)):
            report_path = Path(tmp) / f"{role}.json"
            _, elapsed = run_cli(
                build,
                [
                    "--smoke",
                    "--sizes",
                    "small",
                    "--workload-definition",
                    "decision-bearing",
                    "--scenarios",
                    "start_warm",
                    "--small-observations",
                    "48",
                    "--small-sessions",
                    "8",
                    "--small-sources",
                    "2",
                    "--timeout",
                    "10",
                    "--label",
                    role,
                    "--report",
                    str(report_path),
                ],
                env_extra={"AGENTURM_PARITY_SECRET": "sk-parity-sentinel-0123456789abcdef"},
                timeout=60,
            )
            check(elapsed < 30.0, f"{role} decision-bearing smoke too slow: {elapsed:.2f}s")
            text = report_path.read_text(encoding="utf-8")
            check_no_secret_leaks(text, f"{role} report")
            check(
                "sk-parity-sentinel-0123456789abcdef" not in text,
                f"{role} report leaked sentinel secret",
            )
            report = json.loads(text)
            scenarios = {(item["scenario"], item["history"]): item for item in report["scenarios"]}
            start = scenarios[("start_warm", "small")]
            check(start["status"] == "ok", f"{role} decision-bearing start_warm status: {start['status']}")
            check(
                start["timing"]["n"] >= 1 and start["timing"]["p95"] is not None,
                f"{role} decision-bearing start_warm has no selectable timing",
            )
            check(
                report["metadata"]["parameters"]["workload_definition"] == "decision-bearing",
                f"{role} workload definition metadata missing",
            )
            check(
                set(report["metadata"]["workload_definitions"]["definitions"])
                == {"usage-only", "decision-bearing"},
                f"{role} report missing both workload definitions",
            )
            check(
                set(report["metadata"]["reproducible_commands"]) >= {"usage-only", "decision-bearing"},
                f"{role} report missing reproducible commands",
            )
            workload = report["workloads"][0]
            check(workload["workload_definition"] == "decision-bearing", f"{role} workload definition mismatch")
            check(workload["observations_retained"] == 48, f"{role} observations mismatch")
            check(workload["sessions_retained"] == 8, f"{role} sessions mismatch")
            check(workload["sources_retained"] == 2, f"{role} sources mismatch")
            check(
                workload["observation_kind_counts"] == {"lifecycle": 8, "usage": 40},
                f"{role} observation kinds mismatch: {workload['observation_kind_counts']}",
            )
            reports[role] = report

        fields = (
            "workload_definition",
            "observations_requested",
            "sessions_requested",
            "sources",
            "sources_configured",
            "adapter_sha256",
            "fixture_digest",
            "observations_retained",
            "distinct_events",
            "sources_retained",
            "sessions_retained",
            "observation_kind_counts",
        )
        baseline_workload = reports["baseline"]["workloads"][0]
        candidate_workload = reports["candidate"]["workloads"][0]
        for field in fields:
            check(
                baseline_workload.get(field) == candidate_workload.get(field),
                f"baseline/candidate workload field {field} differs: "
                f"{baseline_workload.get(field)!r} != {candidate_workload.get(field)!r}",
            )
        baseline_meta = reports["baseline"]["metadata"]
        candidate_meta = reports["candidate"]["metadata"]
        if (
            baseline_meta["binary"]["profile"] == candidate_meta["binary"]["profile"]
            and baseline_meta["host"].get("cpu_model") == candidate_meta["host"].get("cpu_model")
            and baseline_meta["host"].get("kernel") == candidate_meta["host"].get("kernel")
            and baseline_meta["host"].get("machine") == candidate_meta["host"].get("machine")
            and baseline_meta["host"].get("cpu_count") == candidate_meta["host"].get("cpu_count")
        ):
            comparison = dl.comparable_baseline(reports["candidate"], reports["baseline"])
            failed = [item for item in comparison["checks"] if not item["ok"]]
            check(comparison["comparable"], f"matched decision-bearing reports not comparable: {failed}")
        check(
            baseline_workload["fixture_digest"] != "",
            "decision-bearing fixture digest must be recorded",
        )


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--self-check", action="store_true", help="run pure checks and optional binary smoke checks")
    parser.add_argument(
        "--binary",
        type=Path,
        default=(Path(os.environ["AGENTURM_DECISION_LOAD_BINARY"]) if os.environ.get("AGENTURM_DECISION_LOAD_BINARY") else None),
        help="agenturm binary for disposable integration smoke checks (optional)",
    )
    parser.add_argument(
        "--baseline-binary",
        type=Path,
        help="optional second build binary for decision-bearing fixture parity (defaults to --binary)",
    )
    parser.add_argument("--skip-integration", action="store_true", help="run pure checks only")
    args = parser.parse_args()
    passed = []
    skipped = []

    checks = [
        ("thresholds/sample sizes/scenarios unchanged", pure_thresholds_and_samples),
        ("legitimate no-selectable-row state", pure_no_selectable_state),
        ("gate evaluator thresholds/statuses preserved", pure_gate_evaluator),
        ("metadata/help/docstring/adapter definitions", pure_metadata_and_docs),
    ]
    for name, function in checks:
        function()
        passed.append(name)

    if args.skip_integration or args.binary is None:
        skipped.append("binary integration smoke (pass --binary to enable)")
    else:
        if dl.pyte is None:
            skipped.append("binary integration smoke (pyte unavailable; run under uv --with pyte==0.8.2)")
        else:
            binary = args.binary.resolve()
            baseline_binary = (args.baseline_binary or args.binary).resolve()
            integration_usage_only_aggregate(binary)
            passed.append("usage-only aggregate reports no_selectable_rows without timeout")
            integration_decision_bearing_parity(binary, baseline_binary)
            passed.append("decision-bearing fixture digest/counts match across two builds")

    print(
        "decision_load parity self-check: PASS · "
        + f"{len(passed)} checks passed"
        + (f", {len(skipped)} skipped: {'; '.join(skipped)}" if skipped else "")
    )
    for name in passed:
        print(f"  PASS {name}")
    for name in skipped:
        print(f"  SKIP {name}")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except AssertionError as error:
        print(f"decision_load parity self-check: FAILED: {error}", file=sys.stderr)
        sys.exit(1)
