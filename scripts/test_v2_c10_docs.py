"""Checks that the C10 review is present, self-contained, and honest."""

from html.parser import HTMLParser
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parent.parent
MARKDOWN = ROOT / "docs" / "reviews" / "v2-compact.md"
HTML = ROOT / "docs" / "reviews" / "v2-compact.html"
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


class CompactDocumentTests(unittest.TestCase):
    def test_v2_c10_docs_record_waiver_without_claiming_activation(self):
        markdown = MARKDOWN.read_text(encoding="utf-8")
        html = HTML.read_text(encoding="utf-8")
        lower = re.sub(r"\s+", " ", html.lower())
        for term in (
            "blocked",
            "not technically qualified",
            "owner decision",
            "qualification waiver",
            "not yet been activated",
            "A01",
            "A03",
            "A04",
            "standard",
            "tool-heavy",
            "unpruned",
            "WAL",
            "indexes",
            "auxiliary",
            "receipts",
            "replay",
            "strictly more than 40%",
            "schema 36",
            "Store::open",
            "TraceScopeTooLarge",
            "partial",
            "benchmark_million_observation_roster",
            "agenturm-storage-v2-compact-evidence/2",
            "independently hashed",
            "server-side SHA-256",
            "digest-bound",
            "compact-specific",
            "workflow_dispatch",
            "postcommit",
            "No fresh candidate-bound run",
            "orchestrator",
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
            "src=\"http",
        ):
            self.assertNotIn(forbidden, lower)
        self.assertIsNone(re.search(r"\b(?:https?://|www\.)", lower))

        parser = _BalanceParser()
        parser.feed(html)
        parser.close()
        self.assertEqual(parser.errors, [])
        self.assertEqual(parser.stack, [])


if __name__ == "__main__":
    unittest.main()
