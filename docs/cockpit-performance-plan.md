# Implementation plan for responsive cockpit navigation

[Self-contained HTML](cockpit-performance-plan.html) · [Implementation and qualification](cockpit-performance-results.html)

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

## Collection while the cockpit is closed

Extend the existing Linux systemd user service into the long-lived owner of the live history database. Today the service runs `collect --watch` for configured sources and host measurements. The live cockpit separately starts a local OpenTelemetry receiver that accepts metrics, traces and logs. Move that receiver into the service alongside source discovery, collection and retention. Reuse the existing receiver routes, configuration and admission code. [Service unit](../crates/applications/agenturm-service/src/lib.rs) · [Cockpit startup](../crates/applications/agenturm-app/src/cockpit_startup.rs) · [Telemetry receiver](../crates/applications/agenturm-app/src/trace_receiver.rs)

Use the existing writer lease to give one process ownership of ingestion for each live store. The daemon commits each batch and its affected session summaries together, acknowledges durable ingestion after commit, and resumes from committed source cursors after restart. Opening a second cockpit should create only another history reader. Both cockpits can read committed summaries directly from SQLite and fetch detail on selection.

On a normal Linux launch, open saved history immediately and start or attach to the user service in the background. Retain embedded collection for environments without a user service manager and keep explicit archive opens read-only. Keep the local prompt read on the interactive path, with the existing source binding available independently of the ingestion queue. Opening prompt history must work during an ingestion backlog with the same single key.

Exercise the process boundary in the live workload. Close every cockpit, submit known metrics, traces and logs, and allow a configured source to advance. Reopen two cockpits and verify both see the committed data, one writer and one receiver. Restart the daemon, replay an acknowledged batch and check the retained count and cursor. Measure foreground p95 during sustained ingestion and first selectable roster with the service already running.

## 1. Capture the navigation baseline

Use the 200-session, 20,000-observation fixture for quick iteration. Use the one-million-observation fixture in section 3 as the reference workload for both storage and end-to-end latency targets. Give it skewed session sizes, timestamp ties, and a synthetic native transcript for the selected session. For repeatable storage comparisons, control the writer and replay the specified append. For live cockpit qualification, enable active collection and exercise the same selection. Run archive navigation separately.

Record first selectable roster, key-to-visible-selection, Enter-to-ready, P-to-text, adjacent-prompt latency, and exit during a refresh. Split timings into queue wait, SQLite work, native source read, model construction and terminal output. Record counts and durations only. Run the same keys with an idle collector, a busy collector and an intentionally stalled background read. Keep fixture setup outside timed intervals. Use deterministic query-work and interaction assertions in ordinary CI. Report p50 and p95 from repeated release runs on the same machine.

## 2. Make foreground navigation independent of refresh

Start here for the quickest user-visible improvement. The existing workspace loader executes requests serially, so increasing queue priority alone cannot free a keypress behind a running query. Give background roster reads their own read-only connection and a single replaceable refresh request. Keep user commands on the foreground path and preserve the order of writes. Tag results with the view generation, session identity and snapshot so a late refresh cannot move the selection or reopen a closed view. Wire cancellation through blocking reads and release read transactions promptly on exit.

Route `P` and activation of Prompts directly to the latest request for the selected session. Remove the extra Enter if activating the inspector tab currently lands on an instruction screen. Start the prompt read immediately. Its existing source, event, revision and session checks run inside that read. Show a loading state only while the requested text is pending. If the source is unavailable, show the reason inline and allow immediate back or adjacent navigation. Keep the user's place in the roster when they return.

**Verify** by holding a background refresh open, pressing P, and reading the fixture prompt before releasing the refresh. Repeat with a previously revoked private-content grant. Press the bracket keys rapidly and Esc during a read. Assert the selected prompt text, focus, absence of approval or chooser screens, and rejection of late deliveries. Exercise the source-unavailable case too. [Workspace loader](../crates/applications/agenturm-ui/src/workspace.rs) · [Prompt navigator](../crates/applications/agenturm-ui/src/workspace/prompt.rs)

## 3. Remove the full-history scan from the latest roster

Keep the catalog in SQLite. Maintain one summary per `(source_id, session_id)` with that pair as its primary key. Last activity is the maximum retained observation timestamp, the count includes every retained observation row, and the latest receipt sequence is the maximum admitted batch sequence among those rows. The latest receipt and latest activity can come from different observations. Add an index ordered by last activity, source ID and session ID, all descending, for the current roster.

- **Write path.** Group newly retained observations by session and upsert only the affected keys in the ingestion transaction. Replaying a receipt must leave counts and maxima intact. Apply corrections using the actual retained-row changes, including any old and new keys they affect. When a correction or prune removes a contributing row, recompute the affected summary from its surviving rows within the same transaction. Delete the summary when its count reaches zero. Exclude source-wide observations from session counts.
- **Upgrade.** Use the next storage schema version. Install the summary table, index and backfill state under the existing writer lease. Backfill in bounded, restartable batches ordered by session identifier. Recompute each batch from retained observations in a writer transaction and commit its progress with it. Apply live admissions throughout. Publish readiness only after the entire keyspace is covered. Keep the existing reader available during backfill and for older read-only archives. Opening saved history should require no migration command or setup screen.
- **Read path.** Resolve the snapshot and summary readiness in the same read transaction. Serve the current list from the summary index. Apply source restrictions and cursor predicates before the page limit, then use the existing indexed lifecycle and relationship lookups for just the returned sessions. Load detailed observation history on demand when the user opens a session or requests a detail. A cursor issued before an intervening write must continue at its original snapshot through the existing historical query.

