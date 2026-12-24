import copy
import hashlib
import json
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


class D14ArchiveGateTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.evidence = self._build_evidence()

    def tearDown(self):
        self.temporary.cleanup()

    def _sha(self, data):
        return hashlib.sha256(data).hexdigest()

    def _layout(self, relative, size, label):
        directory = self.root / relative
        directory.mkdir(parents=True, exist_ok=True)
        payload = (label.encode("utf-8") * ((size // max(1, len(label))) + 2))[:size]
        path = directory / "history.sqlite"
        path.write_bytes(payload)
        digest = self._sha(payload)
        roles = {role: {"bytes": 0, "allocated_bytes": 0} for role in gate.D14_LAYOUT_ROLES}
        roles["main"] = {"bytes": len(payload), "allocated_bytes": len(payload)}
        return {
            "raw_bytes": len(payload),
            "allocated_bytes": len(payload),
            "files": [
                {
                    "path": "history.sqlite",
                    "role": "main",
                    "bytes": len(payload),
                    "allocated_bytes": len(payload),
                    "sha256": digest,
                }
            ],
            "role_bytes": roles,
        }, digest

    def _attribution(self, digest, size):
        components = {}
        for index, component in enumerate(gate.COMPONENTS):
            components[component] = {
                "bytes": index + 1,
                "included_in_total": True,
                "database_sha256": digest,
            }
        return {
            "database_sha256": digest,
            "page_size": 4096,
            "page_count": max(1, (size + 4095) // 4096),
            "free_pages": 0,
            "main_raw_bytes": size,
            "components": components,
        }

    def _reclamation(self, name, candidate_sha, sealed_size, reclaimed_size):
        before_layout, before_sha = self._layout(
            f"work/work-{name}/unused-before", sealed_size, f"{name}-before"
        )
        after_layout, after_sha = self._layout(
            f"work/work-{name}/reclaim", reclaimed_size, f"{name}-after"
        )
        before_attr = self._attribution(before_sha, before_layout["raw_bytes"])
        after_attr = self._attribution(after_sha, after_layout["raw_bytes"])
        return {
            "candidate_sha": candidate_sha,
            "api": "archive_lab_composition::d14_supported_reclamation",
            "supported_lifecycle": True,
            "offline_vacuum_into_substitute": False,
            "staging_policy": "owner-only 0700 staging directory in destination parent with verified cutover",
            "before": {
                "layout": before_layout,
                "attribution": before_attr,
                "allocated_bytes": before_layout["allocated_bytes"],
                "main_sha256": before_sha,
            },
            "after": {
                "layout": after_layout,
                "attribution": after_attr,
                "allocated_bytes": after_layout["allocated_bytes"],
                "main_sha256": after_sha,
            },
            "report": {
                "schema": "agenturm-storage-v2-compaction/1",
                "status": "ok",
                "supported_local_mode": True,
                "active_exclusion_verified": True,
                "owner_only_permissions": True,
                "integrity_verified": True,
                "logical_equivalence_verified": True,
                "free_space": {"required_bytes": 1, "available_bytes": 2, "sufficient": True, "reason": "ok"},
                "before": {"total_bytes": before_layout["raw_bytes"]},
                "after": {"total_bytes": after_layout["raw_bytes"]},
            },
            "reclaimed_allocated_bytes": before_layout["allocated_bytes"] - after_layout["allocated_bytes"],
            "all_files_in_final_layout_counted": 1,
            "sidecars_once": True,
            "reader_interference_accounted": True,
            "active_reader_interference": {
                "attempted": True,
                "rejected": True,
                "bytes_unchanged": True,
                "status": "error",
                "reason": "database is busy: active reader could not be excluded",
            },
            "peak_and_write_cost": {
                "conservative_peak_disk_bytes": before_layout["allocated_bytes"] + 5000,
                "conservative_write_bytes": 6000,
            },
        }

    def _build_evidence(self):
        candidate_sha = "b" * 40
        workloads = []
        for name in gate.D14_WORKLOAD_ORDER:
            baseline_size = 40_000 if name == "payload-heavy" else 12_000
            sealed_size = 13_000 if name == "payload-heavy" else 9_000
            archive_size = 12_800 if name == "payload-heavy" else 2_500
            baseline_layout, baseline_sha = self._layout(
                f"work/work-{name}/sealed-baseline", baseline_size, f"{name}-baseline"
            )
            archive_layout, archive_sha = self._layout(
                f"work/work-{name}/sealed-archive", sealed_size, f"{name}-archive"
            )
            passes = archive_size * gate.D14_RATIO_DENOMINATOR <= baseline_size * gate.D14_RATIO_NUMERATOR
            blocker = None
            status = "PASS" if passes and blocker is None else "FAIL"
            pages = []
            for read_workload in ("sparse", "continuous"):
                approved = gate.D14_APPROVED_READ_LIMITS[read_workload]
                pages.append(
                    {
                        "workload": read_workload,
                        "source_id": "fixture.storage-a",
                        "session_id": "session-0000",
                        "limit": gate.D14_BOUNDED_READ_LIMIT,
                        "latest_revision_only": True,
                        "expected_non_empty": True,
                        "result_count": 1,
                        "has_more": False,
                        "coverage": "complete",
                        "first_event_id": "event-0",
                        "last_event_id": "event-0",
                        "work": {"decoded_records": 1, "sqlite_vm_steps": 10},
                        "budgets": dict(approved),
                    }
                )
            workloads.append(
                {
                    "workload": name,
                    "seed": gate.D14_SEED,
                    "candidate_sha": candidate_sha,
                    "status": status,
                    "fixture_digest": self._sha(name.encode("utf-8")),
                    "admission": {
                        "admitted": True,
                        "payload_rows": 4000 if name == "payload-heavy" else 0,
                        "payload_bytes": 16_384 if name == "payload-heavy" else 0,
                    },
                    "compaction": {
                        "api": gate.D14_CANDIDATE_COMPACTION_API,
                        "archived_records": 100,
                        "max_records_per_block": 128,
                        "max_block_uncompressed_bytes": 262144,
                    },
                    "grants": {
                        "grant_count": 1,
                        "revocation_denied_grant_changed": True,
                        "revocation_denied_exact_replay": True,
                    },
                    "replay": {
                        "api": gate.D14_CANDIDATE_REPLAY_API,
                        "exact_lookup_archived": True,
                        "probe_replayed": True,
                        "fixture_last_batch": "replayed",
                        "inventory": {"batches": 1, "receipts": 1},
                    },
                    "integrity": {
                        "check_integrity": True,
                        "corrupt_block_rejected": True,
                    },
                    "reads": {
                        "workload": name,
                        "candidate_sha": candidate_sha,
                        "api": gate.D14_CANDIDATE_READ_API,
                        "pages": pages,
                        "max_authorized_owners": 256,
                    },
                    "layout": {
                        "baseline": baseline_layout,
                        "archive": archive_layout,
                        "sealed_archive_allocated_bytes": archive_layout["allocated_bytes"],
                        "baseline_attribution": self._attribution(
                            baseline_sha, baseline_layout["raw_bytes"]
                        ),
                        "archive_attribution": self._attribution(
                            archive_sha, archive_layout["raw_bytes"]
                        ),
                    },
                    "work_summary_separation": {
                        "candidate_schema_omits_work_summary_tables": True,
                        "v5_comparison_arm_preserved": True,
                        "included_in_historical_size_gate": False,
                        "bytes_in_historical_size_gate": 0,
                    },
                    "size_gate": {
                        "basis": "physically_reclaimed_after",
                        "baseline_allocated_bytes": baseline_layout["allocated_bytes"],
                        "sealed_before_archive_allocated_bytes": archive_layout["allocated_bytes"],
                        "archive_allocated_bytes": archive_size,
                        "rule": "archive_allocated_bytes * 100 <= baseline_allocated_bytes * 30",
                        "status": "PASS" if passes else "FAIL",
                    },
                    "payload_blocker": blocker,
                    "payload_table": {
                        "measurement_stage": "post_compaction" if name == "payload-heavy" else None,
                        "rows": 4000 if name == "payload-heavy" else 0,
                        "raw_bytes": 16_480 if name == "payload-heavy" else 0,
                        "archived_rows": 4000 if name == "payload-heavy" else 0,
                        "history_sequence_rows": 4000 if name == "payload-heavy" else 0,
                        "archive_locator_rows": 4000 if name == "payload-heavy" else 0,
                        "unsupported_hot_rows": 0,
                        "unsupported_hot_raw_bytes": 0,
                        "compressed_frame_bytes": 8_300 if name == "payload-heavy" else 0,
                        "uncompressed_json_bytes": 16_480 if name == "payload-heavy" else 0,
                        "table_allocated_bytes": 8_900 if name == "payload-heavy" else 0,
                        "supporting_index_allocated_bytes": 128 if name == "payload-heavy" else 0,
                        "table_and_index_allocated_bytes": 9_028 if name == "payload-heavy" else 0,
                    },
                    "payload_storage": (
                        {
                            "full_archive_allocated_bytes": archive_size,
                            "metadata_only_allocated_bytes": 2_000,
                            "payload_table_and_index_allocated_bytes": 9_028,
                            "permitted_lossless_high_entropy_overhead": {
                                "classification": "independently compressed attached telemetry may be high entropy",
                                "counts_toward_unchanged_size_gate": True,
                                "cross_source_or_cross_grant_sharing": False,
                                "pruning_or_silent_drop": False,
                                "note": "lossless frames and mappings remain included in the full-footprint gate",
                            },
                        }
                        if name == "payload-heavy"
                        else None
                    ),
                    "reclamation": self._reclamation(
                        name, candidate_sha, sealed_size, archive_size
                    ),
                }
            )
        evidence = {
            "schema": gate.D14_SCHEMA,
            "seed": gate.D14_SEED,
            "candidate_sha": candidate_sha,
            "binding": {
                "candidate_sha": candidate_sha,
                "seed": gate.D14_SEED,
                "format_under_test": gate.D14_CANDIDATE_FORMAT_UNDER_TEST,
                "candidate_archive_arm": gate.D14_CANDIDATE_READ_API,
                "candidate_compaction_api": gate.D14_CANDIDATE_COMPACTION_API,
                "comparison_arm_preserved": True,
                "size_gate_basis": "physically_reclaimed_after_layout",
            },
            "ratio_policy": {
                "numerator": gate.D14_RATIO_NUMERATOR,
                "denominator": gate.D14_RATIO_DENOMINATOR,
                "average_used": False,
                "pruning_used": False,
                "free_pages_are_savings": False,
            },
            "approved_read_limits": copy.deepcopy(gate.D14_APPROVED_READ_LIMITS),
            "workloads": workloads,
            "overall_size_gate_status": "FAIL",
            "blockers": ["payload-heavy: size gate FAIL; retained per-source payloads exceed unchanged 30% limit"],
            "bounds_support": {
                "measured_pager_ceiling_is_hard_bound": False,
                "strict_pager_runtime_bound_status": "BLOCKED",
                "decode_memory_bound_status": "BLOCKED",
                "safety_proof_status": "BLOCKED",
                "supported_bounds_complete": False,
            },
            "format_decision": {
                "decision": "DO_NOT_PROMOTE",
                "safety_proof_status": "BLOCKED",
                "strict_pager_runtime_bound": "BLOCKED",
                "decode_memory_bound": "BLOCKED",
                "size_gate_status": "FAIL",
            },
        }
        evidence_path = self.root / "d14-evidence.json"
        evidence_path.write_text(json.dumps(evidence, indent=2, sort_keys=True) + "\n")
        (self.root / "d14-attestation.json").write_text(
            json.dumps(
                {
                    "schema": gate.D14_ATTESTATION_SCHEMA,
                    "candidate_sha": candidate_sha,
                    "seed": gate.D14_SEED,
                    "status": "FAIL",
                },
                indent=2,
                sort_keys=True,
            )
            + "\n"
        )
        entries = []
        for path in sorted(self.root.rglob("*")):
            if path.is_file() and path.name != "checksums.json":
                data = path.read_bytes()
                entries.append(
                    {
                        "path": path.relative_to(self.root).as_posix(),
                        "bytes": len(data),
                        "allocated_bytes": len(data),
                        "sha256": self._sha(data),
                    }
                )
        (self.root / "checksums.json").write_text(
            json.dumps(
                {"schema": gate.D14_CHECKSUM_SCHEMA, "files": entries},
                indent=2,
                sort_keys=True,
            )
            + "\n"
        )
        return evidence

    def _evaluate(self, evidence=None, artifact_root=None):
        return gate.evaluate_d14_evidence(
            self.evidence if evidence is None else evidence,
            artifact_root=str(self.root) if artifact_root == "default" else artifact_root,
        )

    def test_d14_gate_accepts_structurally_honest_evidence_and_reports_size_failure(self):
        report = self._evaluate(artifact_root="default")
        self.assertEqual(report["checks"]["v2_d14_structure"]["status"], "PASS")
        self.assertEqual(report["checks"]["v2_d14_size"]["status"], "FAIL")
        self.assertEqual(report["status"], "FAIL")
        self.assertEqual(report["workloads"]["payload-heavy"], "FAIL")
        payload = self.evidence["workloads"][5]
        self.assertIsNone(payload["payload_blocker"])
        self.assertEqual(payload["payload_table"]["unsupported_hot_rows"], 0)
        self.assertTrue(
            payload["payload_storage"]["permitted_lossless_high_entropy_overhead"][
                "counts_toward_unchanged_size_gate"
            ]
        )
        self.assertIn(
            "D14 size gate failed: per-workload ratio failures or unsupported payload blockers remain",
            report["failures"],
        )
        rendered = gate.render_d14_summary(report)
        self.assertIn("OVERALL: FAIL", rendered)
        self.assertIn("v2_d14_bounds BLOCKED", rendered)

    def test_d14_gate_rejects_missing_sidecar_role_and_skipped_workload(self):
        evidence = copy.deepcopy(self.evidence)
        del evidence["workloads"][1]["reclamation"]["after"]["layout"]["role_bytes"]["shm"]
        report = self._evaluate(evidence)
        self.assertEqual(report["checks"]["v2_d14_structure"]["status"], "FAIL")
        self.assertTrue(
            any("missing sidecar role shm" in item for item in report["failures"])
        )
        evidence = copy.deepcopy(self.evidence)
        evidence["workloads"].pop()
        report = self._evaluate(evidence)
        self.assertTrue(
            any("all seven unpruned A01 workloads" in item for item in report["failures"])
        )

    def test_d14_gate_rejects_mixed_candidate_sha_bindings(self):
        for path in (
            ("workload", lambda item: item.__setitem__("candidate_sha", "c" * 40)),
            ("reads", lambda item: item["reads"].__setitem__("candidate_sha", "c" * 40)),
            (
                "reclamation",
                lambda item: item["reclamation"].__setitem__("candidate_sha", "c" * 40),
            ),
        ):
            evidence = copy.deepcopy(self.evidence)
            _, mutate = path
            mutate(evidence["workloads"][2])
            report = self._evaluate(evidence)
            self.assertEqual(report["checks"]["v2_d14_structure"]["status"], "FAIL")
            self.assertTrue(
                any("candidate_sha" in item or "sha" in item for item in report["failures"]),
                report["failures"],
            )

    def test_d14_gate_rejects_unsupported_payload_without_blocker_and_overclaims(self):
        evidence = copy.deepcopy(self.evidence)
        evidence["workloads"][5]["status"] = "PASS"
        report = self._evaluate(evidence)
        self.assertTrue(
            any("status PASS contradicts computed size/blocker facts" in item for item in report["failures"])
        )
        evidence = copy.deepcopy(self.evidence)
        payload = evidence["workloads"][5]
        payload["payload_table"]["unsupported_hot_rows"] = 1
        payload["payload_table"]["unsupported_hot_raw_bytes"] = 1024
        report = self._evaluate(evidence)
        self.assertTrue(
            any("unsupported hot payload requires an explicit blocker" in item for item in report["failures"])
        )
        evidence = copy.deepcopy(self.evidence)
        evidence["workloads"][5]["payload_table"]["rows"] = 0
        report = self._evaluate(evidence)
        self.assertTrue(
            any("rows must be a valid nonnegative integer" in item for item in report["failures"])
        )
        evidence = copy.deepcopy(self.evidence)
        evidence["workloads"][5]["payload_storage"]["permitted_lossless_high_entropy_overhead"][
            "counts_toward_unchanged_size_gate"
        ] = False
        report = self._evaluate(evidence)
        self.assertTrue(
            any("payload exception weakens accounting or source isolation" in item for item in report["failures"])
        )
        evidence = copy.deepcopy(self.evidence)
        evidence["workloads"][5]["payload_storage"]["permitted_lossless_high_entropy_overhead"][
            "cross_source_or_cross_grant_sharing"
        ] = True
        report = self._evaluate(evidence)
        self.assertTrue(
            any("payload exception weakens accounting or source isolation" in item for item in report["failures"])
        )
        evidence = copy.deepcopy(self.evidence)
        evidence["bounds_support"]["measured_pager_ceiling_is_hard_bound"] = True
        report = self._evaluate(evidence)
        self.assertTrue(
            any("bounds support overclaims" in item for item in report["failures"])
        )
        evidence = copy.deepcopy(self.evidence)
        evidence["format_decision"]["decision"] = "PROMOTE"
        report = self._evaluate(evidence)
        self.assertTrue(
            any("format decision overclaims promotion" in item for item in report["failures"])
        )
        evidence = copy.deepcopy(self.evidence)
        evidence["workloads"][0]["work_summary_separation"]["included_in_historical_size_gate"] = True
        report = self._evaluate(evidence)
        self.assertTrue(
            any("work-summary separation evidence incomplete" in item for item in report["failures"])
        )
        evidence = copy.deepcopy(self.evidence)
        evidence["workloads"][0]["size_gate"]["basis"] = "sealed_archive_before_reclamation"
        report = self._evaluate(evidence)
        self.assertTrue(
            any("physically reclaimed layout" in item for item in report["failures"])
        )

    def test_d14_gate_requires_post_compaction_payload_bindings(self):
        for field, value, expected_failure in (
            ("measurement_stage", "pre_compaction", "not post-compaction"),
            ("history_sequence_rows", 3999, "complete history-sequence/archive-locator bindings"),
            ("archive_locator_rows", 3999, "complete history-sequence/archive-locator bindings"),
        ):
            evidence = copy.deepcopy(self.evidence)
            evidence["workloads"][5]["payload_table"][field] = value
            report = self._evaluate(evidence)
            self.assertEqual(report["checks"]["v2_d14_structure"]["status"], "FAIL")
            self.assertTrue(
                any(expected_failure in item for item in report["failures"]),
                report["failures"],
            )

    def test_d14_gate_requires_post_compaction_payloads_to_match_admission_oracle(self):
        evidence = copy.deepcopy(self.evidence)
        table = evidence["workloads"][5]["payload_table"]
        table["rows"] = 3999
        table["archived_rows"] = 3999
        table["history_sequence_rows"] = 3999
        table["archive_locator_rows"] = 3999
        report = self._evaluate(evidence)
        self.assertEqual(report["checks"]["v2_d14_structure"]["status"], "FAIL")
        self.assertTrue(
            any("payload row count differs from independent admission oracle" in item for item in report["failures"]),
            report["failures"],
        )

        evidence = copy.deepcopy(self.evidence)
        table = evidence["workloads"][5]["payload_table"]
        table["raw_bytes"] = 16_383
        table["uncompressed_json_bytes"] = 16_383
        report = self._evaluate(evidence)
        self.assertEqual(report["checks"]["v2_d14_structure"]["status"], "FAIL")
        self.assertTrue(
            any("uncompressed JSON bytes are below admitted raw-text payload bytes" in item for item in report["failures"]),
            report["failures"],
        )

    def test_d14_gate_validates_fixture_row_expectation(self):
        evidence = copy.deepcopy(self.evidence)
        payload_pages = evidence["workloads"][5]["reads"]["pages"]
        for page in payload_pages:
            page["expected_non_empty"] = False
            page["result_count"] = 0
        report = self._evaluate(evidence)
        self.assertEqual(report["checks"]["v2_d14_structure"]["status"], "PASS", report["failures"])

        evidence = copy.deepcopy(self.evidence)
        del evidence["workloads"][0]["reads"]["pages"][0]["expected_non_empty"]
        report = self._evaluate(evidence)
        self.assertTrue(any("missing fixture row expectation" in item for item in report["failures"]))

        evidence = copy.deepcopy(self.evidence)
        evidence["workloads"][0]["reads"]["pages"][0]["result_count"] = 0
        report = self._evaluate(evidence)
        self.assertTrue(any("bounded read returned no observations" in item for item in report["failures"]))

        evidence = copy.deepcopy(self.evidence)
        evidence["workloads"][5]["reads"]["pages"][0]["expected_non_empty"] = False
        report = self._evaluate(evidence)
        self.assertTrue(any("observed rows for a zero-row fixture owner" in item for item in report["failures"]))

    def test_d14_gate_rejects_tampered_or_missing_artifacts(self):
        self.root.joinpath("work/work-tiny/sealed-archive/history.sqlite").write_bytes(b"tampered")
        report = self._evaluate(artifact_root="default")
        self.assertEqual(report["checks"]["v2_d14_structure"]["status"], "FAIL")
        self.assertEqual(report["status"], "FAIL")
        self.assertTrue(
            any("D14 artifact" in item for item in report["failures"]),
            report["failures"],
        )
        (self.root / "checksums.json").unlink()
        report = self._evaluate(artifact_root="default")
        self.assertEqual(report["checks"]["v2_d14_structure"]["status"], "BLOCKED")
        self.assertTrue(
            any("checksum manifest" in item for item in report["missing"]),
            report["missing"],
        )


if __name__ == "__main__":
    unittest.main()
