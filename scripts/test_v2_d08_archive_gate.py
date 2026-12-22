import copy
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import storage_v2_archive_gate as gate
import storage_v2_compare as compare


SOURCE_SHA = "a" * 40
BASELINE_BYTES = 128 * 1024
ARCHIVE_BYTES = 32 * 1024


class ArchiveGateTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.evidence = self._valid_evidence()

    def tearDown(self):
        self.temporary.cleanup()

    def _layout(self, family, arm, size):
        relative = f"{family}/{arm}"
        layout = self.root / relative
        layout.mkdir(parents=True, exist_ok=True)
        database = layout / "history.sqlite"
        database.write_bytes(bytes([len(family) % 251 + 1]) * size)
        return relative, database

    def _arm(self, family, arm, size):
        relative, database = self._layout(family, arm, size)
        value = {
            "layout": relative,
            "database": "history.sqlite",
            "quiescence": {
                "store_stopped": True,
                "checkpointed": True,
                "connections_closed": True,
            },
        }
        return value, database

    def _account(self, arm, database):
        inventory = compare.inventory_layout(database.parent)
        entry = next(item for item in inventory["files"] if item["path"] == database.name)
        arm["accounting"] = {
            "total_allocated_bytes": inventory["allocated_bytes"],
            "components": {
                "locator": {
                    "bytes": 4096,
                    "included_in_total": True,
                    "database_sha256": entry["sha256"],
                },
                "replay": {
                    "bytes": 2048,
                    "included_in_total": True,
                    "database_sha256": entry["sha256"],
                },
                "blob": {
                    "bytes": 8192,
                    "included_in_total": True,
                    "database_sha256": entry["sha256"],
                },
            },
        }

    def _valid_evidence(self):
        fixtures = {}
        for family in gate.REQUIRED_FIXTURES:
            baseline, _baseline_db = self._arm(
                family, "baseline", BASELINE_BYTES
            )
            archive, archive_db = self._arm(
                family, "archive", ARCHIVE_BYTES
            )
            self._account(archive, archive_db)
            fixtures[family] = {
                "baseline": baseline,
                "archive": archive,
            }
        return {
            "schema": gate.SCHEMA,
            "fixtures": fixtures,
            "safety": {
                "candidate_sha": SOURCE_SHA,
                "checks": {
                    key: {
                        "test": test,
                        "candidate_sha": SOURCE_SHA,
                        "outcome": "passed",
                    }
                    for key, test in gate.SAFETY_TESTS.items()
                },
            },
            "read_bounds": {
                "candidate_sha": SOURCE_SHA,
                "test": gate.READ_BOUNDS_TEST,
                "owner_cap_test": gate.OWNER_CAP_TEST,
                "max_authorized_owners": gate.MAX_AUTHORIZED_OWNERS,
                "owner_cap_outcome": "passed",
                "workloads": {
                    workload: {
                        "locator_work_units": 12,
                        "max_locator_work_units": 32,
                        "sqlite_vm_steps": 12_000,
                        "max_sqlite_vm_steps": 32_000,
                        "completed_sql_statements": 7,
                        "progress_callbacks": 12_001,
                        "pager_page_acquisitions": 12,
                        "pager_cache_misses": 2,
                        "max_pager_page_acquisitions": 32,
                        "pager_page_acquisition_overshoot": 0,
                        "coverage": "complete",
                        "decoded_uncompressed_bytes": 8 * 1024 * 1024,
                        "approval_ref": gate.OWNER_APPROVAL_REF,
                    }
                    for workload in ("sparse", "continuous")
                },
            },
        }

    def _evaluate(self, evidence=None):
        return gate.evaluate_evidence(
            evidence if evidence is not None else self.evidence,
            artifact_root=self.root,
        )

    def _rewrite_archive(self, family, size):
        archive = self.evidence["fixtures"][family]["archive"]
        database = self.root / archive["layout"] / archive["database"]
        database.write_bytes(b"z" * size)
        self._account(archive, database)

    def test_synthetic_archive_and_read_controls_pass_but_activation_gates_block(self):
        report = self._evaluate()
        self.assertEqual(report["status"], "BLOCKED")
        self.assertEqual(
            {name: result["status"] for name, result in report["checks"].items()},
            {
                "v2_d08_size": "PASS",
                "v2_d08_overhead": "PASS",
                "v2_d08_safety": "PASS",
                "v2_d08_read_bounds": "PASS",
                "v2_d08_pager_hard_bound": "BLOCKED",
                "v2_d08_grant_authority": "BLOCKED",
            },
        )
        self.assertTrue(
            any(
                "candidate-bound proof" in item
                for item in report["checks"]["v2_d08_pager_hard_bound"]["missing"]
            )
        )
        self.assertTrue(
            any(
                "candidate-bound proof" in item
                for item in report["checks"]["v2_d08_grant_authority"]["missing"]
            )
        )
        self.assertLessEqual(
            report["fixtures"]["standard"]["ratio"],
            gate.SIZE_RATIO_NUMERATOR / gate.SIZE_RATIO_DENOMINATOR,
        )

    def test_size_red_to_green_for_each_full_fixture_ratio(self):
        self._rewrite_archive("standard", 64 * 1024)
        red = self._evaluate()
        self.assertEqual(red["checks"]["v2_d08_size"]["status"], "FAIL")
        self.assertEqual(red["fixtures"]["standard"]["status"], "FAIL")
        self.assertEqual(red["status"], "FAIL")

        self._rewrite_archive("standard", ARCHIVE_BYTES)
        green = self._evaluate()
        self.assertEqual(green["checks"]["v2_d08_size"]["status"], "PASS")
        self.assertEqual(green["fixtures"]["standard"]["status"], "PASS")

    def test_missing_agreed_fixture_is_blocked_and_never_passes(self):
        del self.evidence["fixtures"]["tool-heavy"]
        report = self._evaluate()
        self.assertEqual(report["checks"]["v2_d08_size"]["status"], "BLOCKED")
        self.assertEqual(report["status"], "BLOCKED")
        self.assertTrue(
            any(
                item.startswith("fixtures.tool-heavy")
                for item in report["checks"]["v2_d08_size"]["missing"]
            )
        )

    def test_locator_or_replay_omission_fails_overhead_control(self):
        for component in ("locator", "replay"):
            with self.subTest(component=component):
                self.evidence = self._valid_evidence()
                archive = self.evidence["fixtures"]["standard"]["archive"]
                archive["accounting"]["components"][component][
                    "included_in_total"
                ] = False
                report = self._evaluate()
                self.assertEqual(
                    report["checks"]["v2_d08_overhead"]["status"], "FAIL"
                )
                self.assertEqual(report["status"], "FAIL")
                self.assertTrue(
                    any(
                        component in message and "omitted" in message
                        for message in report["checks"]["v2_d08_overhead"]["failures"]
                    )
                )

    def test_overhead_red_to_green_requires_all_three_components(self):
        archive = self.evidence["fixtures"]["payload-heavy"]["archive"]
        del archive["accounting"]["components"]["blob"]
        red = self._evaluate()
        self.assertEqual(red["checks"]["v2_d08_overhead"]["status"], "BLOCKED")
        self.assertEqual(red["status"], "BLOCKED")
        self.assertTrue(
            any(
                "components.blob" in item
                for item in red["checks"]["v2_d08_overhead"]["missing"]
            )
        )

        self.evidence = self._valid_evidence()
        green = self._evaluate()
        self.assertEqual(green["checks"]["v2_d08_overhead"]["status"], "PASS")

    def test_each_existing_safety_failure_prevents_overall_pass(self):
        for check in gate.SAFETY_TESTS:
            with self.subTest(check=check):
                self.evidence = self._valid_evidence()
                self.evidence["safety"]["checks"][check]["outcome"] = "failed"
                report = self._evaluate()
                self.assertEqual(report["checks"]["v2_d08_safety"]["status"], "FAIL")
                self.assertEqual(report["status"], "FAIL")

    def test_missing_rust_safety_evidence_is_blocked(self):
        evidence = copy.deepcopy(self.evidence)
        del evidence["safety"]
        report = self._evaluate(evidence)
        self.assertEqual(report["checks"]["v2_d08_safety"]["status"], "BLOCKED")
        self.assertNotEqual(report["status"], "PASS")
        self.assertTrue(
            any("v2_d07_access" in item for item in report["checks"]["v2_d08_safety"]["missing"])
        )

    def test_read_bound_overrun_fails_and_missing_instrumentation_blocks(self):
        self.evidence["read_bounds"]["workloads"]["sparse"]["pager_page_acquisitions"] = 33
        self.evidence["read_bounds"]["workloads"]["sparse"][
            "pager_page_acquisition_overshoot"
        ] = 1
        report = self._evaluate()
        self.assertEqual(report["checks"]["v2_d08_read_bounds"]["status"], "FAIL")
        self.assertEqual(report["status"], "FAIL")

        evidence = copy.deepcopy(self.evidence)
        evidence.pop("read_bounds")
        report = self._evaluate(evidence)
        self.assertEqual(report["checks"]["v2_d08_read_bounds"]["status"], "BLOCKED")
        self.assertNotEqual(report["status"], "PASS")
        self.assertTrue(
            any(
                "Rust instrumentation" in item
                for item in report["checks"]["v2_d08_read_bounds"]["missing"]
            )
        )

    def test_read_bounds_require_exact_approval_and_consistent_counters(self):
        evidence = copy.deepcopy(self.evidence)
        evidence["read_bounds"]["workloads"]["sparse"]["approval_ref"] = "pending"
        self.assertEqual(
            self._evaluate(evidence)["checks"]["v2_d08_read_bounds"]["status"],
            "FAIL",
        )
        evidence = copy.deepcopy(self.evidence)
        evidence["read_bounds"]["workloads"]["continuous"]["pager_cache_misses"] = 13
        report = self._evaluate(evidence)
        self.assertEqual(report["checks"]["v2_d08_read_bounds"]["status"], "FAIL")
        evidence = copy.deepcopy(self.evidence)
        evidence["read_bounds"]["workloads"]["continuous"][
            "pager_page_acquisition_overshoot"
        ] = 1
        self.assertEqual(
            self._evaluate(evidence)["checks"]["v2_d08_read_bounds"]["status"],
            "FAIL",
        )

    def test_progress_callbacks_and_decoded_bytes_are_not_approved_budgets(self):
        evidence = copy.deepcopy(self.evidence)
        workload = evidence["read_bounds"]["workloads"]["sparse"]
        workload["progress_callbacks"] = 1_000_000
        workload["decoded_uncompressed_bytes"] = 10**12
        self.assertEqual(
            self._evaluate(evidence)["checks"]["v2_d08_read_bounds"]["status"],
            "PASS",
            "callbacks are approximate and decoded-byte limits remain separately pending",
        )

    def test_owner_cap_requires_256_limit_and_candidate_test_outcome(self):
        evidence = copy.deepcopy(self.evidence)
        evidence["read_bounds"]["max_authorized_owners"] = 257
        self.assertEqual(
            self._evaluate(evidence)["checks"]["v2_d08_read_bounds"]["status"],
            "FAIL",
        )
        evidence = copy.deepcopy(self.evidence)
        evidence["read_bounds"].pop("owner_cap_test")
        self.assertEqual(
            self._evaluate(evidence)["checks"]["v2_d08_read_bounds"]["status"],
            "BLOCKED",
        )

    def test_live_or_uncheckpointed_store_fails_quiescence(self):
        archive = self.evidence["fixtures"]["standard"]["archive"]
        archive["quiescence"]["connections_closed"] = False
        report = self._evaluate()
        self.assertEqual(report["checks"]["v2_d08_size"]["status"], "FAIL")
        self.assertEqual(report["status"], "FAIL")

    def test_missing_quiescence_blocks_ratio_instead_of_reporting_pass(self):
        archive = self.evidence["fixtures"]["standard"]["archive"]
        del archive["quiescence"]
        report = self._evaluate()
        self.assertEqual(report["fixtures"]["standard"]["status"], "BLOCKED")
        self.assertIsNone(report["fixtures"]["standard"]["ratio"])
        self.assertEqual(report["checks"]["v2_d08_size"]["status"], "BLOCKED")
        self.assertEqual(report["status"], "BLOCKED")

    def test_wal_with_remaining_frame_fails_quiescence(self):
        archive = self.evidence["fixtures"]["standard"]["archive"]
        database = self.root / archive["layout"] / archive["database"]
        wal = Path(str(database) + "-wal")
        page_size = 4096
        header = bytearray(32)
        header[:4] = b"\x37\x7f\x06\x82"
        header[8:12] = page_size.to_bytes(4, "big")
        wal.write_bytes(bytes(header) + bytes(24 + page_size))
        # Reconcile the changed physical file so only quiescence is under test.
        self._account(archive, database)
        report = self._evaluate()
        self.assertEqual(report["checks"]["v2_d08_size"]["status"], "FAIL")
        self.assertTrue(
            any(
                "WAL still contains 1 frame" in item
                for item in report["checks"]["v2_d08_size"]["failures"]
            )
        )
        self.assertEqual(report["status"], "FAIL")

    def test_overall_status_precedence_never_turns_blocked_into_pass(self):
        evidence = copy.deepcopy(self.evidence)
        del evidence["read_bounds"]
        report = self._evaluate(evidence)
        self.assertEqual(report["status"], "BLOCKED")
        rendered = gate.render_summary(report)
        self.assertIn("OVERALL: BLOCKED", rendered)
        self.assertNotIn("OVERALL: PASS", rendered)


if __name__ == "__main__":
    unittest.main()
