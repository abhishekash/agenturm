# Implementation plan for responsive cockpit navigation

**The main user test is simple.** Launch Agenturm, select a session, press `P`, read its latest local prompt, browse with `[` and `]`, and use Esc to go back. This must work while the collector is busy. Opening local prompt history is already grant-free in the Linux live cockpit. Preserve that behavior, including for sources whose private-content grant was previously revoked. Activating Prompts should open the reader directly. The reader stays open until the user navigates away. [Local prompt history](default-prompt-history.md)

Build on commit `3b8bea8`. Its release build opened a populated inspector in 9–11 ms on the small synthetic fixture. On the active 6.6-million-observation history, the first store read for 200 sessions still took 36.5 seconds. The first number measures a UI interaction and the second measures a database read. Track them separately. [Performance audit](cockpit-performance-audit.md)

## Proposed user-visible targets

| Action | Target on the reference Linux machine |
| --- | --- |
| Launch against a migrated, populated local history | First selectable roster within 500 ms at p95 on warm filesystem runs. Report cold start and one-time migration separately. |
| Move the selection, go back or switch to a prepared section | Key to visible change within 16 ms at p95, including while a refresh is running. |
| Press Enter or P on a selected session | Show the selected destination within 50 ms at p95. Show locally available prompt text within 150 ms at p95 on the reference fixture. Measure key-to-text separately from key-to-loading. |
| Browse prompts while a source read is slow | The latest key determines the selection. The reader shows which request is loading, clears the previous text on selection change, and remains navigable. |

These are engineering targets to test in release builds. They add no operator setup, confirmation, approval, reveal action or acknowledgement.

## 1. Capture the navigation baseline

Extend the existing storage fixtures and PTY tests with two workloads. Keep the 200-session, 20,000-observation fixture for quick iteration. Add a generated history with several million observations, skewed session sizes, timestamp ties and an active writer for qualification. Use a synthetic native transcript for the live Linux prompt test. An archive-only run exercises a different read path.

Record first selectable roster, key-to-visible-selection, Enter-to-ready, P-to-text, adjacent-prompt latency, and exit during a refresh. Split timings into queue wait, SQLite work, native source read, model construction and terminal output. Record counts and durations only. Run the same keys with an idle collector, a busy collector and an intentionally stalled background read. Keep fixture setup outside timed intervals. Use deterministic query-work and interaction assertions in ordinary CI. Report p50 and p95 from repeated release runs on the same machine.

## 2. Make foreground navigation independent of refresh

Start here for the quickest user-visible improvement. The existing workspace loader executes requests serially, so increasing queue priority alone cannot free a keypress behind a running query. Give background roster reads their own read-only connection and a single replaceable refresh request. Keep user commands on the foreground path and preserve the order of writes. Tag results with the view generation, session identity and snapshot so a late refresh cannot move the selection or reopen a closed view. Wire cancellation through blocking reads and release read transactions promptly on exit.

Route `P` and activation of Prompts directly to the latest request for the selected session. Remove the extra Enter if activating the inspector tab currently lands on an instruction screen. Start the prompt read immediately. Its existing source, event, revision and session checks run inside that read. Show a loading state only while the requested text is pending. If the source is unavailable, show the reason inline and allow immediate back or adjacent navigation. Keep the user's place in the roster when they return.

**Verify** by holding a background refresh open, pressing P, and reading the fixture prompt before releasing the refresh. Repeat with a previously revoked private-content grant. Press the bracket keys rapidly and Esc during a read. Assert the selected prompt text, focus, absence of approval or chooser screens, and rejection of late deliveries. Exercise the source-unavailable case too. [Workspace loader](../crates/applications/agenturm-ui/src/workspace.rs) · [Prompt navigator](../crates/applications/agenturm-ui/src/workspace/prompt.rs)

## 3. Remove the full-history scan from the latest roster

This is the highest-impact storage change and can proceed alongside foreground navigation. Add a derived summary row per source and session containing the latest observation timestamp, highest retained batch sequence and retained observation count. Index the catalog's descending timestamp, source and session order. Keep the existing indexed lifecycle and relationship lookups for the returned page initially.

