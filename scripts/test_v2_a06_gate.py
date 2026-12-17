"""Focused tests for the A06 storage design qualification gate and approval state."""

import copy
import importlib.util
import json
from pathlib import Path
import sys
import unittest

sys.dont_write_bytecode = True
SCRIPT = Path(__file__).with_name("storage_v2_baseline.py")
SPEC = importlib.util.spec_from_file_location("storage_v2_baseline", SCRIPT)
baseline = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(baseline)

SOURCE_SHA = baseline.FROZEN_BASE_SHA
SOURCE_TREE = baseline.FROZEN_BASE_TREE


def complete_provenance():
    def platform_record(role, system, arch, cpu, ram):
        return {
            "role": role,
            "os": {"system": system, "release": "synthetic-1.0"},
            "arch": arch,
            "cpu": cpu,
            "ram_bytes": ram,
            "compiler": {
                "rustc": "rustc 1.100.0 (synthetic)",
                "cargo": "cargo 1.100.0 (synthetic)",
            },
            "flags": {
                "profile": "release",
                "cargo_flags": ["--locked"],
                "rustflags": "",
            },
            "binaries": [
                {"name": "agenturm", "sha256": "a" * 64, "bytes": 1000},
                {"name": "agenturm-plugin-host", "sha256": "b" * 64, "bytes": 500},
            ],
            "python": "3.120.0",
            "sqlite": "3.45.0",
        }

    return {
        "schema": baseline.PROVENANCE_SCHEMA,
        "schema_version": 1,
        "generated_at": "2026-12-17T19:35:22Z",
        "seed": 35035,
        "source": {"sha": SOURCE_SHA, "tree": SOURCE_TREE},
        "platforms": [
            platform_record(
                "linux-reference", "Linux", "x86_64",
                "Synthetic Linux CPU", 16_000_000_000,
            ),
            platform_record(
                "native-apple-silicon", "Darwin", "arm64",
                "Apple M3 Max", 64_000_000_000,
            ),
        ],
        "native_apple_silicon_proof": {
            "source_sha": SOURCE_SHA,
            "os_system": "Darwin",
            "os_release": "25.0.0",
            "arch": "arm64",
            "chip": "Apple M3 Max",
            "collected_at": "2026-12-17T19:36:00Z",
            "command": (
                "python3 scripts/storage_v2_baseline.py --emit-provenance "
                f"--source-sha {SOURCE_SHA}"
            ),
        },
    }


def passing_evidence():
    return {
        "result_present": True,
        "passed": True,
        "covers_proposed_design": True,
        "reason": None,
    }


