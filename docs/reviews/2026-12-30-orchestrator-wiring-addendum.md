# Evidence review — local orchestrator wiring addendum

**Date:** 30 December 2026  
**Integration branch:** `evidence-review-orchestrator`  
**Initial base:** upstream `main` at `48925a7e`  
**Orchestrator:** `local-orchestrator` (OpenCode Go DeepSeek V4.1 Flash 1214, max thinking)

## What this addendum records

ER-12 (`06c8ccdc`) qualified the integrated lane modules and found all automated
local checks green, but correctly recorded two operator-facing gaps:

1. `agenturm_ui::evidence_inbox` was not reachable from the shared UI shell.
2. `agenturm_app::capture_diagnostics` had no shared CLI entrypoint.

This addendum records the local, orchestrator-owned wiring added after that
qualification. It does not replace ER-12's independent report, and no public
remote, PR, CI, publication, or Beads remote was touched.

## Wiring commits

- `09d006d4` — **ER-10 shared CLI entrypoint.** Adds
  `agenturm capture-diagnostics --db <path> [--json] [--limit <1..16384>]`.
  The command opens saved history read-only, projects bounded ER-03 capture
  quality from one page, includes the bundled ER-07 capability summary, and
  renders the metadata-only ER-10 report. It never starts collection, enables
  capture, creates or widens a content grant, or infers source-to-provider
  links. Default limit is 2048; maximum is 16384.
- `986af4cf` — **ER-09 opt-in UI route.** When `AGENTURM_EVIDENCE_INBOX=1`,
  entering the existing opt-in Home route requests `WorkspaceRequest::EvidenceInbox`.
  The app builds bounded per-session ER-02 work summaries and ER-03 capture
  coverage from saved history for at most 24 sessions × 500 observations, then
  reduces them into the ER-09 inbox. The shell renders the inbox, forwards
  queue/inspector keys (`j/k`, arrows, `PgUp/PgDn`, `f`, `0-4`, `#`, `Enter`,
  `Esc`), supports `R` reload, and returns to Agents on exit. Actions route to
  existing request detail, exact turn review, recorded-failures investigation,
  or the collection diagnostics view where those destinations exist. Default
  Agents behavior and the Home route with the variable unset are unchanged.
- `c1e552af` — clippy cleanup (`clone_on_copy`) in the inbox action path.
- `f6ff4150` — local merge of ER-13 (`2551c408`), the operator guide, matched
  human-review protocol extension, pilot runbook, and self-contained HTML.

## Validation after wiring

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --workspace --all-targets --locked --offline -- -D warnings`
  — passed.
- `cargo test --workspace --locked --offline` — **2682 passed, 0 failed,
  30 ignored.** This includes the new wiring tests:
  - `evidence_inbox_page::tests::opt_in_inbox_builds_bounded_queue_from_saved_history`
  - `workspace::inbox_route_tests::opt_in_inbox_renders_in_home_route_and_esc_returns_to_agents`
  - `workspace::inbox_route_tests::opt_in_inbox_keys_filter_and_request_reload_without_leaving_shell`
  - `tests::capture_diagnostics_cli_parses_bounded_saved_history_options`
  - `capture_diagnostics::tests::cli_report_reads_saved_history_and_never_claims_global_health`
- Real-cockpit PTY smoke with `AGENTURM_EVIDENCE_INBOX=1` on the synthetic
  configured-adapter archive: Home displayed the evidence review inbox with 10
  candidates, separated ready-for-review and collection-attention rows, showed
  task/runtime/reason/next action/human time without raw identifiers, opened
  the run detail inspector, and activated into the existing exact-turn review.
- `python3 -B scripts/usability/render_docs.py` reproduced the committed ER-13
  HTML with no diff.
- Existing ER-12 automated contract/qualification tests remained green in the
  full workspace run above. The ER-12 PTY matrix was re-run after wiring with the
  opt-in environment unset: **48 sessions passed** (8 stories × 3 sizes × 2 modes),
  exit 0, confirmation that default-mode behavior is unchanged.

## Honest limits after wiring

- **Verified live native return is not attached to this read-only inbox
  snapshot.** The inbox builds no live route lookup, so native-return states
  remain explicit unknown/unavailable and activation reports that no command
  was executed. Verified live return continues to use the existing Agents /
  request route path; the inbox does not guess or execute a resume command.
- **ER-10 source-to-provider links are not inferred.** The CLI includes the
  bundled capability qualification summary but leaves per-source provider links
  empty unless an explicit caller-owned mapping exists. The existing in-cockpit
  collection diagnostics overlay still shows its prior notice/backfill view;
  the full metadata-only ER-10 report is available through the new CLI.
- **ER-09 inbox is opt-in only.** The default Agents experience is unchanged;
  enabling `AGENTURM_EVIDENCE_INBOX=1` is required to route Home to the inbox.
- **Not run / not qualified:** human operator review and two-week pilot
  (`NOT RUN`), native macOS app/terminal/launchd/menu-bar/GUI gates, live
  provider installations/transcripts, live tmux/remote-broker qualification,
  CI/packaging/publication, and the 30 ignored Rust tests.
- The local Beads epic `agenturm-1jr` remains open pending human/native gates;
  all 13 implementation/qualification child tickets are closed locally.
- No evidence in this addendum asserts current-worktree correctness, release
  certification, or operator value.
