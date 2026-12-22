"""Fail-closed C10 gate controls with synthetic disk and CI-artifact evidence."""

import copy
import contextlib
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
import zipfile

sys.dont_write_bytecode = True
SCRIPT = Path(__file__).with_name("storage_v2_compact_gate.py")
SPEC = importlib.util.spec_from_file_location("storage_v2_compact_gate", SCRIPT)
gate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(gate)
baseline = gate.baseline


def _create_database(layout, rows):
    layout.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="c10-source-", dir="/tmp/opencode") as source:
        source_db = Path(source) / "history.sqlite"
        connection = gate.profile.sqlite3.connect(source_db)
        try:
            connection.execute("PRAGMA journal_mode=WAL")
            connection.execute("PRAGMA wal_autocheckpoint=0")
            connection.execute("CREATE TABLE payloads (value BLOB NOT NULL)")
            payload = b"x" * 3500
            connection.executemany(
                "INSERT INTO payloads(value) VALUES (?)",
                ((payload + index.to_bytes(4, "big"),) for index in range(rows)),
            )
            connection.commit()
            source_wal = Path(str(source_db) + "-wal")
            if not source_wal.is_file():
                raise AssertionError("synthetic live WAL was not created")
            for suffix in ("", "-wal", "-shm"):
                source_path = Path(str(source_db) + suffix)
                if source_path.is_file():
                    shutil.copyfile(source_path, layout / ("history.sqlite" + suffix))
        finally:
            connection.close()
    with (layout / "sparse-auxiliary.bin").open("wb") as stream:
        stream.truncate(64 * 1024)


def _actual_allocation(root, layout_relative):
    layout = root / layout_relative
    database_path = layout / "history.sqlite"
    inventory = gate.compare.inventory_layout(layout)
    if inventory["status"] != "ok":
        raise AssertionError("synthetic layout inventory failed")
    files = [
        {
            "path": item["path"],
            "role": gate._gate_file_role(item["role"]),
            "bytes": item["bytes"],
            "allocated_bytes": item["allocated_bytes"],
            "sha256": item["sha256"],
        }
        for item in inventory["files"]
    ]
    role_bytes = {
        role: {"bytes": 0, "allocated_bytes": 0}
        for role in gate.FILE_ROLES
    }
    for item in files:
        role_bytes[item["role"]]["bytes"] += item["bytes"]
        role_bytes[item["role"]]["allocated_bytes"] += item["allocated_bytes"]
    report = gate.profile.profile_database(database_path, include_dbstat=True)
    if (
        report["status"] != "ok"
        or report["dbstat"]["available"] is not True
        or report["dbstat"]["coverage"]["complete"] is not True
    ):
        raise AssertionError(f"synthetic SQLite profiler did not complete: {report}")
    db = report["database"]
    categories = {
        category: {
            "pages": report["dbstat"]["categories"][category]["pages"],
            "bytes": report["dbstat"]["categories"][category]["bytes"],
        }
        for category in gate.SQLITE_CATEGORIES
    }
    return {
        "schema": gate.ALLOCATION_SCHEMA,
        "layout_path": layout_relative,
        "database_path": "history.sqlite",
        "files": files,
        "role_bytes": role_bytes,
        "raw_bytes": inventory["raw_bytes"],
        "allocated_bytes": inventory["allocated_bytes"],
        "sqlite_pages": {
            "page_size": db["page_size"],
            "page_count": db["page_count"],
            "free_pages": db["free_pages"],
            "used_pages": db["used_pages"],
            "categories": categories,
        },
    }


def _fixture_measurement(root, family, arm, rows, conditions):
    layout_relative = f"fixtures/{family}/{arm}"
    _create_database(root / layout_relative, rows)
    expected = copy.deepcopy(baseline.FULL_FIXTURES[family])
    expected.update({
        "retained_observations": expected["counts"]["observations"],
        "pruned": False,
    })
    return {
        "status": "ok",
        "conditions": copy.deepcopy(conditions),
        "a01": expected,
        "retained_observations": expected["counts"]["observations"],
        "pruned": False,
        "allocation": _actual_allocation(root, layout_relative),
    }


