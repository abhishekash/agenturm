"""Tests for fail-closed C10 CI evidence production using synthetic subprocess output."""

import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

import storage_v2_c10_ci_evidence as producer


TEST_SHA = "1" * 40
TEST_ENVIRONMENT = {
    "GITHUB_ACTIONS": "true",
    "GITHUB_EVENT_NAME": "workflow_dispatch",
    "GITHUB_SHA": TEST_SHA,
    "GITHUB_RUN_ID": "123456789",
    "GITHUB_RUN_ATTEMPT": "2",
}


class SyntheticCommandRunner:
    """Provide deterministic test-only output; artifacts stay in temporary test dirs."""

    def __init__(self, *, a04_exit=0, a04_failure=False, omit_a03_trace=True):
        self.a04_exit = a04_exit
        self.a04_failure = a04_failure
        self.omit_a03_trace = omit_a03_trace
        self.commands = []

    def __call__(self, argv, *, cwd, check, stdout, stderr):
        self.commands.append((list(argv), cwd, check))
        if argv[:3] == ["git", "rev-parse", "HEAD"]:
            return subprocess.CompletedProcess(
                argv, 0, stdout=(TEST_SHA + "\n").encode("ascii"), stderr=b""
            )

        suite = (
            "a03"
            if "v2_compact_qualification::v2_a03_" in argv
            else "a04"
        )
        names = list(producer.EXPECTED_INVOCATIONS[suite]["tests"])
        if suite == "a03" and self.omit_a03_trace:
            names.remove(producer.TRACE_OVERFLOW_TEST)
        exit_code = 0 if suite == "a03" else self.a04_exit
        lines = [f"running {len(names)} tests"]
        for index, name in enumerate(names):
            outcome = "FAILED" if suite == "a04" and self.a04_failure and index == 0 else "ok"
            lines.append(f"test {name} ... {outcome}")
        passed = sum(" ... ok" in line for line in lines)
        failed = sum(" ... FAILED" in line for line in lines)
        status = "FAILED" if failed else "ok"
        lines.append(
            f"test result: {status}. {passed} passed; {failed} failed; "
            "0 ignored; 0 measured; 12 filtered out; finished in 0.01s"
        )
        if suite == "a03" and producer.TRACE_OVERFLOW_TEST in names:
            lines.append(producer.TRACE_OVERFLOW_LINE)
        stdout.write(("\n".join(lines) + "\n").encode("utf-8"))
        stderr.write(b"")
        return subprocess.CompletedProcess(argv, exit_code)


