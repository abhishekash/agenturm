# Agenturm cockpit usability implementation plan

**Goal:** from a selected Agents row, open its recorded failure in at most two actions, identify the correct run, and tell whether an error cause is available. The [QA report](2026-12-26-cockpit-qa.md) describes the 12 findings and evidence. This plan covers the fixes; none are implemented by the report PR.

## Delivery order

| Slice | QA issues | Depends on | Owner and change | Independently testable result |
| --- | --- | --- | --- | --- |
| **A · Repro fixtures** | QA-01–07, QA-09 | — | **Release QA.** Extend the synthetic PTY stories in `scripts/usability/` and use the existing configured-adapter and retained-history test helpers. Keep each story runnable on its own. | On the current build, reproduce an open prompt with a missed roster failure, an empty newest Findings page with older matches, and a wrong first occurrence for an identical failure from another owner. Preserve assertions for exact identity and absent private canary. |
| **B · Selected-run shortcut** | QA-01 | A | **Cockpit UI.** Own the Agents inspector, `workspace.rs`, and `keymap.rs`. Rename `E Errors` to **Failed/interrupted runs**, preserve the shortcut and predicate, and put **Recorded failures** beside **Prompt history**. Reuse scoped failure investigation; open it and start the read in one action with the selected owner and snapshot pinned. Keep work-log Errors as a filter of loaded actions. | A completed session with a failed test and passing retry stays completed. Its recorded failure opens directly from the selected row even if it is absent from the roster facet. The menu and footer agree; Esc restores the same row, filters, and scroll. |
| **C · Bounded failure reads** | QA-02 | A | **Store + app reader.** Own `retained_history.rs`, Store projection/query paths and `investigate_cli/failures.rs`; integrate Findings via `load_workspace_history`. Reuse the pre-limit `WorkLog`/`Traces` pattern. Keep Findings-only diagnostics, requests and evaluation coverage distinct from failure search. Add explicit partial/exhausted states; do not make a new wire shape mandatory for existing readers. | A known failure behind 500+ newer non-failures is returned or the UI explicitly offers continued scanning. Pages have stable snapshot/scope and no duplicates or newly appended rows. A corrected failure does not resurface as current. Old/unsupported readers remain functional with honest coverage. |
| **D · Exact worker path** | QA-04 | A; interface coordinated with C | **Investigation app + UI.** Own worker-scope routing in `investigate_cli` and the investigation overlay. First deliver the smallest safe change: a turn chooser scoped to that worker if a worker-wide read is unavailable; use exact worker-across-turns reads only when supported by the reader. | Two workers reuse a turn ID. Selecting either never returns the sibling's failure; missing turns are explained, and Back restores the worker. No silent widening to the whole session or all sources. |
| **E · Readable, correct occurrence** | QA-03, QA-06, QA-09 | A | **Findings UI + app projection.** Own `findings.rs` on both sides and the investigation result rows. Reuse verified catalog labels and readable observed time; lead with task, runtime, result and safe action. Keep technical refs in the receipt. Select/filter the matching occurrence when an owner matches a group; show other owners only as an explicit action. Name records and invocations separately in Findings/MCP. | With three sources reusing a session ID and two same-title tasks, choose the intended failure at 60×18 and 80×24 without decoding a key. One call with start/finish records is not presented as two invocations; related signals are grouped only with proven common operation identity. |
| **F · Explain absent evidence and collection trouble** | QA-05, QA-08 | C and E | **App + cockpit UI.** Own the presentation of capture/reveal availability and collection notices. Explain metadata-only, unsupported, missing, denied, or unavailable states only when the reader can distinguish them; keep a truthful generic state otherwise. Split **Recorded findings** from **Collection diagnostics** and route each to the right details. | A fixture has a provider failure, a separate source-read error, and metadata-only capture. Both failures are visible in their own lanes; stale saved history is labeled, and no new capture grant or private text is exposed. |
| **G · Review chronology** | QA-07 | A | **Review app + UI.** Own `session_evidence` review transition/presentation and the review pane. Show checks and later reported changes in chronological order across the selected scope, preserving proof strength. | **Fail → pass → later change reported** says no later check in that scope. A reported target is not a verified write. Session-only evidence does not appear in exact-turn review. |
| **H · Scope, compact help, and recovery** | QA-10, QA-11, QA-12 | A; H's shared key/help edits land after B | **Cockpit UI + storage CLI.** Label all-source Metrics vs selected-session Traces, use readable times in ordinary views, word-wrap contextual help, replace empty actions, and disambiguate duplicate Saved Tasks. In `storage_cli.rs`, preserve the explicit database target in over-budget preview guidance. | At 80×24, find back/help without clipped words and identify evidence scope before acting. Empty Decisions offers add/back only. On two synthetic databases, every suggested preview uses the one queried; no production-history operation in tests. |

