#!/usr/bin/env python3
"""Fail-closed validator for H02 native performance qualification evidence.

The gate validates an evidence document containing baseline and candidate
release benchmark reports for an equivalent Linux x86-64 runner and a native
Apple Silicon macOS runner. It also validates equivalent whole-store accounting,
WAL/journal state, long-running simulated-day storage evidence and recovery
evidence. No missing value is treated as zero and no measurement is filled in.
"""

import argparse
import json
import math
import statistics
from pathlib import Path
import sys

SCHEMA = "agenturm-storage-v2-performance-evidence/1"
RESULT_SCHEMA = "agenturm-storage-v2-performance-qualification/1"
BENCHMARK_SCHEMA = "agenturm-macos-benchmark/1"
ACCOUNTING_SCHEMA = "agenturm-storage-v2-whole-store-accounting/1"

CHECK_NAMES = (
    "v2_h02_identity",
    "v2_h02_platform",
    "v2_h02_samples",
    "v2_h02_metrics",
    "v2_h02_storage",
    "v2_h02_recovery",
)
REQUIRED_PLATFORMS = ("linux-x86_64", "macos-arm64")
ROLES = ("baseline", "candidate")
ALL_SCENARIOS = (
    "idle",
    "large-history",
    "prompt-rename",
    "high-rate",
    "missing-source",
    "sleep-resume",
    "watch-modes",
)
MILLION_EVENT_SCENARIO = "million-event"
REQUIRED_SCENARIOS = ALL_SCENARIOS + (MILLION_EVENT_SCENARIO,)
REQUIRED_SEED = 35035
REQUIRED_OBSERVATIONS = 20000
MILLION_EVENT_OBSERVATIONS = 1_000_000
MILLION_EVENT_MIN_SESSIONS = 201
MILLION_EVENT_METRIC = "million_event_roster_refresh_ms"
IDLE_CPU_MAX_PERCENT = 1.0
MIN_WARM_LAUNCHES = 12
MIN_POST_WARMUP_INTERACTIONS = 200
MIN_IDLE_DURATION_S = 60.0
MIN_RECOVERY_SAMPLES = 5
REQUIRED_COMPONENTS = ("main", "wal", "shm", "sidecars")
SIMULATED_DAYS = (1, 7, 30, 90)

# These mirror the documented D-035 repository targets and tolerances in
# scripts/benchmark-macos-cockpit.py. They are intentionally repeated here so
# the qualification gate cannot silently inherit a weakened test constant.
HARD_BUDGETS_MS = {
    "first_roster_warm_ms": (500.0, "cockpit-performance-plan.md launch target"),
    "roster_selection_ms": (16.0, "cockpit-performance-plan.md selection/back target"),
    "prompt_reader_ms": (50.0, "cockpit-performance-plan.md Enter/P target"),
    "prompt_reveal_ms": (150.0, "cockpit-performance-plan.md local prompt text target"),
    "prompt_page_ms": (150.0, "cockpit-performance-plan.md local prompt text target"),
    "prompt_back_ms": (16.0, "cockpit-performance-plan.md back target"),
    MILLION_EVENT_METRIC: (1000.0, "cockpit-performance-plan.md million-event refresh target"),
}
MEASUREMENT_TOLERANCES = {
    "first_roster_cold_ms": (0.25, 50.0),
    "rename_refresh_ms": (0.25, 50.0),
    "prompt_missing_source_ms": (0.25, 50.0),
    "drain_ms": (0.25, 50.0),
}
RESOURCE_TOLERANCES = {
    "cpu_percent": (0.25, 1.0),
    "rss_peak_bytes": (0.15, 16 * 1024 * 1024),
    "disk_read_bytes_per_s": (0.50, 4096.0),
    "wakeups_per_s": (0.25, 1.0),
    "open_fds_max": (0.0, 2.0),
}
INTERACTION_METRICS = (
    "roster_selection_ms",
    "prompt_reader_ms",
    "prompt_reveal_ms",
    "prompt_page_ms",
    "prompt_back_ms",
)
REQUIRED_RESOURCES = (
    ("idle", "ui", "idle"),
    ("idle", "collector", "idle"),
    ("high-rate", "collector", "event"),
    ("missing-source", "collector", "event"),
    ("sleep-resume", "collector", "after-resume"),
    ("watch-modes", "collector", "event"),
    ("watch-modes", "collector", "fallback"),
)
REQUIRED_DRAINS = (
    ("high-rate", "collector", "event"),
    ("missing-source", "collector", "event"),
    ("sleep-resume", "collector", "before-pause"),
    ("sleep-resume", "collector", "after-resume"),
    ("watch-modes", "collector", "event"),
    ("watch-modes", "collector", "fallback"),
)
REQUIRED_LIFECYCLES = (
    ("idle", "collector", "idle"),
    ("high-rate", "collector", "event"),
    ("missing-source", "collector", "event"),
    ("sleep-resume", "collector", "after-resume"),
    ("watch-modes", "collector", "event"),
    ("watch-modes", "collector", "fallback"),
)
REQUIRED_MEASUREMENTS = (
    ("large-history", "ui", "cold", "first_roster_cold_ms"),
    ("large-history", "ui", "warm", "first_roster_warm_ms"),
    ("prompt-rename", "ui", "warm", "roster_selection_ms"),
    ("prompt-rename", "ui", "warm", "prompt_reader_ms"),
    ("prompt-rename", "ui", "warm", "prompt_reveal_ms"),
    ("prompt-rename", "ui", "warm", "prompt_page_ms"),
    ("prompt-rename", "ui", "warm", "prompt_back_ms"),
    ("prompt-rename", "ui", "warm", "rename_refresh_ms"),
    (MILLION_EVENT_SCENARIO, "ui", "warm", MILLION_EVENT_METRIC),
    ("idle", "ui", "idle", "idle_post_wake_selection_ms"),
    ("missing-source", "ui", "warm", "prompt_missing_source_ms"),
    ("high-rate", "collector", "event", "drain_ms"),
    ("missing-source", "collector", "event", "drain_ms"),
    ("sleep-resume", "collector", "after-resume", "drain_ms"),
    ("watch-modes", "collector", "event", "drain_ms"),
    ("watch-modes", "collector", "fallback", "drain_ms"),
)


def _is_int(value):
    return isinstance(value, int) and not isinstance(value, bool)


def _is_number(value):
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and math.isfinite(value)
    )


def _is_nonnegative_int(value):
    return _is_int(value) and value >= 0


def _is_positive_int(value):
    return _is_int(value) and value > 0


def _is_nonnegative_number(value):
    return _is_number(value) and value >= 0


def _is_text(value):
    return isinstance(value, str) and bool(value.strip())


def _is_sha256(value):
    return (
        isinstance(value, str)
        and len(value) == 64
        and all(character in "0123456789abcdef" for character in value)
    )


def _is_sha1(value):
    return (
        isinstance(value, str)
        and len(value) == 40
        and all(character in "0123456789abcdef" for character in value)
    )


def _add_once(items, message):
    if message not in items:
        items.append(message)


def _missing(check, message):
    _add_once(check["missing"], message)


def _failure(check, message):
    _add_once(check["failures"], message)


def _check_status(check):
    if check["failures"]:
        return "FAIL"
    if check["missing"]:
        return "BLOCKED"
    return "PASS"


def _new_checks():
    return {name: {"status": "PASS", "missing": [], "failures": []} for name in CHECK_NAMES}


def _percentile(ordered, percentile):
    return ordered[math.ceil(len(ordered) * percentile) - 1]


def _expected_summary(values):
    ordered = sorted(float(value) for value in values)
    count = len(ordered)
    p95 = _percentile(ordered, 0.95) if count >= 5 else None
    p99 = _percentile(ordered, 0.99) if count >= 5 else None
    return {
        "samples": count,
        "min": round(ordered[0], 3),
        "median": round(statistics.median(ordered), 3),
        "p50": round(statistics.median(ordered), 3),
        "p95": round(p95, 3) if p95 is not None else None,
        "p99": round(p99, 3) if p99 is not None else None,
        "max": round(ordered[-1], 3),
    }


def _close_enough(actual, expected):
    return _is_number(actual) and abs(float(actual) - float(expected)) <= 0.002