class C10EvidenceProducerTests(unittest.TestCase):
    def run_producer(self, root, runner, environment=None):
        return producer.produce_evidence(
            root / "evidence",
            opted_in=True,
            environment=TEST_ENVIRONMENT if environment is None else environment,
            runner=runner,
        )

    def test_exact_contract_invocations_and_artifact_names(self):
        self.assertEqual(
            producer.EXPECTED_INVOCATIONS["a03"]["argv"],
            [
                "cargo", "test", "--locked", "--color", "never", "-p",
                "agenturm-store", "--lib",
                "v2_compact_qualification::v2_a03_", "--", "--nocapture",
            ],
        )
        self.assertEqual(
            producer.EXPECTED_INVOCATIONS["a04"]["argv"],
            [
                "cargo", "test", "--locked", "--color", "never", "-p",
                "agenturm-store", "--lib",
                "v2_compact_qualification::v2_a04_", "--", "--nocapture",
            ],
        )
        self.assertEqual(
            producer.ARTIFACT_NAMES,
            {"a03": "agenturm-c10-a03", "a04": "agenturm-c10-a04"},
        )
        for suite in ("a03", "a04"):
            self.assertTrue(
                all(
                    name.startswith("v2_compact_qualification::")
                    for name in producer.EXPECTED_INVOCATIONS[suite]["tests"]
                )
            )

    def test_missing_trace_test_fails_closed_without_fabricating_candidate_output(self):
        runner = SyntheticCommandRunner()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            status, diagnostics = self.run_producer(root, runner)
            self.assertEqual(status, 1)
            cargo_commands = [
                call[0] for call in runner.commands if call[0][0] == "cargo"
            ]
            self.assertEqual(
                cargo_commands,
                [
                    producer.EXPECTED_INVOCATIONS["a03"]["argv"],
                    producer.EXPECTED_INVOCATIONS["a04"]["argv"],
                ],
            )
            self.assertTrue(any("missing required test(s)" in item for item in diagnostics))
            self.assertTrue(
                any(producer.TRACE_OVERFLOW_TEST in item for item in diagnostics)
            )

            a03_dir = root / "evidence" / "a03"
            result = json.loads((a03_dir / "result.json").read_text(encoding="utf-8"))
            self.assertEqual(result["exit_code"], 0)
            self.assertEqual(result["candidate_sha"], TEST_SHA)
            self.assertEqual(result["candidate_schema_version"], 36)
            self.assertEqual(result["run_id"], 123456789)
            self.assertEqual(result["run_attempt"], 2)
            self.assertEqual(result["invocation"]["environment"], {})
            self.assertEqual(
                result["stdout_sha256"],
                hashlib.sha256((a03_dir / "stdout.log").read_bytes()).hexdigest(),
            )
            self.assertEqual(
                sorted(path.name for path in a03_dir.iterdir()),
                ["result.json", "stderr.log", "stdout.log"],
            )
            stdout = (a03_dir / "stdout.log").read_text(encoding="utf-8")
            expected_invocation = "C10_INVOKE " + json.dumps(
                {
                    "argv": producer.EXPECTED_INVOCATIONS["a03"]["argv"],
                    "environment": {},
                },
                sort_keys=True,
                separators=(",", ":"),
            )
            self.assertTrue(
                stdout.startswith(
                    expected_invocation
                    + "\n"
                    + f"C10_CANDIDATE suite=a03 schema=36 sha={TEST_SHA} "
                    "run=123456789 attempt=2\n"
                )
            )
            self.assertNotIn(producer.TRACE_OVERFLOW_LINE, stdout)

    def test_a04_nonzero_exit_and_failed_test_count_are_recorded_and_rejected(self):
        runner = SyntheticCommandRunner(a04_exit=101, a04_failure=True)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            status, diagnostics = self.run_producer(root, runner)
            self.assertEqual(status, 1)
            self.assertTrue(any("a04 cargo test exited 101" in item for item in diagnostics))
            expected_a04 = len(producer.EXPECTED_INVOCATIONS["a04"]["tests"])
            self.assertTrue(
                any(
                    f"passed={expected_a04 - 1} failed=1 ignored=0" in item
                    for item in diagnostics
                )
            )
            result = json.loads(
                (root / "evidence" / "a04" / "result.json").read_text(encoding="utf-8")
            )
            self.assertEqual(result["exit_code"], 101)

    def test_zero_test_result_is_rejected(self):
        class ZeroTestRunner(SyntheticCommandRunner):
            def __call__(self, argv, *, cwd, check, stdout, stderr):
                if argv[:3] == ["git", "rev-parse", "HEAD"]:
                    return super().__call__(
                        argv, cwd=cwd, check=check, stdout=stdout, stderr=stderr
                    )
                stdout.write(
                    b"running 0 tests\n"
                    b"test result: ok. 0 passed; 0 failed; 0 ignored; "
                    b"0 measured; 12 filtered out; finished in 0.00s\n"
                )
                return subprocess.CompletedProcess(argv, 0)

        with tempfile.TemporaryDirectory() as temporary:
            status, diagnostics = self.run_producer(
                Path(temporary), ZeroTestRunner()
            )
            self.assertEqual(status, 1)
            self.assertTrue(
                any("Cargo summary is missing or has nonzero/mismatched counts" in item
                    for item in diagnostics)
            )

    def test_requires_explicit_dispatch_opt_in_and_matching_checked_out_sha(self):
        runner = SyntheticCommandRunner()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with self.assertRaises(producer.ProducerError):
                producer.produce_evidence(
                    root / "evidence",
                    opted_in=False,
                    environment=TEST_ENVIRONMENT,
                    runner=runner,
                )
            self.assertFalse((root / "evidence").exists())

            wrong_sha = dict(TEST_ENVIRONMENT, GITHUB_SHA="2" * 40)
            with self.assertRaisesRegex(producer.ProducerError, "does not match"):
                self.run_producer(root, runner, wrong_sha)
            self.assertFalse((root / "evidence").exists())

    def test_refuses_to_overwrite_an_existing_output_directory(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            output = root / "evidence"
            output.mkdir()
            with self.assertRaisesRegex(producer.ProducerError, "already exists"):
                self.run_producer(root, SyntheticCommandRunner())

    def test_candidate_specific_compact_commands_can_produce_valid_artifacts(self):
        runner = SyntheticCommandRunner(omit_a03_trace=False)
        with tempfile.TemporaryDirectory() as temporary:
            status, diagnostics = self.run_producer(Path(temporary), runner)
            self.assertEqual(status, 0, diagnostics)
            self.assertEqual(
                {
                    call[0][8]
                    for call in runner.commands
                    if call[0][0] == "cargo"
                },
                {
                    "v2_compact_qualification::v2_a03_",
                    "v2_compact_qualification::v2_a04_",
                },
            )


if __name__ == "__main__":
    unittest.main()
