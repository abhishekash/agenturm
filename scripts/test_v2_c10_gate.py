"""Fail-closed C10 gate controls using synthetic evidence only."""

import copy
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
SCRIPT = Path(__file__).with_name("storage_v2_compact_gate.py")
SPEC = importlib.util.spec_from_file_location("storage_v2_compact_gate", SCRIPT)
gate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(gate)
baseline = gate.baseline


def _allocation(total):
    wal_bytes = 128
    main_bytes = total - wal_bytes
    page_size = 4096
    used_pages = main_bytes // page_size
    categories = {
        category: {"pages": 0, "bytes": 0}
        for category in gate.SQLITE_CATEGORIES
    }
    categories["tables"] = {
        "pages": used_pages,
        "bytes": used_pages * page_size,
    }
    files = [
        {
            "id": "main",
            "role": "main",
            "bytes": main_bytes,
            "allocated_bytes": main_bytes,
        },
        {
            "id": "wal",
            "role": "wal",
            "bytes": wal_bytes,
            "allocated_bytes": wal_bytes,
        },
    ]
    role_bytes = {
        role: {"bytes": 0, "allocated_bytes": 0}
        for role in gate.FILE_ROLES
    }
    role_bytes["main"] = {
        "bytes": main_bytes,
        "allocated_bytes": main_bytes,
    }
    role_bytes["wal"] = {
        "bytes": wal_bytes,
        "allocated_bytes": wal_bytes,
    }
    return {
        "schema": gate.ALLOCATION_SCHEMA,
        "inventory_complete": True,
        "included_once": True,
        "double_counted": False,
        "files": files,
        "role_bytes": role_bytes,
        "raw_bytes": total,
        "allocated_bytes": total,
        "sqlite_pages": {
            "complete": True,
            "page_size": page_size,
            "page_count": used_pages,
            "free_pages": 0,
            "allocated_pages": used_pages,
            "attributed_pages": used_pages,
            "categories": categories,
        },
    }


def _measurement(family, total):
    expected = copy.deepcopy(baseline.FULL_FIXTURES[family])
    expected.update({
        "retained_observations": expected["counts"]["observations"],
        "pruned": False,
    })
    return {
        "status": "ok",
        "conditions": {
            "seed": gate.DEFAULT_SEED,
            "hardware": "synthetic-linux-x86_64",
            "journal_mode": "wal",
            "sqlite_version": "3.50.0-synthetic",
            "source_sha": "b" * 40,
            "retention": "unpruned",
        },
        "a01": expected,
        "retained_observations": expected["counts"]["observations"],
        "pruned": False,
        "allocation": _allocation(total),
    }


def complete_evidence():
    conditions = {
        "seed": gate.DEFAULT_SEED,
        "hardware": "synthetic-linux-x86_64",
        "journal_mode": "wal",
        "sqlite_version": "3.50.0-synthetic",
        "source_sha": "b" * 40,
        "retention": "unpruned",
    }
    fixtures = {}
    for family in gate.REQUIRED_FIXTURES:
        reference_bytes = 100_000 if family in gate.REQUIRED_SIZE_FIXTURES else 20_000
        compact_bytes = reference_bytes // 2 if family in gate.REQUIRED_SIZE_FIXTURES else 18_000
        reference = _measurement(family, reference_bytes)
        compact = _measurement(family, compact_bytes)
        reference["conditions"] = copy.deepcopy(conditions)
        compact["conditions"] = copy.deepcopy(conditions)
        fixtures[family] = {"reference": reference, "compact": compact}

    a03_tests = {
        test: True for test in (*gate.REQUIRED_A03_TESTS, gate.TRACE_OVERFLOW_TEST)
    }
    a04_tests = {test: True for test in gate.REQUIRED_A04_TESTS}
    measurements = {
        "reference": {
            "commit": {
                "samples_ms": [10.0, 12.0, 11.0, 13.0],
                "p50_ms": 11.5,
                "p95_ms": 13.0,
            },
            "roster_refresh": {
                "samples_ms": [1.0, 2.0, 2.0, 3.0],
                "p50_ms": 2.0,
                "p95_ms": 3.0,
            },
        },
        "compact": {
            "commit": {
                "samples_ms": [8.0, 9.0, 10.0, 11.0],
                "p50_ms": 9.5,
                "p95_ms": 11.0,
            },
            "roster_refresh": {
                "samples_ms": [0.8, 1.0, 1.2, 1.5],
                "p50_ms": 1.1,
                "p95_ms": 1.5,
            },
        },
    }
    return {
        "schema": gate.EVIDENCE_SCHEMA,
        "candidate_schema_version": 36,
        "candidate_sha": "b" * 40,
        "conditions": conditions,
        "fixtures": fixtures,
        "a03": {
            "schema": gate.A03_SCHEMA,
            "scope": "candidate-compact-schema-36",
            "candidate_schema_version": 36,
            "candidate_sha": "b" * 40,
            "result_present": True,
            "passed": True,
            "command": "cargo test --locked -p agenturm-store v2_equivalence",
            "exit_code": 0,
            "tests": a03_tests,
            "trace_overflow": {
                "v1": "partial",
                "compact": "partial",
                "passed": True,
            },
        },
        "a04": {
            "schema": gate.A04_SCHEMA,
            "scope": "candidate-compact-schema-36",
            "candidate_schema_version": 36,
            "candidate_sha": "b" * 40,
            "result_present": True,
            "passed": True,
            "command": "cargo test --locked -p agenturm-store v2_fault_tests",
            "exit_code": 0,
            "tests": a04_tests,
        },
        "performance": {
            "schema": gate.PERFORMANCE_SCHEMA,
            "command": gate.PERFORMANCE_COMMAND,
            "candidate_sha": "b" * 40,
            "conditions": copy.deepcopy(conditions),
            "result_present": True,
            "passed": True,
            "exit_code": 0,
            "repeats": 4,
            "fixture": {
                "observations": 1_000_000,
                "seed": gate.DEFAULT_SEED,
                "retention": "unpruned",
                "matched_conditions": True,
            },
            "measurements_ms": measurements,
            "interaction_budget_tests": {
                gate.REQUIRED_PERFORMANCE_TESTS[0]: {
                    "candidate_schema_version": 36,
                    "candidate_sha": "b" * 40,
                    "passed": True,
                    "observed_ms": 100.0,
                    "budget_ms": gate.INTERACTION_ROSTER_BUDGET_MS,
                },
            },
        },
        "integration": {
            "schema_version": 36,
            "requirements": {
                requirement: True
                for requirement in gate.INTEGRATION_REQUIREMENTS
            },
        },
    }