def _get_dict(parent, key, check, path):
    if not isinstance(parent, dict) or key not in parent:
        _missing(check, path)
        return None
    value = parent[key]
    if not isinstance(value, dict):
        _failure(check, f"{path} must be an object")
        return None
    return value


def _get_list(parent, key, check, path):
    if not isinstance(parent, dict) or key not in parent:
        _missing(check, path)
        return None
    value = parent[key]
    if not isinstance(value, list):
        _failure(check, f"{path} must be a list")
        return None
    return value


def _arm_pairs(evidence, check):
    platforms = _get_dict(evidence, "platforms", check, "platforms")
    if platforms is None:
        return []
    pairs = []
    for platform_name in REQUIRED_PLATFORMS:
        platform = _get_dict(platforms, platform_name, check, f"platforms.{platform_name}")
        if platform is None:
            continue
        pair = {}
        for role in ROLES:
            arm = _get_dict(platform, role, check, f"platforms.{platform_name}.{role}")
            if arm is not None:
                pair[role] = arm
        if len(pair) == 2:
            pairs.append((platform_name, pair))
    return pairs


def _report_from_arm(arm, check, path):
    report = _get_dict(arm, "report", check, f"{path}.report")
    if report is None:
        return None
    schema = report.get("schema")
    if schema != BENCHMARK_SCHEMA:
        if schema is None:
            _missing(check, f"{path}.report.schema")
        else:
            _failure(check, f"{path}.report.schema must be {BENCHMARK_SCHEMA!r}")
    return report


def _environment(report, check, path):
    metadata = _get_dict(report, "metadata", check, f"{path}.metadata")
    if metadata is None:
        return None
    return _get_dict(metadata, "environment", check, f"{path}.metadata.environment")


def _validate_build_fields(env, check, path):
    build = _get_dict(env, "build", check, f"{path}.build")
    if build is None:
        return None
    if not _is_sha1(build.get("git_sha")):
        if "git_sha" not in build or build.get("git_sha") is None:
            _missing(check, f"{path}.build.git_sha")
        else:
            _failure(check, f"{path}.build.git_sha must be a 40-character lowercase commit SHA")
    if not _is_sha256(build.get("binary_sha256")):
        if "binary_sha256" not in build or build.get("binary_sha256") is None:
            _missing(check, f"{path}.build.binary_sha256")
        else:
            _failure(check, f"{path}.build.binary_sha256 must be a SHA-256 digest")
    if build.get("binary_profile") != "release":
        _failure(check, f"{path}.build.binary_profile must be 'release'")
    if not _is_positive_int(build.get("binary_size_bytes")):
        _failure(check, f"{path}.build.binary_size_bytes must be a positive integer")
    if not _is_text(build.get("binary_version")):
        _failure(check, f"{path}.build.binary_version must be recorded")
    if not _is_text(build.get("rustc_version")):
        _missing(check, f"{path}.build.rustc_version")
    elif "rustc" not in build.get("rustc_version", "").lower():
        _failure(check, f"{path}.build.rustc_version must identify the compiler")
    for key in ("plugin_host_sha256", "pi_adapter_sha256"):
        if not _is_sha256(build.get(key)):
            if key not in build or build.get(key) is None:
                _missing(check, f"{path}.build.{key}")
            else:
                _failure(check, f"{path}.build.{key} must be a SHA-256 digest")
    if "rustflags" not in build:
        _missing(check, f"{path}.build.rustflags")
    elif build.get("rustflags") is not None and not isinstance(build.get("rustflags"), str):
        _failure(check, f"{path}.build.rustflags must be a string or null")
    profile = build.get("cargo_profile_release")
    if not isinstance(profile, dict):
        if "cargo_profile_release" not in build:
            _missing(check, f"{path}.build.cargo_profile_release")
        else:
            _failure(check, f"{path}.build.cargo_profile_release must be an object")
    elif any(value is not None and not isinstance(value, str) for value in profile.values()):
        _failure(check, f"{path}.build.cargo_profile_release values must be strings or null")
    if "build_flags_note" not in build and not profile:
        _missing(check, f"{path}.build.cargo_profile_release or build_flags_note")
    if build.get("git_dirty") is not False:
        _failure(check, f"{path}.build.git_dirty must be false for a release qualification build")
    return build


def _validate_identity(evidence, check):
    if not isinstance(evidence, dict):
        _missing(check, "evidence")
        return
    if evidence.get("schema") != SCHEMA:
        if "schema" not in evidence:
            _missing(check, "schema")
        else:
            _failure(check, f"schema must be {SCHEMA!r}")
    for platform_name, pair in _arm_pairs(evidence, check):
        identities = {}
        for role, arm in pair.items():
            arm_path = f"platforms.{platform_name}.{role}"
            report = _report_from_arm(arm, check, arm_path)
            if report is None:
                continue
            env = _environment(report, check, f"{arm_path}.report")
            if env is None:
                continue
            build = _validate_build_fields(env, check, f"{arm_path}.report.metadata.environment")
            if build is not None:
                identities[role] = build
        if len(identities) == 2:
            baseline = identities["baseline"]
            candidate = identities["candidate"]
            if baseline.get("git_sha") == candidate.get("git_sha"):
                _failure(check, f"platforms.{platform_name}: baseline and candidate source SHAs are identical")
            if baseline.get("binary_sha256") == candidate.get("binary_sha256"):
                _failure(
                    check,
                    f"platforms.{platform_name}: baseline and candidate executable digests are identical",
                )


def _validate_power(platform_name, env, check, path):
    power = _get_dict(env, "power", check, f"{path}.power")
    if power is None:
        return None
    for key in ("mode", "source", "source_command"):
        if not _is_text(power.get(key)):
            _missing(check, f"{path}.power.{key}")
    if platform_name == "macos-arm64":
        if power.get("mode") != "normal":
            _failure(check, f"{path}.power.mode must be 'normal' for native macOS qualification")
        if power.get("source") != "ac":
            _failure(check, f"{path}.power.source must be 'ac' for native macOS qualification")
        if power.get("lowpowermode") != "0":
            _failure(check, f"{path}.power.lowpowermode must be '0'")
        if "pmset" not in power.get("source_command", "").lower():
            _failure(check, f"{path}.power.source_command must identify pmset")
    else:
        if power.get("source") not in ("ac", "battery", "unknown"):
            _failure(check, f"{path}.power.source must be ac, battery or unavailable/unknown")
    return power


def _validate_platform_environment(platform_name, env, check, path):
    if env is None:
        return
    os_info = _get_dict(env, "os", check, f"{path}.os")
    if os_info is None:
        return
    system = os_info.get("system")
    architecture = env.get("architecture")
    platform_text = os_info.get("platform")
    if platform_name == "macos-arm64":
        if system != "Darwin":
            _failure(check, f"{path}.os.system must be Darwin for macos-arm64, not {system!r}")
        if architecture != "arm64":
            _failure(check, f"{path}.architecture must be arm64 for macos-arm64, not {architecture!r}")
        lowered_platform = platform_text.lower() if isinstance(platform_text, str) else ""
        if "macos" not in lowered_platform and "darwin" not in lowered_platform:
            _failure(check, f"{path}.os.platform must identify macOS/Darwin")
        if "arm64" not in lowered_platform:
            _failure(check, f"{path}.os.platform must identify arm64")
        chip = env.get("chip")
        if not isinstance(chip, str) or "apple" not in chip.lower():
            _failure(check, f"{path}.chip must identify native Apple Silicon hardware")
    else:
        if system != "Linux":
            _failure(check, f"{path}.os.system must be Linux for linux-x86_64, not {system!r}")
        if architecture not in ("x86_64", "amd64"):
            _failure(check, f"{path}.architecture must be x86_64 for linux-x86_64, not {architecture!r}")
        if not isinstance(platform_text, str) or "linux" not in platform_text.lower():
            _failure(check, f"{path}.os.platform must identify Linux")
        if not _is_text(env.get("chip")):
            _failure(check, f"{path}.chip must identify the Linux CPU")
    for key in ("release", "version"):
        if not _is_text(os_info.get(key)):
            _missing(check, f"{path}.os.{key}")
    if os_info.get("mac_ver") is not None and not isinstance(os_info.get("mac_ver"), str):
        _failure(check, f"{path}.os.mac_ver must be a string or null")
    if not _is_positive_int(env.get("memory_bytes")):
        _failure(check, f"{path}.memory_bytes must be a positive integer")
    _validate_power(platform_name, env, check, path)


