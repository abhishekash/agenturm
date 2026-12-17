"""Regression checks for the A06 self-contained baseline report artifacts."""

from html.parser import HTMLParser
import importlib.util
from pathlib import Path
import sys
import unittest

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parent.parent
MARKDOWN = ROOT / "docs" / "reviews" / "v2-baseline.md"
HTML = ROOT / "docs" / "reviews" / "v2-baseline.html"
SCRIPT = Path(__file__).with_name("storage_v2_baseline.py")
SPEC = importlib.util.spec_from_file_location("storage_v2_baseline_docs", SCRIPT)
baseline = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(baseline)

VOID_TAGS = {
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link",
    "meta", "param", "source", "track", "wbr",
}


class _BalanceParser(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.stack = []
        self.errors = []
        self.tags = set()

    def handle_starttag(self, tag, attrs):
        tag = tag.lower()
        self.tags.add(tag)
        if tag not in VOID_TAGS:
            self.stack.append(tag)

    def handle_startendtag(self, tag, attrs):
        self.tags.add(tag.lower())

    def handle_endtag(self, tag):
        tag = tag.lower()
        if tag in VOID_TAGS:
            return
        if not self.stack or self.stack[-1] != tag:
            self.errors.append((tag, list(self.stack)))
            return
        self.stack.pop()


class DocumentTests(unittest.TestCase):
    def test_v2_a06_reports_present_and_self_contained(self):
        markdown = MARKDOWN.read_text(encoding="utf-8")
        html = HTML.read_text(encoding="utf-8")
        lower = html.lower()

        required_terms = (
            baseline.FROZEN_BASE_SHA,
            baseline.FROZEN_BASE_TREE,
            baseline.RELEASE_ARTIFACT_SCHEMA,
            "A01", "A03", "A04", "A05",
            "pending", "orchestrator", "native Apple Silicon",
            "compact SQLite", "Zstd", "indexes", "WAL", "auxiliary", "replay",
            "seven", "approval", "not measured", "orchestrator-owned",
            "macos-qualification.txt", "release-metadata.json",
            "verifier_checks", "Darwin", "arm64",
            "agenturm-rust-linux-x86_64",
            "agenturm-rust-macos-aarch64-candidate",
            "agenturm-0.3.30-linux-x86_64.tar.gz",
            "agenturm-0.3.30-macos-aarch64.tar.gz",
            "https://github.com/abhishekash/agenturm/actions/runs/50138436489",
            "https://github.com/abhishekash/agenturm/actions/runs/50138436832",
            "https://github.com/abhishekash/agenturm/actions/runs/50138436832/job/candidate",
            "https://github.com/abhishekash/agenturm/actions/runs/50138436454",
            "https://github.com/abhishekash/agenturm/actions/runs/50138436454/job/154604177448",
            "6a21e0184bf1bd5d73e20f93b63261a4bea29312bc55241cff0e394f34bfc95d",
            "5a8551a4cbcff065dc891327e16ea89f3941b92d7e4cd1926ff03745e0c55efc",
            "1aa25f6b458d5280e09872f25caa321eb26b5d6e71d85f8b0e1ca9b9006d679b",
            "c95fbb61f7c2999e19e8d9e91eee9d299e618a5276a687cbf48d2a3884260d4f",
            "8c5d7a6b46e9a3107b13710cc773232167d988b7a8533b8bd8701f090176a20c",
            "7761b28ccab023484465ca1f282e6a536657c7f65f763b3254a3b14f43f59fca",
            "live-verified",
            baseline.BASELINE_CI_EVIDENCE_SCHEMA,
            baseline.CANDIDATE_QUALIFICATION_SCHEMA,
            "a03-baseline-parity",
            "a04-baseline-fault",
            "pending-candidate-qualification",
            "ready-for-orchestrator-approval",
            "50138436454",
            "f81a3c3e1d3c70f22c4d34802a0b16988647b665cfb92f999f6d4315a1495b1c",
            "C10",
            "D08",
        )
        for term in required_terms:
            self.assertIn(term, markdown)
            self.assertIn(term, html)
        for family in baseline.FAMILY_ORDER:
            self.assertIn(f"`{family}`", markdown)
            self.assertIn(f"<code>{family}</code>", html)
        for family, expectation in baseline.FULL_FIXTURES.items():
            self.assertIn(f"`{expectation['logical_sha256']}`", markdown)
            self.assertIn(expectation["logical_sha256"], html)
            formatted = f"{expectation['counts']['observations']:,}"
            self.assertIn(formatted, markdown)
            self.assertIn(formatted, html)
        for platform in ("linux", "macos"):
            for binary in baseline.FROZEN_RELEASE_ARTIFACT_EVIDENCE[platform]["binaries"]:
                self.assertIn(binary["sha256"], markdown)
                self.assertIn(binary["sha256"], html)
        for value in (
            "446,464", "344,064", "225,280", "22.9%", "49.5%", "265.207",
            "33", "live-verified", "eligible_for_approval: true",
            "approved: false", "pending-candidate-qualification",
            "blocks_design_approval: false", "blocks_production_acceptance: true",
        ):
            self.assertIn(value, markdown)
            self.assertIn(value, html)
        self.assertNotIn("267.207", html)
        self.assertNotIn("Can design approval be granted now? No.", markdown)
        self.assertNotIn("Can design approval be granted now? No.", html)
        self.assertNotIn("eligible_for_approval: false", markdown)
        self.assertNotIn("eligible_for_approval: false", html)

        self.assertTrue(lower.startswith("<!doctype html>"))
        self.assertIn('name="viewport"', lower)
        self.assertIn("color-scheme", lower)
        self.assertIn("prefers-color-scheme:dark", lower.replace(" ", ""))
        self.assertIn("max-width", lower)
        self.assertIn("<style>", lower)
        self.assertNotIn("<script", lower)
        self.assertNotIn("<link", lower)
        self.assertNotIn("<img", lower)
        self.assertNotIn("@import", lower)
        self.assertNotIn("url(", lower)
        self.assertNotIn('src="http', lower)
        self.assertNotIn("src='http", lower)
        self.assertNotIn('href="http', lower)
        self.assertNotIn("href='http", lower)

        parser = _BalanceParser()
        parser.feed(html)
        parser.close()
        self.assertEqual(parser.errors, [])
        self.assertEqual(parser.stack, [])
        self.assertTrue({"html", "head", "body", "main", "table"}.issubset(parser.tags))


if __name__ == "__main__":
    unittest.main()