class CompactGateTests(unittest.TestCase):
    def test_v2_c10_size(self):
        evidence = complete_evidence()
        report = gate.evaluate_evidence(evidence)
        self.assertTrue(report["requirements"][
            "standard_and_tool_heavy_reduction_at_least_50_percent"
        ])
        self.assertTrue(report["qualified"], report)
        for family in gate.REQUIRED_SIZE_FIXTURES:
            for value in report["size_reduction"][family].values():
                self.assertEqual(value["ratio"], 0.5)
                self.assertTrue(value["passed"])

    def test_v2_c10_false_win(self):
        for label, mutate in (
            (
                "missing allocation metadata",
                lambda value: value["fixtures"]["standard"]["compact"][
                    "allocation"
                ].pop("role_bytes"),
            ),
            (
                "different retention",
                lambda value: value["fixtures"]["tool-heavy"]["compact"].update(
                    {"retained_observations": 1}
                ),
            ),
            (
                "unreported WAL bytes",
                lambda value: value["fixtures"]["standard"]["compact"][
                    "allocation"
                ]["role_bytes"]["wal"].update({"bytes": 0}),
            ),
            (
                "incomplete index attribution",
                lambda value: value["fixtures"]["standard"]["compact"][
                    "allocation"
                ]["sqlite_pages"]["categories"].pop("indexes"),
            ),
        ):
            with self.subTest(control=label):
                evidence = complete_evidence()
                mutate(evidence)
                report = gate.evaluate_evidence(evidence)
                self.assertFalse(report["qualified"])
                self.assertTrue(
                    report["missing"] or report["reasons"],
                    report,
                )

    def test_v2_c10_parity(self):
        evidence = complete_evidence()
        self.assertTrue(gate.evaluate_evidence(evidence)["qualified"])

        mismatch = copy.deepcopy(evidence)
        mismatch["a03"]["trace_overflow"].update({
            "v1": "partial",
            "compact": "error",
            "passed": False,
        })
        report = gate.evaluate_evidence(mismatch)
        self.assertFalse(report["qualified"])
        self.assertFalse(report["requirements"]["a03_candidate_parity"])
        self.assertTrue(any("trace-overflow parity fails" in item
                            for item in report["reasons"]))

        missing_case = copy.deepcopy(evidence)
        missing_case["a03"]["tests"].pop(gate.REQUIRED_A03_TESTS[0])
        report = gate.evaluate_evidence(missing_case)
        self.assertFalse(report["qualified"])
        self.assertTrue(any(gate.REQUIRED_A03_TESTS[0] in item
                            for item in report["reasons"]))

    def test_v2_c10_performance(self):
        evidence = complete_evidence()
        self.assertTrue(gate.evaluate_evidence(evidence)["qualified"])

        regression = copy.deepcopy(evidence)
        regression["performance"]["measurements_ms"]["compact"]["roster_refresh"] = {
            "samples_ms": [2.0, 3.0, 4.0, 5.0],
            "p50_ms": 3.5,
            "p95_ms": 5.0,
        }
        report = gate.evaluate_evidence(regression)
        self.assertFalse(report["qualified"])
        self.assertFalse(report["requirements"][
            "million_row_performance_and_interaction_budgets"
        ])
        self.assertTrue(any("roster_refresh p95 regressed" in item
                            for item in report["reasons"]))

        missing_large = copy.deepcopy(evidence)
        del missing_large["fixtures"]["large"]
        report = gate.evaluate_evidence(missing_large)
        self.assertFalse(report["qualified"])
        self.assertFalse(report["requirements"][
            "all_full_a01_fixtures_matched_and_unpruned"
        ])

        incomplete = copy.deepcopy(evidence)
        incomplete["performance"]["fixture"]["observations"] = 1_032
        report = gate.evaluate_evidence(incomplete)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("million-observation" in item
                            for item in report["reasons"]))

    def test_v2_c10_report_is_json_safe_and_unapproved(self):
        report = gate.evaluate_evidence({})
        self.assertFalse(report["qualified"])
        self.assertEqual(report["status"], "blocked")
        self.assertEqual(report["approval"]["owner"], "orchestrator")
        self.assertFalse(report["approval"]["beads_write_performed"])
        json.dumps(report, allow_nan=False)

    def test_v2_c10_cli_missing_bundle_fails_closed(self):
        with tempfile.TemporaryDirectory(
            prefix="c10-gate-", dir="/tmp/opencode"
        ) as directory:
            missing_path = str(Path(directory) / "missing-evidence.json")
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                code = gate.main(["--evidence", missing_path])
        self.assertEqual(code, 2)
        report = json.loads(output.getvalue())
        self.assertFalse(report["qualified"])
        self.assertEqual(report["status"], "blocked")
        self.assertIn("evidence file could not be inspected", report["reasons"])


if __name__ == "__main__":
    unittest.main()
