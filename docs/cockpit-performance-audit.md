# Cockpit navigation performance audit

29 November 2026 · Linux x86-64 · Rust release build

[Self-contained HTML](cockpit-performance-audit.html) · [Implementation and qualification](cockpit-performance-results.html)

## Where the time goes

The largest measured wait is opening the session roster on a large history. The local schema-28 database was 7.0 GiB and held 6,618,142 observations across 42,470 admitted batches. A read-only run of the roster aggregate returned 201 candidates in 27.1 seconds. A second run took 17.8 seconds. These are individual wall-clock samples under desktop load.

SQLite uses the session index to visit observations, looks up each observation's batch, and builds temporary trees for grouping and ordering. The limit applies after that work. In a single pinned read transaction, forcing a sequential scan returned identical candidates in 10.3 and 10.4 seconds. Both plans still scale with retained history. A permanent planner hint would also apply to stores with different proportions of session and source observations.

A fresh Rust Store connection opened in 1.49 ms. Its first 200-session page, including fact lookups, took 36.53 seconds while the history was active. The next live read returned a changed page, so the cache-hit measurements below use a stable synthetic fixture. These samples include filesystem and competing workload effects. The three-second roster refresh interval starts again after the response.

## Interaction measurements

An 80×24 PTY drove the release binary through the normal `cockpit --db` entry point. The fixture contained 200 sessions and 20,000 synthetic observations with no live collector. The harness waited for a populated roster, sent 15 Down keys, opened the selected session, switched to Prompts and Details, returned to the roster and quit.

| Operation | Observed latency |
| --- | --- |
| Enter to output containing the loaded inspector tab strip, original 80 ms poll | 81.3, 81.5, 89.0 ms |
| Same action with the shorter initial poll | 9.3, 9.4, 11.5 ms |
| Down to first terminal bytes, final build | Per-run medians of 1.9–2.1 ms |
| Prompts to prepared Details pane, final build | 0.7, 3.1, 0.8 ms |
| First 200-session Store read on the stable fixture | 90.8 ms |
| Five repeated Store reads on the same connection and snapshot | 0.047–0.130 ms |

The PTY measured terminal output from the process. Terminal-emulator presentation adds its own latency. The before/after runs used the same fixture and key sequence to test the polling change. The timings are three desktop runs with concurrent build activity. Production key-to-frame percentiles, collector CPU, peak memory and checkpoint stalls require a longer instrumented run.

## Changes in this checkout

- The store keeps one unrestricted first page per connection. It resolves the current snapshot inside a read transaction before reuse and checks the requested page size. New admissions and retention barriers change the snapshot. Source-restricted queries take their own read path. The cockpit still refreshes titles, review marks and pending requests separately.
- Overview, Details, Activity and Tools share a pinned session page. The app supplies the actual pane IDs, including any suffix needed to avoid an extension ID collision. Switching among available sections selects the prepared pane. Older pages and projections such as MCP use the loader.
- The roster computes group sizes and duplicate-title counts in one pass per frame and finds delegated parents in one pass per catalog update. Evidence tables format only the one-line rows that fit between the column header and the bottom border.
- The event loop checks for a result after 8 ms following an active redraw, doubling the wait up to 80 ms for longer reads. Keyboard events wake the poll immediately. The roster labels the selection keys, the inspector labels the section and open keys, and selecting Prompts shows its entry action.

## Remaining work in priority order

| Priority | Path | Cost or failure mode | Improvement and verification |
| --- | --- | --- | --- |
| 1 | Session catalog on first open and after writes | Each changed snapshot reaggregates millions of observations. Even a warm connection misses during active ingestion. | Maintain session summaries in the admission transaction and index the newest-session order. Keep the pinned historical query for older snapshots. Compare results across revisions, out-of-order events, equal timestamps, source grants and pruning. Measure index build, write cost and database growth. |
| 2 | Foreground navigation during refresh | One loader executes requests serially. A navigation action can wait for an entire roster refresh. Some input paths return while a request is pending. Exiting can wait for an in-flight read. | Give interactive reads priority and make background SQLite reads interruptible. Keep mutation ordering intact. Measure Enter-to-ready and quit during a deliberately slow refresh. |
| 3 | Collector tick | The cockpit schedules collection at one-second intervals. Kernel refresh admits batches, reads up to 16,384 recent observations and evaluates extensions. The collection report consumes admission results and failures. | Instrument admission, history read and extension evaluation independently. Evaluate a collection-only path that retains storage-failure reporting. Measure idle CPU, interference during navigation and ingestion throughput with a backlog. |
| 4 | Roster enrichment | Each nonempty page also reads up to 256 observations for activity captions and 5,000 for pending requests. Native context can scan up to 32 MiB of Claude prefixes per roster and reopens the store to verify identity. | Deliver the basic roster first and fill labels and attention state separately. Reuse verified facts by source, receipt and identity. Keep partial or loading state visible and verify changes to grants and review marks. |
| 5 | Opening one inspector | The default session history page reads up to 500 records, evaluates extensions, then builds panes and tables for several sections. Reusing the result speeds tab navigation but first open pays for all those models. | Time extension evaluation, evidence sorting, pane construction and first paint separately. Build expensive secondary panes on first use against the pinned page. |
| 6 | Scrolling and filtering | The roster still builds off-screen variable-height rows, filters compute several counts per frame, and project-label disambiguation scans the catalog. Generic pane layout wraps full content for scroll bounds and rendering. Evidence filtering still builds index vectors. | Cache counts and project labels when filters or data change, cache wrapping by pane and width, and render only visible roster rows. Compare buffers during resize, Unicode wrapping, filtering and deep scrolling. |
| 7 | Background I/O and tail latency | Source rotation can discard process-local prefix verification caches. Startup performs source discovery before the first saved roster. Long reads can overlap writes, checkpointing or retention. The sampled WAL occupied 583 MiB. | Measure process starts, bytes hashed, discovery time, read-transaction duration, checkpoint progress and retention time during normal collection. WAL size alone cannot identify checkpoint starvation. |
| 8 | Performance regression coverage | Query-work tests cover recent observation pages. They do not exercise the interaction between a refresh, a queued key and terminal output. | Use a large synthetic catalog and PTY workload in release mode. Record first useful roster, key-to-first-output, key-to-ready, refresh queue time, query work and idle CPU separately. Exercise archive and live collection at 60×18, 80×24 and 120×32. |

The storage and source-poll benchmarks cover complementary workloads. [Indexed history pages](navigation-performance.md) · [Verified source prefixes](jsonl-source-poll-performance.md)
