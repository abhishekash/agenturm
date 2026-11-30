# Can a reviewer tell what the agent actually did?

**Verdict: not reliably across the cockpit.** A reviewer can now distinguish the two checkout runs in the roster and reconstruct a failed MCP call or a completed file operation without reading a UUID. The moment they follow a failure, pick a turn or inspect a trace, they are back to choosing between database keys. **Hold the ordinary-view usability gate open.** The evidence skill passed its scoped, bounded fixture checks. Neither result is a human participant score.

[62-state panel ledger: routes, evidence and retests](panel-ledger.html) · [Run the original ten-project test prompt](audit-prompt.html) · [Use the evidence skill](../../.agents/skills/agenturm-inspect/SKILL.html)

## What you can say about the screenshot

Here is a handoff a reviewer can defend from the candidate's 80×24 replay. The timestamps are **observed UTC on 2026-11-29**; workspace names come from the saved tasks, not from inferred Git branches.

| Task | What happened | What the evidence does not establish |
| --- | --- | --- |
| **Checkout review · 支払い — payments-web, Pi** | A file operation started at 17:46:25 and succeeded at 17:46:26. A shell check failed at 17:46:27; a later one passed at 17:46:28. At 17:46:29 another file operation started and a change record reported one target. | The native fixture really called `read` on a clipboard PNG. The public tool record retained **file**, not the exact verb or target. It doesn't describe the image. The later change is not a verified write, and neither the earlier passing check nor “completed” certifies it. **Next:** check the final edit before release (the saved brief’s next action). |
| **Checkout review · 支払い — payments-api, Claude Code** | At 17:46:16, the recorded MCP call `github / search_code` failed. The preceding entry was its start, not another user's search. | Server, tool, method and result are available. The query argument, failure cause and latency are not in this view. Do not attach this call to Pi even though the native session and call IDs collide. |

There are **two different clipboard tests**. One is the native tool argument above, which the public projection deliberately does not reveal. The other is a separate saved task whose *title* was literally `/tmp/pi-clipboard-bce737f5-19c9-4eb8-88b2-364d2bb58c31.png`. Showing **Clipboard image** there is a presentation fix, not recovery of the first tool’s target and not discovery of anybody’s intent. A useful title such as “Inspect the checkout screenshot” must have its own authorized source. Neither the original saved title nor the prompt is rewritten.

## Before and after

| Ordinary view | Baseline | Candidate | Still worth fixing |
| --- | --- | --- | --- |
| Roster and chooser | Both checkout tasks had clipped timestamp suffixes; the third task was a generated temp path. | Duplicate titles prefer a distinguishing provider to a timestamp. Generated clipboard/image/file titles get display labels without a file read. | Saved Tasks can still list both Checkout reviews with no differentiator. “Pi · Checkout review · 支払い · Pi” repeats the provider on several routes. |
| Tools, Operations and MCP | Compact rows spent space on latency without showing time; ordinary detail devoted its first page to source, session and operation IDs. | UTC, action and result fit at 60 columns. Enter shows the observed activity and missing target/arguments; **#** toggles exact references and Esc resets the choice. | Workspace-wide calls still need task context. MCP inventory calls two lifecycle records “2” page calls where the grouped Operations view counts one invocation. |
| Session Overview | “No file edits on this page” despite a change record; “total 0” with only input/output reported. | “1 file-change record · 1 reported target”; input 120, output 18, total **unreported**. Mixed coverage carries a reported-record denominator. | “Latest attributable progress” leads with an assistant message-role marker rather than the preceding change. The exact-turn review calls a reported target a “file edit.” |
| Metrics | `Unix 179…`, bare `17`, hash for the series, numeric snapshot as the navigation footer. | The two gauge points read **13 ms** and **17 ms**, 1 ms apart, with UTC dates. Footer distinguishes all authorized sources, a selected source and the selected series. | Scope remains all authorized metric sources from the session shortcut when no source filter was applied. That is now labeled, not magically session attribution. Histogram/exemplar usability needs its own fixture. |

