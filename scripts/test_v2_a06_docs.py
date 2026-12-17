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
            "A01", "A03", "A04", "A05",
            "pending", "orchestrator", "native Apple Silicon",
            "compact SQLite", "Zstd", "indexes", "WAL", "auxiliary", "replay",
            "seven", "approval",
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
        for value in ("446,464", "344,064", "225,280", "22.9%", "49.5%", "265.207"):
            self.assertIn(value, markdown)
            self.assertIn(value, html)
        self.assertNotIn("267.207", html)
        self.assertIn("not measured", markdown)
        self.assertIn("not measured", html)
        self.assertIn("orchestrator-owned", markdown)
        self.assertIn("orchestrator-owned", html)

        self.assertTrue(lower.startswith("<!doctype html>"))
        self.assertIn('name="viewport"', lower)
        self.assertIn("color-scheme", lower)
        self.assertIn("prefers-color-scheme:dark", lower.replace(" ", ""))
        self.assertIn("max-width", lower)
        self.assertIn("<style>", lower)
        self.assertNotIn("<script", lower)
        self.assertNotIn("http://", lower)
        self.assertNotIn("https://", lower)
        self.assertNotIn("<link", lower)
        self.assertNotIn("<img", lower)
        self.assertNotIn("@import", lower)
        self.assertNotIn("url(", lower)

        parser = _BalanceParser()
        parser.feed(html)
        parser.close()
        self.assertEqual(parser.errors, [])
        self.assertEqual(parser.stack, [])
        self.assertTrue({"html", "head", "body", "main", "table"}.issubset(parser.tags))


if __name__ == "__main__":
    unittest.main()