- **Write path.** Update summaries in the same transaction as admission, using the rows actually inserted into retained history. Replays must be idempotent. Group updates by affected session within a batch. During pruning, identify affected sessions before deletion, recompute their retained summaries and remove empty sessions in the same transaction.
- **Upgrade.** Use the next storage schema version. Install the summary table, index and backfill state under the existing writer lease. Backfill in bounded, restartable batches ordered by session identifier. Recompute each batch from retained observations in a writer transaction and commit its progress with it. Apply live admissions throughout. Publish readiness only after the entire keyspace is covered. Keep the existing reader available during backfill and for older read-only archives. Opening saved history should require no migration command or setup screen.
- **Read path.** Resolve the snapshot and summary readiness in the same read transaction. Use the summary for a current snapshot. Apply source restrictions and cursor predicates before the page limit. Keep the aggregate for older pinned snapshots. Preserve ordering, continuation cursors, review versions and source scoping.

**Verify** complete page equality against the existing aggregate across interrupted upgrades, concurrent admissions, corrections, timestamp ties, restricted sources, older cursors and pruning. Inspect SQLite statement counters on a fresh connection and after a write. Increasing retained observations tenfold at fixed session count should leave latest-page work approximately flat. Record backfill duration, longest writer hold, disk growth and admission throughput. Test backup and restore of both completed and in-progress upgrades. [Catalog](../crates/storage/agenturm-store/src/session_catalog.rs) · [Admission and migration](../crates/storage/agenturm-store/src/lib.rs) · [Retention](../crates/storage/agenturm-store/src/retention.rs)

## 4. Show useful rows first and enrich them in place

Return selectable roster rows as soon as the catalog is ready. Load task titles, activity captions, review marks, native context and pending requests afterward. Merge by source, session and snapshot. Preserve selection by identity when labels or ordering change. Treat unresolved attention or review state as unknown so a partial result cannot imply that a session is clear. Start saved-history reads alongside source discovery wherever an existing store is available.

For inspectors, time extension evaluation and pane construction separately. Keep cheap shared sections ready for instant switching. Build expensive secondary models on first use against the same pinned snapshot. A direct prompt request takes precedence over enrichment and inspector preparation.

**Verify** with a stalled enrichment source. The roster must accept movement, Enter and P before metadata finishes, then update the same rows in place. Test refresh after changing the selected session and after returning from its inspector. [Roster assembly](../crates/applications/agenturm-app/src/lib.rs) · [Session panes](../crates/applications/agenturm-app/src/session_evidence.rs)

## 5. Cut recurring collector and rendering costs

1. Split collection admission and reporting from full snapshot construction. The current one-second collector path can read 16,384 observations and evaluate extensions. Give the collector an admission path that returns the statuses and failures its report consumes. Keep full evaluation for callers that need a snapshot. Compare reports, cursor acknowledgements and failure handling on idle, replay and backlog workloads. Measure idle CPU and ingestion throughput alongside foreground p95.
2. Profile long rosters and evidence filters while scrolling. Cache counts and project labels when their inputs change, cache wrapped lines by pane and width, and format only visible variable-height roster rows. Compare rendered output and focus at 60×18, 80×24 and 120×32, including Unicode and resize.
3. Measure source process starts, bytes rehashed, discovery time, WAL checkpoint progress and retention duration during sustained collection. Use those timings to choose any further change to source rotation or maintenance scheduling. Preserve fairness across followed sources. [Kernel collection](../crates/core/agenturm-kernel/src/lib.rs) · [Source polling measurements](jsonl-source-poll-performance.md)

## Delivery and release

Land the PTY regression with the foreground fix. Deliver the catalog migration as a separate storage change so its compatibility and write-cost results are independently reviewable. Follow with progressive enrichment, then the collector and rendering changes justified by the measurements. For each delivery, rerun its affected interaction on the same fixture. For release qualification, run both the live cockpit and the archive path, record baseline and candidate latency distributions, and publish the first-upgrade cost alongside steady-state results.