**How big was the change?** The same script drove frozen baseline and candidate binaries. Each size visited 55 ordinary states, two intentionally exact receipts and five explicit source-reader states. Each run also visited ten empty-archive routes per size. The check is a pattern/known-error detector over the visible cells, not a rating of all text, unique defects or participants.

| Starting size | Flagged ordinary samples before | After | Sampled ordinary states |
| --- | ---: | ---: | ---: |
| 60×18 | 27 | 14 | 55 |
| 80×24 | 33 | 16 | 55 |
| 120×36 | 36 | 16 | 55 |
| **Total** | **96** | **46** | **165** |

At least one size flagged **36 distinct ordinary states before, 16 after**. The 16 still flagged are workspace Activity and its event inspector; Traces and its execution tree; Findings, its occurrence selector and evaluation selector; session Details and Activity; workspace Overview; session Usage and unlinked Traces; the turn chooser; investigation scope and results; and workflow incidents. The last shows a raw epoch rather than an identity. Wider screens exposed additional defects by opening an always-visible detail pane. A green 60-column capture can just mean the bad line is off-screen.

## Operator journeys and acceptance

- **Find who needs me.** On the populated archive, Home said “No open requests,” not “everything succeeded.” In the live story, Invoice rounding needed approval and Release notes › Changelog needed input. Updating a separate decision/outcome did not change the selected permission row. In the degraded story an unavailable collector did not erase old requests or manufacture an actionable native destination.
- **Recognize a target when it *is* recorded.** The independent configured-adapter story displayed “Capability · shell,” “Target · cargo test -p billing,” “Scope · once” and “Origin · User” on the pinned decision. It did **not** show execution succeeded there. The later outcome was a separate event; in the no-decision variant the cockpit did not manufacture user authorization. This is the pattern to extend to tools, not an invitation to expose arbitrary arguments.
- **Read a call without learning an ID.** From the roster, `3 → Enter` (two actions) reached the named failed MCP call. For the selected Pi task the tested path to the successful file completion was `Enter → Tab ×5 → down ×3 → Enter` (ten actions). The task-specific path is safer than a mixed list but too long for this common question. These are replayed routes, not optimal key counts or human timings.
- **Review the right scope.** Session Review has the failed and passed shell checks. Home’s exact-turn review says **no check recorded**, correctly: those check records carry no turn anchor. The OTLP source sharing that native session ID had an error span but no explicit link to the Pi session. The session Traces empty state was right; its UUID footer was not.
- **Read intentionally, hand off durably.** In the Pi reader, earlier/later toggled between two actual requests. Unavailable normalization did not replace the original. The saved task title plus *workspace* resolved the right anchor in a fresh CLI process; the saved next action was recoverable without copying the TUI. This did **not** prove saving and reopening a From/To draft or OS clipboard delivery.
- **Cross-check privacy.** A distinctive synthetic private string occupied tool arguments/results and a log body. It was absent from the sampled terminal cells and skill output. An exact receipt or # is permission to see metadata, not permission to fetch a payload. The workspace tests separately exercise grant and source-proof failures. No audit of all possible sensitive strings, real-user archives or all private-reader lifetimes is claimed.

## Ranked next changes

First fix the decisions that can send a reviewer to the wrong run or make them ship an unverified edit. Component names here assign implementation responsibility, not ownership to a person. Use typed, admitted observations; do not add provider switches in the host or UI.