### Acceptance workload: one million observations, one append, one refresh

1. Seed exactly 1,000,000 retained observations across multiple sources and more than 200 sessions. Include session IDs shared by different sources and tied timestamps. Prepare identical baseline and candidate copies. Open the first 200-session page on the candidate and save its cursor.
2. Through normal ingestion, append one event to one existing session below the first-page boundary. Give it a timestamp that moves it to the top. Refresh on the same reader connection. Assert that exactly one summary changed, its count rose by one, and its last activity and receipt sequence match the committed event. A same-named session under another source must be unchanged.
3. At the refreshed snapshot, compare the entire current page and cursor against the existing aggregate on the same database. Repeat with a source restriction. Follow the pre-append cursor and compare that page with the aggregate at the original snapshot.
4. Collect `EXPLAIN QUERY PLAN` and SQLite statement-work counters for the post-append current-list read, including its fact lookups. Require an ordered summary-index read and bounded observation-index lookups. Reject plans or counters showing a history-wide observation scan or sort. Count work after the write so an unchanged-page cache hit cannot satisfy this test.
5. On the baseline and candidate copies, time the identical single-event commit and the subsequent 200-session refresh separately in release mode. Repeat from equivalent seeded state under the same cache and journal conditions. Report median and p95 refresh and commit latency, plus added ingestion cost in milliseconds and percent. Keep seeding, backfill and comparison queries outside the timed intervals.

Also exercise interrupted backfill, concurrent admissions, corrections, pruning of a maximum, deletion of a session's final row, and backup/restore of partially backfilled stores. Record backfill duration, longest writer hold and disk growth separately. [Catalog](../crates/storage/agenturm-store/src/session_catalog.rs) · [Admission and migration](../crates/storage/agenturm-store/src/lib.rs) · [Retention](../crates/storage/agenturm-store/src/retention.rs)

## 4. Show useful rows first and enrich them in place

Return selectable roster rows as soon as the catalog is ready. Load task titles, activity captions, review marks, native context and pending requests afterward. Merge by source, session and snapshot. Preserve selection by identity when labels or ordering change. Treat unresolved attention or review state as unknown so a partial result cannot imply that a session is clear. Start saved-history reads alongside source discovery wherever an existing store is available.

For inspectors, time extension evaluation and pane construction separately. Keep cheap shared sections ready for instant switching. Build expensive secondary models on first use against the same pinned snapshot. A direct prompt request takes precedence over enrichment and inspector preparation.

**Verify** with a stalled enrichment source. The roster must accept movement, Enter and P before metadata finishes, then update the same rows in place. Test refresh after changing the selected session and after returning from its inspector. [Roster assembly](../crates/applications/agenturm-app/src/lib.rs) · [Session panes](../crates/applications/agenturm-app/src/session_evidence.rs)

## 5. Cut recurring collector and rendering costs

1. Split collection admission and reporting from full snapshot construction. The current one-second collector path can read 16,384 observations and evaluate extensions. Give the collector an admission path that returns the statuses and failures its report consumes. Keep full evaluation for callers that need a snapshot. Compare reports, cursor acknowledgements and failure handling on idle, replay and backlog workloads. Measure idle CPU and ingestion throughput alongside foreground p95.
2. Profile long rosters and evidence filters while scrolling. Cache counts and project labels when their inputs change, cache wrapped lines by pane and width, and format only visible variable-height roster rows. Compare rendered output and focus at 60×18, 80×24 and 120×32, including Unicode and resize.
3. Measure source process starts, bytes rehashed, discovery time, WAL checkpoint progress and retention duration during sustained collection. Use those timings to choose any further change to source rotation or maintenance scheduling. Preserve fairness across followed sources. [Kernel collection](../crates/core/agenturm-kernel/src/lib.rs) · [Source polling measurements](jsonl-source-poll-performance.md)

## Delivery and release

Capture the baseline first. Move live capture into the user service alongside the foreground-reader work. The catalog migration can land independently through the shared storage admission path. The foreground loader gives a user who already has a selectable session an immediate response during refresh. The indexed catalog shortens the wait before the user can make that first selection. Progressive enrichment connects the two by making the first summary rows actionable as soon as they arrive.

Run one integrated release test on the reference fixture. Launch the live cockpit, append the event from section 3, and hold roster enrichment open. Select the updated session, press `P`, read the expected prompt, browse to its neighbor, and return to the same session while enrichment is still pending. Release enrichment and confirm that the selection survives the update. Record the startup, selection and key-to-text timings from this sequence against the targets above. Run the archive path separately for roster and snapshot correctness, and report first-upgrade costs separately from steady-state timings.

Use those results to prioritize collector, rendering and maintenance work. Ship the foreground and catalog improvements as soon as their respective interaction and correctness tests pass.