def _fixture_manifest(report, check, path):
    metadata = _get_dict(report, "metadata", check, f"{path}.metadata")
    if metadata is None:
        return None
    env = _get_dict(metadata, "environment", check, f"{path}.metadata.environment")
    if env is None:
        return None
    return _get_dict(env, "fixture", check, f"{path}.metadata.environment.fixture")


ENVIRONMENT_EQUIVALENCE_KEYS = ("architecture", "chip", "memory_bytes")


def _validate_fixture_fields(manifest, check, path):
    if manifest is None:
        return
    if manifest.get("seed") != REQUIRED_SEED:
        _failure(check, f"{path}.seed must be {REQUIRED_SEED}")
    for key in ("observations_requested", "observations_retained", "sessions_retained",
                "expected_roster_sessions", "pi_source_bytes", "adapter_source_bytes",
                "history_db_bytes", "state_artifacts_bytes", "state_artifacts_files"):
        if not _is_nonnegative_int(manifest.get(key)):
            if key not in manifest or manifest.get(key) is None:
                _missing(check, f"{path}.{key}")
            else:
                _failure(check, f"{path}.{key} must be a nonnegative integer")
    if manifest.get("observations_requested") != REQUIRED_OBSERVATIONS:
        _failure(check, f"{path}.observations_requested must be {REQUIRED_OBSERVATIONS}")
    if manifest.get("observations_retained") != REQUIRED_OBSERVATIONS:
        _failure(check, f"{path}.observations_retained must be {REQUIRED_OBSERVATIONS}")
    if not _is_positive_int(manifest.get("sessions_retained")):
        _failure(check, f"{path}.sessions_retained must be positive")
    if not _is_positive_int(manifest.get("expected_roster_sessions")):
        _failure(check, f"{path}.expected_roster_sessions must be positive")
    if not _is_sha256(manifest.get("fixture_digest")):
        if "fixture_digest" not in manifest or manifest.get("fixture_digest") is None:
            _missing(check, f"{path}.fixture_digest")
        else:
            _failure(check, f"{path}.fixture_digest must be a SHA-256 digest")
    if manifest.get("seed_exit_code") != 0:
        _failure(check, f"{path}.seed_exit_code must be 0")
    if not _is_positive_int(manifest.get("history_db_bytes")):
        _failure(check, f"{path}.history_db_bytes must be positive")


def _million_event_manifest(report, check, path):
    metadata = _get_dict(report, "metadata", check, f"{path}.metadata")
    if metadata is None:
        return None
    return _get_dict(metadata, "million_event", check, f"{path}.metadata.million_event")


def _validate_million_event_fields(manifest, check, path):
    if manifest is None:
        return
    if manifest.get("seed") != REQUIRED_SEED:
        _failure(check, f"{path}.seed must be {REQUIRED_SEED}")
    for key in ("observations_requested", "observations_retained"):
        value = manifest.get(key)
        if not _is_positive_int(value):
            if key not in manifest or value is None:
                _missing(check, f"{path}.{key}")
            else:
                _failure(check, f"{path}.{key} must be a positive integer")
        elif value != MILLION_EVENT_OBSERVATIONS:
            _failure(check, f"{path}.{key} must be {MILLION_EVENT_OBSERVATIONS}")
    sessions = manifest.get("sessions_retained")
    if not _is_positive_int(sessions):
        if "sessions_retained" not in manifest or sessions is None:
            _missing(check, f"{path}.sessions_retained")
        else:
            _failure(check, f"{path}.sessions_retained must be a positive integer")
    elif sessions < MILLION_EVENT_MIN_SESSIONS:
        _failure(check, f"{path}.sessions_retained must be at least {MILLION_EVENT_MIN_SESSIONS}")
    if not _is_sha256(manifest.get("fixture_digest")):
        if "fixture_digest" not in manifest or manifest.get("fixture_digest") is None:
            _missing(check, f"{path}.fixture_digest")
        else:
            _failure(check, f"{path}.fixture_digest must be a SHA-256 digest")
    if manifest.get("seed_exit_code") != 0:
        _failure(check, f"{path}.seed_exit_code must be 0")


def _validate_platform(evidence, check):
    for platform_name, pair in _arm_pairs(evidence, check):
        snapshots = {}
        for role, arm in pair.items():
            arm_path = f"platforms.{platform_name}.{role}"
            report = _report_from_arm(arm, check, arm_path)
            if report is None:
                continue
            path = f"{arm_path}.report.metadata.environment"
            env = _environment(report, check, f"{arm_path}.report")
            if env is None:
                continue
            _validate_platform_environment(platform_name, env, check, path)
            fixture = _fixture_manifest(report, check, arm_path)
            _validate_fixture_fields(fixture, check, f"{path}.fixture")
            metadata = _get_dict(report, "metadata", check, f"{arm_path}.report.metadata")
            parameters = (
                _get_dict(metadata, "parameters", check, f"{arm_path}.report.metadata.parameters")
                if metadata is not None
                else None
            )
            million_event = (
                _get_dict(metadata, "million_event", check, f"{arm_path}.report.metadata.million_event")
                if metadata is not None
                else None
            )
            _validate_million_event_fields(million_event, check, f"{arm_path}.report.metadata.million_event")
            build = _get_dict(env, "build", check, f"{path}.build")
            os_info = env.get("os") if isinstance(env.get("os"), dict) else {}
            power = env.get("power") if isinstance(env.get("power"), dict) else {}
            snapshots[role] = {
                "os": os_info,
                "environment": {key: env.get(key) for key in ENVIRONMENT_EQUIVALENCE_KEYS},
                "power": power,
                "build": {
                    key: build.get(key)
                    for key in ("rustc_version", "rustflags", "cargo_profile_release")
                }
                if isinstance(build, dict)
                else {},
                "fixture": dict(fixture) if isinstance(fixture, dict) else {},
                "parameters": dict(parameters) if isinstance(parameters, dict) else {},
                "million_event": dict(million_event) if isinstance(million_event, dict) else {},
            }
        if len(snapshots) == 2:
            baseline = snapshots["baseline"]
            candidate = snapshots["candidate"]
            for field in ("os", "environment", "power", "build", "fixture", "parameters", "million_event"):
                if baseline[field] != candidate[field]:
                    _failure(
                        check,
                        f"platforms.{platform_name}: baseline and candidate {field} evidence must match",
                    )


def _measurement_map(report, check, path):
    measurements = _get_list(report, "measurements", check, f"{path}.measurements")
    if measurements is None:
        return None
    result = {}
    for index, item in enumerate(measurements):
        if not isinstance(item, dict):
            _failure(check, f"{path}.measurements[{index}] must be an object")
            continue
        key = (
            item.get("scenario"),
            item.get("role"),
            item.get("arm"),
            item.get("metric"),
        )
        if not all(_is_text(part) for part in key):
            _failure(check, f"{path}.measurements[{index}] lacks scenario/role/arm/metric")
            continue
        if key in result:
            _failure(check, f"{path}.measurements contains duplicate key {key}")
            continue
        result[key] = item
    return result


def _resource_map(report, check, path):
    resources = _get_list(report, "resources", check, f"{path}.resources")
    if resources is None:
        return None
    result = {}
    for index, item in enumerate(resources):
        if not isinstance(item, dict):
            _failure(check, f"{path}.resources[{index}] must be an object")
            continue
        key = (item.get("scenario"), item.get("role"), item.get("arm"))
        if not all(_is_text(part) for part in key):
            _failure(check, f"{path}.resources[{index}] lacks scenario/role/arm")
            continue
        if key in result:
            _failure(check, f"{path}.resources contains duplicate key {key}")
            continue
        result[key] = item
    return result


def _drain_map(report, check, path):
    drains = _get_list(report, "drains", check, f"{path}.drains")
    if drains is None:
        return None
    result = {}
    for index, item in enumerate(drains):
        if not isinstance(item, dict):
            _failure(check, f"{path}.drains[{index}] must be an object")
            continue
        key = (item.get("scenario"), item.get("role"), item.get("arm"))
        if not all(_is_text(part) for part in key):
            _failure(check, f"{path}.drains[{index}] lacks scenario/role/arm")
            continue
        if key in result:
            _failure(check, f"{path}.drains contains duplicate key {key}")
            continue
        result[key] = item
    return result


