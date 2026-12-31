#!/usr/bin/env python3
"""Generate the reproducible runtime x version x binary compatibility matrix.

Offline and metadata-only. Parses the bundled capability descriptors, their
tracing setup descriptors, the registered configured-provider fixture, and the
synthetic OpenCode 2.2.5 version fixture. It never probes an installed runtime,
runs an adapter, reads a native transcript or operator configuration, or
contacts a network.

The live-qualification ledger below is deliberately empty at this base: the
pinned ER capability matrix has zero live-qualified cells. Unqualified or
untested cells stay `unknown`, never green, and every `last live` value is
`never` until an explicit dated result is recorded.

Usage:
  python3 -B scripts/usability/decision_compatibility.py --write
  python3 -B scripts/usability/decision_compatibility.py --check
"""

from __future__ import annotations

import argparse
import copy
import html
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HARNESS_ROOT = ROOT / "crates/plugins/harnesses"
CAPABILITY_FIXTURE = ROOT / "crates/test-support/fixtures/capability_report/configured_provider.json"
NATIVE_OPENCODE_FIXTURE = (
    ROOT / "crates/test-support/fixtures/native_review/opencode-2.2.5.synthetic.json"
)
ER_MATRIX = ROOT / "docs/reviews/2026-12-30-provider-capability-matrix.md"
OUTPUT_MARKDOWN = ROOT / "docs/reviews/decision-compatibility.md"
OUTPUT_HTML = ROOT / "docs/reviews/decision-compatibility.html"
CARGO_TOML = ROOT / "Cargo.toml"

REPORT_DATE = "2026-12-30"
CANDIDATE_REV = "9d65937d"
RELEASE_VERSION = "0.3.32"
RELEASE_TAG = "rust-v0.3.32"
RELEASE_COMMIT = "534cfb6117633100e48a17b28785bed58dc59e29"

EXPECTED_RUNTIMES = ("Claude Code", "Codex", "Kiro", "OpenCode", "Pi")

# Explicit live results only: (plugin_or_boundary_id, category) -> record with
# date (YYYY-MM-DD), result (supported/partial/unsupported/unknown), basis.
# Deliberately empty at the pinned base: no live qualification has run.
LIVE_QUALIFICATIONS: dict[tuple[str, str], dict[str, str]] = {}

DIMENSIONS = (
    "prompts",
    "checks",
    "edits",
    "errors",
    "approvals",
    "workers",
    "usage",
    "revision_evidence",
    "terminal_handoff",
    "local_collection",
    "broker_collection",
    "linux_platform",
    "macos_platform",
)
PROVENANCES = ("live_qualified", "synthetic_only", "unsupported", "unknown")
ORIGINS = ("bundled", "configured")
LIMITATIONS = (
    "requests-without-decision",
    "credit-usage-only",
    "relationship-only",
    "locate-linux-only",
    "no-copy-resume",
)

DIMENSION_LABELS = {
    "prompts": "Prompt",
    "checks": "Checks",
    "edits": "Edits",
    "errors": "Failures",
    "approvals": "Permissions",
    "workers": "Workers",
    "usage": "Usage",
    "revision_evidence": "Revision evidence",
    "terminal_handoff": "Terminal handoff",
    "local_collection": "Discovery / local collection",
    "broker_collection": "Broker collection",
    "linux_platform": "Linux platform",
    "macos_platform": "macOS platform",
}
PROVENANCE_LABELS = {
    "live_qualified": "live-qualified",
    "synthetic_only": "synthetic-only",
    "unsupported": "unsupported",
    "unknown": "unknown",
}
ORIGIN_LABELS = {"bundled": "bundled", "configured": "configured"}
LIMITATION_TEXTS = {
    "requests-without-decision": (
        "Requests without decision",
        "Requests or closures are recorded, but no explicit decision is captured",
    ),
    "credit-usage-only": (
        "Credit usage only",
        "Records credit usage only; token usage is not captured",
    ),
    "relationship-only": (
        "Relationship only",
        "Worker relationship or identity only; spawn and launch facts are not captured",
    ),
    "locate-linux-only": (
        "Locate requires Linux",
        "Verified live terminal locate is available on Linux only",
    ),
    "no-copy-resume": (
        "No copy-resume command",
        "No verified native resume command is offered for copy fallback",
    ),
}

CATEGORIES = (
    (
        "discovery",
        "Discovery",
        "local_collection",
        "Mapping proxy: ER local_collection descriptor; discovery roots come from the tracing setup descriptor.",
    ),
    (
        "prompt",
        "Prompt",
        "prompts",
        "ER prompts: user prompt references or verified prompt text.",
    ),
    (
        "commands_checks",
        "Commands / checks",
        "checks",
        "ER checks: typed check outcomes only; raw command capture is not separately qualified.",
    ),
    ("edits", "Edits", "edits", "ER edits: reported file edit or file change metadata."),
    ("failures", "Failures", "errors", "ER errors: recorded failures, errors or diagnostics."),
    (
        "permissions",
        "Permissions",
        "approvals",
        "ER approvals: native approval/input requests and explicit decisions.",
    ),
    ("workers", "Workers", "workers", "ER workers: delegated worker identity/relationship."),
    ("usage", "Usage", "usage", "ER usage: recorded token, credit or reported-cost usage."),
    (
        "native_otlp",
        "Native OTLP",
        None,
        "Tracing setup descriptor plus documented receiver contract (not an ER capability dimension).",
    ),
)

RUST_DIMENSIONS = {
    "Prompts": "prompts",
    "Checks": "checks",
    "Edits": "edits",
    "Errors": "errors",
    "Approvals": "approvals",
    "Workers": "workers",
    "Usage": "usage",
    "RevisionEvidence": "revision_evidence",
    "TerminalHandoff": "terminal_handoff",
    "LocalCollection": "local_collection",
    "BrokerCollection": "broker_collection",
    "LinuxPlatform": "linux_platform",
    "MacosPlatform": "macos_platform",
}
RUST_PROVENANCES = {
    "LiveQualified": "live_qualified",
    "SyntheticOnly": "synthetic_only",
    "Unsupported": "unsupported",
    "Unknown": "unknown",
}
RUST_LIMITATIONS = {
    "RequestsWithoutDecision": "requests-without-decision",
    "CreditUsageOnly": "credit-usage-only",
    "RelationshipOnly": "relationship-only",
    "LocateLinuxOnly": "locate-linux-only",
    "NoCopyResume": "no-copy-resume",
}
RUST_ORIGINS = {"Bundled": "bundled", "Configured": "configured"}


class DriftError(ValueError):
    def __init__(self, errors):
        if isinstance(errors, str):
            errors = [errors]
        self.errors = list(errors)
        super().__init__("; ".join(self.errors))


def fail(errors):
    raise DriftError(errors)


def valid_plugin_id(value: str) -> bool:
    return (
        bool(value)
        and len(value) <= 96
        and value[0].islower()
        and value[-1].isalnum()
        and all(ch.islower() or ch.isdigit() or ch in "._-" for ch in value)
        and ".." not in value
    )


def valid_display_name(value: str) -> bool:
    return (
        bool(value)
        and len(value) <= 64
        and not value.startswith(" ")
        and not value.endswith(" ")
        and ".." not in value
        and all(ch.isalnum() or ch in " ._+-()" for ch in value)
    )


