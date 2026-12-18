#!/usr/bin/env python3
"""Produce candidate-bound A03/A04 CI logs for the C10 compact gate.

This is deliberately an opt-in GitHub Actions producer, not a local evidence
generator. The command vectors, result fields, markers, and artifact file names
match the contract in storage_v2_compact_gate.py. Only candidate-specific
synthetic Rust tests are run; missing compact tests fail qualification rather
than being represented by generated output.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys

sys.dont_write_bytecode = True

RUN_RESULT_SCHEMA = "agenturm-storage-v2-compact-run-result/1"
REQUIRED_A03_TESTS = (
    "v2_compact_qualification::v2_a03_compact_observation_snapshots_match_v1",
)
TRACE_OVERFLOW_TEST = (
    "v2_compact_qualification::v2_a03_compact_trace_overflow_matches_v1_partial_coverage"
)
TRACE_OVERFLOW_LINE = "C10_TRACE_OVERFLOW v1=partial compact=partial"
RUN_RESULT_MAX_BYTES = 64 * 1024
RUN_LOG_MAX_BYTES = 16 * 1024 * 1024
HEX40 = re.compile(r"^[0-9a-f]{40}$")
DECIMAL = re.compile(r"^[1-9][0-9]*$")
TEST_LINE = re.compile(r"^test\s+([A-Za-z0-9_:]+)\s+\.\.\.\s+(ok|FAILED|ignored)\s*$")
CARGO_RESULT = re.compile(
    r"^test result: (ok|FAILED)\.\s+(\d+) passed;\s+(\d+) failed;\s+"
    r"(\d+) ignored;"
)

EXPECTED_INVOCATIONS = {
    "a03": {
        "argv": [
            "cargo",
            "test",
            "--locked",
            "--color",
            "never",
            "-p",
            "agenturm-store",
            "--lib",
            "v2_compact_qualification::v2_a03_",
            "--",
            "--nocapture",
        ],
        "environment": {},
        "tests": (*REQUIRED_A03_TESTS, TRACE_OVERFLOW_TEST),
    },
    "a04": {
        "argv": [
            "cargo",
            "test",
            "--locked",
            "--color",
            "never",
            "-p",
            "agenturm-store",
            "--lib",
            "v2_compact_qualification::v2_a04_",
            "--",
            "--nocapture",
        ],
        "environment": {},
        "tests": (
            "v2_compact_qualification::v2_a04_compact_precommit_kill_preserves_checkpoint",
            "v2_compact_qualification::v2_a04_compact_postcommit_kill_keeps_replayable_commit",
            "v2_compact_qualification::v2_a04_compact_failed_admission_rolls_back_rows_receipt_and_cursor",
        ),
    },
}
ARTIFACT_NAMES = {
    "a03": "agenturm-c10-a03",
    "a04": "agenturm-c10-a04",
}


class ProducerError(Exception):
    """A missing or inconsistent GitHub Actions provenance input."""


def _positive_decimal(environment, name):
    value = environment.get(name, "")
    if not isinstance(value, str) or not DECIMAL.fullmatch(value):
        raise ProducerError(f"{name} must be a positive decimal GitHub Actions value")
    return int(value)


def _identity(repo_root, environment, runner, opted_in):
    if (
        environment.get("GITHUB_ACTIONS") != "true"
        or environment.get("GITHUB_EVENT_NAME") != "workflow_dispatch"
        or not opted_in
    ):
        raise ProducerError(
            "C10 evidence requires an explicit workflow_dispatch opt-in"
        )

    candidate_sha = environment.get("GITHUB_SHA", "")
    if not isinstance(candidate_sha, str) or not HEX40.fullmatch(candidate_sha):
        raise ProducerError("GITHUB_SHA must be a full lowercase candidate commit SHA")
    run_id = _positive_decimal(environment, "GITHUB_RUN_ID")
    run_attempt = _positive_decimal(environment, "GITHUB_RUN_ATTEMPT")

    try:
        checked_out = runner(
            ["git", "rev-parse", "HEAD"],
            cwd=str(repo_root),
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
    except OSError as error:
        raise ProducerError(f"could not read the checked-out candidate SHA: {error}") from error
    if checked_out.returncode != 0:
        raise ProducerError("git rev-parse HEAD failed; candidate identity is unavailable")
    try:
        checked_out_sha = checked_out.stdout.decode("ascii").strip()
    except (AttributeError, UnicodeDecodeError):
        raise ProducerError("git returned an invalid checked-out candidate SHA") from None
    if not HEX40.fullmatch(checked_out_sha) or checked_out_sha != candidate_sha:
        raise ProducerError("GITHUB_SHA does not match the checked-out candidate commit")

    schema_source = repo_root / "crates/storage/agenturm-store/src/v2_migration.rs"
    try:
        source = schema_source.read_text(encoding="utf-8")
    except OSError as error:
        raise ProducerError(f"schema-36 candidate source is unavailable: {error}") from error
    schema_match = re.search(
        r"(?m)^\s*pub const V2_SCHEMA_VERSION:\s*i64\s*=\s*(\d+)\s*;",
        source,
    )
    if schema_match is None or int(schema_match.group(1)) != 36:
        raise ProducerError("checked-out candidate does not declare schema version 36")

    return candidate_sha, run_id, run_attempt


def _markers(suite, candidate_sha, run_id, run_attempt):
    invocation = EXPECTED_INVOCATIONS[suite]
    invocation_marker = "C10_INVOKE " + json.dumps(
        {
            "argv": invocation["argv"],
            "environment": invocation["environment"],
        },
        sort_keys=True,
        separators=(",", ":"),
    )
    candidate_marker = (
        f"C10_CANDIDATE suite={suite} schema=36 sha={candidate_sha} "
        f"run={run_id} attempt={run_attempt}"
    )
    return f"{invocation_marker}\n{candidate_marker}\n".encode("ascii")


def _parse_log(stdout_bytes):
    try:
        stdout = stdout_bytes.decode("utf-8")
    except UnicodeDecodeError:
        return None, None, "stdout.log is not valid UTF-8"

    tests = {}
    duplicate_tests = []
    summaries = []
    for line in stdout.splitlines():
        match = TEST_LINE.fullmatch(line)
        if match:
            name, outcome = match.groups()
            if name in tests:
                duplicate_tests.append(name)
            tests[name] = outcome
        summary = CARGO_RESULT.match(line)
        if summary:
            summaries.append(
                (
                    summary.group(1),
                    int(summary.group(2)),
                    int(summary.group(3)),
                    int(summary.group(4)),
                )
            )
    return stdout, (tests, duplicate_tests, summaries), None


def _validate_result(suite, result, stdout_bytes, stderr_bytes):
    errors = []
    if result["exit_code"] != 0:
        errors.append(f"{suite} cargo test exited {result['exit_code']}")
    if len(stdout_bytes) > RUN_LOG_MAX_BYTES or len(stderr_bytes) > RUN_LOG_MAX_BYTES:
        errors.append(f"{suite} raw log exceeds the gate's 16 MiB per-log limit")
    try:
        stderr_bytes.decode("utf-8")
    except UnicodeDecodeError:
        errors.append(f"{suite} stderr.log is not valid UTF-8")

    stdout, parsed, parse_error = _parse_log(stdout_bytes)
    if parse_error:
        errors.append(f"{suite} {parse_error}")
        return errors, {"passed": 0, "failed": 0, "ignored": 0}
    tests, duplicate_tests, summaries = parsed
    invocation = EXPECTED_INVOCATIONS[suite]
    invocation_marker = "C10_INVOKE " + json.dumps(
        {
            "argv": invocation["argv"],
            "environment": invocation["environment"],
        },
        sort_keys=True,
        separators=(",", ":"),
    )
    candidate_marker = (
        f"C10_CANDIDATE suite={suite} schema=36 sha={result['candidate_sha']} "
        f"run={result['run_id']} attempt={result['run_attempt']}"
    )
    lines = stdout.splitlines()
    if lines.count(invocation_marker) != 1 or lines.count(candidate_marker) != 1:
        errors.append(f"{suite} raw stdout lacks its exact invocation/candidate markers")

    expected_tests = set(invocation["tests"])
    if duplicate_tests:
        errors.append(f"{suite} raw stdout repeats test result(s): {', '.join(duplicate_tests)}")
    if set(tests) != expected_tests:
        missing = sorted(expected_tests - set(tests))
        extra = sorted(set(tests) - expected_tests)
        if missing:
            errors.append(f"{suite} missing required test(s): {', '.join(missing)}")
        if extra:
            errors.append(f"{suite} has unexpected test result(s): {', '.join(extra)}")
    failed = sum(outcome == "FAILED" for outcome in tests.values())
    ignored = sum(outcome == "ignored" for outcome in tests.values())
    passed = sum(outcome == "ok" for outcome in tests.values())
    if not expected_tests or passed != len(expected_tests) or failed != 0 or ignored != 0:
        errors.append(
            f"{suite} test outcomes are not all passing "
            f"(passed={passed}, failed={failed}, ignored={ignored}, "
            f"required={len(expected_tests)})"
        )
    if (
        len(summaries) != 1
        or summaries[0] != ("ok", len(expected_tests), 0, 0)
    ):
        errors.append(f"{suite} Cargo summary is missing or has nonzero/mismatched counts")
    if suite == "a03":
        trace_lines = [
            line for line in lines if line.startswith("C10_TRACE_OVERFLOW ")
        ]
        if trace_lines != [TRACE_OVERFLOW_LINE]:
            errors.append(
                "a03 trace-overflow parity is missing or is not exactly "
                "'C10_TRACE_OVERFLOW v1=partial compact=partial'"
            )
    return errors, {"passed": passed, "failed": failed, "ignored": ignored}


def _write_suite(suite, output_root, repo_root, candidate_sha, run_id,
                 run_attempt, runner):
    suite_dir = output_root / suite
    suite_dir.mkdir()
    stdout_path = suite_dir / "stdout.log"
    stderr_path = suite_dir / "stderr.log"
    argv = EXPECTED_INVOCATIONS[suite]["argv"]
    with stdout_path.open("xb") as stdout_file, stderr_path.open("xb") as stderr_file:
        stdout_file.write(_markers(suite, candidate_sha, run_id, run_attempt))
        stdout_file.flush()
        try:
            process = runner(
                argv,
                cwd=str(repo_root),
                check=False,
                stdout=stdout_file,
                stderr=stderr_file,
            )
            exit_code = process.returncode
        except OSError as error:
            stderr_file.write(f"could not execute cargo test: {error}\n".encode("utf-8"))
            exit_code = 127

    stdout_bytes = stdout_path.read_bytes()
    stderr_bytes = stderr_path.read_bytes()
    result = {
        "schema": RUN_RESULT_SCHEMA,
        "suite": suite,
        "candidate_sha": candidate_sha,
        "candidate_schema_version": 36,
        "run_id": run_id,
        "run_attempt": run_attempt,
        "invocation": {
            "argv": argv,
            "environment": EXPECTED_INVOCATIONS[suite]["environment"],
        },
        "exit_code": exit_code,
        "stdout_sha256": hashlib.sha256(stdout_bytes).hexdigest(),
        "stderr_sha256": hashlib.sha256(stderr_bytes).hexdigest(),
    }
    encoded_result = (json.dumps(result, indent=2, sort_keys=True) + "\n").encode("utf-8")
    (suite_dir / "result.json").write_bytes(encoded_result)
    errors, counts = _validate_result(suite, result, stdout_bytes, stderr_bytes)
    if len(encoded_result) > RUN_RESULT_MAX_BYTES:
        errors.append(f"{suite} result.json exceeds the gate's 64 KiB limit")
    return result, counts, errors


def produce_evidence(output_dir, *, opted_in=False, environment=None, runner=None):
    """Run both exact test commands and return (exit_status, diagnostics)."""
    environment = os.environ if environment is None else environment
    runner = subprocess.run if runner is None else runner
    repo_root = Path(__file__).resolve().parents[1]
    candidate_sha, run_id, run_attempt = _identity(
        repo_root, environment, runner, opted_in
    )

    output_root = Path(output_dir)
    if output_root.exists() or output_root.is_symlink():
        raise ProducerError(f"evidence output directory already exists: {output_root}")
    output_root.mkdir(parents=True)

    qualified = True
    diagnostics = []
    for suite in ("a03", "a04"):
        result, counts, errors = _write_suite(
            suite, output_root, repo_root, candidate_sha, run_id, run_attempt, runner
        )
        diagnostics.append(
            f"{suite}: exit={result['exit_code']} "
            f"passed={counts['passed']} failed={counts['failed']} "
            f"ignored={counts['ignored']}"
        )
        if errors:
            qualified = False
        diagnostics.extend(errors)
    return (0 if qualified else 1), diagnostics


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output-dir",
        required=True,
        help="new directory for the a03 and a04 artifact payloads",
    )
    parser.add_argument(
        "--opt-in",
        action="store_true",
        help="required explicit acknowledgement for this workflow_dispatch run",
    )
    args = parser.parse_args(argv)
    try:
        exit_code, diagnostics = produce_evidence(
            args.output_dir, opted_in=args.opt_in
        )
    except ProducerError as error:
        print(f"C10 evidence unavailable: {error}", file=sys.stderr)
        return 2
    for diagnostic in diagnostics:
        print(diagnostic, file=sys.stderr)
    if exit_code:
        print("C10 A03/A04 evidence did not qualify; see diagnostics above.", file=sys.stderr)
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
