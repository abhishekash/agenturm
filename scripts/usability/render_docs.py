"""Regenerate the self-contained audit, cockpit, pilot and skill HTML. Requires markdown-it-py."""

import re
from html import escape
from pathlib import Path

from markdown_it import MarkdownIt

ROOT = Path(__file__).resolve().parents[2]
SOURCES = (
    "docs/usability/audit-prompt.md",
    "docs/usability/results.md",
    "docs/usability/panel-ledger.md",
    "docs/usability/session-names.md",
    "docs/usability/filters.md",
    "docs/usability/2026-12-26-cockpit-qa.md",
    "docs/usability/2026-12-26-cockpit-implementation-plan.md",
    "docs/usability/cockpit-human-review.md",
    "docs/usability/evidence-review-operator-guide.md",
    "docs/usability/evidence-review-operator-pilot.md",
    ".agents/skills/agenturm-inspect/SKILL.md",
)
CSS = """
:root{color-scheme:light dark;--paper:#fff;--ink:#19262f;--line:#b8c6ce;--link:#075891;--tint:#eff4f6}
@media(prefers-color-scheme:dark){:root{--paper:#121b23;--ink:#e4eef3;--line:#51616d;--link:#90d3ff;--tint:#1c2934}}
*{box-sizing:border-box}body{margin:0;background:var(--paper);color:var(--ink);font:1rem/1.55 system-ui,sans-serif}
main{margin:auto;max-width:82rem;padding:clamp(1rem,4vw,3rem)}p,li{max-width:88ch}a{color:var(--link)}
h1,h2,h3{line-height:1.2}h2{margin-top:2em;border-top:1px solid var(--line);padding-top:1em}
code{background:var(--tint);padding:.08em .22em;overflow-wrap:anywhere}pre,.scroll{overflow-x:auto}
pre{padding:1em;background:var(--tint)}pre code{padding:0}table{border-collapse:collapse;width:100%;min-width:40rem}
th,td{border-bottom:1px solid var(--line);text-align:left;vertical-align:top;padding:.55em}th{background:var(--tint)}
li+li{margin-top:.35em}footer{margin-top:2em}blockquote{border-left:.25em solid var(--link);margin-left:0;padding-left:1em}
@media(max-width:40rem){main{padding:.85em}th,td{padding:.4em}.scroll:focus{outline:2px solid var(--link)}}
"""


def render(path):
    source = path.read_text(encoding="utf-8")
    if source.startswith("---\n"):
        source = source.split("---\n", 2)[2]
    title = next(line[2:] for line in source.splitlines() if line.startswith("# "))
    body = MarkdownIt("commonmark", {"html": False}).enable("table").render(source)
    body = re.sub(
        r"<h2>([^<]+)</h2>",
        lambda m: f'<h2 id="{re.sub(r"[^a-z0-9]+", "-", m[1].lower()).strip("-")}">{m[1]}</h2>',
        body,
    )
    body = body.replace(
        "<table>", '<div class="scroll" tabindex="0" role="region" aria-label="Scrollable table"><table>'
    )
    body = body.replace("</table>", "</table></div>")
    path.with_suffix(".html").write_text(
        f'<!doctype html>\n<html lang="en"><head><meta charset="utf-8">'
        f'<meta name="viewport" content="width=device-width,initial-scale=1"><title>{escape(title)}</title>'
        f'<style>{CSS}</style></head><body><main>{body}<footer><a href="{path.name}">Markdown source</a>'
        f"</footer></main></body></html>\n",
        encoding="utf-8",
    )


if __name__ == "__main__":
    for document in SOURCES:
        render(ROOT / document)