def _lifecycle_map(report, check, path):
    entries = _get_list(report, "process_lifecycle", check, f"{path}.process_lifecycle")
    if entries is None:
        return None
    result = {}
    for index, item in enumerate(entries):
        if not isinstance(item, dict):
            _failure(check, f"{path}.process_lifecycle[{index}] must be an object")
            continue
        key = (item.get("scenario"), item.get("role"), item.get("arm"))
        if not all(_is_text(part) for part in key):
            _failure(check, f"{path}.process_lifecycle[{index}] lacks scenario/role/arm")
            continue
        if key in result:
            _failure(check, f"{path}.process_lifecycle contains duplicate key {key}")
            continue
        result[key] = item
    return result


def _validate_measurement_summary(item, check, path):
    required = (
        "scenario", "role", "arm", "metric", "unit", "samples", "min",
        "median", "p50", "p95", "p99", "max", "values",
    )
    for key in required:
        if key not in item:
            _missing(check, f"{path}.{key}")
    values = item.get("values")
    if not isinstance(values, list) or not values:
        if "values" not in item or values is None:
            _missing(check, f"{path}.values")
        else:
            _failure(check, f"{path}.values must be a non-empty list")
        return None
    if any(not _is_nonnegative_number(value) for value in values):
        _failure(check, f"{path}.values must contain finite nonnegative numbers")
        return None
    if item.get("samples") != len(values):
        _failure(check, f"{path}.samples must equal the recorded sample count {len(values)}")
    if item.get("unit") != "ms":
        _failure(check, f"{path}.unit must be 'ms'")
    expected = _expected_summary(values)
    for key in ("min", "median", "p50", "max"):
        if key in item and not _close_enough(item.get(key), expected[key]):
            _failure(check, f"{path}.{key} does not match recorded values")
    for key in ("p95", "p99"):
        if expected[key] is None:
            if item.get(key) is not None:
                _failure(check, f"{path}.{key} must be null with fewer than five samples")
        elif not _close_enough(item.get(key), expected[key]):
            if key not in item or item.get(key) is None:
                _failure(check, f"{path}.{key} is missing or insufficient for {len(values)} samples")
            else:
                _failure(check, f"{path}.{key} does not match recorded values")
    return expected


def _validate_resource_summary(item, check, path, *, idle=False):
    required = (
        "scenario", "role", "arm", "samples", "duration_s", "cpu_percent",
        "cpu_percent_first_half", "cpu_percent_second_half", "rss_peak_bytes",
        "rss_median_bytes", "disk_read_bytes", "disk_read_bytes_per_s",
        "wakeups", "wakeups_per_s", "wakeups_source", "disk_source",
        "open_fds_first", "open_fds_last", "open_fds_max", "open_fds_delta",
        "leak_ok", "threads_peak", "unavailable",
    )
    for key in required:
        if key not in item:
            _missing(check, f"{path}.{key}")
    if not _is_nonnegative_int(item.get("samples")) or item.get("samples", 0) < 2:
        _failure(check, f"{path}.samples must be at least 2")
    duration = item.get("duration_s")
    if not _is_nonnegative_number(duration) or duration <= 0:
        _failure(check, f"{path}.duration_s must be positive")
    elif idle and duration < MIN_IDLE_DURATION_S:
        _failure(check, f"{path}.duration_s must cover at least {MIN_IDLE_DURATION_S:g}s idle")
    for key in (
        "cpu_percent", "cpu_percent_first_half", "cpu_percent_second_half",
        "rss_peak_bytes", "rss_median_bytes", "disk_read_bytes",
        "disk_read_bytes_per_s", "wakeups", "wakeups_per_s", "threads_peak",
    ):
        if key in item and not _is_nonnegative_number(item.get(key)):
            _failure(check, f"{path}.{key} is missing resource evidence")
    if idle:
        for key in ("cpu_percent", "cpu_percent_first_half", "cpu_percent_second_half"):
            value = item.get(key)
            if _is_number(value) and value > IDLE_CPU_MAX_PERCENT:
                _failure(check, f"{path}.{key} must be <= {IDLE_CPU_MAX_PERCENT:g}% idle CPU per process")
    for key in ("wakeups_source", "disk_source"):
        if not _is_text(item.get(key)):
            _failure(check, f"{path}.{key} must identify the counter source")
    for key in ("open_fds_first", "open_fds_last", "open_fds_max"):
        if key in item and not _is_nonnegative_int(item.get(key)):
            _failure(check, f"{path}.{key} is missing descriptor evidence")
    if "open_fds_delta" in item and not _is_int(item.get("open_fds_delta")):
        _failure(check, f"{path}.open_fds_delta must be an integer")
    first = item.get("open_fds_first")
    last = item.get("open_fds_last")
    maximum = item.get("open_fds_max")
    if all(_is_int(value) for value in (first, last, maximum)):
        if maximum < max(first, last):
            _failure(check, f"{path}.open_fds_max must cover first and last samples")
        if item.get("open_fds_delta") != last - first:
            _failure(check, f"{path}.open_fds_delta must equal last minus first")
        if item.get("leak_ok") is not (last <= first + 2):
            _failure(check, f"{path}.leak_ok must equal last <= first + 2")
    if item.get("leak_ok") is not True:
        _failure(check, f"{path}.leak_ok must be true")
    if item.get("unavailable") != []:
        if "unavailable" not in item:
            _missing(check, f"{path}.unavailable")
        else:
            _failure(check, f"{path}.unavailable must be empty when counters are present")
    if _is_number(duration) and duration > 0:
        if _is_number(item.get("disk_read_bytes")) and _is_number(item.get("disk_read_bytes_per_s")):
            if not _close_enough(item.get("disk_read_bytes_per_s"), item.get("disk_read_bytes") / duration):
                _failure(check, f"{path}.disk_read_bytes_per_s does not match duration")
        if _is_number(item.get("wakeups")) and _is_number(item.get("wakeups_per_s")):
            if not _close_enough(item.get("wakeups_per_s"), item.get("wakeups") / duration):
                _failure(check, f"{path}.wakeups_per_s does not match duration")


def _validate_parameters(report, check, path):
    metadata = _get_dict(report, "metadata", check, f"{path}.metadata")
    if metadata is None:
        return None
    parameters = _get_dict(metadata, "parameters", check, f"{path}.metadata.parameters")
    if parameters is None:
        return None
    runs = parameters.get("runs")
    if not _is_positive_int(runs) or runs < MIN_WARM_LAUNCHES:
        if "runs" not in parameters or runs is None:
            _missing(check, f"{path}.metadata.parameters.runs")
        else:
            _failure(check, f"{path}.metadata.parameters.runs must be at least {MIN_WARM_LAUNCHES}")
    duration = parameters.get("duration_s")
    if not _is_number(duration) or duration < MIN_IDLE_DURATION_S:
        if "duration_s" not in parameters or duration is None:
            _missing(check, f"{path}.metadata.parameters.duration_s")
        else:
            _failure(
                check,
                f"{path}.metadata.parameters.duration_s must be at least {MIN_IDLE_DURATION_S:g}s",
            )
    if parameters.get("seed") != REQUIRED_SEED:
        _failure(check, f"{path}.metadata.parameters.seed must be {REQUIRED_SEED}")
    if parameters.get("observations") != REQUIRED_OBSERVATIONS:
        _failure(check, f"{path}.metadata.parameters.observations must be {REQUIRED_OBSERVATIONS}")
    if parameters.get("mode_repeats") != 1:
        _failure(check, f"{path}.metadata.parameters.mode_repeats must be 1")
    scenarios = parameters.get("scenario_list")
    if not isinstance(scenarios, list):
        _missing(check, f"{path}.metadata.parameters.scenario_list")
    elif set(scenarios) != set(REQUIRED_SCENARIOS):
        _failure(
            check,
            f"{path}.metadata.parameters.scenario_list must include all benchmark and million-event scenarios",
        )
    return parameters


def _require_indexed(keys, required, check, path, suffix):
    for key in required:
        if key not in keys:
            _missing(check, f"{path} missing {suffix} {key}")


