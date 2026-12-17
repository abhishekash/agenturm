"""Focused tests for A06 frozen-source and platform provenance qualification."""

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


def complete_provenance():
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


class ProvenanceTests(unittest.TestCase):
    def test_v2_a06_provenance(self):
        # Positive control: both distinct platform records, binary digests and
        # an explicit Darwin/arm64 proof qualify.
        provenance = complete_provenance()
        qualified = baseline.validate_provenance(
            provenance,
            expected_source_sha=SOURCE_SHA,
            expected_tree_sha=SOURCE_TREE,
        )
        self.assertTrue(qualified["qualified"], qualified)
        self.assertEqual(qualified["status"], "qualified")
        self.assertEqual(qualified["missing"], [])
        self.assertEqual(qualified["reasons"], [])
        self.assertTrue(qualified["native_apple_silicon"]["proven"])
        self.assertTrue(qualified["native_apple_silicon"]["distinct_from_linux"])
        self.assertEqual(
            set(qualified["platform_roles"]),
            {"linux-reference", "native-apple-silicon"},
        )
        self.assertEqual(
            baseline.platform_role_for("Linux", "x86_64"), "linux-reference"
        )
        self.assertEqual(
            baseline.platform_role_for("Darwin", "arm64"), "native-apple-silicon"
        )
        self.assertIsNone(baseline.platform_role_for("Linux", "arm64"))
        json.dumps(qualified, allow_nan=False)

        # Missing frozen source SHA fails qualification.
        missing_sha = copy.deepcopy(provenance)
        del missing_sha["source"]["sha"]
        result = baseline.validate_provenance(missing_sha)
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "pending")
        self.assertTrue(any("source SHA" in item for item in result["missing"]))

        wrong_sha = copy.deepcopy(provenance)
        wrong_sha["source"]["sha"] = "1" * 40
        result = baseline.validate_provenance(
            wrong_sha, expected_source_sha=SOURCE_SHA
        )
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "invalid")
        self.assertTrue(any("frozen integrated source" in item for item in result["reasons"]))

        missing_tree = copy.deepcopy(provenance)
        del missing_tree["source"]["tree"]
        result = baseline.validate_provenance(missing_tree)
        self.assertFalse(result["qualified"])
        self.assertTrue(any("tree" in item for item in result["missing"]))

        # Missing binary digest fails even when every other field is present.
        missing_digest = copy.deepcopy(provenance)
        del missing_digest["platforms"][0]["binaries"][0]["sha256"]
        result = baseline.validate_provenance(missing_digest)
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "pending")
        self.assertTrue(any(
            "binary digest for linux-reference:agenturm" in item
            for item in result["missing"]
        ))

        malformed_digest = copy.deepcopy(provenance)
        malformed_digest["platforms"][1]["binaries"][1]["sha256"] = "not-a-digest"
        result = baseline.validate_provenance(malformed_digest)
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "invalid")
        self.assertTrue(any("not a SHA-256" in item for item in result["reasons"]))

        no_binaries = copy.deepcopy(provenance)
        no_binaries["platforms"][0]["binaries"] = []
        result = baseline.validate_provenance(no_binaries)
        self.assertFalse(result["qualified"])
        self.assertTrue(any(
            "binary hashes for linux-reference" in item
            for item in result["missing"]
        ))

        # Missing native arm64 proof fails qualification honestly; Linux cannot
        # be relabeled as native Apple Silicon or supply a Darwin proof.
        missing_proof = copy.deepcopy(provenance)
        del missing_proof["native_apple_silicon_proof"]
        result = baseline.validate_provenance(missing_proof)
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "pending")
        self.assertTrue(any(
            "native Apple Silicon" in item and "proof" in item
            for item in result["missing"]
        ))
        self.assertFalse(result["native_apple_silicon"]["proven"])

        missing_mac_platform = copy.deepcopy(provenance)
        missing_mac_platform["platforms"] = [missing_mac_platform["platforms"][0]]
        result = baseline.validate_provenance(missing_mac_platform)
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "pending")
        self.assertTrue(any(
            "native Apple Silicon" in item
            for item in result["missing"]
        ))

        linux_labeled_mac = copy.deepcopy(provenance)
        linux_labeled_mac["platforms"][0]["role"] = "native-apple-silicon"
        result = baseline.validate_provenance(linux_labeled_mac)
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "invalid")
        self.assertTrue(any(
            "cannot be labeled native Apple Silicon" in item
            for item in result["reasons"]
        ))

        linux_as_mac_proof = copy.deepcopy(provenance)
        linux_as_mac_proof["native_apple_silicon_proof"]["os_system"] = "Linux"
        result = baseline.validate_provenance(linux_as_mac_proof)
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "invalid")
        self.assertTrue(any(
            "proof os_system must be Darwin" in item
            for item in result["reasons"]
        ))

        fabricate_arm64 = copy.deepcopy(provenance)
        fabricate_arm64["native_apple_silicon_proof"]["arch"] = "x86_64"
        result = baseline.validate_provenance(fabricate_arm64)
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "invalid")
        self.assertTrue(any(
            "proof arch must be arm64" in item
            for item in result["reasons"]
        ))

        # The stage handoff uses the same schema; a Linux-only local record is
        # pending until the native proof and release binary hashes arrive.
        linux_only = copy.deepcopy(provenance)
        linux_only["platforms"] = [linux_only["platforms"][0]]
        del linux_only["native_apple_silicon_proof"]
        result = baseline.validate_provenance(linux_only)
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "pending")
        json.dumps(result, allow_nan=False)


if __name__ == "__main__":
    unittest.main()
