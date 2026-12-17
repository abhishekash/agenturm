"""Regression checks for the A05 self-contained comparison report artifacts."""

from html.parser import HTMLParser
from pathlib import Path
import sys
import unittest

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parent.parent
MARKDOWN = ROOT / "docs" / "reviews" / "v2-engine-comparison.md"
HTML = ROOT / "docs" / "reviews" / "v2-engine-comparison.html"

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
    def test_v2_a05_reports_present_and_self_contained(self):
        markdown = MARKDOWN.read_text(encoding="utf-8")
        html = HTML.read_text(encoding="utf-8")
        lower = html.lower()

        for term in (
            "sqlite-current", "sqlite-compact", "sqlite-zstd-blocks",
            "redb", "duckdb-parquet", "Dolt", "standard-smoke",
        ):
            self.assertIn(term, markdown)
            self.assertIn(term, lower if term == term.lower() else html)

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