class GateTests(unittest.TestCase):
    def test_v2_a06_gate(self):
        qualified_provenance = baseline.validate_provenance(
            complete_provenance(),
            expected_source_sha=SOURCE_SHA,
            expected_tree_sha=SOURCE_TREE,
        )
        self.assertTrue(qualified_provenance["qualified"])
        fixtures = baseline.qualify_fixtures(
            baseline.frozen_fixture_reports("full"), fixture_set="full"
        )
        self.assertTrue(fixtures["qualified"])
        comparison = baseline.comparison_evidence_from_a05_reference()

        # Positive control: complete provenance, all seven fixtures, comparison,
        # candidate parity and candidate fault results make the evidence gate
        # eligible, but final approval remains orchestrator-owned and unwritten.
        gate = baseline.evaluate_qualification_gate(
            provenance_result=qualified_provenance,
            fixtures_result=fixtures,
            comparison_evidence=comparison,
            parity_evidence=passing_evidence(),
            fault_evidence=passing_evidence(),
        )
        self.assertTrue(gate["eligible_for_approval"], gate)
        self.assertEqual(gate["status"], "ready-for-orchestrator-approval")
        self.assertFalse(gate["approved"])
        self.assertIn("orchestrator", gate["approval_owner"])
        self.assertTrue(gate["orchestrator_approval"]["required"])
        self.assertEqual(gate["orchestrator_approval"]["status"], "pending")
        self.assertFalse(gate["orchestrator_approval"]["beads_write_performed"])
        self.assertEqual(gate["missing"], [])
        self.assertEqual(gate["reasons"], [])
        self.assertTrue(all(
            requirement["passed"] is True
            for requirement in gate["requirements"].values()
        ))
        self.assertTrue(gate["recommendation"]["supported_by_comparison_evidence"])
        self.assertEqual(
            gate["recommendation"]["design_id"],
            baseline.DESIGN_ID,
        )
        self.assertFalse(gate["recommendation"]["measured_combined_layout"])
        json.dumps(gate, allow_nan=False)

        # Final approval requires fixture_set == full. A qualified seven-family
        # smoke run cannot satisfy the final gate.
        smoke_fixtures = baseline.qualify_fixtures(
            baseline.frozen_fixture_reports("smoke"), fixture_set="smoke"
        )
        self.assertTrue(smoke_fixtures["qualified"])
        self.assertEqual(smoke_fixtures["fixture_set"], "smoke")
        smoke_gate = baseline.evaluate_qualification_gate(
            provenance_result=qualified_provenance,
            fixtures_result=smoke_fixtures,
            comparison_evidence=comparison,
            parity_evidence=passing_evidence(),
            fault_evidence=passing_evidence(),
        )
        self.assertFalse(smoke_gate["eligible_for_approval"])
        self.assertEqual(smoke_gate["status"], "pending")
        self.assertFalse(smoke_gate["approved"])
        self.assertTrue(any(
            "fixture_set 'smoke' is not full" in item
            for item in smoke_gate["missing"]
        ))
        self.assertFalse(smoke_gate["requirements"]["fixtures"]["passed"])
        self.assertTrue(smoke_gate["requirements"]["fixtures"]["full_set_required"])

        # Comparison gate requires measured compact/archived targets and their
        # parity evidence, not merely structurally present target dictionaries.
        for target_key, field_name in (
            ("compact", "measured"),
            ("compact", "parity_checks_all_true"),
            ("archived_zstd_blocks", "measured"),
            ("archived_zstd_blocks", "parity_checks_all_true"),
        ):
            with self.subTest(target=target_key, field=field_name):
                bad_target = copy.deepcopy(comparison)
                bad_target["targets"][target_key][field_name] = False
                result = baseline.evaluate_qualification_gate(
                    provenance_result=qualified_provenance,
                    fixtures_result=fixtures,
                    comparison_evidence=bad_target,
                    parity_evidence=passing_evidence(),
                    fault_evidence=passing_evidence(),
                )
                self.assertFalse(result["eligible_for_approval"])
                self.assertEqual(result["status"], "pending")
                self.assertFalse(result["approved"])
                self.assertTrue(any(
                    "target" in item and (
                        "measurement is missing" in item
                        or "parity evidence is missing" in item
                    )
                    for item in result["missing"]
                ))

        # CLI expected tree defaults to the frozen base tree; overriding it
        # explicitly requires a bounded justification.
        parser = baseline.build_arg_parser()
        default_args = parser.parse_args([])
        self.assertEqual(default_args.expected_tree_sha, SOURCE_TREE)
        self.assertEqual(default_args.expected_source_sha, SOURCE_SHA)
        self.assertIsNone(default_args.tree_sha)
        self.assertTrue(baseline.validate_tree_override(default_args))
        bad_override = parser.parse_args(["--expected-tree-sha", "0" * 40])
        with self.assertRaisesRegex(ValueError, "tree-override-reason"):
            baseline.validate_tree_override(bad_override)
        justified_override = parser.parse_args([
            "--expected-tree-sha", "0" * 40,
            "--tree-override-reason", "synthetic qualification control",
        ])
        self.assertTrue(baseline.validate_tree_override(justified_override))

        # Missing parity, fault, or comparison evidence must each prevent
        # approval eligibility and leave the gate pending.
        for name in ("parity", "fault", "comparison"):
            with self.subTest(missing=name):
                args = {
                    "provenance_result": qualified_provenance,
                    "fixtures_result": fixtures,
                    "comparison_evidence": copy.deepcopy(comparison),
                    "parity_evidence": passing_evidence(),
                    "fault_evidence": passing_evidence(),
                }
                args[f"{name}_evidence"] = None
                result = baseline.evaluate_qualification_gate(**args)
                self.assertFalse(result["eligible_for_approval"])
                self.assertEqual(result["status"], "pending")
                self.assertFalse(result["approved"])
                self.assertEqual(result["orchestrator_approval"]["status"], "pending")
                self.assertTrue(any(name in item for item in result["missing"]))

        # Deliberately failing parity/fault results and incomplete or
        # non-equivalent comparison controls also block approval.
        for name in ("parity", "fault"):
            failed = passing_evidence()
            failed["passed"] = False
            args = {
                "provenance_result": qualified_provenance,
                "fixtures_result": fixtures,
                "comparison_evidence": comparison,
                "parity_evidence": passing_evidence(),
                "fault_evidence": passing_evidence(),
            }
            args[f"{name}_evidence"] = failed
            result = baseline.evaluate_qualification_gate(**args)
            self.assertFalse(result["eligible_for_approval"])
            self.assertFalse(result["approved"])
            self.assertTrue(any(name in item for item in result["missing"]))

        uncovered_parity = passing_evidence()
        uncovered_parity["covers_proposed_design"] = False
        result = baseline.evaluate_qualification_gate(
            provenance_result=qualified_provenance,
            fixtures_result=fixtures,
            comparison_evidence=comparison,
            parity_evidence=uncovered_parity,
            fault_evidence=passing_evidence(),
        )
        self.assertFalse(result["eligible_for_approval"])
        self.assertTrue(any(
            "parity evidence does not cover" in item
            for item in result["missing"]
        ))

        for mutation in (
            {"result_present": False},
            {"qualified": False},
            {"same_fixture_for_all_engines": False},
            {"includes_indexes_wal_auxiliary_replay": False},
            {"measured_baseline_bytes": None},
        ):
            bad_comparison = copy.deepcopy(comparison)
            bad_comparison.update(mutation)
            result = baseline.evaluate_qualification_gate(
                provenance_result=qualified_provenance,
                fixtures_result=fixtures,
                comparison_evidence=bad_comparison,
                parity_evidence=passing_evidence(),
                fault_evidence=passing_evidence(),
            )
            self.assertFalse(result["eligible_for_approval"])
            self.assertFalse(result["approved"])
            self.assertTrue(result["missing"])

        # Missing native proof or missing fixture family blocks approval even
        # when parity, fault and comparison evidence are complete.
        pending_provenance = copy.deepcopy(complete_provenance())
        del pending_provenance["native_apple_silicon_proof"]
        pending_result = baseline.validate_provenance(
            pending_provenance, expected_source_sha=SOURCE_SHA
        )
        result = baseline.evaluate_qualification_gate(
            provenance_result=pending_result,
            fixtures_result=fixtures,
            comparison_evidence=comparison,
            parity_evidence=passing_evidence(),
            fault_evidence=passing_evidence(),
        )
        self.assertFalse(result["eligible_for_approval"])
        self.assertEqual(result["status"], "pending")
        self.assertTrue(any(
            "native Apple Silicon" in item for item in result["missing"]
        ))

        partial_fixtures = [item for item in baseline.frozen_fixture_reports("full")
                            if item["family"] != "payload-heavy"]
        partial_result = baseline.qualify_fixtures(partial_fixtures, fixture_set="full")
        result = baseline.evaluate_qualification_gate(
            provenance_result=qualified_provenance,
            fixtures_result=partial_result,
            comparison_evidence=comparison,
            parity_evidence=passing_evidence(),
            fault_evidence=passing_evidence(),
        )
        self.assertFalse(result["eligible_for_approval"])
        self.assertTrue(any(
            "payload-heavy" in item for item in result["missing"]
        ))

        # Honest record for this environment: the real A03/A04 links have no
        # candidate run results, so the gate remains pending and unapproved
        # even with the A05 comparison reference attached.
        actual_parity = baseline.actual_parity_evidence()
        actual_fault = baseline.actual_fault_evidence()
        self.assertFalse(actual_parity["result_present"])
        self.assertFalse(actual_fault["result_present"])
        actual_gate = baseline.evaluate_qualification_gate(
            provenance_result=qualified_provenance,
            fixtures_result=fixtures,
            comparison_evidence=comparison,
            parity_evidence=actual_parity,
            fault_evidence=actual_fault,
        )
        self.assertFalse(actual_gate["eligible_for_approval"])
        self.assertEqual(actual_gate["status"], "pending")
        self.assertFalse(actual_gate["approved"])
        self.assertTrue(any("parity" in item for item in actual_gate["missing"]))
        self.assertTrue(any("fault" in item for item in actual_gate["missing"]))

        # Recommendation controls: missing comparison is uncertain, and a target
        # larger than the measured baseline is rejected rather than approved.
        uncertain = baseline.recommend_storage_design(None)
        self.assertEqual(uncertain["status"], "uncertain")
        self.assertFalse(uncertain["supported_by_comparison_evidence"])
        rejected_comparison = copy.deepcopy(comparison)
        rejected_comparison["targets"]["compact"]["counted_bytes"] = (
            comparison["measured_baseline_bytes"] + 1
        )
        rejected_comparison["targets"]["archived_zstd_blocks"]["counted_bytes"] = (
            comparison["measured_baseline_bytes"] + 1
        )
        rejected = baseline.recommend_storage_design(rejected_comparison)
        self.assertEqual(rejected["status"], "rejected")
        self.assertFalse(rejected["supported_by_comparison_evidence"])

        # The built report explicitly keeps Beads/orchestrator approval pending
        # when candidate parity/fault evidence is missing, even with complete
        # provenance and all seven fixtures.
        report = baseline.build_baseline_report(
            complete_provenance(),
            source_sha=SOURCE_SHA,
            tree_sha=SOURCE_TREE,
            fixture_set="full",
            fixture_reports=baseline.frozen_fixture_reports("full"),
            expected_source_sha=SOURCE_SHA,
            expected_tree_sha=SOURCE_TREE,
            generated_at="2026-12-17T19:35:22Z",
        )
        self.assertTrue(report["provenance"]["qualification"]["qualified"])
        self.assertTrue(report["fixtures"]["qualified"])
        self.assertEqual(report["qualification_gate"]["status"], "pending")
        self.assertFalse(report["qualification_gate"]["eligible_for_approval"])
        self.assertEqual(report["design_approval"]["status"], "pending")
        self.assertFalse(report["design_approval"]["approved"])
        self.assertTrue(report["recommendation"]["supported_by_comparison_evidence"])
        self.assertIn("combined", report["recommendation"]["evidence"]["combined_layout"]["reason"])
        json.dumps(report, allow_nan=False)

        # Actual frozen artifact-backed provenance now qualifies, while the gate
        # still remains pending/unapproved because candidate A03 parity and A04
        # fault results are not attached.
        local_linux = complete_provenance()["platforms"][0]
        artifact_provenance = baseline.artifact_provenance_from_evidence(
            copy.deepcopy(baseline.FROZEN_RELEASE_ARTIFACT_EVIDENCE),
            local_platform=local_linux,
            generated_at="2026-12-17T20:10:00Z",
        )
        artifact_report = baseline.build_baseline_report(
            artifact_provenance,
            source_sha=SOURCE_SHA,
            tree_sha=SOURCE_TREE,
            fixture_set="full",
            fixture_reports=baseline.frozen_fixture_reports("full"),
            expected_source_sha=SOURCE_SHA,
            expected_tree_sha=SOURCE_TREE,
            generated_at="2026-12-17T20:10:00Z",
        )
        self.assertTrue(artifact_report["provenance"]["qualification"]["qualified"])
        self.assertTrue(artifact_report["fixtures"]["qualified"])
        self.assertEqual(artifact_report["qualification_gate"]["status"], "pending")
        self.assertFalse(artifact_report["qualification_gate"]["eligible_for_approval"])
        self.assertFalse(artifact_report["qualification_gate"]["approved"])
        self.assertEqual(artifact_report["design_approval"]["status"], "pending")
        self.assertFalse(artifact_report["design_approval"]["approved"])
        self.assertTrue(any(
            "parity" in item
            for item in artifact_report["qualification_gate"]["missing"]
        ))
        self.assertTrue(any(
            "fault" in item
            for item in artifact_report["qualification_gate"]["missing"]
        ))
        self.assertFalse(any(
            "native Apple Silicon" in item
            for item in artifact_report["qualification_gate"]["missing"]
        ))
        self.assertEqual(
            artifact_report["release_artifacts"]["schema"],
            baseline.RELEASE_ARTIFACT_SCHEMA,
        )
        self.assertEqual(
            artifact_report["provenance"]["record"]["platforms"][1]["binaries"][0]["sha256"],
            "8c5d7a6b46e9a3107b13710cc773232167d988b7a8533b8bd8701f090176a20c",
        )
        json.dumps(artifact_report, allow_nan=False)


if __name__ == "__main__":
    unittest.main()