| Rank · consequence | Owner and change | Done when |
| --- | --- | --- |
| **1 · Wrong run or wrong failure** | UI catalog labels + Activity, Findings, investigation, turn and saved-task selectors: resolve a task/project/provider label using the **exact owner and compatible history**. Lead with what happened and when; put provenance behind a named action. | With two same-title tasks and three sources sharing a session string, choose the failed search and the failed local check correctly at all sizes. No raw key is required; unknown/ambiguous stays explicit. Machine refs still select the original event/revision. |
| **2 · False release confidence** | App review/attention summaries: distinguish a target reported by a tool from a confirmed edit. Show time-ordered check and change facts across the explicitly selected scope. | For fail → pass → change request without a later check, answer “later change not validated here.” Never say it wrote the file, passed after the change, or had a turn-level check. Preserve the valid absence of a check in exact-turn review. |
| **3 · Cannot answer which tool, on what, for which task** | Session evidence + Operations UI; adapter/contract owners **only if adding new evidence**: attach a proven task label and offer an already authorized safe target classification where one exists. Elevate the last consequential call from Overview. | A reviewer can give task, observed UTC, exact tool **or class**, target **or why unavailable**, and result in one detail view. A sparse/new provider still works; no retrieval of command text or file paths just to make a label nicer. |
| **4 · Trace/evaluation dead ends** | Traces, Findings and evaluations: name a failed run by a safe recorded description/status/duration; keep graph structure, whether a link exists and current-vs-pinned evaluation scope. | Name the 17 ms error span and failed evaluation without a hash; follow only proven links. Missing span name becomes “unnamed span,” not a guessed service. Exact references remain reachable. |
| **5 · Misread costs, counts or time** | Metrics, Usage, MCP inventory, workspace Overview and Workflow: use human UTC/units and scoped denominators consistently. Distinguish operation records from invocations and unknown from zero. | Start/finish of one call cannot read as two independent calls. 120 input tokens with null total stays null; 17 ms does not become 17 s; an incident’s source-reported time does not render as epoch nanoseconds. |
| **6 · Empty screens and fragile handoffs** | Workbench, Host, prompt index and contextual help: state the subject, evidence availability and one valid next action. Disambiguate From/To before save. | Empty Host never says select another row; empty Decisions says no decisions; draft survives resize and can be reopened with the same owner/next action. Disabled or missing handoff is honest. |
| **7 · Unknown human and platform outcomes** | Release QA: run the consented task-based trial plus platform, remote/receiver, accessibility, and guarded-reader cases listed in the ledger. | Report paired human correctness/timeouts/wrong-run counts separately from PTY latency. Do not claim real Kiro permission semantics, contrast, mouse, macOS or remote parity from this Linux replay. |

If more target detail is needed, design a minimal public metadata contract (e.g. a known target *kind*), with opt-in, backward compatibility, admission validation and an independent configured plugin test. **Do not parse a saved prompt in the UI, join on title, display command arguments by default, or turn a local filename into a claim about its contents.**

## Agent evidence gate

The [agenturm-inspect skill](../../.agents/skills/agenturm-inspect/SKILL.html) has a no-dependency Python helper. It uses an explicit archive and public CLI, not SQLite internals, terminal scraping or a running assistant. The helper reads metadata; task-ledger commands are a separate, optional working-copy workflow because they open a writable sidecar.

| Challenge on the same fixture | Result |
| --- | --- |
| Select an owner with partial roster and duplicate keys | 5 sessions; one native session ID under **3** sources. Roster limit 1 reported more. Title + payments-web identified the Pi task; title alone did not. An empty archive returned no sessions. |
| Paginate without crossing a boundary | **21** Pi events via **6** pages at limit 4 reproduced the single pinned read exactly. Reusing its cursor with a different source, session, snapshot or backup file produced no evidence; an absent session produced an empty scoped result. |
| Recover reported tool facts | One Claude MCP start and failure for github/search_code; neither appeared in Pi evidence. The Pi file success had null exact tool/target. Event, revision, worker, turn and operation references remained available when reported. |
| Cross-check independent reads | The exact turn omitted the session-only checks. Scoped failure investigation reported two signals and exhausted its search scope. The OTLP source supplied the 13/17 ms points and a failed evaluation for its own trace. Host had no samples. The saved task supplied its next action. These reads have different scopes; they are not one atomic transaction. |

## Validation and performance

Tested on Linux x86-64, Rust **1.100.0**, Python **3.12.3**, pyte **0.8.2**, Agenturm **0.3.17**. Baseline tree: `a76d12d0` (the same tree as `a6c0e7df`); candidate: the Rust changes accompanying this report. Debug binary SHA-256 prefixes for this build: baseline `4fdf839add57`, candidate `97151ee5a5ca`. These identify build artifacts, not human-readable run labels.