def _result_artifact(root, suite, candidate_sha, *, invocation=None, tests=None,
                     trace=("partial", "partial"), run_id=None, run_attempt=1,
                     artifact_candidate_sha=None):
    expected = gate.EXPECTED_INVOCATIONS[suite]
    invocation = invocation or {
        "argv": expected["argv"],
        "environment": expected["environment"],
    }
    tests = tuple(expected["tests"] if tests is None else tests)
    run_id = run_id or (71003 if suite == "a03" else 71004)
    run_attempt = run_attempt or 1
    result_candidate_sha = artifact_candidate_sha or candidate_sha
    artifact_id = run_id + 100_000
    artifact_name = gate.RUN_ARTIFACT_NAMES[suite]
    run_marker = (
        f"C10_CANDIDATE suite={suite} schema=36 sha={result_candidate_sha} "
        f"run={run_id} attempt={run_attempt}"
    )
    invocation_marker = "C10_INVOKE " + json.dumps(
        invocation, sort_keys=True, separators=(",", ":")
    )
    lines = [run_marker, invocation_marker]
    lines.extend(f"test {test} ... ok" for test in tests)
    lines.append(
        f"test result: ok. {len(tests)} passed; 0 failed; "
        "0 ignored; 0 measured; 0 filtered out"
    )
    if suite == "a03":
        lines.append(
            f"C10_TRACE_OVERFLOW v1={trace[0]} compact={trace[1]}"
        )
    stdout = ("\n".join(lines) + "\n").encode()
    stderr = b""
    result = {
        "schema": gate.RUN_RESULT_SCHEMA,
        "suite": suite,
        "candidate_sha": result_candidate_sha,
        "candidate_schema_version": 36,
        "run_id": run_id,
        "run_attempt": run_attempt,
        "invocation": invocation,
        "exit_code": 0,
        "stdout_sha256": hashlib.sha256(stdout).hexdigest(),
        "stderr_sha256": hashlib.sha256(stderr).hexdigest(),
    }
    archive_relative = f"ci-artifacts/{suite}.zip"
    archive_path = root / archive_relative
    archive_path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        archive.writestr("result.json", json.dumps(result, sort_keys=True).encode())
        archive.writestr("stdout.log", stdout)
        archive.writestr("stderr.log", stderr)
    archive_digest = hashlib.sha256(archive_path.read_bytes()).hexdigest()
    descriptor = {
        "run_id": run_id,
        "run_attempt": run_attempt,
        "artifact_id": artifact_id,
        "artifact_name": artifact_name,
        "archive": archive_relative,
    }
    provenance = {
        "repository": gate.REPOSITORY,
        "run_id": run_id,
        "run_attempt": run_attempt,
        "head_sha": candidate_sha,
        "run_head_sha": "d" * 40,
        "workflow_path": gate.WORKFLOW_PATH,
        "run_status": "completed",
        "run_conclusion": "success",
        "job_name": gate.CI_JOB_NAME,
        "job_status": "completed",
        "job_conclusion": "success",
        "artifact_id": artifact_id,
        "artifact_name": artifact_name,
        "artifact_digest": f"sha256:{archive_digest}",
    }
    return descriptor, provenance