def _validate_samples(report, check, path):
    parameters = _validate_parameters(report, check, path)
    manifest = _fixture_manifest(report, check, path)
    _validate_fixture_fields(manifest, check, f"{path}.metadata.environment.fixture")
    million_event = _million_event_manifest(report, check, path)
    _validate_million_event_fields(million_event, check, f"{path}.metadata.million_event")
    measurements = _measurement_map(report, check, path)
    resources = _resource_map(report, check, path)
    _drain_map(report, check, path)
    if measurements is not None:
        _require_indexed(measurements, REQUIRED_MEASUREMENTS, check, path, "measurement")
        runs = parameters.get("runs") if isinstance(parameters, dict) else None
        for scenario, metric in (
            ("large-history", "first_roster_warm_ms"),
            ("prompt-rename", "rename_refresh_ms"),
            (MILLION_EVENT_SCENARIO, MILLION_EVENT_METRIC),
        ):
            item = measurements.get((scenario, "ui", "warm", metric))
            if item is not None:
                samples = item.get("samples")
                if not _is_int(samples) or samples < MIN_WARM_LAUNCHES:
                    _failure(check, f"{path} {metric} must have at least {MIN_WARM_LAUNCHES} warm launches")
                elif _is_positive_int(runs) and samples < runs:
                    _failure(check, f"{path} {metric} samples must match the recorded runs")
        for metric in ("first_roster_cold_ms", "idle_post_wake_selection_ms", "prompt_missing_source_ms"):
            match = [item for key, item in measurements.items() if key[3] == metric]
            for item in match:
                if not _is_nonnegative_int(item.get("samples")) or item.get("samples", 0) < 1:
                    _failure(check, f"{path} {metric} must record at least one sample")
        for metric in INTERACTION_METRICS:
            item = measurements.get(("prompt-rename", "ui", "warm", metric))
            if item is None:
                _failure(check, f"{path} missing required interaction measurement {metric}")
                continue
            samples = item.get("samples")
            if not _is_int(samples) or samples < MIN_POST_WARMUP_INTERACTIONS:
                _failure(
                    check,
                    f"{path} {metric} must have at least {MIN_POST_WARMUP_INTERACTIONS} post-warmup interactions",
                )
            if item.get("p95") is None or item.get("p99") is None:
                _failure(check, f"{path} {metric} lacks p95/p99 for post-warmup interactions")
    if resources is not None:
        _require_indexed(resources, REQUIRED_RESOURCES, check, path, "resource")
        for key in REQUIRED_RESOURCES:
            resource = resources.get(key)
            if resource is None:
                continue
            if not _is_nonnegative_int(resource.get("samples")) or resource.get("samples", 0) < 2:
                _failure(check, f"{path} resource {key} must have at least two samples")
            if key[0] == "idle":
                duration = resource.get("duration_s")
                if not _is_number(duration) or duration < MIN_IDLE_DURATION_S:
                    _failure(check, f"{path} resource {key} must cover at least 60s idle")


def _measurement_value(item):
    if item.get("p95") is not None:
        return float(item["p95"])
    if item.get("p50") is not None:
        return float(item["p50"])
    return float(item["median"])


def _validate_samples_evidence(evidence, check):
    if not isinstance(evidence, dict):
        _missing(check, "evidence")
        return
    platform_map = _get_dict(evidence, "platforms", check, "platforms")
    if platform_map is None:
        return
    for platform_name in REQUIRED_PLATFORMS:
        platform = _get_dict(platform_map, platform_name, check, f"platforms.{platform_name}")
        if platform is None:
            continue
        for role in ROLES:
            arm = _get_dict(platform, role, check, f"platforms.{platform_name}.{role}")
            if arm is None:
                continue
            arm_path = f"platforms.{platform_name}.{role}"
            report = _report_from_arm(arm, check, arm_path)
            if report is not None:
                _validate_samples(report, check, arm_path)


def _validate_metrics(evidence, check):
    for platform_name, pair in _arm_pairs(evidence, check):
        reports = {}
        resources_by_role = {}
        measurements_by_role = {}
        for role, arm in pair.items():
            arm_path = f"platforms.{platform_name}.{role}"
            report = _report_from_arm(arm, check, arm_path)
            if report is None:
                continue
            reports[role] = report
            measurements = _measurement_map(report, check, arm_path)
            resources = _resource_map(report, check, arm_path)
            if measurements is None or resources is None:
                continue
            measurements_by_role[role] = measurements
            resources_by_role[role] = resources
            for key, item in measurements.items():
                _validate_measurement_summary(item, check, f"{arm_path}.measurement[{key}]")
                metric = item.get("metric")
                if metric in HARD_BUDGETS_MS:
                    budget, _reference = HARD_BUDGETS_MS[metric]
                    if item.get("samples", 0) < 5 or item.get("p95") is None:
                        _failure(check, f"{arm_path} {key}: insufficient samples for p95 budget")
                    elif float(item["p95"]) > budget:
                        _failure(check, f"{arm_path} {key}: p95 {item['p95']}ms exceeds budget {budget}ms")
            for key, resource in resources.items():
                _validate_resource_summary(
                    resource,
                    check,
                    f"{arm_path}.resource[{key}]",
                    idle=key[0] == "idle",
                )
            _require_indexed(measurements, REQUIRED_MEASUREMENTS, check, arm_path, "measurement")
            # Missing required measurements must fail metrics as well as samples.
            for key in REQUIRED_MEASUREMENTS:
                if key not in measurements:
                    _failure(check, f"{arm_path}: missing required measurement {key}")
            _require_indexed(resources, REQUIRED_RESOURCES, check, arm_path, "resource")
            # Missing required resource entries must fail metrics as well as samples.
            for key in REQUIRED_RESOURCES:
                if key not in resources:
                    _failure(check, f"{arm_path}: missing resource evidence {key}")
            if report.get("regressions"):
                _failure(check, f"{arm_path}: benchmark report contains regressions")
            if report.get("blocker_target") not in (None,):
                _failure(check, f"{arm_path}: benchmark report has blocker_target {report.get('blocker_target')!r}")
        if set(measurements_by_role) == set(ROLES):
            for key, candidate in measurements_by_role["candidate"].items():
                if key[3] not in MEASUREMENT_TOLERANCES:
                    continue
                baseline = measurements_by_role["baseline"].get(key)
                if baseline is None:
                    _failure(check, f"platforms.{platform_name}: baseline missing measurement {key}")
                    continue
                relative, absolute = MEASUREMENT_TOLERANCES[key[3]]
                prior = _measurement_value(baseline)
                allowed = max(absolute, abs(prior) * relative)
                value = _measurement_value(candidate)
                if value > prior + allowed:
                    _failure(
                        check,
                        f"platforms.{platform_name} {key}: candidate value {value} exceeds baseline tolerance "
                        f"{prior} + {allowed:g}",
                    )
        if set(resources_by_role) == set(ROLES):
            for key, candidate in resources_by_role["candidate"].items():
                baseline = resources_by_role["baseline"].get(key)
                if baseline is None:
                    _failure(check, f"platforms.{platform_name}: baseline missing resource {key}")
                    continue
                for metric, (relative, absolute) in RESOURCE_TOLERANCES.items():
                    current_value = candidate.get(metric)
                    prior_value = baseline.get(metric)
                    if current_value is None or prior_value is None:
                        _failure(check, f"platforms.{platform_name} {key}: missing resource evidence {metric}")
                        continue
                    allowed = max(absolute, abs(prior_value) * relative)
                    if float(current_value) > float(prior_value) + allowed:
                        _failure(
                            check,
                            f"platforms.{platform_name} {key}.{metric}: {current_value} exceeds baseline "
                            f"tolerance {prior_value} + {allowed:g}",
                        )
            for key in REQUIRED_RESOURCES:
                if key not in resources_by_role["candidate"]:
                    _failure(check, f"platforms.{platform_name}: candidate missing resource evidence {key}")