def validate_descriptor_raw(raw) -> dict:
    """Validate one descriptor record shape and return its normalized model.

    Mirrors the protocol's strict serde shape (`deny_unknown_fields`) and
    registration invariants without echoing potentially private values.
    """
    errors: list[str] = []
    if not isinstance(raw, dict):
        fail(["descriptor must be an object"])
    allowed_top = {"plugin_id", "display_name", "origin", "dimensions"}
    for key in raw:
        if key not in allowed_top:
            errors.append(f"unexpected field: {key}")
    for field in ("plugin_id", "display_name", "origin"):
        if field not in raw:
            errors.append(f"missing required field: {field}")
        elif not isinstance(raw[field], str):
            errors.append(f"{field} must be a string")

    dimensions_raw = raw.get("dimensions", [])
    if "dimensions" in raw and not isinstance(dimensions_raw, list):
        errors.append("dimensions must be a list")
        dimensions_raw = []
    if isinstance(dimensions_raw, list) and len(dimensions_raw) > len(DIMENSIONS):
        errors.append("too many dimensions")

    parsed_dimensions = []
    seen_dimensions = set()
    if isinstance(dimensions_raw, list):
        for index, entry in enumerate(dimensions_raw):
            prefix = f"dimensions[{index}]"
            if not isinstance(entry, dict):
                errors.append(f"{prefix} must be an object")
                continue
            for key in entry:
                if key not in {"dimension", "provenance", "limitations"}:
                    errors.append(f"unexpected field: {prefix}.{key}")
            dimension = entry.get("dimension")
            provenance = entry.get("provenance")
            for field, value in (("dimension", dimension), ("provenance", provenance)):
                if field not in entry:
                    errors.append(f"missing required field: {prefix}.{field}")
                elif not isinstance(value, str):
                    errors.append(f"{prefix}.{field} must be a string")
            if isinstance(dimension, str) and dimension not in DIMENSIONS:
                errors.append(f"invalid dimension at {prefix}.dimension")
                dimension = None
            if isinstance(provenance, str) and provenance not in PROVENANCES:
                errors.append(f"invalid provenance at {prefix}.provenance")
                provenance = None
            limitations = []
            if "limitations" in entry:
                if not isinstance(entry["limitations"], list):
                    errors.append(f"{prefix}.limitations must be a list")
                else:
                    for limit_index, limitation in enumerate(entry["limitations"]):
                        if not isinstance(limitation, str) or limitation not in LIMITATIONS:
                            errors.append(f"invalid limitation at {prefix}.limitations[{limit_index}]")
                        else:
                            limitations.append(limitation)
            if isinstance(dimension, str) and dimension in DIMENSIONS:
                if dimension in seen_dimensions:
                    errors.append(f"duplicate dimension: {dimension}")
                seen_dimensions.add(dimension)
            if isinstance(provenance, str) and provenance in PROVENANCES and isinstance(dimension, str) and dimension in DIMENSIONS:
                if len(limitations) > 4:
                    errors.append(f"too many limitations at {prefix}.limitations")
                if len(set(limitations)) != len(limitations):
                    errors.append(f"duplicate limitation at {prefix}.limitations")
                if limitations and provenance not in ("live_qualified", "synthetic_only"):
                    errors.append(f"limitation requires demonstrated provenance at {prefix}")
                parsed_dimensions.append(
                    {
                        "dimension": dimension,
                        "provenance": provenance,
                        "limitations": limitations,
                    }
                )

    if not errors:
        if not valid_plugin_id(raw["plugin_id"]):
            errors.append("invalid plugin_id")
        if not valid_display_name(raw["display_name"]):
            errors.append("invalid display_name")
        if raw["origin"] not in ORIGINS:
            errors.append("invalid origin")
    if errors:
        fail(sorted(set(errors), key=errors.index))

    return {
        "plugin_id": raw["plugin_id"],
        "display_name": raw["display_name"],
        "origin": raw["origin"],
        "dimensions": parsed_dimensions,
    }


def parse_rust_descriptor(path: Path) -> dict:
    source = path.read_text(encoding="utf-8")
    clean = "\n".join(line.split("//", 1)[0] for line in source.splitlines())
    match = re.search(
        r'ProviderCapabilityDescriptor::new\(\s*"([^"]+)"\s*,\s*"([^"]+)"\s*,\s*ProviderOrigin::(\w+)\s*,?\s*\)',
        clean,
        re.S,
    )
    if not match:
        fail([f"cannot parse descriptor constructor in {path.relative_to(ROOT)}"])
    plugin_id, display_name, origin_name = match.groups()
    if origin_name not in RUST_ORIGINS:
        fail([f"unknown descriptor origin in {path.relative_to(ROOT)}"])
    dimension_matches = list(
        re.finditer(
            r"\.with_(limited_)?dimension\(\s*Dimension::(\w+)\s*,\s*Provenance::(\w+)\s*(?:,\s*\[(.*?)\])?\s*,?\s*\)",
            clean,
            re.S,
        )
    )
    call_count = len(re.findall(r"\.with_(?:limited_)?dimension\(", clean))
    if len(dimension_matches) != call_count:
        fail([f"unparsed dimension call in {path.relative_to(ROOT)}"])
    dimensions = []
    for item in dimension_matches:
        is_limited, dimension_name, provenance_name, limitations_source = item.groups()
        if dimension_name not in RUST_DIMENSIONS:
            fail([f"unknown dimension {dimension_name} in {path.relative_to(ROOT)}"])
        if provenance_name not in RUST_PROVENANCES:
            fail([f"unknown provenance {provenance_name} in {path.relative_to(ROOT)}"])
        limitations = []
        if limitations_source is not None:
            names = re.findall(r"Limitation::(\w+)", limitations_source)
            if len(names) != len(re.findall(r"Limitation::", limitations_source)):
                fail([f"unparsed limitation in {path.relative_to(ROOT)}"])
            for name in names:
                if name not in RUST_LIMITATIONS:
                    fail([f"unknown limitation {name} in {path.relative_to(ROOT)}"])
                limitations.append(RUST_LIMITATIONS[name])
        if is_limited and not limitations:
            fail([f"limited dimension without limitation in {path.relative_to(ROOT)}"])
        dimensions.append(
            {
                "dimension": RUST_DIMENSIONS[dimension_name],
                "provenance": RUST_PROVENANCES[provenance_name],
                "limitations": limitations,
            }
        )
    return validate_descriptor_raw(
        {
            "plugin_id": plugin_id,
            "display_name": display_name,
            "origin": RUST_ORIGINS[origin_name],
            "dimensions": dimensions,
        }
    )


def parse_tracing_setup(path: Path) -> dict:
    source = path.read_text(encoding="utf-8")
    clean = "\n".join(line.split("//", 1)[0] for line in source.splitlines())

    def string_field(name: str) -> str:
        match = re.search(rf'\b{name}:\s*"([^"]*)"', clean)
        if not match:
            fail([f"missing tracing setup field {name} in {path.relative_to(ROOT)}"])
        return match.group(1)

    edit_match = re.search(r"\bedit:\s*(Some\([^)]*\)|None)", clean)
    if not edit_match:
        fail([f"missing tracing setup edit field in {path.relative_to(ROOT)}"])
    detection_match = re.search(r"\bdetection_files:\s*&\[(.*?)\]", clean, re.S)
    detection_files = (
        re.findall(r'"([^"]*)"', detection_match.group(1)) if detection_match else []
    )
    return {
        "name": string_field("name"),
        "executable": string_field("executable"),
        "root_env": string_field("root_env"),
        "default_root": string_field("default_root"),
        "detection_files": detection_files,
        "setting": string_field("setting"),
        "qualified_version": string_field("qualified_version"),
        "has_edit": edit_match.group(1) != "None",
        "unavailable": string_field("unavailable"),
        "source": clean,
    }


def load_harnesses() -> list[dict]:
    harnesses = []
    paths = sorted(HARNESS_ROOT.glob("*/src/capability.rs"))
    if not paths:
        fail(["no bundled capability descriptors found"])
    for path in paths:
        tracing_path = path.parent / "tracing_setup.rs"
        if not tracing_path.is_file():
            fail([f"missing tracing setup descriptor for {path.parent.parent.name}"])
        descriptor = parse_rust_descriptor(path)
        tracing = parse_tracing_setup(tracing_path)
        if tracing["name"] != descriptor["display_name"]:
            fail(
                [
                    f"tracing setup name mismatch for {descriptor['plugin_id']}: "
                    f"{tracing['name']!r} != {descriptor['display_name']!r}"
                ]
            )
        harnesses.append(
            {
                "dir": path.parent.parent.name,
                "descriptor": descriptor,
                "tracing": tracing,
            }
        )
    harnesses.sort(key=lambda item: item["descriptor"]["plugin_id"])
    names = [item["descriptor"]["display_name"] for item in harnesses]
    missing = [name for name in EXPECTED_RUNTIMES if name not in names]
    if missing:
        fail([f"missing registered runtimes: {', '.join(missing)}"])
    return harnesses