class SyntheticGitHubVerifier(gate.GitHubArtifactVerifier):
    """Synthetic API responses exercised through the production verifier."""

    def __init__(self, records):
        self.records = records

    def _api(self, path):
        pieces = path.split("/")
        if len(pieces) < 6:
            raise ValueError("unsupported synthetic GitHub API path")
        run_id = int(pieces[5].split("?", 1)[0])
        record = next(
            (
                item for key, item in self.records.items()
                if key[0] == run_id
            ),
            None,
        )
        if record is None:
            raise ValueError("synthetic GitHub run or artifact was not found")
        if len(pieces) == 6:
            return {
                "id": record["run_id"],
                "run_attempt": record["run_attempt"],
                "head_sha": record["run_head_sha"],
                "event": "pull_request",
                "pull_requests": [{
                    "head": {
                        "sha": record["head_sha"],
                        "repo": None,
                    },
                }],
                "status": record["run_status"],
                "conclusion": record["run_conclusion"],
                "path": record["workflow_path"] + "@refs/pull/612/merge",
                "repository": {"full_name": record["repository"]},
            }
        if pieces[6].startswith("jobs"):
            return {
                "jobs": [{
                    "name": record["job_name"],
                    "run_attempt": record["run_attempt"],
                    "status": record["job_status"],
                    "conclusion": record["job_conclusion"],
                }]
            }
        if pieces[6].startswith("artifacts"):
            return {
                "artifacts": [{
                    "id": record["artifact_id"],
                    "name": record["artifact_name"],
                    "expired": False,
                    "digest": record["artifact_digest"],
                    "workflow_run": {
                        "id": record["run_id"],
                        "head_sha": record["run_head_sha"],
                    },
                }]
            }
        raise ValueError("unsupported synthetic GitHub API path")