- Formatting and workspace/all-target Clippy with warnings denied passed. Ordinary locked workspace tests: **1,173 passed, 0 failed, 10 opt-in tests ignored**. Ran the full and degraded attention PTY stories and the independent registered-adapter PTY story explicitly. The 20 repaired screen states and the skill checks have a separate CI regression mode, not an exemption from the broad red gate.
- A separate **release** PTY run used a fresh **one-million-observation** fixture. Twelve warm launches and arrivals per arm; 72 selection moves per arm. Busy writer: **43 batches, 688 unrelated rows in 6.881 s**. The table gives p95 milliseconds; not human reading speed, cold start or time in a real terminal emulator.

| Time to visible evidence (p95) | Idle | Busy | Target |
| --- | ---: | ---: | ---: |
| Selectable roster | 29.842 ms | 29.420 ms | 500 ms |
| Selectable Home | 50.719 ms | 52.044 ms | 500 ms |
| Move visible Home selection | 3.937 ms | 4.416 ms | 16 ms |
| Home Enter → selected request | 0.454 ms | 0.497 ms | 50 ms |
| Durable receipt → visible request | 202.235 ms | 206.838 ms | 2,000 ms |

A fast key redraw does not make a hash understandable. **No human participants were run.** Use the [existing five-developer trial](../rfcs/local-agent-observability-trial.md) for triage and permission comprehension. Add two blinded questions on equivalent A/B fixtures: “Which checkout run used code search and what happened?” and “Is there evidence the final change passed a check?” Record correctness, wrong-run selections, hints, time to answer and recovery after Back. Score “target not reported” as correct when that is all the evidence supports. Never use real private prompts to make the test more realistic.

## Reproduce

From the repository root on Linux with a Rust toolchain and Python 3.11+:

```sh
cargo build --locked --bin agenturm --bin agenturm-plugin-host \
  --bin agenturm-pi-harness --bin agenturm-claude-harness
scratch=$(mktemp -d)
python3 -m venv "$scratch/venv"
"$scratch/venv/bin/python" -m pip install pyte==0.8.2
bin="${CARGO_TARGET_DIR:-target}/debug"

# Broad UX gate: 0 clear, 1 reproducible findings, 2 incomplete replay.
PYTHONDONTWRITEBYTECODE=1 "$scratch/venv/bin/python" scripts/usability/audit.py \
  --bin-dir "$bin" --cells > "$scratch/candidate.json"

# Independent CI gate: fail on a repaired surface/skill regression;
# still enumerate and count the open findings.
PYTHONDONTWRITEBYTECODE=1 "$scratch/venv/bin/python" scripts/usability/audit.py \
  --bin-dir "$bin" --check-fixed
```

To compare, build the same four binaries from `a76d12d0` into a separate target directory and point the **candidate’s audit script** at that directory without `--check-fixed`. Each invocation creates its own temporary archive, configured adapters, synthetic task ledger, ephemeral loopback receiver and empty archive; the runner accepts **no operator database**. Exact dates, IDs derived from fixture bytes, and binary hashes may differ between runs. Keep the screen report if wanted, then remove the disposable venv/build/report files you created.

See [the CI workflow](../../.github/workflows/ci.yml) for the exact opt-in PTY story commands. To repeat the load test, set `AGENTURM_TEST_PYTHON` to the absolute venv Python and `AGENTURM_REFERENCE_HOME` to a new empty absolute directory under `/tmp` (not HOME), then run:

```sh
cargo test --release --locked -p agenturm-store seed_reference_cockpit_history -- --ignored --nocapture
cargo test --release --locked -p agenturm-app --test cockpit_reference \
  -- --ignored --exact reference_cockpit_under_ingest --nocapture
```

The [panel ledger](panel-ledger.html) names the unexercised paths and how to test them. To regenerate the audit, cockpit guides and skill in self-contained HTML from their Markdown sources, run `python3 scripts/usability/render_docs.py` with `markdown-it-py==3.0.0` installed.
