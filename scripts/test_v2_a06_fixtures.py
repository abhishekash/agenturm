"""Focused tests for A06 seven-family fixture qualification and frozen digests."""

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

REQUIRED_FAMILIES = (
    "tiny",
    "standard",
    "large",
    "tool-heavy",
    "telemetry-heavy",
    "payload-heavy",
    "long-id",
)


class FixtureTests(unittest.TestCase):
    def test_v2_a06_fixtures(self):
        # Positive control: all seven frozen full families with matching
        # digests/counts qualify together; no favorable subset is accepted.
        self.assertEqual(baseline.FAMILY_ORDER, REQUIRED_FAMILIES)
        reports = baseline.frozen_fixture_reports("full")
        self.assertEqual(len(reports), 7)
        self.assertEqual([item["family"] for item in reports], list(REQUIRED_FAMILIES))
        result = baseline.qualify_fixtures(reports, fixture_set="full")
        self.assertTrue(result["qualified"], result)
        self.assertEqual(result["status"], "qualified")
        self.assertTrue(result["all_seven_required"])
        self.assertEqual(result["passed_families"], list(REQUIRED_FAMILIES))
        self.assertEqual(result["missing_families"], [])
        json.dumps(result, allow_nan=False)

        # Exercise the real A01 expected projection for all seven bounded smoke
        # families, including the golden tiny-smoke logical digest from A01.
        exercised = baseline.exercise_all_fixtures("smoke")
        by_family = {item["family"]: item for item in exercised}
        self.assertEqual(set(by_family), set(baseline.SMOKE_FAMILY_ORDER))
        self.assertEqual(
            by_family["tiny-smoke"]["logical_sha256"],
            "4fba373a93ce8bdb43f57395079fede2fdd07e4e6301d53b0877c02b2ad9bc40",
        )
        self.assertEqual(
            by_family["tool-heavy-smoke"]["counts"]["tool_turns"], 266
        )
        self.assertEqual(
            (
                by_family["payload-heavy-smoke"]["counts"]["payload_items"],
                by_family["payload-heavy-smoke"]["counts"]["payload_rows"],
                by_family["payload-heavy-smoke"]["counts"]["payload_bytes"],
            ),
            (20, 40, 163840),
        )
        self.assertEqual(
            (
                by_family["long-id-smoke"]["coverage"]["long_event_id_bytes"],
                by_family["long-id-smoke"]["coverage"]["long_session_id_bytes"],
            ),
            (255, 511),
        )
        smoke_result = baseline.qualify_fixtures(exercised, fixture_set="smoke")
        self.assertTrue(smoke_result["qualified"], smoke_result)
        self.assertEqual(smoke_result["passed_families"], list(
            baseline.SMOKE_FAMILY_ORDER
        ))

        # Negative controls: missing family, wrong digest, wrong count,
        # duplicate family, and unexpected family each fail qualification.
        missing = [item for item in reports if item["family"] != "large"]
        result = baseline.qualify_fixtures(missing, fixture_set="full")
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "pending")
        self.assertIn("fixture family large", result["missing"])
        self.assertEqual(
            result["passed_families"],
            [name for name in REQUIRED_FAMILIES if name != "large"],
        )

        wrong_digest = copy.deepcopy(reports)
        wrong_digest[0]["logical_sha256"] = "0" * 64
        result = baseline.qualify_fixtures(wrong_digest, fixture_set="full")
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "invalid")
        self.assertTrue(any(
            "tiny logical digest does not match" in item
            for item in result["reasons"]
        ))

        short_digest = copy.deepcopy(reports)
        short_digest[1]["logical_sha256"] = "abc"
        result = baseline.qualify_fixtures(short_digest, fixture_set="full")
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "invalid")
        self.assertTrue(any(
            "standard logical digest is missing or malformed" in item
            for item in result["reasons"]
        ))

        wrong_count = copy.deepcopy(reports)
        wrong_count[1]["counts"]["observations"] = 19_999
        result = baseline.qualify_fixtures(wrong_count, fixture_set="full")
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "invalid")
        self.assertTrue(any(
            "standard counts do not match" in item
            for item in result["reasons"]
        ))

        boolean_count = copy.deepcopy(reports)
        boolean_count[0]["counts"]["corrections"] = False
        result = baseline.qualify_fixtures(boolean_count, fixture_set="full")
        self.assertFalse(result["qualified"])
        self.assertTrue(any(
            "tiny counts do not match" in item
            for item in result["reasons"]
        ))

        wrong_seed = copy.deepcopy(reports)
        wrong_seed[0]["seed"] = 35036
        result = baseline.qualify_fixtures(wrong_seed, fixture_set="full")
        self.assertFalse(result["qualified"])
        self.assertTrue(any(
            "tiny fixture seed does not match" in item
            for item in result["reasons"]
        ))

        duplicate = list(reports) + [copy.deepcopy(reports[0])]
        result = baseline.qualify_fixtures(duplicate, fixture_set="full")
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "invalid")
        self.assertTrue(any(
            "duplicate fixture family tiny" in item
            for item in result["reasons"]
        ))

        unexpected = list(reports) + [{
            "family": "favorable-only",
            "schema": baseline.FIXTURE_REPORT_SCHEMA,
            "seed": 35035,
            "mode": "usage",
            "logical_sha256": "0" * 64,
            "counts": {},
        }]
        result = baseline.qualify_fixtures(unexpected, fixture_set="full")
        self.assertFalse(result["qualified"])
        self.assertEqual(result["status"], "invalid")
        self.assertTrue(any(
            "unexpected fixture family" in item
            for item in result["reasons"]
        ))


if __name__ == "__main__":
    unittest.main()
