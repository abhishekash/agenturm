"""Checks that the H02 performance review is present, self-contained, and honest."""

from html.parser import HTMLParser
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parent.parent
MARKDOWN = ROOT / "docs" / "reviews" / "v2-performance.md"
HTML = ROOT / "docs" / "reviews" / "v2-performance.html"
VOID_TAGS = {
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link",
    "meta", "param", "source", "track", "wbr",
}


class _BalanceParser(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.stack = []
        self.errors = []

    def handle_starttag(self, tag, attrs):
        if tag.lower() not in VOID_TAGS:
            self.stack.append(tag.lower())

    def handle_startendtag(self, tag, attrs):
        return

    def handle_endtag(self, tag):
        tag = tag.lower()
        if tag in VOID_TAGS:
            return
        if not self.stack or self.stack[-1] != tag:
            self.errors.append(tag)
            return
        self.stack.pop()


class PerformanceDocumentTests(unittest.TestCase):
    def test_v2_h02_docs_record_gate_without_claiming_qualification(self):
        markdown = MARKDOWN.read_text(encoding="utf-8")
        html = HTML.read_text(encoding="utf-8")
        lower = re.sub(r"\s+", " ", html.lower())
        for term in (
            "gate defined; qualification not yet claimed",
            "attach or manufacture",
            "v2_h02_identity",
            "v2_h02_platform",
            "v2_h02_samples",
            "v2_h02_metrics",
            "v2_h02_storage",
            "v2_h02_recovery",
            "distinct executable SHA-256 digests",
            "same executable digest",
            "Linux report or environment placed under the macOS key fails",
            "12 warm launch samples",
            "200 post-warmup interactions",
            "60 seconds",
            "p50/p95/p99",
            "million-event roster refresh",
            "1000 ms",
            "1% of one CPU core",
            "at least one accepted and one rejected checkpoint",
            "peak RSS",
            "logical",
            "physical",
            "WAL",
            "maintenance stalls",
            "1, 7, 30, and 90 days",
            "SIGSTOP/SIGCONT proxy",
            "rejected checkpoint",
            "zero duplicates",
            "zero missed events",
            "seed is 35035",
            "20,000",
            "D-035",
            "agenturm-storage-v2-performance-evidence/1",
            "agenturm-storage-v2-performance-qualification/1",
            "PASS",
            "FAIL",
            "BLOCKED",
            "fallback-no-native-backend",
            "No native Linux plus Apple Silicon H02 evidence bundle is attached",
            "synthetic records only",
            "72 selection samples",
            "5-second default duration",
            "no sample count or threshold was lowered",
            "compact roster-refresh p95 regression",
            "C10/D08 storage savings",
            "git diff --check",
        ):
            self.assertIn(term.lower(), markdown.lower())
            self.assertIn(term.lower(), lower)

        self.assertTrue(lower.startswith("<!doctype html>"))
        for fragment in (
            'name="viewport"',
            "color-scheme",
            "prefers-color-scheme: dark",
            "max-width",
            "<style>",
        ):
            self.assertIn(fragment, lower)
        for forbidden in (
            "<script",
            "<link",
            "<img",
            "@import",
            "url(",
            'href="http',
            'src="http',
        ):
            self.assertNotIn(forbidden, lower)
        self.assertIsNone(re.search(r"\b(?:https?://|www\.)", lower))
        self.assertTrue(re.search(r"@media\s*\(\s*prefers-color-scheme:\s*dark\s*\)", lower))

        parser = _BalanceParser()
        parser.feed(html)
        parser.close()
        self.assertEqual(parser.errors, [])
        self.assertEqual(parser.stack, [])


if __name__ == "__main__":
    unittest.main()