**Schedule:** land A first. Then run up to four isolated worktrees for B, C, E, and G. D can start once B frees the shared navigation files; F follows C/E. Start H's storage CLI work independently, then land its UI work after B. The integrator serializes shared `workspace.rs`, keymap, Findings/Investigation data contracts, and reader/wire changes. Each slice gets an independent review on its exact diff, a focused test command, and its own PR; integrate only after required checks pass. Use the operator-selected model for any delegated work.

## First shippable change: B

1. Replay A's Pi fixture on the base build: **P** opens the prompt, **E** says no matching failures, **7** shows the failed test. Verify the passing retry and completed lifecycle stay in place.
2. Rename the lifecycle facet, its empty state, and help together. Make **Recorded failures** an action on the current session, not a second meanings-of-Errors toggle. Use the existing investigation request; keep exact source, session, and snapshot. For a worker without a supported scope, expose the limitation and the exact turn route rather than issuing a failing or broader query.
3. Keep the bounded coverage wording until C lands. Opening the new action must not claim there are no retained failures just because the first page returned none.
4. Verify at 80×24 and 60×18 that keyboard and palette reach the same scope, one Escape returns to the original row, and a late response from A cannot appear under B after a selection change. No new capture settings, grants, or retention behavior.

## Retained read contract for C–F

- **Evidence:** keep lifecycle, tool/check/MCP, trace/log and collection signals distinct. An upstream provider that did not emit an error cannot be made complete by a UI change. New parser work requires a sanitized event from that runtime and belongs in its adapter.
- **Scope:** explicit all authorized sources, exact session, exact worker, or exact turn. Never join on native session ID alone or turn a missing worker scope into session scope. Keep source authorization and current read incarnation checks with their existing owners.
- **Page contract:** filter the appropriate admitted kinds before the result page limit when supported. Resolve corrections against the pinned snapshot before calling a failure current. Bind continuation to query, scope, snapshot and history identity; use the last examined key for a bounded scan fallback. Present returned count, whether more can be scanned, and whether scope is exhausted. No whole-history prefetch and no schema/index change without a measured blocker.
- **Compatibility:** validate explicit archive, local collector history and compatible/older broker reads. Ship the local route first if remote readers cannot support the richer query; keep their existing results and label limits. Test supported legacy/compact readers without activating an experimental storage format. If the typed contract changes, exercise a synthetic independent provider through ordinary registration.
- **Private evidence:** metadata-first. A prompt reader already working does not authorize log/command payloads. Existing proof, grants, revocation and stale-source checks remain the only reveal path.

## Acceptance before calling triage fixed

| Gate | Evidence to record |
| --- | --- |
| **Correctness** | Recovered tool failure, terminal provider failure, no capture, permission denied, delayed collector, and 500+ newer non-failures. Each has a distinct outcome. Late reads, expired cursors, and cross-source/worker controls fail closed. |
| **Usability** | At 60×18, 80×24, 120×30, and in monochrome, the selected-run path is at most two actions. The operator reads task, observed time, failure kind and availability before technical refs. Back restores selection and filters. Include resize and a real-PTY exit check. |
| **Human review** | Run the same tasks blind with a small group of reviewers: “Which run failed?”, “How do you know?”, and “Was the final change tested?” Record wrong-run choices, hints and time to evidence; do not use automation timings as human results. |
| **Integration** | Record binary/commit, fixture, counts, platform, focused tests and required CI in the report. Keep native macOS and remote gaps explicit where not run. Confirm guide/help/CLI terminology from the integrated build. No new release or tag without authorization. |

**Release gates:** B is independently useful and can ship with honest paging caveats. Consider failure triage fixed only after **B–F** and the corresponding acceptance cases pass. G/H can land independently. The older screenshot review and intermittent JSON/wrapping report stay separately tracked.

### Baseline checks for implementation PRs

```sh
cargo test --locked -p agenturm-ui --lib finding
cargo test --locked -p agenturm-app --test prompt_content failure
cargo build --locked --bin agenturm --bin agenturm-plugin-host \
  --bin agenturm-pi-harness --bin agenturm-claude-harness
uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/audit.py --bin-dir target/debug --cells
uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/filters.py --bin-dir target/debug
```

The broad audit exits **1** when it completes with open findings and **2** for an incomplete replay. Record the affected screen and assertion, not just its exit code. A adds targeted red/green assertions so improvement in one slice does not have to wait for every historical screen flag to clear.