def _validate_whole_store(whole_store, check, path):
    if whole_store is None:
        return
    components = _get_dict(whole_store, "components", check, f"{path}.components")
    if components is None:
        return
    missing_components = [name for name in REQUIRED_COMPONENTS if name not in components]
    for name in missing_components:
        _missing(check, f"{path}.components.{name}")
    if missing_components:
        return
    logical_total = 0
    physical_total = 0
    for name, component in components.items():
        if not _is_text(name):
            _failure(check, f"{path}.components has an invalid component name")
            continue
        if not isinstance(component, dict):
            _failure(check, f"{path}.components.{name} must be an object")
            continue
        logical = component.get("logical_bytes")
        physical = component.get("physical_bytes")
        if not _is_nonnegative_int(logical):
            _failure(check, f"{path}.components.{name}.logical_bytes must be a nonnegative integer")
        else:
            logical_total += logical
        if not _is_nonnegative_int(physical):
            _failure(check, f"{path}.components.{name}.physical_bytes must be a nonnegative integer")
        else:
            physical_total += physical
    logical = whole_store.get("logical_bytes")
    physical = whole_store.get("physical_bytes")
    whole = whole_store.get("whole_store_bytes")
    for key, value in (("logical_bytes", logical), ("physical_bytes", physical), ("whole_store_bytes", whole)):
        if not _is_nonnegative_int(value):
            _failure(check, f"{path}.{key} must be a nonnegative integer")
    if _is_nonnegative_int(logical) and logical != logical_total:
        _failure(check, f"{path}.logical_bytes must equal the component sum {logical_total}")
    if _is_nonnegative_int(physical) and physical != physical_total:
        _failure(check, f"{path}.physical_bytes must equal the component sum {physical_total}")
    if _is_nonnegative_int(whole) and _is_nonnegative_int(physical) and whole != physical:
        _failure(check, f"{path}.whole_store_bytes must equal the physical allocation total")
    if _is_nonnegative_int(whole) and whole <= 0:
        _failure(check, f"{path}.whole_store_bytes must be positive")


def _validate_io(io_record, check, path):
    if io_record is None:
        return
    for key in ("logical_read_bytes", "logical_write_bytes", "physical_read_bytes", "physical_write_bytes"):
        if not _is_nonnegative_int(io_record.get(key)):
            _failure(check, f"{path}.{key} must be a nonnegative integer")


def _validate_stall_summary(record, check, path):
    if record is None:
        return
    values = record.get("values_ms")
    if not isinstance(values, list) or not values:
        _failure(check, f"{path}.values_ms must be a non-empty list")
        return
    if any(not _is_nonnegative_number(value) for value in values):
        _failure(check, f"{path}.values_ms must contain finite nonnegative numbers")
        return
    if record.get("samples") != len(values):
        _failure(check, f"{path}.samples must equal the recorded maintenance stall count")
    if len(values) < 5:
        _failure(check, f"{path} requires at least five samples for p95/p99")
    expected = _expected_summary(values)
    for key, expected_key in (
        ("p50_ms", "p50"),
        ("p95_ms", "p95"),
        ("p99_ms", "p99"),
        ("max_ms", "max"),
    ):
        if expected[expected_key] is None:
            if record.get(key) is not None:
                _failure(check, f"{path}.{key} must be null with fewer than five samples")
        elif not _close_enough(record.get(key), expected[expected_key]):
            _failure(check, f"{path}.{key} does not match recorded values")


def _validate_storage(evidence, check):
    for platform_name, pair in _arm_pairs(evidence, check):
        accounting_by_role = {}
        journal_by_role = {}
        component_sets = {}
        fixture_by_role = {}
        for role, arm in pair.items():
            arm_path = f"platforms.{platform_name}.{role}"
            report = _report_from_arm(arm, check, arm_path)
            storage = _get_dict(arm, "storage", check, f"{arm_path}.storage")
            if storage is None:
                continue
            path = f"{arm_path}.storage"
            if report is not None:
                manifest = _fixture_manifest(report, check, arm_path)
                if manifest is not None:
                    fixture_by_role[role] = manifest.get("fixture_digest")
                    if storage.get("fixture_digest") != manifest.get("fixture_digest"):
                        _failure(check, f"{path}.fixture_digest must match the benchmark fixture digest")
            if not _is_sha256(storage.get("fixture_digest")):
                _failure(check, f"{path}.fixture_digest must be a SHA-256 digest")
            accounting = _get_dict(storage, "accounting", check, f"{path}.accounting")
            if accounting is not None:
                accounting_by_role[role] = accounting
                if accounting.get("schema") != ACCOUNTING_SCHEMA:
                    _failure(check, f"{path}.accounting.schema must be {ACCOUNTING_SCHEMA!r}")
                if not _is_text(accounting.get("method")):
                    _failure(check, f"{path}.accounting.method must be recorded")
                for key in ("includes_wal", "includes_shm", "includes_sidecars", "journal_quiescent"):
                    if accounting.get(key) is not True:
                        _failure(check, f"{path}.accounting.{key} must be true")
                if not _is_positive_int(accounting.get("allocation_unit_bytes")):
                    _failure(check, f"{path}.accounting.allocation_unit_bytes must be positive")
            journal = _get_dict(storage, "journal", check, f"{path}.journal")
            if journal is not None:
                journal_by_role[role] = journal
                if journal.get("mode") != "wal":
                    _failure(check, f"{path}.journal.mode must be 'wal'")
                if journal.get("state") != "checkpointed":
                    _failure(check, f"{path}.journal.state must be 'checkpointed'")
                if journal.get("checkpoint") != "TRUNCATE":
                    _failure(check, f"{path}.journal.checkpoint must be 'TRUNCATE'")
                if journal.get("busy") != 0:
                    _failure(check, f"{path}.journal.busy must be 0")
                if journal.get("wal_bytes") != 0:
                    _failure(check, f"{path}.journal.wal_bytes must be 0 after checkpoint")
                if journal.get("uncheckpointed_frames") != 0:
                    _failure(check, f"{path}.journal.uncheckpointed_frames must be 0")
            whole_store = _get_dict(storage, "whole_store", check, f"{path}.whole_store")
            _validate_whole_store(whole_store, check, f"{path}.whole_store")
            if whole_store is not None and isinstance(whole_store.get("components"), dict):
                component_sets[role] = tuple(sorted(whole_store["components"]))
            _validate_io(_get_dict(storage, "io", check, f"{path}.io"), check, f"{path}.io")
            stalls = _get_dict(storage, "maintenance_stalls", check, f"{path}.maintenance_stalls")
            _validate_stall_summary(stalls, check, f"{path}.maintenance_stalls")
            days = _get_list(storage, "simulated_days", check, f"{path}.simulated_days")
            if days is not None:
                seen_days = []
                for index, day in enumerate(days):
                    day_path = f"{path}.simulated_days[{index}]"
                    if not isinstance(day, dict):
                        _failure(check, f"{day_path} must be an object")
                        continue
                    day_number = day.get("days")
                    if not _is_int(day_number) or day_number <= 0:
                        _failure(check, f"{day_path}.days must be a positive integer")
                    else:
                        seen_days.append(day_number)
                    for key in ("whole_store_bytes", "logical_bytes", "physical_bytes",
                                "wal_bytes", "retained_observations", "maintenance_stall_count"):
                        if not _is_nonnegative_int(day.get(key)):
                            _failure(check, f"{day_path}.{key} must be a nonnegative integer")
                    if _is_int(day.get("whole_store_bytes")) and _is_int(day.get("physical_bytes")):
                        if day["whole_store_bytes"] != day["physical_bytes"]:
                            _failure(check, f"{day_path}.whole_store_bytes must equal physical_bytes")
                    if day.get("wal_bytes") != 0:
                        _failure(check, f"{day_path}.wal_bytes must be 0")
                    if day.get("journal_state") != "checkpointed":
                        _failure(check, f"{day_path}.journal_state must be 'checkpointed'")
                    if day.get("checkpoint_ok") is not True:
                        _failure(check, f"{day_path}.checkpoint_ok must be true")
                    if _is_positive_int(day.get("retained_observations")) is not True:
                        _failure(check, f"{day_path}.retained_observations must be positive")
                if sorted(seen_days) != list(SIMULATED_DAYS) or len(seen_days) != len(SIMULATED_DAYS):
                    _failure(check, f"{path}.simulated_days must cover exactly 1, 7, 30 and 90 days")
        if "baseline" in accounting_by_role and "candidate" in accounting_by_role:
            if accounting_by_role["baseline"] != accounting_by_role["candidate"]:
                _failure(check, f"platforms.{platform_name}: baseline and candidate storage accounting metadata differ")
        if "baseline" in journal_by_role and "candidate" in journal_by_role:
            if journal_by_role["baseline"] != journal_by_role["candidate"]:
                _failure(check, f"platforms.{platform_name}: baseline and candidate journal state differs")
        if "baseline" in component_sets and "candidate" in component_sets:
            if component_sets["baseline"] != component_sets["candidate"]:
                _failure(check, f"platforms.{platform_name}: baseline and candidate storage components differ")
        if "baseline" in fixture_by_role and "candidate" in fixture_by_role:
            if fixture_by_role["baseline"] != fixture_by_role["candidate"]:
                _failure(check, f"platforms.{platform_name}: baseline and candidate storage fixture digests differ")