def load_configured_descriptor() -> dict:
    try:
        raw = json.loads(CAPABILITY_FIXTURE.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        fail([f"cannot read registered configured provider fixture: {type(error).__name__}"])
    descriptor = validate_descriptor_raw(raw)
    if descriptor["origin"] != "configured":
        fail(["registered configured fixture must have origin configured"])
    if descriptor["plugin_id"].startswith("example.rust-"):
        fail(["registered configured fixture must not borrow a bundled plugin id"])
    return descriptor


def validate_native_fixture(raw) -> str:
    errors = []
    if not isinstance(raw, dict):
        fail(["native fixture must be an object"])
    for key in ("fixture_kind", "schema_target", "rows"):
        if key not in raw:
            errors.append(f"missing required field: {key}")
    rows = raw.get("rows")
    version = None
    if "rows" in raw and not isinstance(rows, dict):
        errors.append("rows must be an object")
    elif isinstance(rows, dict):
        sessions = rows.get("session_v2")
        if "session_v2" not in rows:
            errors.append("missing required field: rows.session_v2")
        elif not isinstance(sessions, list):
            errors.append("rows.session_v2 must be a list")
        elif not sessions:
            errors.append("rows.session_v2 must not be empty")
        else:
            first = sessions[0]
            if not isinstance(first, dict):
                errors.append("rows.session_v2[0] must be an object")
            elif "version" not in first:
                errors.append("missing required field: rows.session_v2[0].version")
            elif not isinstance(first["version"], str):
                errors.append("rows.session_v2[0].version must be a string")
            else:
                version = first["version"]
    if errors:
        fail(errors)
    return version


def load_native_opencode_fixture() -> dict:
    try:
        raw = json.loads(NATIVE_OPENCODE_FIXTURE.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        fail([f"cannot read OpenCode native fixture: {type(error).__name__}"])
    return {"raw": raw, "version": validate_native_fixture(raw)}


def workspace_version() -> str:
    match = re.search(r'^version\s*=\s*"([^"]+)"', CARGO_TOML.read_text(encoding="utf-8"), re.M)
    if not match:
        fail(["cannot read workspace version from Cargo.toml"])
    return match.group(1)


def expanded_dimensions(descriptor: dict) -> dict[str, dict]:
    by_dimension = {item["dimension"]: item for item in descriptor["dimensions"]}
    return {
        dimension: by_dimension.get(
            dimension,
            {"dimension": dimension, "provenance": "unknown", "limitations": []},
        )
        for dimension in DIMENSIONS
    }


def summarize_descriptors(descriptors: list[dict]) -> dict[str, int]:
    summary = {
        "providers": len(descriptors),
        "cells": 0,
        "live_qualified": 0,
        "synthetic_only": 0,
        "unsupported": 0,
        "unknown": 0,
    }
    for descriptor in descriptors:
        for assessment in expanded_dimensions(descriptor).values():
            summary["cells"] += 1
            summary[assessment["provenance"]] += 1
    return summary


def parse_er_matrix_summary(path: Path) -> dict:
    source = path.read_text(encoding="utf-8")
    match = re.search(
        r"\*\*Schema:\*\* `agenturm-capability-matrix/(\d+)` · \*\*Providers:\*\* (\d+) · "
        r"\*\*Cells:\*\* (\d+) · \*\*Live-qualified cells:\*\* (\d+)",
        source,
    )
    if not match:
        fail(["cannot parse pinned ER capability matrix summary"])
    schema, providers, cells, live = (int(value) for value in match.groups())
    counts = {}
    for key in ("live_qualified", "synthetic_only", "unsupported", "unknown"):
        label = PROVENANCE_LABELS[key]
        row = re.search(rf"\|\s*`{re.escape(label)}`\s*\|\s*(\d+)\s*\|", source)
        if not row:
            fail([f"cannot parse pinned ER capability summary row {label}"])
        counts[key] = int(row.group(1))
    if counts.get("live_qualified", 0) != live:
        fail(["pinned ER capability matrix live-qualified summary is inconsistent"])
    return {
        "schema": schema,
        "providers": providers,
        "cells": cells,
        "live_qualified": live,
        **counts,
    }


def live_record(identifier: str, category: str):
    record = LIVE_QUALIFICATIONS.get((identifier, category))
    if record is None:
        return None
    required = ("date", "result", "runtime_version", "runtime_binary", "basis")
    missing = [field for field in required if not record.get(field)]
    if missing:
        fail([f"incomplete live qualification record for {identifier}/{category}: {', '.join(missing)}"])
    if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", record.get("date", "")):
        fail([f"invalid live qualification date for {identifier}/{category}"])
    if record.get("result") not in ("supported", "partial", "unsupported", "unknown"):
        fail([f"invalid live qualification result for {identifier}/{category}"])
    return record


def derive_status(provenance: str, limitations: list[str], live) -> str:
    if live is not None:
        if provenance != "live_qualified":
            fail(["live qualification requires live_qualified provenance"])
        result = live["result"]
        if result == "supported" and limitations:
            return "partial"
        return result
    if provenance == "live_qualified":
        fail(["live_qualified provenance requires a dated live result record"])
    if provenance in ("unsupported", "setup-unavailable"):
        return "unsupported"
    return "unknown"


PROVENANCE_DISPLAY = {
    "live_qualified": "live-qualified",
    "synthetic_only": "synthetic-only",
    "unsupported": "unsupported",
    "unknown": "unknown",
    "tracing-setup-only": "tracing-setup-only",
    "setup-unavailable": "setup-unavailable",
    "not-in-descriptor": "not-in-descriptor",
    "receiver-contract": "receiver-contract",
    "boundary": "boundary",
    "no-release-record": "no-release-record",
}


def provenance_display(value: str) -> str:
    return PROVENANCE_DISPLAY.get(value, value)


def make_cell(
    provenance: str,
    limitations: list[str],
    *,
    extra_note: str = "",
    live=None,
) -> dict:
    status = derive_status(provenance, limitations, live)
    return {
        "status": status,
        "provenance": provenance,
        "limitations": list(limitations),
        "last_live": live["date"] if live else "never",
        "extra_note": extra_note,
    }


def mechanism_note(tracing: dict) -> str:
    source = tracing["source"]
    if "measured_extension" in source and "HookMetric::Count" in source:
        return "local server plugin; structural span and count measurement"
    if "measured_extension" in source and "HookMetric::Duration" in source:
        return "local extension; structural span and duration measurement"
    if "otlp-http" in source:
        return "native OTLP/HTTP trace and metrics exporters"
    if "CLAUDE_CODE_ENHANCED_TELEMETRY_BETA" in source:
        return "native beta tracing exporter"
    return "tracing setup descriptor"


def native_otlp_cell(identifier: str, tracing: dict, live=None) -> dict:
    qualified = tracing["qualified_version"].strip()
    if not tracing["has_edit"] or not qualified:
        note = tracing["unavailable"] or "Trace setup unavailable"
        return make_cell(
            "setup-unavailable",
            [],
            extra_note=note,
            live=live_record(identifier, "native_otlp"),
        )
    notes = [
        f"{mechanism_note(tracing)}; verified setup version {qualified} (not live qualification)",
        "other versions require qualification",
    ]
    limitations = []
    if "measured_extension" in tracing["source"]:
        limitations.append("structural spans/measurements only; no prompt text, arguments, or tool results")
    if "otlp-http" in tracing["source"]:
        limitations.append("short-lived sessions may exit before batched export arrives")
    return make_cell(
        "tracing-setup-only",
        limitations,
        extra_note="; ".join(notes),
        live=live_record(identifier, "native_otlp"),
    )


def build_model(
    harnesses: list[dict],
    configured: dict,
    opencode_version: str,
) -> dict:
    bundled_descriptors = [item["descriptor"] for item in harnesses]
    all_descriptors = bundled_descriptors + [configured]
    er_summary = summarize_descriptors(all_descriptors)
    bundled_summary = summarize_descriptors(bundled_descriptors)

    candidate_rows = []
    for item in harnesses:
        descriptor = item["descriptor"]
        tracing = item["tracing"]
        identifier = descriptor["plugin_id"]
        dims = expanded_dimensions(descriptor)
        cells = {}
        for key, _label, dimension, _description in CATEGORIES[:-1]:
            assessment = dims[dimension]
            extra = ""
            if descriptor["display_name"] == "Kiro" and key == "permissions":
                extra = "native permission capture unrun"
            cells[key] = make_cell(
                assessment["provenance"],
                assessment["limitations"],
                extra_note=extra,
                live=live_record(identifier, key),
            )
        cells["native_otlp"] = native_otlp_cell(identifier, tracing)
        candidate_rows.append(
            {
                "runtime": descriptor["display_name"],
                "provider_id": identifier,
                "origin": descriptor["origin"],
                "version": tracing["qualified_version"] or "unqualified",
                "version_source": (
                    "tracing setup descriptor and synthetic OpenCode fixture"
                    if descriptor["display_name"] == "OpenCode"
                    else "tracing setup descriptor"
                    if tracing["qualified_version"]
                    else "no qualified version recorded (read-only)"
                ),
                "binary": tracing["executable"],
                "discovery_root": f"{tracing['root_env']} / {tracing['default_root']}",
                "last_live": "never",
                "cells": cells,
            }
        )

    configured_dims = expanded_dimensions(configured)
    configured_cells = {}
    for key, _label, dimension, _description in CATEGORIES[:-1]:
        assessment = configured_dims[dimension]
        configured_cells[key] = make_cell(
            assessment["provenance"],
            assessment["limitations"],
            live=live_record(configured["plugin_id"], key),
        )
    configured_cells["native_otlp"] = make_cell(
        "not-in-descriptor",
        [],
        extra_note="no native tracing setup descriptor in registered configured fixture",
        live=live_record(configured["plugin_id"], "native_otlp"),
    )
    candidate_rows.append(
        {
            "runtime": configured["display_name"],
            "provider_id": configured["plugin_id"],
            "origin": configured["origin"],
            "version": "fixture (synthetic)",
            "version_source": "registered configured provider fixture",
            "binary": "n/a (fixture JSON)",
            "discovery_root": "fixture (no runtime root)",
            "last_live": "never",
            "cells": configured_cells,
        }
    )

    boundary_cells = {}
    for key, _label, _dimension, _description in CATEGORIES:
        if key == "native_otlp":
            boundary_cells[key] = make_cell(
                "receiver-contract",
                [],
                extra_note=(
                    "loopback OTLP/HTTP traces/logs/metrics (protobuf/JSON); "
                    "narrow structural span projection; payload/log capture separately permissioned"
                ),
                live=live_record("boundary.otlp-http", key),
            )
        else:
            boundary_cells[key] = make_cell(
                "boundary",
                [],
                extra_note="not a runtime provider descriptor",
                live=live_record("boundary.otlp-http", key),
            )
    candidate_rows.append(
        {
            "runtime": "OTLP boundary",
            "provider_id": "boundary.otlp-http",
            "origin": "boundary",
            "version": "any OTLP/HTTP",
            "version_source": "receiver contract and usage guide",
            "binary": "agenturm run / serve-traces",
            "discovery_root": "loopback OTLP/HTTP",
            "last_live": "never",
            "cells": boundary_cells,
        }
    )

    release_rows = []
    for row in candidate_rows:
        release_cells = {
            key: make_cell("no-release-record", [])
            for key, _label, _dimension, _description in CATEGORIES
        }
        release_rows.append({**row, "cells": release_cells})

    def status_counts(rows):
        counts = {"supported": 0, "partial": 0, "unsupported": 0, "unknown": 0}
        for row in rows:
            for cell in row["cells"].values():
                counts[cell["status"]] += 1
        return counts

    limitations_rows = []
    for descriptor in all_descriptors:
        for assessment in expanded_dimensions(descriptor).values():
            for limitation in assessment["limitations"]:
                limitations_rows.append(
                    {
                        "runtime": descriptor["display_name"],
                        "dimension": assessment["dimension"],
                        "dimension_label": DIMENSION_LABELS[assessment["dimension"]],
                        "limitation": limitation,
                        "label": LIMITATION_TEXTS[limitation][0],
                        "meaning": LIMITATION_TEXTS[limitation][1],
                    }
                )

    setup_notes = []
    for item in harnesses:
        descriptor = item["descriptor"]
        tracing = item["tracing"]
        cell = candidate_rows[
            [row["provider_id"] for row in candidate_rows].index(descriptor["plugin_id"])
        ]["cells"]["native_otlp"]
        setup_notes.append(
            {
                "runtime": descriptor["display_name"],
                "version": tracing["qualified_version"] or "unqualified",
                "binary": tracing["executable"],
                "status": cell["status"],
                "provenance": cell["provenance"],
                "note": cell["extra_note"] or tracing["unavailable"],
            }
        )
    setup_notes.append(
        {
            "runtime": configured["display_name"],
            "version": "fixture (synthetic)",
            "binary": "n/a (fixture JSON)",
            "status": configured_cells["native_otlp"]["status"],
            "provenance": configured_cells["native_otlp"]["provenance"],
            "note": configured_cells["native_otlp"]["extra_note"],
        }
    )
    setup_notes.append(
        {
            "runtime": "OTLP boundary",
            "version": "any OTLP/HTTP",
            "binary": "agenturm run / serve-traces",
            "status": boundary_cells["native_otlp"]["status"],
            "provenance": boundary_cells["native_otlp"]["provenance"],
            "note": boundary_cells["native_otlp"]["extra_note"],
        }
    )

    return {
        "report_date": REPORT_DATE,
        "candidate_rev": CANDIDATE_REV,
        "workspace_version": workspace_version(),
        "release_version": RELEASE_VERSION,
        "release_tag": RELEASE_TAG,
        "release_commit": RELEASE_COMMIT,
        "er_summary": er_summary,
        "bundled_summary": bundled_summary,
        "bundled_count": len(bundled_descriptors),
        "opencode_version_fixture": opencode_version,
        "categories": CATEGORIES,
        "candidate_rows": candidate_rows,
        "release_rows": release_rows,
        "candidate_counts": status_counts(candidate_rows),
        "release_counts": status_counts(release_rows),
        "limitations_rows": limitations_rows,
        "setup_notes": setup_notes,
        "drift_lines": [],
    }


def check_shape_rejection(label: str, raw: dict, expected_error: str):
    try:
        validate_descriptor_raw(raw)
    except DriftError as error:
        if expected_error not in error.errors:
            fail([f"{label} drift check expected {expected_error!r}, got {error.errors!r}"])
        return
    fail([f"{label} drift check accepted an invalid record shape"])


def run_drift_checks(model: dict, harnesses: list[dict], configured: dict, native_fixture: dict):
    lines = []
    fixture_raw = json.loads(CAPABILITY_FIXTURE.read_text(encoding="utf-8"))
    expanded = expanded_dimensions(configured)
    if len(expanded) != len(DIMENSIONS) or len(configured["dimensions"]) != 13:
        fail(["registered configured fixture did not expose all 13 dimensions"])
    lines.append(
        "drift-check: registered capability fixture valid: "
        f"{configured['plugin_id']} ({len(configured['dimensions'])} dimensions)"
    )

    runtime_names = ", ".join(item["descriptor"]["display_name"] for item in harnesses)
    lines.append(
        f"drift-check: registered runtimes present: {runtime_names} "
        f"({len(harnesses)} bundled) + configured fixture + OTLP boundary"
    )

    # Changed record shape: descriptor fixture dimensions mapping instead of list.
    changed = copy.deepcopy(fixture_raw)
    changed["dimensions"] = {"prompts": "synthetic_only"}
    check_shape_rejection("descriptor dimensions mapping", changed, "dimensions must be a list")
    lines.append(
        "drift-check: changed record shape rejected (descriptor dimensions mapping): "
        "dimensions must be a list"
    )

    changed = copy.deepcopy(fixture_raw)
    changed["raw_path"] = "PRIVATE_VALUE"
    check_shape_rejection("descriptor unknown field", changed, "unexpected field: raw_path")
    lines.append(
        "drift-check: changed record shape rejected (descriptor unknown field): "
        "unexpected field: raw_path"
    )

    # Changed native fixture record shape: session rows mapping instead of list.
    native_changed = copy.deepcopy(native_fixture["raw"])
    native_changed["rows"]["session_v2"] = {"id": "ses_shape_changed"}
    try:
        validate_native_fixture(native_changed)
    except DriftError as error:
        if "rows.session_v2 must be a list" not in error.errors:
            fail([f"native shape drift check unexpected result: {error.errors!r}"])
    else:
        fail(["native fixture shape drift check accepted a changed record shape"])
    lines.append(
        "drift-check: changed record shape rejected (native session_v2 mapping): "
        "rows.session_v2 must be a list"
    )

    # Missing fields in descriptor fixture.
    missing = copy.deepcopy(fixture_raw)
    del missing["dimensions"][0]["provenance"]
    check_shape_rejection(
        "descriptor missing provenance", missing, "missing required field: dimensions[0].provenance"
    )
    lines.append(
        "drift-check: missing required field rejected (descriptor): "
        "dimensions[0].provenance"
    )

    missing = copy.deepcopy(fixture_raw)
    del missing["display_name"]
    check_shape_rejection(
        "descriptor missing display_name", missing, "missing required field: display_name"
    )
    lines.append(
        "drift-check: missing required field rejected (descriptor): display_name"
    )

    # Missing field in native fixture record.
    native_missing = copy.deepcopy(native_fixture["raw"])
    del native_missing["rows"]["session_v2"][0]["version"]
    try:
        validate_native_fixture(native_missing)
    except DriftError as error:
        expected = "missing required field: rows.session_v2[0].version"
        if expected not in error.errors:
            fail([f"native missing-field drift check unexpected result: {error.errors!r}"])
    else:
        fail(["native fixture missing-field drift check accepted a missing field"])
    lines.append(
        "drift-check: missing required field rejected (native fixture): "
        "rows.session_v2[0].version"
    )

    # Omitted dimension (valid record) expands to explicit unknown, not green.
    omitted = copy.deepcopy(fixture_raw)
    omitted["dimensions"] = [
        item for item in omitted["dimensions"] if item.get("dimension") != "prompts"
    ]
    omitted_model = validate_descriptor_raw(omitted)
    prompt_cell = expanded_dimensions(omitted_model)["prompts"]
    if prompt_cell["provenance"] != "unknown":
        fail(["omitted dimension did not expand to unknown"])
    prompt_status = derive_status(prompt_cell["provenance"], prompt_cell["limitations"], None)
    if prompt_status != "unknown":
        fail(["omitted dimension did not stay unknown"])
    lines.append(
        "drift-check: omitted dimension remains unknown: prompts (provenance unknown, never live)"
    )

    no_dimensions = copy.deepcopy(fixture_raw)
    no_dimensions.pop("dimensions", None)
    no_dimensions_model = validate_descriptor_raw(no_dimensions)
    expanded_none = expanded_dimensions(no_dimensions_model)
    statuses = [
        derive_status(item["provenance"], item["limitations"], None)
        for item in expanded_none.values()
    ]
    if len(expanded_none) != 13 or any(status != "unknown" for status in statuses):
        fail(["omitted dimensions did not expand to 13 unknown cells"])
    lines.append(
        "drift-check: omitted dimensions expand to 13 explicit unknown cells (0 supported)"
    )

    # Pinned ER capability report parity.
    er = parse_er_matrix_summary(ER_MATRIX)
    computed = model["er_summary"]
    if (
        er["providers"] != computed["providers"]
        or er["cells"] != computed["cells"]
        or er["live_qualified"] != computed["live_qualified"]
        or er["synthetic_only"] != computed["synthetic_only"]
        or er["unsupported"] != computed["unsupported"]
        or er["unknown"] != computed["unknown"]
    ):
        fail(
            [
                "ER capability report drift: committed summary "
                f"{er!r} != computed {computed!r}"
            ]
        )
    lines.append(
        f"drift-check: ER capability summary matches committed matrix: "
        f"{computed['providers']} providers, {computed['cells']} cells, "
        f"{computed['live_qualified']} live-qualified, {computed['synthetic_only']} synthetic-only, "
        f"{computed['unsupported']} unsupported, {computed['unknown']} unknown"
    )
    bundled = model["bundled_summary"]
    lines.append(
        f"drift-check: bundled capability summary: {bundled['providers']} providers, "
        f"{bundled['cells']} cells, {bundled['live_qualified']} live-qualified"
    )

    # OpenCode synthetic fixture version parity.
    opencode_harness = next(
        item for item in harnesses if item["descriptor"]["display_name"] == "OpenCode"
    )
    if opencode_harness["tracing"]["qualified_version"] != native_fixture["version"]:
        fail(
            [
                "OpenCode synthetic version fixture drift: "
                f"{native_fixture['version']} != {opencode_harness['tracing']['qualified_version']}"
            ]
        )
    lines.append(
        "drift-check: OpenCode synthetic version fixture matches tracing setup: "
        f"{native_fixture['version']}"
    )

    # Kiro native permission capture remains unrun and unknown.
    kiro = next(item for item in harnesses if item["descriptor"]["display_name"] == "Kiro")
    kiro_approvals = expanded_dimensions(kiro["descriptor"])["approvals"]
    kiro_row = next(row for row in model["candidate_rows"] if row["runtime"] == "Kiro")
    if (
        kiro_approvals["provenance"] != "synthetic_only"
        or "requests-without-decision" not in kiro_approvals["limitations"]
        or kiro_row["cells"]["permissions"]["status"] != "unknown"
        or kiro_row["cells"]["permissions"]["last_live"] != "never"
    ):
        fail(["Kiro permissions are not unknown with unrun native capture"])
    lines.append(
        "drift-check: Kiro permissions remain unknown: synthetic-only, "
        "requests-without-decision, native permission capture unrun"
    )

    cand = model["candidate_counts"]
    lines.append(
        "drift-check: candidate 9-category matrix: "
        f"{len(model['candidate_rows'])} rows, {cand['supported']} supported, "
        f"{cand['partial']} partial, {cand['unsupported']} unsupported, "
        f"{cand['unknown']} unknown; last live never for all cells"
    )
    rel = model["release_counts"]
    lines.append(
        f"drift-check: release {RELEASE_VERSION} 9-category matrix: "
        f"{len(model['release_rows'])} rows, {rel['supported']} supported, "
        f"{rel['partial']} partial, {rel['unsupported']} unsupported, "
        f"{rel['unknown']} unknown; no release descriptor record, last live never"
    )
    return lines


def fmt_cell_text(cell: dict) -> str:
    text = (
        f"**{cell['status']}** (provenance {provenance_display(cell['provenance'])}; "
        f"last live {cell['last_live']})"
    )
    if cell["extra_note"]:
        text += f" — {cell['extra_note']}"
    if cell["limitations"]:
        text += f" [limitations: {', '.join(cell['limitations'])}]"
    return text


def render_markdown(model: dict, drift_lines: list[str]) -> str:
    er = model["er_summary"]
    lines = []
    add = lines.append
    add("# Agenturm runtime compatibility matrix: release vs candidate")
    add("")
    add(f"**Report date:** {model['report_date']}  ")
    add("**Schema:** `agenturm-decision-compatibility/1`  ")
    add(
        f"**Candidate:** `{model['candidate_rev']}` (workspace version "
        f"{model['workspace_version']}, unreleased evidence-review base)  "
    )
    add(
        f"**Release:** Rust `{model['release_version']}` (`{model['release_tag']}` @ "
        f"`{model['release_commit'][:8]}`)  "
    )
    add(
        f"**Pinned ER capability report:** {er['providers']} providers · {er['cells']} cells · "
        f"**{er['live_qualified']} live-qualified**  "
    )
    add("**Last live qualification:** `never` for every runtime, category and cell in this report.")
    add("")
    add(
        "**Scope and method:** This is an offline, metadata-only matrix generated from the bundled "
        "capability descriptors (`crates/plugins/harnesses/*/src/capability.rs`), their tracing setup "
        "descriptors (`tracing_setup.rs`), the registered configured-provider fixture "
        "(`crates/test-support/fixtures/capability_report/configured_provider.json`), and the "
        "synthetic OpenCode 2.2.5 native fixture. It does not probe installed runtimes, read native "
        "transcripts or operator configuration, run adapters, execute checks, or contact a network. "
        "Synthetic fixtures and descriptors are never live qualification. "
        "Kiro native permission capture remains unrun and no `PermissionDecision` is inferred."
    )
    add("")
    add("## Status rules and provenance")
    add("")
    add(
        "Status is derived from descriptor provenance, qualification date and the last recorded live "
        "result. The live-qualification ledger is empty at this pinned base, so every `last live` is "
        "`never`. Unqualified or untested cells stay `unknown`, never green."
    )
    add("")
    add("| Status | Derivation | Candidate cells | Release cells |")
    add("| --- | --- | ---: | ---: |")
    add(
        f"| `supported` | Explicit `live_qualified` provenance and dated live result, no limitations | "
        f"{model['candidate_counts']['supported']} | {model['release_counts']['supported']} |"
    )
    add(
        f"| `partial` | Explicit `live_qualified` provenance and dated live result with recorded limitations | "
        f"{model['candidate_counts']['partial']} | {model['release_counts']['partial']} |"
    )
    add(
        f"| `unsupported` | Registered descriptor (or tracing setup descriptor for native OTLP) explicitly "
        f"does not provide it | {model['candidate_counts']['unsupported']} | "
        f"{model['release_counts']['unsupported']} |"
    )
    add(
        f"| `unknown` | No recorded live result/date, including `synthetic-only`, unestablished, omitted or "
        f"untested; never promoted to supported | {model['candidate_counts']['unknown']} | "
        f"{model['release_counts']['unknown']} |"
    )
    add("")
    add("| Provenance | Meaning |")
    add("| --- | --- |")
    add("| `live-qualified` | Explicit live qualification recorded for this exact dimension; current cells: 0 |")
    add("| `synthetic-only` | Exercised only with synthetic fixtures or descriptors; not live qualification |")
    add("| `unsupported` | Registered descriptor explicitly does not provide this dimension |")
    add("| `unknown` | Not established by the registered descriptor |")
    add("| `tracing-setup-only` | Tracing setup descriptor present for a verified version; never a live qualification |")
    add("| `setup-unavailable` | Tracing setup descriptor explicitly unavailable (Kiro) |")
    add("| `not-in-descriptor` | No corresponding descriptor or setup field registered |")
    add("| `receiver-contract` / `boundary` | Documented generic local OTLP receiver boundary; not a runtime provider descriptor |")
    add("| `no-release-record` | Release tag predates the ER capability descriptors and has no recorded live result |")
    add("")
    add("## Release vs candidate")
    add("")
    add("| Comparison | Release 0.3.32 | Candidate 9d65937d |")
    add("| --- | --- | --- |")
    add(
        f"| Source tag / revision | `{model['release_tag']}` @ `{model['release_commit'][:8]}` | "
        f"`{model['candidate_rev']}` (workspace version {model['workspace_version']}) |"
    )
    add("| ER capability descriptors | Not present at release tag | 5 bundled + 1 configured fixture |")
    add(
        f"| ER descriptor cells | No release descriptor record | {er['cells']} cells; "
        f"{er['synthetic_only']} synthetic-only, {er['unsupported']} unsupported, "
        f"{er['unknown']} unknown, **0 live-qualified** |"
    )
    add(
        f"| 9-category matrix statuses | 0 supported, 0 partial, 0 unsupported, "
        f"{model['release_counts']['unknown']} unknown | {model['candidate_counts']['supported']} supported, "
        f"{model['candidate_counts']['partial']} partial, {model['candidate_counts']['unsupported']} unsupported, "
        f"{model['candidate_counts']['unknown']} unknown |"
    )
    add("| Kiro native permission capture | Unrun (`unknown`) | Unrun (`unknown`) |")
    add("| Last live qualification | `never` | `never` |")
    add("")
    add(
        "Candidate descriptors are not retroactively attributed to the release: every release cell "
        "stays `unknown` because the release tag has no capability descriptor record and no live "
        "qualification is recorded."
    )
    add("")
    add("## Runtime × version × binary")
    add("")
    add("| Runtime | Provider ID | Origin | Version | Runtime binary | Version source | Discovery root | Last live |")
    add("| --- | --- | --- | --- | --- | --- | --- | --- |")
    for row in model["candidate_rows"]:
        add(
            f"| {row['runtime']} | `{row['provider_id']}` | {row['origin']} | {row['version']} | "
            f"`{row['binary']}` | {row['version_source']} | `{row['discovery_root']}` | {row['last_live']} |"
        )
    add("")
    add(
        "Versions are the tracing setup descriptor's verified versions, not live reader qualifications; "
        "the native reader itself is version-unqualified. OpenCode's synthetic fixture confirms 2.2.5. "
        "Kiro has no qualified version and appears read-only."
    )
    add("")
    add("## Coverage category mapping")
    add("")
    add("| Category | ER dimension / source | Coverage meaning |")
    add("| --- | --- | --- |")
    for _key, label, dimension, description in model["categories"]:
        source = f"`{dimension}`" if dimension else "tracing setup descriptor + receiver contract"
        add(f"| {label} | {source} | {description} |")
    add("")
    add("## Candidate matrix (`9d65937d`)")
    add("")
    add(
        "Cell format: status (provenance; last live) with recorded limitations or notes. "
        "Every cell's last live date is `never`."
    )
    add("")
    add("| Runtime · version · binary | " + " | ".join(label for _k, label, _d, _desc in model["categories"]) + " |")
    add("| --- | " + " | ".join("---" for _ in model["categories"]) + " |")
    for row in model["candidate_rows"]:
        cells = " | ".join(
            fmt_cell_text(row["cells"][key]).replace("|", "\\|") for key, _l, _d, _desc in model["categories"]
        )
        add(
            f"| {row['runtime']} · {row['version']} · `{row['binary']}` | {cells} |"
        )
    add("")
    add("## Release matrix (`0.3.32`)")
    add("")
    add(
        "The `rust-v0.3.32` tag predates the ER capability descriptors. No release descriptor "
        "record or live qualification exists, so every category is `unknown` with provenance "
        "`no-release-record` and last live `never`."
    )
    add("")
    add("| Runtime · version · binary | " + " | ".join(label for _k, label, _d, _desc in model["categories"]) + " |")
    add("| --- | " + " | ".join("---" for _ in model["categories"]) + " |")
    for row in model["release_rows"]:
        cells = " | ".join(
            fmt_cell_text(row["cells"][key]).replace("|", "\\|") for key, _l, _d, _desc in model["categories"]
        )
        add(
            f"| {row['runtime']} · {row['version']} · `{row['binary']}` | {cells} |"
        )
    add("")
    add("## Recorded limitations and caveats")
    add("")
    add("| Runtime | Dimension | Limitation | Meaning |")
    add("| --- | --- | --- | --- |")
    for item in model["limitations_rows"]:
        add(
            f"| {item['runtime']} | {item['dimension_label']} | {item['label']} | {item['meaning']} |"
        )
    add("")
    add(
        "**Kiro native permission capture unrun:** synthetic replay establishes matched request "
        "closure and requests without decision only. No native allow-once, denial or retry "
        "transcript exists; Kiro permissions remain `unknown` and no `PermissionDecision` is inferred."
    )
    add("")
    add("| Runtime | Version | Binary | Native OTLP status | Provenance | Setup note |")
    add("| --- | --- | --- | --- | --- | --- |")
    for item in model["setup_notes"]:
        add(
            f"| {item['runtime']} | {item['version']} | `{item['binary']}` | {item['status']} | "
            f"{item['provenance']} | {item['note']} |"
        )
    add("")
    add("## Offline drift checks")
    add("")
    add(
        "The refresh script runs these checks offline against the registered configured fixture, "
        "the bundled descriptors, the synthetic OpenCode fixture and the committed ER matrix. "
        "Changed record shapes and missing required fields are rejected; omitted dimensions expand "
        "to explicit `unknown`, never green. `--check` also verifies that both committed documents "
        "match the regenerated output."
    )
    add("")
    add("```text")
    add("$ python3 -B scripts/usability/decision_compatibility.py --check")
    lines.extend(drift_lines)
    add("drift-check: committed decision-compatibility docs match generated markdown/html")
    add("```")
    add("")
    add("## Refresh and recording live results")
    add("")
    add("Run offline from the repository root (Python standard library only):")
    add("")
    add("```sh")
    add("python3 -B scripts/usability/decision_compatibility.py --write")
    add("python3 -B scripts/usability/decision_compatibility.py --check")
    add("```")
    add("")
    add(
        "The script's live-qualification ledger is empty, so zero cells are `supported` or `partial`. "
        "A live result must be recorded explicitly with runtime/version/binary, category, date, "
        "result and evidence basis; native results are recorded by the native qualification work. "
        "Until such a dated result is present, unqualified and untested cells remain `unknown`. "
        "Do not hand-edit the generated documents: refresh them from the descriptors and fixtures."
    )
    add("")
    add("## Boundaries and related documents")
    add("")
    add("- [Pinned ER provider capability matrix](2026-12-30-provider-capability-matrix.md)")
    add("- [ER-12 integration qualification](2026-12-30-evidence-review-integration-qualification.md)")
    add("- [Evidence review operator guide](../usability/evidence-review-operator-guide.md)")
    add("- [Usage guide](../usage.md)")
    add("- [Kiro permission qualification](../rfcs/local-agent-observability-qualification.md)")
    add("")
    add(
        "This report makes no live support claim: it is metadata-only, zero cells are live-qualified, "
        "the release has no descriptor record here, Kiro native permission capture is unrun, generic "
        "OTLP is a narrow structural receiver contract rather than full payload semantics, and no "
        "human, native macOS or productivity claim is made. Synthetic-only materials are never "
        "promoted to live support."
    )
    add("")
    return "\n".join(lines)


def esc(value) -> str:
    return html.escape(str(value), quote=True)


def html_cell(cell: dict) -> str:
    status = cell["status"]
    meta = [f"provenance {provenance_display(cell['provenance'])}", f"last live {cell['last_live']}"]
    notes = []
    if cell["extra_note"]:
        notes.append(cell["extra_note"])
    if cell["limitations"]:
        notes.append("limitations: " + ", ".join(cell["limitations"]))
    title = "; ".join(meta + notes)
    note_html = ""
    if notes:
        note_html = f'<span class="note">{esc("; ".join(notes))}</span>'
    return (
        f"<td class=\"cell\" title=\"{esc(title)}\">"
        f'<span class="status status-{esc(status)}">{esc(status)}</span>'
        f'<span class="meta">{esc(" · ".join(meta))}</span>'
        f"{note_html}</td>"
    )


def html_table(headers: list[str], rows: list[list[str]], *, caption: str = "") -> str:
    caption_html = f"<caption>{esc(caption)}</caption>" if caption else ""
    head = "".join(f'<th scope="col">{esc(header)}</th>' for header in headers)
    body = []
    for row in rows:
        body.append("<tr>" + "".join(row) + "</tr>")
    return (
        f'<div class="table-wrap" tabindex="0" role="region" aria-label="{esc(caption or "Scrollable table")}">'
        f"<table>{caption_html}<thead><tr>{head}</tr></thead><tbody>"
        + "\n".join(body)
        + "</tbody></table></div>"
    )


def render_html(model: dict, drift_lines: list[str]) -> str:
    er = model["er_summary"]
    parts = []
    add = parts.append
    add(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n"
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n"
        "<title>Agenturm runtime compatibility matrix: release vs candidate</title>\n"
        "<style>\n"
        ":root{color-scheme:light dark;--bg:#fff;--fg:#18242c;--muted:#4f6170;--line:#b8c6ce;"
        "--panel:#f1f5f7;--accent:#075891;--unknown-bg:#edf2f5;--unknown-fg:#25343e;"
        "--unsupported-bg:#f7ebe6;--unsupported-fg:#6d2c17;--supported-bg:#e5f3ea;"
        "--supported-fg:#1b5130;--partial-bg:#f4efdf;--partial-fg:#5b4714}\n"
        "@media(prefers-color-scheme:dark){:root{--bg:#111a21;--fg:#e7eff4;--muted:#a9bac5;"
        "--line:#42535f;--panel:#19262f;--accent:#8fd3ff;--unknown-bg:#20313c;--unknown-fg:#d6e4ec;"
        "--unsupported-bg:#3a2620;--unsupported-fg:#f3c9b8;--supported-bg:#1d3828;"
        "--supported-fg:#c2e8d0;--partial-bg:#3a3320;--partial-fg:#eedc9e}}\n"
        "*{box-sizing:border-box}html{scroll-behavior:smooth}"
        "body{margin:0;background:var(--bg);color:var(--fg);font:1rem/1.55 system-ui,-apple-system,"
        "\"Segoe UI\",sans-serif}main{max-width:82rem;margin:0 auto;padding:clamp(1rem,3vw,2.5rem)}"
        "h1,h2,h3{line-height:1.2}h2{margin-top:2.1rem;padding-top:.7rem;border-top:1px solid var(--line)}"
        "p,li{max-width:95ch}a{color:var(--accent)}code{font-family:ui-monospace,SFMono-Regular,Menlo,"
        "Consolas,monospace;background:var(--panel);padding:.08em .25em;border-radius:.25rem;"
        "overflow-wrap:anywhere}pre{background:var(--panel);border:1px solid var(--line);border-radius:.4rem;"
        "padding:.9rem 1rem;overflow-x:auto}pre code{background:none;padding:0}"
        ".table-wrap{overflow-x:auto;margin:1rem 0;border:1px solid var(--line);border-radius:.4rem;"
        "background:var(--bg)}table{border-collapse:collapse;width:100%;font-size:.92rem}"
        "caption{caption-side:top;text-align:left;padding:.55rem .6rem;color:var(--muted);font-weight:600}"
        "th,td{padding:.5rem .6rem;border-bottom:1px solid var(--line);text-align:left;vertical-align:top}"
        "th{background:var(--panel);white-space:nowrap}tbody tr:last-child td{border-bottom:0}"
        "td.cell{min-width:12rem}.status{display:inline-block;font-weight:650;border-radius:.25rem;"
        "padding:.04em .38em;border:1px solid var(--line);line-height:1.35}.status.unknown{background:var(--unknown-bg);"
        "color:var(--unknown-fg)}.status.unsupported{background:var(--unsupported-bg);color:var(--unsupported-fg)}"
        ".status.supported{background:var(--supported-bg);color:var(--supported-fg)}"
        ".status.partial{background:var(--partial-bg);color:var(--partial-fg)}"
        ".meta{display:block;margin-top:.25rem;color:var(--muted);font-size:.82rem}"
        ".note{display:block;margin-top:.2rem;color:var(--muted);font-size:.78rem}"
        "footer{margin-top:2.5rem;border-top:1px solid var(--line);padding-top:1rem;color:var(--muted)}"
        "@media(max-width:48rem){main{padding:.85rem}h1{font-size:1.65rem}h2{font-size:1.25rem}"
        "th,td{padding:.4rem}.table-wrap{border-radius:.25rem}}"
        "@media print{body{background:#fff;color:#000}.table-wrap{overflow:visible}}"
        "</style>\n</head>\n<body>\n<main>\n"
    )
    add("<h1>Agenturm runtime compatibility matrix: release vs candidate</h1>\n")
    add(
        f"<p><strong>Report date:</strong> {esc(model['report_date'])}<br>"
        f"<strong>Schema:</strong> <code>agenturm-decision-compatibility/1</code><br>"
        f"<strong>Candidate:</strong> <code>{esc(model['candidate_rev'])}</code> "
        f"(workspace version {esc(model['workspace_version'])}, unreleased evidence-review base)<br>"
        f"<strong>Release:</strong> Rust <code>{esc(model['release_version'])}</code> "
        f"(<code>{esc(model['release_tag'])}</code> @ <code>{esc(model['release_commit'][:8])}</code>)<br>"
        f"<strong>Pinned ER capability report:</strong> {er['providers']} providers · {er['cells']} cells · "
        f"<strong>{er['live_qualified']} live-qualified</strong><br>"
        f"<strong>Last live qualification:</strong> <code>never</code> for every runtime, category and cell "
        f"in this report.</p>"
    )
    add(
        "<p><strong>Scope and method:</strong> This is an offline, metadata-only matrix generated from the "
        "bundled capability descriptors (<code>crates/plugins/harnesses/*/src/capability.rs</code>), their "
        "tracing setup descriptors (<code>tracing_setup.rs</code>), the registered configured-provider "
        "fixture (<code>crates/test-support/fixtures/capability_report/configured_provider.json</code>), "
        "and the synthetic OpenCode 2.2.5 native fixture. It does not probe installed runtimes, read native "
        "transcripts or operator configuration, run adapters, execute checks, or contact a network. "
        "Synthetic fixtures and descriptors are never live qualification. Kiro native permission capture "
        "remains unrun and no <code>PermissionDecision</code> is inferred.</p>"
    )

    add('<h2 id="status-rules">Status rules and provenance</h2>\n')
    add(
        "<p>Status is derived from descriptor provenance, qualification date and the last recorded live "
        "result. The live-qualification ledger is empty at this pinned base, so every <code>last live</code> "
        "is <code>never</code>. Unqualified or untested cells stay <code>unknown</code>, never green.</p>"
    )
    status_rows = [
        [
            f"<td><code>{esc(status)}</code></td>",
            f"<td>{esc(meaning)}</td>",
            f"<td>{model['candidate_counts'][status]}</td>",
            f"<td>{model['release_counts'][status]}</td>",
        ]
        for status, meaning in (
            ("supported", "Explicit live_qualified provenance and dated live result, no limitations"),
            ("partial", "Explicit live_qualified provenance and dated live result with recorded limitations"),
            (
                "unsupported",
                "Registered descriptor (or tracing setup descriptor for native OTLP) explicitly does not provide it",
            ),
            (
                "unknown",
                "No recorded live result/date, including synthetic-only, unestablished, omitted or untested; never promoted to supported",
            ),
        )
    ]
    add(html_table(["Status", "Derivation", "Candidate cells", "Release cells"], status_rows, caption="Status derivation"))
    provenance_rows = [
        [f"<td><code>{esc(label)}</code></td>", f"<td>{esc(meaning)}</td>"]
        for label, meaning in (
            ("live-qualified", "Explicit live qualification recorded for this exact dimension; current cells: 0"),
            ("synthetic-only", "Exercised only with synthetic fixtures or descriptors; not live qualification"),
            ("unsupported", "Registered descriptor explicitly does not provide this dimension"),
            ("unknown", "Not established by the registered descriptor"),
            ("tracing-setup-only", "Tracing setup descriptor present for a verified version; never a live qualification"),
            ("setup-unavailable", "Tracing setup descriptor explicitly unavailable (Kiro)"),
            ("not-in-descriptor", "No corresponding descriptor or setup field registered"),
            ("receiver-contract / boundary", "Documented generic local OTLP receiver boundary; not a runtime provider descriptor"),
            ("no-release-record", "Release tag predates the ER capability descriptors and has no recorded live result"),
        )
    ]
    add(html_table(["Provenance", "Meaning"], provenance_rows, caption="Provenance vocabulary"))

    add('<h2 id="comparison">Release vs candidate</h2>\n')
    comparison_rows = [
        [
            f"<td>Source tag / revision</td>",
            f"<td><code>{esc(model['release_tag'])}</code> @ <code>{esc(model['release_commit'][:8])}</code></td>",
            f"<td><code>{esc(model['candidate_rev'])}</code> (workspace version {esc(model['workspace_version'])})</td>",
        ],
        [
            "<td>ER capability descriptors</td>",
            "<td>Not present at release tag</td>",
            "<td>5 bundled + 1 configured fixture</td>",
        ],
        [
            "<td>ER descriptor cells</td>",
            "<td>No release descriptor record</td>",
            f"<td>{er['cells']} cells; {er['synthetic_only']} synthetic-only, {er['unsupported']} unsupported, "
            f"{er['unknown']} unknown, <strong>0 live-qualified</strong></td>",
        ],
        [
            "<td>9-category matrix statuses</td>",
            f"<td>0 supported, 0 partial, 0 unsupported, {model['release_counts']['unknown']} unknown</td>",
            f"<td>{model['candidate_counts']['supported']} supported, {model['candidate_counts']['partial']} partial, "
            f"{model['candidate_counts']['unsupported']} unsupported, {model['candidate_counts']['unknown']} unknown</td>",
        ],
        ["<td>Kiro native permission capture</td>", "<td>Unrun (<code>unknown</code>)</td>", "<td>Unrun (<code>unknown</code>)</td>"],
        ["<td>Last live qualification</td>", "<td><code>never</code></td>", "<td><code>never</code></td>"],
    ]
    add(html_table(["Comparison", "Release 0.3.32", "Candidate 9d65937d"], comparison_rows))
    add(
        "<p>Candidate descriptors are not retroactively attributed to the release: every release cell "
        "stays <code>unknown</code> because the release tag has no capability descriptor record and no "
        "live qualification is recorded.</p>"
    )

    add('<h2 id="runtimes">Runtime × version × binary</h2>\n')
    runtime_rows = [
        [
            f"<td>{esc(row['runtime'])}</td>",
            f"<td><code>{esc(row['provider_id'])}</code></td>",
            f"<td>{esc(row['origin'])}</td>",
            f"<td>{esc(row['version'])}</td>",
            f"<td><code>{esc(row['binary'])}</code></td>",
            f"<td>{esc(row['version_source'])}</td>",
            f"<td><code>{esc(row['discovery_root'])}</code></td>",
            f"<td>{esc(row['last_live'])}</td>",
        ]
        for row in model["candidate_rows"]
    ]
    add(
        html_table(
            [
                "Runtime",
                "Provider ID",
                "Origin",
                "Version",
                "Runtime binary",
                "Version source",
                "Discovery root",
                "Last live",
            ],
            runtime_rows,
            caption="Runtime metadata (candidate; release uses the same runtime version and binary rows)",
        )
    )
    add(
        "<p>Versions are the tracing setup descriptor's verified versions, not live reader qualifications; "
        "the native reader itself is version-unqualified. OpenCode's synthetic fixture confirms 2.2.5. "
        "Kiro has no qualified version and appears read-only.</p>"
    )

    add('<h2 id="category-mapping">Coverage category mapping</h2>\n')
    mapping_rows = []
    for _key, label, dimension, description in model["categories"]:
        source = f"<code>{esc(dimension)}</code>" if dimension else "tracing setup descriptor + receiver contract"
        mapping_rows.append([f"<td>{esc(label)}</td>", f"<td>{source}</td>", f"<td>{esc(description)}</td>"])
    add(html_table(["Category", "ER dimension / source", "Coverage meaning"], mapping_rows))

    def matrix_table(rows, caption):
        headers = ["Runtime · version · binary"] + [label for _k, label, _d, _desc in model["categories"]]
        table_rows = []
        for row in rows:
            first = (
                f"<td><strong>{esc(row['runtime'])}</strong><br>"
                f"<span class=\"meta\">{esc(row['version'])} · <code>{esc(row['binary'])}</code></span></td>"
            )
            cells = [html_cell(row["cells"][key]) for key, _l, _d, _desc in model["categories"]]
            table_rows.append([first] + cells)
        return html_table(headers, table_rows, caption=caption)

    add('<h2 id="candidate-matrix">Candidate matrix (<code>9d65937d</code>)</h2>\n')
    add(
        "<p>Cell format: status, provenance, last live; recorded limitations or notes appear below. "
        "Every cell's last live date is <code>never</code>.</p>"
    )
    add(matrix_table(model["candidate_rows"], "Candidate 9d65937d runtime compatibility matrix"))

    add('<h2 id="release-matrix">Release matrix (<code>0.3.32</code>)</h2>\n')
    add(
        "<p>The <code>rust-v0.3.32</code> tag predates the ER capability descriptors. No release descriptor "
        "record or live qualification exists, so every category is <code>unknown</code> with provenance "
        "<code>no-release-record</code> and last live <code>never</code>.</p>"
    )
    add(matrix_table(model["release_rows"], "Release 0.3.32 runtime compatibility matrix"))

    add('<h2 id="limitations">Recorded limitations and caveats</h2>\n')
    limitation_rows = [
        [
            f"<td>{esc(item['runtime'])}</td>",
            f"<td>{esc(item['dimension_label'])}</td>",
            f"<td>{esc(item['label'])}</td>",
            f"<td>{esc(item['meaning'])}</td>",
        ]
        for item in model["limitations_rows"]
    ]
    add(html_table(["Runtime", "Dimension", "Limitation", "Meaning"], limitation_rows))
    add(
        "<p><strong>Kiro native permission capture unrun:</strong> synthetic replay establishes matched "
        "request closure and requests without decision only. No native allow-once, denial or retry "
        "transcript exists; Kiro permissions remain <code>unknown</code> and no "
        "<code>PermissionDecision</code> is inferred.</p>"
    )
    setup_rows = [
        [
            f"<td>{esc(item['runtime'])}</td>",
            f"<td>{esc(item['version'])}</td>",
            f"<td><code>{esc(item['binary'])}</code></td>",
            f"<td><span class=\"status status-{esc(item['status'])}\">{esc(item['status'])}</span></td>",
            f"<td><code>{esc(item['provenance'])}</code></td>",
            f"<td>{esc(item['note'])}</td>",
        ]
        for item in model["setup_notes"]
    ]
    add(html_table(["Runtime", "Version", "Binary", "Native OTLP status", "Provenance", "Setup note"], setup_rows))

    add('<h2 id="drift-checks">Offline drift checks</h2>\n')
    add(
        "<p>The refresh script runs these checks offline against the registered configured fixture, "
        "the bundled descriptors, the synthetic OpenCode fixture and the committed ER matrix. Changed "
        "record shapes and missing required fields are rejected; omitted dimensions expand to explicit "
        "<code>unknown</code>, never green. <code>--check</code> also verifies that both committed "
        "documents match the regenerated output.</p>"
    )
    drift_text = [
        "$ python3 -B scripts/usability/decision_compatibility.py --check",
        *drift_lines,
        "drift-check: committed decision-compatibility docs match generated markdown/html",
    ]
    add("<pre><code>" + esc("\n".join(drift_text)) + "</code></pre>\n")

    add('<h2 id="refresh">Refresh and recording live results</h2>\n')
    add("<p>Run offline from the repository root (Python standard library only):</p>")
    add(
        "<pre><code>python3 -B scripts/usability/decision_compatibility.py --write\n"
        "python3 -B scripts/usability/decision_compatibility.py --check</code></pre>"
    )
    add(
        "<p>The script's live-qualification ledger is empty, so zero cells are <code>supported</code> "
        "or <code>partial</code>. A live result must be recorded explicitly with runtime/version/binary, "
        "category, date, result and evidence basis; native results are recorded by the native "
        "qualification work. Until such a dated result is present, unqualified and untested cells remain "
        "<code>unknown</code>. Do not hand-edit the generated documents: refresh them from the "
        "descriptors and fixtures.</p>"
    )

    add('<h2 id="related">Boundaries and related documents</h2>\n')
    add(
        "<ul>"
        '<li><a href="2026-12-30-provider-capability-matrix.html">Pinned ER provider capability matrix</a> '
        '(<a href="2026-12-30-provider-capability-matrix.md">Markdown</a>)</li>'
        '<li><a href="2026-12-30-evidence-review-integration-qualification.html">ER-12 integration qualification</a></li>'
        '<li><a href="../usability/evidence-review-operator-guide.html">Evidence review operator guide</a></li>'
        '<li><a href="../usage.md">Usage guide</a></li>'
        '<li><a href="../rfcs/local-agent-observability-qualification.html">Kiro permission qualification</a></li>'
        "</ul>"
    )
    add(
        "<p>This report makes no live support claim: it is metadata-only, zero cells are live-qualified, "
        "the release has no descriptor record here, Kiro native permission capture is unrun, generic "
        "OTLP is a narrow structural receiver contract rather than full payload semantics, and no "
        "human, native macOS or productivity claim is made. Synthetic-only materials are never "
        "promoted to live support.</p>"
    )
    add(
        "</main>\n<footer>Generated offline from registered descriptors and fixtures by "
        "<code>scripts/usability/decision_compatibility.py</code>. "
        '<a href="decision-compatibility.md">Markdown source</a></footer>\n</body>\n</html>\n'
    )
    return "".join(parts)


def generate(model: dict, drift_lines: list[str]) -> tuple[str, str]:
    return (
        render_markdown(model, drift_lines),
        render_html(model, drift_lines),
    )


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--write", action="store_true", help="regenerate markdown and html documents")
    mode.add_argument("--check", action="store_true", help="verify drift gates and committed documents")
    args = parser.parse_args()
    check_mode = not args.write

    try:
        harnesses = load_harnesses()
        configured = load_configured_descriptor()
        native_fixture = load_native_opencode_fixture()
        model = build_model(harnesses, configured, native_fixture["version"])
        drift_lines = run_drift_checks(model, harnesses, configured, native_fixture)
        model["drift_lines"] = drift_lines
        markdown_text, html_text = generate(model, drift_lines)
        if check_mode:
            current_markdown = (
                OUTPUT_MARKDOWN.read_text(encoding="utf-8") if OUTPUT_MARKDOWN.exists() else ""
            )
            current_html = OUTPUT_HTML.read_text(encoding="utf-8") if OUTPUT_HTML.exists() else ""
            if current_markdown != markdown_text:
                fail(["committed decision-compatibility markdown drifted; run --write"])
            if current_html != html_text:
                fail(["committed decision-compatibility html drifted; run --write"])
            for line in drift_lines:
                print(line)
            print("drift-check: committed decision-compatibility docs match generated markdown/html")
            return 0
        OUTPUT_MARKDOWN.write_text(markdown_text, encoding="utf-8")
        OUTPUT_HTML.write_text(html_text, encoding="utf-8")
        for line in drift_lines:
            print(line)
        print(f"wrote {OUTPUT_MARKDOWN.relative_to(ROOT)} ({len(markdown_text.encode('utf-8'))} bytes)")
        print(f"wrote {OUTPUT_HTML.relative_to(ROOT)} ({len(html_text.encode('utf-8'))} bytes)")
        return 0
    except DriftError as error:
        for item in error.errors:
            print(f"drift-check failed: {item}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