def complete_evidence(root):
    candidate_sha = "b" * 40
    conditions = {
        "seed": gate.DEFAULT_SEED,
        "hardware": "synthetic-linux-x86_64",
        "os": "linux x86_64",
        "compiler": "rustc synthetic",
        "journal_mode": "wal",
        "sqlite_version": gate.profile.sqlite3.sqlite_version,
        "source_sha": candidate_sha,
        "retention": "unpruned",
        "baseline_binary_sha256": "1" * 64,
        "candidate_binary_sha256": "2" * 64,
        "sample_counts": {
            "profiles": len(gate.REQUIRED_SIZE_FIXTURES),
            "fixtures": len(gate.REQUIRED_FIXTURES),
            "performance_repeats": 4,
        },
        "fixture_digests": {
            family: baseline.FULL_FIXTURES[family]["logical_sha256"]
            for family in gate.REQUIRED_FIXTURES
        },
    }
    fixtures = {}
    for family in gate.REQUIRED_FIXTURES:
        reference_rows, compact_rows = (
            (128, 8) if family in gate.REQUIRED_SIZE_FIXTURES else (24, 8)
        )
        fixtures[family] = {
            "reference": _fixture_measurement(
                root, family, "reference", reference_rows, conditions
            ),
            "compact": _fixture_measurement(
                root, family, "compact", compact_rows, conditions
            ),
        }

    records = {}
    a03, provenance = _result_artifact(root, "a03", candidate_sha)
    records[(
        a03["run_id"], a03["run_attempt"], a03["artifact_id"], a03["artifact_name"]
    )] = provenance
    a04, provenance = _result_artifact(root, "a04", candidate_sha)
    records[(
        a04["run_id"], a04["run_attempt"], a04["artifact_id"], a04["artifact_name"]
    )] = provenance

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
    evidence = {
        "schema": gate.EVIDENCE_SCHEMA,
        "candidate_schema_version": 36,
        "candidate_sha": candidate_sha,
        "conditions": conditions,
        "fixtures": fixtures,
        "a03": a03,
        "a04": a04,
        "performance": {
            "schema": gate.PERFORMANCE_SCHEMA,
            "command": gate.PERFORMANCE_COMMAND,
            "candidate_sha": candidate_sha,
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
                "logical_sha256": baseline.FULL_FIXTURES["large"]["logical_sha256"],
            },
            "measurements_ms": measurements,
            "interaction_budget_tests": {
                gate.REQUIRED_PERFORMANCE_TESTS[0]: {
                    "candidate_schema_version": 36,
                    "candidate_sha": candidate_sha,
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
    return evidence, SyntheticGitHubVerifier(records)


class CompactGateTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(
            prefix="c10-evidence-", dir="/tmp/opencode"
        )
        self.root = Path(self.temporary.name)
        self.evidence, self.verifier = complete_evidence(self.root)

    def tearDown(self):
        self.temporary.cleanup()

    def evaluate(self, evidence):
        return gate.evaluate_evidence(
            evidence,
            artifact_root=self.root,
            ci_verifier=self.verifier,
        )

    def test_v2_c10_storage_threshold_is_strictly_over_40_percent(self):
        qualifies = gate._exceeds_storage_reduction_target
        self.assertTrue(qualifies(100, 59))
        self.assertFalse(qualifies(100, 60))
        self.assertFalse(qualifies(100, 61))
        self.assertFalse(qualifies(0, 0))
        self.assertFalse(qualifies(100, -1))
        self.assertFalse(qualifies(True, 0))

    def test_v2_c10_conditions_require_distinct_binaries_os_compiler_and_sample_counts(self):
        for field in ("os", "compiler", "sample_counts", "fixture_digests"):
            evidence = copy.deepcopy(self.evidence)
            del evidence["conditions"][field]
            report = self.evaluate(evidence)
            self.assertFalse(report["qualified"], field)
        evidence = copy.deepcopy(self.evidence)
        evidence["conditions"]["candidate_binary_sha256"] = evidence["conditions"][
            "baseline_binary_sha256"
        ]
        report = self.evaluate(evidence)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("distinct builds" in reason
                            for reason in report["reasons"]))
        evidence = copy.deepcopy(self.evidence)
        evidence["conditions"]["fixture_digests"]["standard"] = "0" * 64
        report = self.evaluate(evidence)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("fixture logical digest differs" in reason
                            for reason in report["reasons"]))

    def test_v2_c10_synthetic_provenance_positive_control(self):
        report = self.evaluate(self.evidence)
        self.assertTrue(report["qualified"], report)
        self.assertTrue(report["requirements"]["a03_candidate_parity"])
        self.assertTrue(report["requirements"]["a04_candidate_fault"])
        for family in gate.REQUIRED_SIZE_FIXTURES:
            for measurement in report["size_reduction"][family].values():
                self.assertLess(measurement["ratio"], 0.6)
                self.assertTrue(measurement["passed"])

    def test_v2_c10_file_and_logical_page_inventory_are_independent(self):
        baseline_allocation = self.evidence["fixtures"]["standard"]["compact"][
            "allocation"
        ]
        main_file = next(
            item for item in baseline_allocation["files"] if item["role"] == "main"
        )
        self.assertGreater(
            baseline_allocation["sqlite_pages"]["page_count"]
            * baseline_allocation["sqlite_pages"]["page_size"],
            main_file["bytes"],
        )
        main_and_wal_bytes = sum(
            item["bytes"] for item in baseline_allocation["files"]
            if item["role"] in ("main", "wal")
        )
        self.assertLess(
            main_and_wal_bytes,
            100 * baseline_allocation["sqlite_pages"]["page_size"],
        )
        sparse_file = next(
            item for item in baseline_allocation["files"]
            if item["path"] == "sparse-auxiliary.bin"
        )
        self.assertGreater(sparse_file["bytes"], sparse_file["allocated_bytes"])

        evidence = copy.deepcopy(self.evidence)
        allocation = evidence["fixtures"]["standard"]["compact"]["allocation"]
        wal = next(item for item in allocation["files"] if item["role"] == "wal")
        allocation["files"].remove(wal)
        allocation["role_bytes"]["wal"]["bytes"] = 0
        allocation["role_bytes"]["wal"]["allocated_bytes"] = 0
        allocation["raw_bytes"] -= wal["bytes"]
        allocation["allocated_bytes"] -= wal["allocated_bytes"]
        report = self.evaluate(evidence)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("independently hashed layout" in reason
                            for reason in report["reasons"]))

        forged_pages = copy.deepcopy(self.evidence)
        pages = forged_pages["fixtures"]["standard"]["compact"][
            "allocation"
        ]["sqlite_pages"]
        pages.update({
            "page_count": 100,
            "free_pages": 100,
            "used_pages": 0,
        })
        report = self.evaluate(forged_pages)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("differs from the read-only profile" in reason
                            for reason in report["reasons"]))

    def test_v2_c10_wal_manifest_deletion_and_adjusted_totals_fail(self):
        evidence = copy.deepcopy(self.evidence)
        allocation = evidence["fixtures"]["standard"]["compact"]["allocation"]
        allocation.update({
            "inventory_complete": True,
            "included_once": True,
            "double_counted": False,
        })
        wal = next(item for item in allocation["files"] if item["role"] == "wal")
        allocation["files"].remove(wal)
        allocation["role_bytes"]["wal"]["bytes"] = 0
        allocation["role_bytes"]["wal"]["allocated_bytes"] = 0
        allocation["raw_bytes"] -= wal["bytes"]
        allocation["allocated_bytes"] -= wal["allocated_bytes"]
        report = self.evaluate(evidence)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("unsupported fields" in reason
                            for reason in report["reasons"]))

    def test_v2_c10_a03_rejects_claims_commands_names_and_wrong_candidates(self):
        forged = copy.deepcopy(self.evidence)
        forged["a03"].update({
            "command": "cargo test anything",
            "passed": True,
            "result_present": True,
            "tests": {
                test: True
                for test in (*gate.REQUIRED_A03_TESTS, gate.TRACE_OVERFLOW_TEST)
            },
        })
        report = self.evaluate(forged)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("unsupported fields" in reason
                            for reason in report["reasons"]))

        descriptor = self.evidence["a03"]
        wrong_invocation = {
            "argv": ["cargo", "test", "--", "always_pass"],
            "environment": {},
        }
        alternate, provenance = _result_artifact(
            self.root, "a03", self.evidence["candidate_sha"],
            invocation=wrong_invocation,
            run_id=descriptor["run_id"],
            run_attempt=descriptor["run_attempt"],
        )
        self.verifier.records[(
            alternate["run_id"], alternate["run_attempt"],
            alternate["artifact_id"], alternate["artifact_name"],
        )] = provenance
        report = self.evaluate(self.evidence)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("invocation differs" in reason for reason in report["reasons"]))

        missing_case, provenance = _result_artifact(
            self.root, "a03", self.evidence["candidate_sha"],
            tests=gate.EXPECTED_INVOCATIONS["a03"]["tests"][:-1],
            run_id=descriptor["run_id"],
            run_attempt=descriptor["run_attempt"],
        )
        self.verifier.records[(
            missing_case["run_id"], missing_case["run_attempt"],
            missing_case["artifact_id"], missing_case["artifact_name"],
        )] = provenance
        report = self.evaluate(self.evidence)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("raw test names differ" in reason for reason in report["reasons"]))

        wrong_candidate, provenance = _result_artifact(
            self.root, "a03", self.evidence["candidate_sha"],
            artifact_candidate_sha="c" * 40,
            run_id=descriptor["run_id"],
            run_attempt=descriptor["run_attempt"],
        )
        self.verifier.records[(
            wrong_candidate["run_id"], wrong_candidate["run_attempt"],
            wrong_candidate["artifact_id"], wrong_candidate["artifact_name"],
        )] = provenance
        report = self.evaluate(self.evidence)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("not bound to this candidate and run" in reason
                            for reason in report["reasons"]))

    def test_v2_c10_a04_rejects_asserted_pass_and_wrong_run_provenance(self):
        forged = copy.deepcopy(self.evidence)
        forged["a04"] = {
            "schema": "agenturm-storage-v2-compact-a04/1",
            "command": "cargo test anything",
            "passed": True,
            "result_present": True,
            "candidate_sha": self.evidence["candidate_sha"],
            "tests": {test: True for test in gate.REQUIRED_A04_TESTS},
        }
        report = self.evaluate(forged)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("unsupported fields" in reason
                            for reason in report["reasons"]))

        descriptor = self.evidence["a04"]
        wrong_invocation, provenance = _result_artifact(
            self.root, "a04", self.evidence["candidate_sha"],
            invocation={
                "argv": ["cargo", "test", "--", "always_pass"],
                "environment": {},
            },
            run_id=descriptor["run_id"],
            run_attempt=descriptor["run_attempt"],
        )
        self.verifier.records[(
            wrong_invocation["run_id"], wrong_invocation["run_attempt"],
            wrong_invocation["artifact_id"], wrong_invocation["artifact_name"],
        )] = provenance
        report = self.evaluate(self.evidence)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("invocation differs" in reason for reason in report["reasons"]))

        key = (
            self.evidence["a04"]["run_id"],
            self.evidence["a04"]["run_attempt"],
            self.evidence["a04"]["artifact_id"],
            self.evidence["a04"]["artifact_name"],
        )
        self.verifier.records[key]["head_sha"] = "c" * 40
        report = self.evaluate(self.evidence)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("GitHub artifact verification failed" in reason
                            for reason in report["reasons"]))

    def test_v2_c10_ci_digest_trace_parity_and_performance_controls(self):
        original = self.evidence["a03"]
        mismatch, provenance = _result_artifact(
            self.root, "a03", self.evidence["candidate_sha"],
            trace=("partial", "error"),
            run_id=original["run_id"],
            run_attempt=original["run_attempt"],
        )
        self.verifier.records[(
            mismatch["run_id"], mismatch["run_attempt"],
            mismatch["artifact_id"], mismatch["artifact_name"],
        )] = provenance
        report = self.evaluate(self.evidence)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("expected the raw-run outcome" in reason
                            for reason in report["reasons"]))

        archive_path = self.root / original["archive"]
        with archive_path.open("ab") as stream:
            stream.write(b"tampered")
        report = self.evaluate(self.evidence)
        self.assertFalse(report["qualified"])
        self.assertTrue(any("digest differs from GitHub" in reason
                            for reason in report["reasons"]))

        regression = copy.deepcopy(self.evidence)
        regression["performance"]["measurements_ms"]["compact"]["roster_refresh"] = {
            "samples_ms": [2.0, 3.0, 4.0, 5.0],
            "p50_ms": 3.5,
            "p95_ms": 5.0,
        }
        report = self.evaluate(regression)
        self.assertFalse(report["qualified"])
        self.assertFalse(report["requirements"][
            "million_row_performance_and_interaction_budgets"
        ])
        self.assertTrue(any("roster_refresh p95 regressed" in item
                            for item in report["reasons"]))

    def test_v2_c10_missing_fixtures_and_unapproved_json_report(self):
        incomplete = copy.deepcopy(self.evidence)
        del incomplete["fixtures"]["large"]
        report = self.evaluate(incomplete)
        self.assertFalse(report["qualified"])
        self.assertFalse(report["requirements"][
            "all_full_a01_fixtures_matched_and_unpruned"
        ])

        report = gate.evaluate_evidence({})
        self.assertFalse(report["qualified"])
        self.assertEqual(report["status"], "blocked")
        self.assertEqual(report["approval"]["owner"], "orchestrator")
        self.assertFalse(report["approval"]["beads_write_performed"])
        blockers = report["orchestrator_integration_requirements"]
        self.assertTrue(any("trace-overflow partial-coverage parity" in blocker
                            and "schema-36 Store dispatch" in blocker
                            for blocker in blockers))
        self.assertFalse(any("TraceScopeTooLarge" in blocker for blocker in blockers))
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