def _validate_checkpoint_ids(listing, check, path):
    ids = []
    if not isinstance(listing, list):
        _failure(check, f"{path} must be a list")
        return None
    for index, item in enumerate(listing):
        if not _is_text(item):
            _failure(check, f"{path}[{index}] must be a checkpoint id")
            continue
        if item in ids:
            _failure(check, f"{path} contains duplicate checkpoint id {item!r}")
        ids.append(item)
    return set(ids)


def _validate_checkpoint_consistency(recovery, check, path):
    checkpoints = _get_list(recovery, "checkpoints", check, f"{path}.checkpoints")
    if checkpoints is None:
        return
    dispositions = {}
    applied = set()
    for index, checkpoint in enumerate(checkpoints):
        item_path = f"{path}.checkpoints[{index}]"
        if not isinstance(checkpoint, dict):
            _failure(check, f"{item_path} must be an object")
            continue
        checkpoint_id = checkpoint.get("checkpoint_id")
        if not _is_text(checkpoint_id):
            _failure(check, f"{item_path}.checkpoint_id must be recorded")
            continue
        if checkpoint_id in dispositions:
            _failure(check, f"{path}.checkpoints contains duplicate checkpoint_id {checkpoint_id!r}")
            continue
        disposition = checkpoint.get("disposition")
        if disposition not in ("accepted", "rejected"):
            _failure(check, f"{item_path}.disposition must be 'accepted' or 'rejected'")
            continue
        if not isinstance(checkpoint.get("applied"), bool):
            _failure(check, f"{item_path}.applied must be a boolean")
            continue
        dispositions[checkpoint_id] = disposition
        if checkpoint["applied"]:
            applied.add(checkpoint_id)
        if disposition == "rejected" and checkpoint["applied"]:
            _failure(check, f"{item_path}: rejected checkpoint {checkpoint_id!r} was accepted/applied")
    accepted = _validate_checkpoint_ids(
        recovery.get("accepted_checkpoint_ids"), check, f"{path}.accepted_checkpoint_ids"
    )
    rejected = _validate_checkpoint_ids(
        recovery.get("rejected_checkpoint_ids"), check, f"{path}.rejected_checkpoint_ids"
    )
    applied_ids = _validate_checkpoint_ids(
        recovery.get("applied_checkpoint_ids"), check, f"{path}.applied_checkpoint_ids"
    )
    expected_accepted = {cid for cid, disposition in dispositions.items() if disposition == "accepted"}
    expected_rejected = {cid for cid, disposition in dispositions.items() if disposition == "rejected"}
    if not checkpoints:
        _failure(check, f"{path}.checkpoints must record accepted and rejected checkpoints")
    else:
        if not expected_accepted:
            _failure(check, f"{path}.checkpoints must include at least one accepted checkpoint")
        if not expected_rejected:
            _failure(check, f"{path}.checkpoints must include at least one rejected checkpoint")
    if accepted is not None and accepted != expected_accepted:
        _failure(check, f"{path}.accepted_checkpoint_ids must match accepted checkpoints")
    if rejected is not None and rejected != expected_rejected:
        _failure(check, f"{path}.rejected_checkpoint_ids must match rejected checkpoints")
    if applied_ids is not None and applied_ids != applied:
        _failure(check, f"{path}.applied_checkpoint_ids must match applied checkpoints")
    if accepted is not None and rejected is not None and accepted & rejected:
        _failure(check, f"{path}: accepted and rejected checkpoint sets overlap")
    if applied_ids is not None and rejected is not None and applied_ids & rejected:
        _failure(check, f"{path}: a rejected checkpoint was applied")
    if applied != expected_accepted:
        _failure(check, f"{path}: accepted/rejected checkpoint disposition contradicts applied state")


def _validate_recovery_actions(recovery, check, path):
    actions = _get_list(recovery, "actions", check, f"{path}.actions")
    if actions is None:
        return None
    action_ids = []
    expected_counts = {}
    for index, action in enumerate(actions):
        item_path = f"{path}.actions[{index}]"
        if not isinstance(action, dict):
            _failure(check, f"{item_path} must be an object")
            continue
        action_id = action.get("action_id")
        if not _is_text(action_id):
            _failure(check, f"{item_path}.action_id must be recorded")
            continue
        if action_id in action_ids:
            _failure(check, f"{path}.actions contains duplicate action {action_id!r}")
            continue
        action_ids.append(action_id)
        expected = action.get("expected")
        applied = action.get("applied")
        duplicates = action.get("duplicates")
        missed = action.get("missed")
        if not _is_positive_int(expected):
            _failure(check, f"{item_path}.expected must be a positive integer")
            continue
        if not _is_nonnegative_int(applied):
            _failure(check, f"{item_path}.applied must be a nonnegative integer")
        elif applied != expected:
            _failure(check, f"{item_path}: missed or extra actions ({applied} applied, {expected} expected)")
        if not _is_nonnegative_int(duplicates):
            _failure(check, f"{item_path}.duplicates must be a nonnegative integer")
        elif duplicates != 0:
            _failure(check, f"{item_path}: duplicated actions recorded ({duplicates})")
        if not _is_nonnegative_int(missed):
            _failure(check, f"{item_path}.missed must be a nonnegative integer")
        elif missed != 0:
            _failure(check, f"{item_path}: missed actions recorded ({missed})")
        if action.get("passed") is not True:
            _failure(check, f"{item_path}.passed must be true")
        expected_counts[action_id] = expected
    if not actions:
        _failure(check, f"{path}.actions must record recovered actions")
    return expected_counts


def _validate_recovery_events(events, check, path):
    if events is None:
        return
    for key in ("expected", "observed", "distinct", "duplicates", "missed"):
        if not _is_nonnegative_int(events.get(key)):
            _failure(check, f"{path}.{key} must be a nonnegative integer")
    expected = events.get("expected")
    observed = events.get("observed")
    distinct = events.get("distinct")
    if _is_int(expected) and _is_int(observed) and _is_int(distinct):
        if observed != expected or distinct != expected:
            _failure(check, f"{path}: missed events ({distinct} distinct, {observed} observed, {expected} expected)")
        if events.get("duplicates") != 0 or events.get("missed") != 0:
            _failure(check, f"{path}: duplicated or missed event accounting is inconsistent")
    if events.get("passed") is not True:
        _failure(check, f"{path}.passed must be true")


def _validate_drain_record(drain, check, path):
    for key in ("expected_events", "observed_events", "distinct_events", "duplicates", "missed_events"):
        if not _is_nonnegative_int(drain.get(key)):
            _failure(check, f"{path}.{key} must be a nonnegative integer")
    expected = drain.get("expected_events")
    observed = drain.get("observed_events")
    distinct = drain.get("distinct_events")
    if _is_int(expected) and expected <= 0:
        _failure(check, f"{path}.expected_events must be positive")
    if _is_int(expected) and _is_int(observed) and _is_int(distinct):
        if observed != expected or distinct != expected:
            _failure(check, f"{path}: missed or extra events after drain")
        if drain.get("final_cursor") != str(expected):
            _failure(check, f"{path}.final_cursor must equal the final expected sequence {expected}")
    if drain.get("duplicates") != 0:
        _failure(check, f"{path}.duplicates must be 0")
    if drain.get("missed_events") != 0:
        _failure(check, f"{path}.missed_events must be 0")
    if drain.get("passed") is not True:
        _failure(check, f"{path}.passed must be true")
    if not _is_text(drain.get("source_id")):
        _failure(check, f"{path}.source_id must identify the drained source")


