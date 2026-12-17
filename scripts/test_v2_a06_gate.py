"""Focused tests for the A06 baseline design gate and candidate qualification split."""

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
        baseline_parity = baseline.baseline_parity_evidence()
        baseline_fault = baseline.baseline_fault_evidence()

        self.assertEqual(baseline_parity["schema"], baseline.BASELINE_CI_EVIDENCE_SCHEMA)
        self.assertEqual(baseline_parity["kind"], "a03-baseline-parity")
        self.assertEqual(baseline_parity["scope"], "baseline-sqlite")
        self.assertIn("candidate compact+zstd parity", baseline_parity["scope_statement"].lower())
        self.assertEqual(baseline_parity["candidate_qualification_deferred_to"], "C10")
        self.assertFalse(baseline_parity["candidate_result_claimed"])
        self.assertEqual(
            baseline_parity["result"]["run_id"], "50138436454"
        )
        self.assertEqual(
            baseline_parity["result"]["run_url"],
            "https://github.com/abhishekash/agenturm/actions/runs/50138436454",
        )
        self.assertEqual(baseline_parity["result"]["head_sha"], SOURCE_SHA)
        self.assertEqual(baseline_parity["result"]["conclusion"], "success")
        self.assertEqual(baseline_parity["result"]["job_conclusion"], "success")
        self.assertEqual(
            baseline_parity["result"]["workflow_sha256"],
            "f81a3c3e1d3c70f22c4d34802a0b16988647b665cfb92f999f6d4315a1495b1c",
        )
        self.assertEqual(baseline_fault["kind"], "a04-baseline-fault")
        self.assertEqual(baseline_fault["scope"], "baseline-sqlite")
        self.assertIn("candidate compact+zstd fault", baseline_fault["scope_statement"].lower())
        self.assertEqual(baseline_fault["candidate_qualification_deferred_to"], "D08")
        self.assertEqual(
            baseline_fault["result"]["run_id"], baseline_parity["result"]["run_id"]
        )

        # Positive control: valid provenance, all seven full fixtures, A05
        # comparison, and passing baseline A03/A04 CI evidence make the design
        # gate eligible, while candidate qualification stays pending and final
        # approval remains orchestrator-owned/unwritten.
        gate = baseline.evaluate_qualification_gate(
            provenance_result=qualified_provenance,
            fixtures_result=fixtures,
            comparison_evidence=comparison,
            baseline_parity_evidence=baseline_parity,
            baseline_fault_evidence=baseline_fault,
        )
        self.assertTrue(gate["eligible_for_approval"], gate)
        self.assertEqual(gate["status"], "ready-for-orchestrator-approval")
        self.assertFalse(gate["approved"])
        self.assertIn("orchestrator", gate["approval_owner"])
        self.assertTrue(gate["orchestrator_approval"]["required"])
        self.assertEqual(gate["orchestrator_approval"]["status"], "pending")
        self.assertFalse(gate["orchestrator_approval"]["beads_write_performed"])
        self.assertEqual(gate["design_approval"]["status"],
                         "eligible-for-orchestrator-approval")
        self.assertTrue(gate["design_approval"]["eligible_for_approval"])
        self.assertFalse(gate["design_approval"]["approved"])
        self.assertTrue(gate["design_approval"]["orchestrator_action_required"])
        self.assertFalse(gate["design_approval"]["beads_write_performed"])
        self.assertEqual(gate["missing"], [])
        self.assertEqual(gate["reasons"], [])
        self.assertTrue(all(
            requirement["passed"] is True
            for requirement in gate["requirements"].values()
        ))
        self.assertEqual(
            set(gate["requirements"]),
            {
                "provenance", "native_apple_silicon", "fixtures", "comparison",
                "baseline_a03_parity", "baseline_a04_fault",
            },
        )
        candidate = gate["candidate_qualification"]
        self.assertEqual(candidate["schema"], baseline.CANDIDATE_QUALIFICATION_SCHEMA)
        self.assertEqual(candidate["status"], "pending-candidate-qualification")
        self.assertFalse(candidate["result_present"])
        self.assertIsNone(candidate["passed"])
        self.assertFalse(candidate["blocks_design_approval"])
        self.assertTrue(candidate["blocks_production_acceptance"])
        self.assertEqual(candidate["required_for"], ["C10", "D08"])
        self.assertEqual(candidate["a03_candidate_parity"]["status"], "pending")
        self.assertFalse(candidate["a03_candidate_parity"]["result_present"])
        self.assertIsNone(candidate["a03_candidate_parity"]["passed"])
        self.assertEqual(candidate["a04_candidate_fault"]["status"], "pending")
        self.assertFalse(candidate["a04_candidate_fault"]["result_present"])
        self.assertIsNone(candidate["a04_candidate_fault"]["passed"])
        self.assertEqual(gate["production_acceptance"]["status"],
                         "pending-candidate-qualification")
        self.assertFalse(gate["production_acceptance"]["eligible"])
        self.assertFalse(gate["production_acceptance"]["blocks_design_approval"])
        self.assertTrue(
            gate["production_acceptance"][
                "design_approval_does_not_imply_production_acceptance"
            ]
        )
        self.assertTrue(gate["recommendation"]["supported_by_comparison_evidence"])
        self.assertEqual(gate["recommendation"]["design_id"], baseline.DESIGN_ID)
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
            baseline_parity_evidence=baseline_parity,
            baseline_fault_evidence=baseline_fault,
        )
        self.assertFalse(smoke_gate["eligible_for_approval"])
        self.assertEqual(smoke_gate["status"], "pending")
        self.assertFalse(smoke_gate["approved"])
        self.assertTrue(any(
            "fixture_set 'smoke' is not full" in item
            for item in smoke_gate["missing"]
        ))

        # Comparison gate requires measured compact/archived targets and their
        # parity evidence, not merely structurally present dictionaries.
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
                    baseline_parity_evidence=baseline_parity,
                    baseline_fault_evidence=baseline_fault,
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

        # Missing or failed baseline A03 parity and A04 fault evidence block
        # eligibility with explicit negative controls.
        for label, keyword, expected_prefix in (
            ("parity", "baseline_parity_evidence", "baseline A03 parity evidence"),
            ("fault", "baseline_fault_evidence", "baseline A04 fault evidence"),
        ):
            with self.subTest(missing=label):
                args = {
                    "provenance_result": qualified_provenance,
                    "fixtures_result": fixtures,
                    "comparison_evidence": comparison,
                    "baseline_parity_evidence": copy.deepcopy(baseline_parity),
                    "baseline_fault_evidence": copy.deepcopy(baseline_fault),
                }
                args[keyword] = None
                result = baseline.evaluate_qualification_gate(**args)
                self.assertFalse(result["eligible_for_approval"])
                self.assertEqual(result["status"], "pending")
                self.assertFalse(result["approved"])
                self.assertTrue(any(
                    expected_prefix in item for item in result["missing"]
                ))

            with self.subTest(failed=label):
                failed = copy.deepcopy(
                    baseline_parity if label == "parity" else baseline_fault
                )
                failed["passed"] = False
                args = {
                    "provenance_result": qualified_provenance,
                    "fixtures_result": fixtures,
                    "comparison_evidence": comparison,
                    "baseline_parity_evidence": baseline_parity,
                    "baseline_fault_evidence": baseline_fault,
                }
                args[keyword] = failed
                result = baseline.evaluate_qualification_gate(**args)
                self.assertFalse(result["eligible_for_approval"])
                self.assertFalse(result["approved"])
                self.assertTrue(any(
                    f"{expected_prefix} did not pass" in item
                    for item in result["missing"]
                ))

        # Malformed, failed-CI, wrong-SHA, wrong-scope, or candidate-claiming
        # baseline evidence is rejected for both parity and fault.
        for label, keyword in (
            ("parity", "baseline_parity_evidence"),
            ("fault", "baseline_fault_evidence"),
        ):
            base_evidence = copy.deepcopy(
                baseline_parity if label == "parity" else baseline_fault
            )
            mutations = (
                ("schema", lambda item: item.update({"schema": "wrong"}),
                 "schema is not supported"),
                ("scope", lambda item: item.update({"scope": "candidate"}),
                 "scope must be baseline-sqlite"),
                ("scope-deferred",
                 lambda item: item.update({"scope_statement": "baseline sqlite only"}),
                 "scope statement"),
                ("commit",
                 lambda item: item.update({"evidence_commit": "0" * 40}),
                 "evidence commit"),
                ("candidate-claim",
                 lambda item: item.update({"candidate_result_claimed": True}),
                 "must not claim candidate"),
                ("result-flag",
                 lambda item: item.update({"result_present": False}),
                 "evidence result is missing"),
                ("ci-head",
                 lambda item: item["result"].update({"head_sha": "0" * 40}),
                 "CI provenance head_sha"),
                ("ci-head-short",
                 lambda item: item["result"].update({"head_sha": "f" * 40}),
                 "CI provenance head_sha"),
                ("ci-failure",
                 lambda item: item["result"].update({"conclusion": "failure"}),
                 "CI provenance conclusion"),
                ("ci-run",
                 lambda item: item["result"].update({"run_id": "999"}),
                 "CI provenance run_id"),
                ("ci-missing",
                 lambda item: item.pop("result"),
                 "CI result provenance is missing"),
            )
            for mutation_name, mutate, expected_text in mutations:
                with self.subTest(label=label, mutation=mutation_name):
                    malformed = copy.deepcopy(base_evidence)
                    mutate(malformed)
                    args = {
                        "provenance_result": qualified_provenance,
                        "fixtures_result": fixtures,
                        "comparison_evidence": comparison,
                        "baseline_parity_evidence": baseline_parity,
                        "baseline_fault_evidence": baseline_fault,
                    }
                    args[keyword] = malformed
                    result = baseline.evaluate_qualification_gate(**args)
                    self.assertFalse(result["eligible_for_approval"])
                    self.assertFalse(result["approved"])
                    self.assertTrue(any(
                        expected_text in item for item in result["missing"]
                    ), result["missing"])

        # Missing comparison evidence still blocks eligibility.
        result = baseline.evaluate_qualification_gate(
            provenance_result=qualified_provenance,
            fixtures_result=fixtures,
            comparison_evidence=None,
            baseline_parity_evidence=baseline_parity,
            baseline_fault_evidence=baseline_fault,
        )
        self.assertFalse(result["eligible_for_approval"])
        self.assertEqual(result["status"], "pending")
        self.assertFalse(result["approved"])
        self.assertTrue(any("comparison" in item for item in result["missing"]))

        # Wrong frozen source tree and missing native proof still fail
        # qualification/gate even with valid baseline CI evidence.
        wrong_tree = complete_provenance()
        wrong_tree["source"]["tree"] = "2" * 40
        wrong_tree_result = baseline.validate_provenance(
            wrong_tree,
            expected_source_sha=SOURCE_SHA,
            expected_tree_sha=SOURCE_TREE,
        )
        self.assertFalse(wrong_tree_result["qualified"])
        self.assertEqual(wrong_tree_result["status"], "invalid")
        self.assertTrue(any("tree" in item for item in wrong_tree_result["reasons"]))
        result = baseline.evaluate_qualification_gate(
            provenance_result=wrong_tree_result,
            fixtures_result=fixtures,
            comparison_evidence=comparison,
            baseline_parity_evidence=baseline_parity,
            baseline_fault_evidence=baseline_fault,
        )
        self.assertFalse(result["eligible_for_approval"])
        self.assertEqual(result["status"], "blocked")
        self.assertFalse(result["approved"])

        pending_provenance = copy.deepcopy(complete_provenance())
        del pending_provenance["native_apple_silicon_proof"]
        pending_result = baseline.validate_provenance(
            pending_provenance, expected_source_sha=SOURCE_SHA
        )
        result = baseline.evaluate_qualification_gate(
            provenance_result=pending_result,
            fixtures_result=fixtures,
            comparison_evidence=comparison,
            baseline_parity_evidence=baseline_parity,
            baseline_fault_evidence=baseline_fault,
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
            baseline_parity_evidence=baseline_parity,
            baseline_fault_evidence=baseline_fault,
        )
        self.assertFalse(result["eligible_for_approval"])
        self.assertTrue(any("payload-heavy" in item for item in result["missing"]))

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

        # The built report makes design approval eligible from baseline evidence
        # while explicitly keeping candidate compact+Zstd qualification pending.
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
        self.assertEqual(
            report["qualification_gate"]["status"], "ready-for-orchestrator-approval"
        )
        self.assertTrue(report["qualification_gate"]["eligible_for_approval"])
        self.assertFalse(report["qualification_gate"]["approved"])
        self.assertEqual(report["design_approval"]["status"],
                         "ready-for-orchestrator-approval")
        self.assertTrue(report["design_approval"]["eligible_for_approval"])
        self.assertFalse(report["design_approval"]["approved"])
        self.assertEqual(
            report["candidate_qualification"]["status"],
            "pending-candidate-qualification",
        )
        self.assertFalse(report["candidate_qualification"]["result_present"])
        self.assertIsNone(report["candidate_qualification"]["passed"])
        self.assertFalse(report["candidate_qualification"]["blocks_design_approval"])
        self.assertTrue(report["candidate_qualification"]["blocks_production_acceptance"])
        self.assertEqual(
            report["production_acceptance"]["status"],
            "pending-candidate-qualification",
        )
        self.assertFalse(report["production_acceptance"]["eligible"])
        self.assertEqual(
            report["baseline_evidence"]["schema"],
            baseline.BASELINE_CI_EVIDENCE_SCHEMA,
        )
        self.assertEqual(report["baseline_evidence"]["scope"], "baseline-sqlite")
        self.assertTrue(
            report["baseline_evidence"]["a03_parity"]["passed"]
        )
        self.assertTrue(
            report["baseline_evidence"]["a04_fault"]["passed"]
        )
        self.assertFalse(
            report["baseline_evidence"]["candidate_compact_zstd_results_attached"]
        )
        self.assertTrue(report["recommendation"]["supported_by_comparison_evidence"])
        self.assertIn(
            "combined",
            report["recommendation"]["evidence"]["combined_layout"]["reason"],
        )
        json.dumps(report, allow_nan=False)

        # Actual frozen artifact-backed provenance + baseline CI evidence yields
        # ready-for-orchestrator-approval while candidate qualification is pending.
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
        self.assertEqual(
            artifact_report["qualification_gate"]["status"],
            "ready-for-orchestrator-approval",
        )
        self.assertTrue(
            artifact_report["qualification_gate"]["eligible_for_approval"]
        )
        self.assertFalse(artifact_report["qualification_gate"]["approved"])
        self.assertEqual(artifact_report["design_approval"]["status"],
                         "ready-for-orchestrator-approval")
        self.assertFalse(artifact_report["design_approval"]["approved"])
        self.assertEqual(
            artifact_report["candidate_qualification"]["status"],
            "pending-candidate-qualification",
        )
        self.assertFalse(
            artifact_report["candidate_qualification"]["blocks_design_approval"]
        )
        self.assertTrue(
            artifact_report["candidate_qualification"]["blocks_production_acceptance"]
        )
        self.assertEqual(artifact_report["qualification_gate"]["missing"], [])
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