def _validate_recovery_timing(recovery, check, path):
    timing = _get_dict(recovery, "recovery_timing", check, f"{path}.recovery_timing")
    if timing is None:
        return
    values = timing.get("values_ms")
    if not isinstance(values, list) or len(values) < MIN_RECOVERY_SAMPLES:
        _failure(check, f"{path}.recovery_timing requires at least {MIN_RECOVERY_SAMPLES} samples")
        return
    if any(not _is_nonnegative_number(value) for value in values):
        _failure(check, f"{path}.recovery_timing.values_ms must be finite nonnegative numbers")
        return
    if timing.get("samples") != len(values):
        _failure(check, f"{path}.recovery_timing.samples must equal recorded samples")
    expected = _expected_summary(values)
    for key, expected_key in (("p50_ms", "p50"), ("p95_ms", "p95"), ("p99_ms", "p99")):
        if not _close_enough(timing.get(key), expected[expected_key]):
            _failure(check, f"{path}.recovery_timing.{key} does not match recorded values")


def _validate_recovery(evidence, check):
    for platform_name, pair in _arm_pairs(evidence, check):
        action_maps = {}
        for role, arm in pair.items():
            arm_path = f"platforms.{platform_name}.{role}"
            report = _report_from_arm(arm, check, arm_path)
            recovery = _get_dict(arm, "recovery", check, f"{arm_path}.recovery")
            if recovery is not None:
                _validate_checkpoint_consistency(recovery, check, f"{arm_path}.recovery")
                action_maps[role] = _validate_recovery_actions(recovery, check, f"{arm_path}.recovery")
                _validate_recovery_events(
                    _get_dict(recovery, "events", check, f"{arm_path}.recovery.events"),
                    check,
                    f"{arm_path}.recovery.events",
                )
                _validate_recovery_timing(recovery, check, f"{arm_path}.recovery")
                if recovery.get("recovered") is not True:
                    _failure(check, f"{arm_path}.recovery.recovered must be true")
                if recovery.get("integrity_ok") is not True:
                    _failure(check, f"{arm_path}.recovery.integrity_ok must be true")
                if recovery.get("state_matches") is not True:
                    _failure(check, f"{arm_path}.recovery.state_matches must be true")
                if recovery.get("journal_state_after_recovery") != "checkpointed":
                    _failure(check, f"{arm_path}.recovery.journal_state_after_recovery must be checkpointed")
                if recovery.get("wal_after_recovery_bytes") != 0:
                    _failure(check, f"{arm_path}.recovery.wal_after_recovery_bytes must be 0")
            if report is None:
                continue
            drains = _drain_map(report, check, arm_path)
            if drains is not None:
                _require_indexed(drains, REQUIRED_DRAINS, check, arm_path, "drain")
                for key, drain in drains.items():
                    _validate_drain_record(drain, check, f"{arm_path}.drain[{key}]")
                required_missing = any(key not in drains for key in REQUIRED_DRAINS)
                if required_missing:
                    for key in REQUIRED_DRAINS:
                        if key not in drains:
                            _failure(check, f"{arm_path}: missing drain evidence {key}")
                missing_source = drains.get(("missing-source", "collector", "event"))
                if missing_source is not None and missing_source.get("missing_root_initial_rows") != 0:
                    _failure(check, f"{arm_path}: missing source fabricated events before recreation")
                before = drains.get(("sleep-resume", "collector", "before-pause"))
                after = drains.get(("sleep-resume", "collector", "after-resume"))
                if before is not None and after is not None:
                    if after.get("events_during_pause") != 20:
                        _failure(check, f"{arm_path}: sleep-resume must record 20 events during suspension")
                    if _is_int(before.get("expected_events")) and _is_int(after.get("expected_events")):
                        if after["expected_events"] != before["expected_events"] + 20:
                            _failure(check, f"{arm_path}: sleep-resume expected event count is inconsistent")
                    resume_mode = after.get("resume_mode", "")
                    if not isinstance(resume_mode, str) or "sigstop" not in resume_mode.lower() or "proxy" not in resume_mode.lower():
                        _failure(check, f"{arm_path}: sleep-resume must record the SIGSTOP/SIGCONT proxy")
                for arm_name, mode in (("event", "event"), ("fallback", "fallback")):
                    watch = drains.get(("watch-modes", "collector", arm_name))
                    if watch is None:
                        continue
                    if watch.get("requested_mode") != mode:
                        _failure(check, f"{arm_path}: watch-modes {arm_name} requested_mode mismatch")
                    expected_backend = mode
                    if mode == "event" and platform_name == "linux-x86_64":
                        expected_backend = "fallback-no-native-backend"
                    if watch.get("effective_backend") != expected_backend:
                        _failure(
                            check,
                            f"{arm_path}: watch-modes {arm_name} effective_backend must be {expected_backend!r}",
                        )
            lifecycle = _lifecycle_map(report, check, arm_path)
            if lifecycle is not None:
                _require_indexed(lifecycle, REQUIRED_LIFECYCLES, check, arm_path, "process_lifecycle")
                for key, entry in lifecycle.items():
                    if entry.get("exit_code") != 0:
                        _failure(check, f"{arm_path}.process_lifecycle[{key}].exit_code must be 0")
                for key in REQUIRED_LIFECYCLES:
                    if key not in lifecycle:
                        _failure(check, f"{arm_path}: missing process lifecycle evidence {key}")
        if "baseline" in action_maps and "candidate" in action_maps:
            if action_maps["baseline"] != action_maps["candidate"]:
                _failure(check, f"platforms.{platform_name}: baseline and candidate recovery action counts differ")


def evaluate_evidence(evidence, *, input_error=None):
    """Validate H02 qualification evidence; missing and malformed fields fail closed."""
    checks = _new_checks()
    if input_error is not None:
        for check in checks.values():
            _missing(check, f"evidence unavailable: {input_error}")
    elif evidence is None:
        for check in checks.values():
            _missing(check, "evidence is required")
    else:
        for name in CHECK_NAMES:
            check = checks[name]
            try:
                if name == "v2_h02_identity":
                    _validate_identity(evidence, check)
                elif name == "v2_h02_platform":
                    _validate_platform(evidence, check)
                elif name == "v2_h02_samples":
                    _validate_samples_evidence(evidence, check)
                elif name == "v2_h02_metrics":
                    _validate_metrics(evidence, check)
                elif name == "v2_h02_storage":
                    _validate_storage(evidence, check)
                elif name == "v2_h02_recovery":
                    _validate_recovery(evidence, check)
            except Exception as error:  # fail closed on malformed evidence
                _failure(check, f"malformed evidence: {type(error).__name__}: {error}")
    for check in checks.values():
        check["status"] = _check_status(check)
    failures = []
    missing = []
    for name in CHECK_NAMES:
        check = checks[name]
        for message in check["failures"]:
            _add_once(failures, f"{name}: {message}")
        for message in check["missing"]:
            _add_once(missing, f"{name}: {message}")
    status = "FAIL" if failures else ("BLOCKED" if missing else "PASS")
    return {
        "schema": RESULT_SCHEMA,
        "status": status,
        "qualified": status == "PASS",
        "checks": checks,
        "failures": failures,
        "missing": missing,
    }


def _read_bounded_json(path, limit=8 * 1024 * 1024):
    path = Path(path)
    if not path.is_file() or path.is_symlink():
        raise ValueError("evidence path must be a regular file")
    data = path.read_bytes()
    if len(data) > limit:
        raise ValueError("evidence file exceeds the bounded read limit")
    return json.loads(data.decode("utf-8"))


def render_summary(result):
    lines = [f"H02 qualification: {result['status']}"]
    for name, check in result["checks"].items():
        lines.append(
            f"{name}: {check['status']} (failures={len(check['failures'])}, missing={len(check['missing'])})"
        )
        for message in check["failures"]:
            lines.append(f"  failure: {message}")
        for message in check["missing"]:
            lines.append(f"  missing: {message}")
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--evidence", type=Path, required=True, help="H02 qualification evidence JSON")
    parser.add_argument("--pretty", action="store_true")
    parser.add_argument("--summary", action="store_true")
    args = parser.parse_args(argv)
    evidence = None
    input_error = None
    try:
        evidence = _read_bounded_json(args.evidence)
    except (OSError, ValueError, json.JSONDecodeError) as error:
        input_error = str(error)
    result = evaluate_evidence(evidence, input_error=input_error)
    if args.summary:
        print(render_summary(result))
    else:
        print(json.dumps(result, indent=2 if args.pretty else None, sort_keys=True))
    return 0 if result["status"] == "PASS" else (1 if result["status"] == "FAIL" else 2)


if __name__ == "__main__":
    sys.exit(main())
