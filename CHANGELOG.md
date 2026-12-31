# Changelog

## Rust 0.3.34 — restore classic Agents default

- Restore the classic Agents roster as the default view on `agenturm` and saved-history launches. The decision-first Home from 0.3.33 is now opt-in with `AGENTURM_DECISION_HOME=1`.
- `AGENTURM_CLASSIC_HOME=1` remains supported as an explicit classic override; `AGENTURM_EVIDENCE_INBOX=1` keeps the older legacy review inbox. No history schema migration is required, and existing review sidecars stay inert unless the opt-in decision Home is used.
- The evidence review, progressive loading, live refresh, failure-triage and storage-maintenance work from 0.3.33 remains available when opted in or through its existing CLI and classic paths.

[Rust 0.3.34 release notes](docs/releases/rust-0.3.34.html)

## Rust 0.3.33 — decision-first Home

- The cockpit opens on a decision-first Home built from retained local evidence: **Needs a response** leads with recorded requests, **While away** compares changes against your last deliberate review baseline, and **Enter** opens a review with the plain-language status, reason, recorded time, recovery, missing cause, recommended check and one safe next action. Exact owner rows keep workers separate; `#` reveals technical provenance only when requested.
- `Mark reviewed` and `u` undo store bounded exact-identity review state in private local sidecar files beside the history database. `AGENTURM_CLASSIC_HOME=1`, `Esc` from Home, and `AGENTURM_EVIDENCE_INBOX=1` preserve classic Agents, the legacy opt-in inbox and rollback without a schema migration.
- Startup publishes a bounded indexed summary before full evidence and completes evidence progressively. Live history commits refresh the Home without manual `R`, while paused collectors and idle views stay quiet. Matched synthetic release checks pass all eight startup/RSS regression budgets, scroll p95 stays below 100 ms, and the input thread performs no non-terminal reads.
- Failure triage opens recorded failures for the selected run in one action, pages retained failure evidence before the result limit, keeps exact worker/turn scope, separates collection diagnostics, shows readable occurrence and review chronology, and explains metadata-only or unavailable evidence honestly.
- Storage budgets gain explicit preview-confirmed cleanup batches and conditional offline compaction when over budget. Saved preferences remain advisory and never activate automatic retention.
- Privacy boundaries stay explicit: no false all-clear or current-checkout verification, bounded pages marked `Partial history`, read-only saved-history mode, local prompt history without an acknowledgement wall, and exports only after preview confirmation.

[See the full release notes and qualification boundaries](docs/releases/rust-0.3.33.html)

## Rust 0.3.32 — running agents first

- Agents and Home put confirmed running work before requests and review items. A stale running report stays available in the roster without appearing as current work.
- The OpenCode adapter accepts databases up to 4 GiB on Apple Silicon macOS and Linux, up from 1 GiB. Collection keeps its existing recent-session, WAL, record, and response limits.

[Rust 0.3.32 release notes](docs/releases/rust-0.3.32.html)

## Rust 0.3.31 — saved storage budget preferences

- Save lightweight, balanced, or observatory storage preferences from the CLI or Settings and verify them after restart. A preset resets an old size override; a same-command override wins, while an override-only update keeps the selected preset.
- Storage status now compares measured physical allocation with the saved byte budget and reports advisory pressure, exact overage, and unavailable or unlimited states in text, JSON, and Settings.
- Saved preferences remain separate from the active maintenance policy. They do not activate retention, delete or compact data, schedule cleanup, checkpoint SQLite, or throttle collection. Cleanup preview remains read-only.
- Document the commands, safeguards, and Settings flow in the [storage preferences guide](docs/storage-preferences.html).

[Rust 0.3.31 release notes](docs/releases/rust-0.3.31.html)

## Rust 0.3.30 — native macOS qualification, release automation and cockpit latency

- Native Apple Silicon macOS qualification now covers collection, cockpit prompt navigation and private-content grants, investigations and saved tasks, Git context, MCP/extension inventory, launchd collection, process and host metrics, clipboard, attention notifications, terminal workflows and signal recovery, trace review, peer-verified broker and remote history, backup/recovery, and curl/Homebrew distribution.
- Cockpit prompt navigation is faster on macOS through a compact terminal backend and validated prompt configuration reuse; release budgets for roster, selection, prompt reader, reveal, paging and back transitions pass on native Apple Silicon runners.
- Installers verify checksums, bundle layout, adapters, metadata, architecture and version before installation, support safe upgrade/rollback/uninstall with history and configuration retained, and use portable release packaging checks.
- GitHub Release tag workflows assemble qualified macOS arm64, Linux x86-64 and Linux arm64 archives and update the Homebrew tap after an authorized published release; no Apple developer account, certificate or notarization is required.

[Rust 0.3.30 release notes](docs/releases/rust-0.3.30.html)

## Rust 0.3.29 — open agents while history loads

- The cockpit opens a selectable roster from the session catalog before it loads run states, titles, and attention. A source-gap index keeps status reads from scanning unrelated history; while an older collector holds the writer lease, the cockpit bounds legacy reads and marks unverified run states as unavailable.
- CI covers indexed and bounded startup reads and opens recorded session evidence in a real terminal while an older writer still holds the history lease.

[Rust 0.3.29 release notes](docs/releases/rust-0.3.29.html)

## Rust 0.3.28 — roster loading fix

- Fix a severe first-load stall in session loading introduced in 0.3.26: the per-session lifecycle fact query carried a correlated newer-turn scan over the whole source, so the first roster page could take seconds (and far longer on large histories) while the cockpit sat on "Loading session evidence…". Lifecycle facts are now fetched once per session through the sparse index and reduced in Rust, preserving exact correction and newer-turn semantics. On a 200-session telemetry-heavy store the first roster page drops from ~7s to ~0.2s in debug builds. Regression tests for bounded roster loading and crowded session work-log loads now run in CI.

[Rust 0.3.28 release notes](docs/releases/rust-0.3.28.html)

## Rust 0.3.27 — command detail from the work log

- Press **C** in the Work log to reveal the verified recorded command invocation for the selected Codex shell operation through the existing grant path. Only the exact invocation occurrence can reveal, worker occurrences keep their exact selector, and anything without native proof stays an honest unavailable instead of borrowed content.
- Session work-log pages now filter retained history to work evidence before the page limit (`HistoryProjection::WorkLog`), so a page full of usage, cost, metric or trace records can no longer crowd the agent's actual work out of the log. Older paging continues through projected rows.

[Rust 0.3.27 release notes](docs/releases/rust-0.3.27.html)

## Rust 0.3.26 — developer work log

- Activity becomes the per-agent developer **Work log**: a chronological account of the user request, file operations and reported edits, commands and checks with results, MCP calls, worker delegation, permissions, pull requests and turn outcomes. Start/finish records correlate into one operation, unfinished work stays **Started**, and anything retained metadata did not capture is named as not captured instead of inferred. No usage, cost, metric, host or trace rows appear. **Enter** opens the selected operation, **/** filters the loaded actions, **f** cycles Files/Commands/Checks/MCP/Errors, **W** scopes to the main agent or one loaded worker, and **#** toggles technical references. Private payloads keep the existing grant reveal, now worker-exact. [Developer work log](docs/usage.md#developer-work-log)

[Rust 0.3.26 release notes](docs/releases/rust-0.3.26.html)

## Rust 0.3.25 — recent backfill and unlimited history

- Backfill the latest 10 sessions per runtime updated within 48 hours. OpenCode publishes session state and relationships before reading detailed evidence. Activity shows progress and supports cancellation. History keeps previously collected evidence indefinitely. [Recent backfill and saved history](docs/usage.md#recent-backfill-and-saved-history)

[Rust 0.3.25 release notes](docs/releases/rust-0.3.25.html)

## Rust 0.3.24 — stable roster status bands

- Keep Agents in the same status order in every grouping mode: open requests, current Working, current Ready, other recorded attention, then everything else. Status beats recency, grouped headings identify repeated status sections, and folded delegates do not promote their parent. [Cockpit filters](docs/usability/filters.md)

[Rust 0.3.24 release notes](docs/releases/rust-0.3.24.html)

## Rust 0.3.23 — Codex names after rollout cleanup

- Keep Codex thread names, worker nicknames and workspaces in the Agents roster after Codex moves or deletes the original rollout. The read-only native state must still match the retained session ID and source path. [Session names](docs/usability/session-names.md)

[Rust 0.3.23 release notes](docs/releases/rust-0.3.23.html)

## Rust 0.3.22 — recorded failure causes

- Show why a Codex run failed without retaining provider error text. `task_complete` errors are classified as network permission, authentication, rate limit, context limit, sandbox, or network failures; the selected task shows the cause instead of **Failure cause not recorded**. Raw messages are never stored. [Session names](docs/usability/session-names.md)

[Rust 0.3.22 release notes](docs/releases/rust-0.3.22.html)

## Rust 0.3.21 — archived roster ordering

- Keep an explicit archive's roster ordered by retained activity. Native file clocks now affect **Updated** only while live follow collection is active, so copied or restored transcripts with fresh mtimes cannot jump ahead of the recorded order. [Session names](docs/usability/session-names.md)

[Rust 0.3.21 release notes](docs/releases/rust-0.3.21.html)

## Rust 0.3.20 — logical task names and live roster

- At startup, choose **Enable** to configure local traces and metrics for detected harnesses. Review the selected harnesses and press **Enter** to apply. **Esc** defers setup until your next launch. [Telemetry setup](docs/usage.md#choose-which-agents-send-local-traces)
- In Agents, show OpenCode session titles even while OpenCode keeps writing its database, and read Codex thread names and subagent nicknames from its state database for retained sessions outside the recent follow window. [Session names](docs/usability/session-names.md)
- Optionally name a native session without an explicit title from its first user request. Set `AGENTURM_INFER_TASK_NAMES=1` before launching; the label is one bounded, sanitized line and may reveal prompt text in the roster and exports. Off by default. [Prompt privacy](docs/privacy.md#native-prompt-history)
- Keep the Agents roster to exactly one line per task. Open requests, failures, agent and role context, recent activity and the full title live in **Selected task** and the **Last state** column. Titles are capped at 64 cells; first-request labels drop conversational filler and trailing question marks; duplicate labels use short session numbers instead of UTC timestamps. Empty state buckets are hidden from the state line. [Session names](docs/usability/session-names.md)
- Stop claiming current work from a stale lifecycle: a running session with no recorded activity for more than two hours shows muted **Running** and leaves the **Working** count. A second cockpit retries the writer lease and resumes collection after the first window closes instead of staying read-only. **Updated** now uses the native source clock when available, so an active OpenCode/Claude/Pi/Codex session stays current even while a large message backlog is still being ingested. [Session names](docs/usability/session-names.md)
- Sparse trace and MCP pages use partial indexes, so an empty projection no longer scans unrelated retained history. Workspace navigation shows its destination and loading panes immediately, and the session inspector keeps its title and session context visible at narrow widths. The history schema advances from 32 to 33.

[Rust 0.3.20 release notes](docs/releases/rust-0.3.20.html)

## Rust 0.3.19 — attention, permissions and local tracing

- Open recorded permission history with **M**. OpenCode provider failures show a recognized HTTP error and retry delay when available.
- On first interactive live launch, choose which supported local harnesses send OpenTelemetry traces. Reopen setup from the command palette.

- The terminal cockpit now distinguishes selected rows, active tabs and filters without relying on color. Panes share a divider, task titles and ages line up, fields keep the editing cursor visible, and footer shortcuts fit as complete key/verb pairs. [See the before/after gallery and qualification results](docs/cockpit-visual-system.html).

- In Agents, **Today** now means updated on the current local calendar date. Older open requests remain in History / Attention and Home. Filter counts reflect the other active filters, Tab reaches To review, and reset clears the roster filters. Empty evidence lists no longer preview a hidden row. [Cockpit filter guide and test results](docs/usability/filters.html)
- Show the running version in the cockpit header and Help. In Agents, show the last reported lifecycle when request coverage is incomplete, and a dash rather than a repeated “Unknown” when there is no state to summarize. [Roster guide](docs/usability/session-names.html#reading-the-cockpit-header-and-last-state)
- Discover Kiro sessions from `$KIRO_HOME/sessions` (default `~/.kiro`): prompts, replies, shell commands with their recorded exit codes, file edits, MCP calls, turn outcomes and errors. Kiro tool approvals become waiting requests until answered. Delegated workers link to the session or worker that spawned them and take their outcome from it. List Kiro MCP servers from user and workspace `mcp.json`, and offer `kiro-cli chat --resume-id` for top-level sessions. Show Kiro-reported credits for each run, each session and all stored history, where other runtimes show tokens. List the tool-approval answers recorded in each Kiro session in the inspector, with rule-blocked calls, the standing user, workspace and agent rules that apply, and the folders trusted in Kiro.

[Rust 0.3.19 release notes](docs/releases/rust-0.3.19.html)

## Rust 0.3.18 — session names and recorded actions

- On Linux, the Agents roster shows verified Pi and OpenCode session names without a saved task. An OpenCode rescan keeps an already-admitted owner's title visible while the database and WAL still match the collection checkpoint.
- An unnamed session can lead with its last recorded action and result. Search for the displayed caption with `/`. The caption is not a task title or a claim about the outcome of the run.
- Open the optional Home view from the command palette to triage requests and review turns. Tool details lead with recorded work; exact references remain available. Metric points show UTC times, values and units when recorded.
- Before upgrading from the official 0.3.17 release, back up your workspace and stop older collectors. The first 0.3.18 writer upgrades history from schema 30 to 32; 0.3.17 cannot reopen the upgraded database.

[Rust 0.3.18 release notes](docs/releases/rust-0.3.18.html)

## Rust 0.3.17 — live prompts and faster startup

- Select recent sessions while the full roster loads on large histories. The first writer upgrades history to schema 30, and the collector builds the session index incrementally.
- Use the live collector's discovery roots to read recent prompts even when a stale archive source list exists beside the database.
- Surface sessions that need attention, prioritize changed transcripts, and skip unchanged roster reads.

- Open local Linux prompt history without an enable step, including after prior content revocation. The latest prompt opens by default, navigation moves directly between prompts, and the reader has no display timeout or acknowledgement step. Exact source/session/worker/event/revision checks remain; tool-payload permissions stay separate. [Prompt privacy](docs/default-prompt-history.html).

[Rust 0.3.17 release notes](docs/releases/rust-0.3.17.html)

## Rust 0.3.16 — navigation performance

- Index recent history, source-scoped pages, and roster lifecycle/relationship facts to avoid full-store sorts during navigation and collection. Seek directly to exact sessions and older-page cursors. Writer startup upgrades to schema 28; stop older versions before opening the upgraded store. [Performance scope and validation](docs/navigation-performance.html).
- Load workspace Traces before paging, preserving exact snapshot-bound continuation.
- Reduce cockpit startup latency and prioritize interactive work while sources start.

[Rust 0.3.16 release notes](docs/releases/rust-0.3.16.html)

## Rust 0.3.12 — prompt history

- Read Codex metadata headers up to 256 KiB and verified transcript prefixes up to 64 MiB, preserving exact inode, checkpoint and content proofs. Normal native headers previously exceeded the 8 KiB row bound and were incorrectly reported as changed sources.
- Let Linux users enable saved prompt history for the selected local source directly from Prompts, without quitting the app or running a grant command. The action grants user-text access for that source only; tool payload permissions remain separate.
- Use the default collector’s validated source configuration for prompt and private evidence reads, including retained sources. Display the actual failure reason when a source cannot be read.
- Open captured text when an adapter has no readable normalization. Keep Activity, MCP and Tools in the selected-agent inspector, with MCP filtering applied before the history page limit.
- Test fresh, unapproved prompt sources at 120×32, 80×24 and 60×18, including enable, reveal, redaction, MCP and Tools navigation.

[Rust 0.3.12 release notes](docs/releases/rust-0.3.12.md)

## Rust 0.3.11 — stable

- Publish the native Rust app as a stable release for Apple Silicon macOS 13+ and Linux x86-64/ARM64.
- Install the complete bundle as `agenturm` through the direct curl installer or Homebrew tap, without Python or a Rust toolchain.
- Verify native installation, repeat installation, launcher replacement, and companion binaries on all three targets.

[Rust 0.3.11 release notes](docs/releases/rust-0.3.11.md)

## Rust 0.3.10 prerelease

- Improve task roster readability, responsive task details, and prompt empty states.
- Support exact worker-scoped prompt history with Codex worker evidence isolation; scope MCP and Activity to the selected agent.
- Restore private prompt lookup for retained transcripts outside active polling slots and native Codex titles for explicitly configured sources.
- Include catalog-driven harness discovery in Linux and Apple Silicon bundles; keep Python test suites excluded from CI.

[Rust 0.3.10 prerelease notes](docs/releases/rust-0.3.10.md)

## Rust 0.3.9 prerelease

- Add standalone Linux x86-64/ARM64 and Apple Silicon macOS 13+ bundles, with a pinned curl bootstrap and separate `agenturm-rust` launcher. Intel Macs and Rosetta remain unsupported; unsigned macOS builds are preview-only pending independent clean-host acceptance.
- Attach the verified Linux and macOS archives plus SHA-256 sidecars to the versioned GitHub release, checking each artifact against the tagged commit.

[Rust 0.3.9 prerelease notes](docs/releases/rust-0.3.9.md)

## Rust 0.3.2

- Preserve structured Codex turn failures and pair recognized Codex, Pi, and OpenCode checks with their recorded tool operations and exit outcomes.
- Show recorded Codex edit counts in Review and expose an exact-turn `agenturm review` command.
- Reopen eligible older OpenCode prompts using retained source proofs. Inspect a selected Codex MCP payload with a current, separate grant.
- Add an opt-in Linux x86-64 isolation profile for pinned static connectors that use the local process protocol without credentials or network access.

[Rust 0.3.2 release notes](docs/releases/rust-0.3.2.md)

## 0.2.8

- Simplify the default UI with compact global controls, four primary tabs plus More, five footer actions and fewer repeated counts and evidence previews. Retain detailed history/provenance routes and explicit error, empty and loading states.
- Keep header and navigation geometry stable across view changes and expanded inspection; clarify the Session: All filter.
- Preserve exact-turn interruption evidence and recorded causes, prefer later resume/completion events over old interruptions, and keep inspection linked to the selected execution.
- Add live adoption and compatibility badges to the repository.

## 0.2.7

- Give evidence panels consistent section indentation and wrapping. Activity messages use a short identity instead of repeating a clipped body; narrative Markdown renders lists, links, code and responsive tables. Structured payloads retain their nesting, while original text, command output and exports stay literal. Detail dialogs reflow when resized or revealed.

## 0.2.6

- Make the attention count navigable by click or `!`, revealing affected agents across search, scope and collapsed branches. Name the reason in each row and lead the inspector with why attention is needed and the next action; unconfirmed waits do not become approval or reply requests.
- Open the interactive cockpit before receiver connection and database initialization, and avoid a redundant full-health startup read. Keep navigation and quit responsive while setup runs.
- Separate monitor connection status from history availability. Keep available agents visible, label incomplete older history next to the list, and show source coverage and read-failure details with a refresh action in Diagnostics. Actual outages and authentication errors remain explicit; unavailable counts stay unknown.

## 0.2.5

- Put the selected request's terminal and resume-copy actions in Workflow and the waiting-session inspector, with explicit labels and keyboard/palette routes. Fence terminal selection by the current receiver and preserve the distinction between selecting a verified tmux pane and attaching to it; no resume command is executed.
- In Review, prioritize the latest strictly ordered comparable recorded check attempt without deleting earlier history, and label continuity-draft request text as the latest captured request rather than the original request.
- Reframe quick-start guidance around recorded requests, clarify Seen versus source-backed resolution, and document the existing receiver/watcher commands.

## 0.2.4

- Skip exact unchanged OpenCode storage rows inside their policy-fenced transaction while preserving SDK counts and repair work. Distinguish healthy in-flight native writes from retries, including policy-only failures; retain all pending-data authority fences. Validate keyboard modal transitions against fresh foreground focus and close test-fixture connections deterministically.

- Reduce redundant safety scanning and operation parsing during history preparation, with frozen-behavior comparisons covering redaction, ownership, duplicate occurrences and source mutation. Keep uncertain and typed evidence on the full validation path.
- Bound initial source indexing so newly discovered agents do not inherit an entire unrelated history batch. Close generated-workload database connections deterministically and measure the first useful native terminal frame separately from full readiness.

- Publish bounded prepared native source updates and their canonical summaries in one transaction. Preserve large-update background processing, rollback safety, capture policy and older-job checks.

- Keep Activity, Metrics and Sessions HTTP pages readable while unrelated derived indexes catch up. Certify their own readiness, source snapshots and cache responses; preserve strict scoped reads and redaction. Validate retained-history reconstruction, receiver/cockpit restarts and clean shutdowns.

- Record each completed functional-soak cycle with a fresh observation, including the final cycle. Preserve missing evidence and screen retained run reports without publishing raw health content.

- Keep raw MCP HTTP inventory available while unrelated derived queues catch up. Certify initial history, receiver identity and raw snapshots, preserve healthy caching and keep agent-scoped reads strict.

- Coordinate health-side metadata writes with bounded startup indexing and backfill transactions. Preserve caller-owned transactions, exact source snapshots and visible fatal errors; active HTTP availability remains under validation.

- Stop soak startup on explicit indexing errors and retain bounded metadata-safe diagnostics for failed active HTTP reads. Require actual readiness booleans, preserve original failures and keep ordinary startup deadlines and polling cadence.

- Exercise the current MCP readiness check in monitoring fixtures and close the native-turn proof fixture's SQLite connection deterministically, preserving all evidence assertions.

- Show fresh, read-only native agent observations while initial history indexes. Keep task text, history totals and workflow actions unavailable, with truthful keyboard-reachable loading states on every view and normal behavior restored after coherent data arrives.

- Keep locally queued and in-flight derivation with its worker, fence source commits through queue publication, and bound fair repair batches. Preserve external-writer reconciliation and truthful unavailable reads while growing-trace latency remains under validation.

- Publish ingested span identities atomically, coalesce already-completed derived repairs, reuse bounded sanitized per-trace facts and connection-local aggregation state, and skip provably empty MCP execution joins. Preserve redaction, source ownership and snapshot certification; retain failed cadence measurements while full resource acceptance remains open.

- Reuse qualified retry references and index exact bounded linked-log lookups during Activity replay. Preserve source semantics and disclose the index footprint and write cost; complete-monitor resource acceptance remains separate.

- Put recorded edits, paths, checks and issues before agent claims in the session Overview, with explicit evidence coverage. Share UI-free source preparation with headless consumers and fence optional native log batches to the receiver inside their write transaction.

- Freeze explicitly mapped read-only Git observations in Review and prepare editable continuity drafts with explicit approval. Preserve authored task fields and decisions; qualify bounded path-overlap/check chronology and fence every contributing source through copy and export.

- Attribute Findings rows, counts and source reads to each recorded occurrence in one snapshot. Rebuild invalidated evidence after old-writer changes and restart. Read exact sources with `s`; preserve capture-policy fences through previews, copy and export.

- Share typed, bounded operation facts across Review, error reminders and Activity failure grouping. Preserve command/output provenance and exact ownership; require complete redacted-safe inputs before grouping or observing later matching success. Rebuild older activity/result projections through the resumable history queue.

- Share bounded static session preparation across the Agents roster and Workflow while recomputing health and attention. Honor fresh capture revocation in paused inspectors, retained prompt/evidence buffers and in-flight AI summaries; retain exact receiver/producer/worker/session boundaries.

- Batch bounded session identity, label and uncovered-log reads in one source snapshot. Preserve older uncovered errors, typed recovery references and nullable ownership; record the paired latency gain and still-open resource targets. Share scoped MCP grouping between complete inventory and bounded page selection; preserve both measured latency-tail results and unchanged ownership/metric semantics.

- Investigate exact recorded paths and literal command/instruction phrases across retained indexed history with `agenturm investigate`, Ctrl+F and Activity History. Keep source navigation pinned to receiver and full execution identity, with bounded paging, keyboard reading and sticky capture revocation.

- Explain per-tool loaded-window outcome/latency denominators and selected task cache/usage limits. Keep optional exact-model configured estimates separate from reported cost, skip unchanged bounded formatting, and clear usage modals on live Feed capture or receiver changes.

- Share durable attention with a headless watcher and bounded opt-in native lifecycle bridge. Preserve exact pending/resolved requests beyond recent Activity, use one overlay in Agents/Review/Workflow, freeze Pause while honoring revocation, and defer notifications when clock, identity or coverage is incomplete.

- Reuse read-only leases for the background compatibility watcher’s empty probe, releasing them before transactional repair. Preserve the polling interval, bounded drain and live external-writer invalidation.

- Keep MCP scope, call identity, hydration and execution enrichment in one source snapshot. Separate producer/worker/session/server collisions, retain ambiguous calls, and expose typed recorded payloads without borrowing trace-root ownership.
- Retry native batches after partial storage failures; fence stale collector positions and file replacements. Persist internal-review capture revocation, scrub derived text atomically and reject content-bearing legacy writes to those sources. Upgrade all collectors that share the database.
- Index MCP and connection lookups, bound original-task reads, share fair atomic history batches and reuse bounded read-only metadata connections. Record the healthy retained-history measurements and the still-open resource targets.
- Use denser three-line wide Agents rows and reuse Workflow's installed widget tree while preserving short-terminal hierarchy, keyboard navigation and selection.

- Preserve whole-turn identity, recorded step membership, checks and usage when saving terminal Review into a task. Reject contradictory frozen scopes; keep older inconsistent links readable while withholding ambiguous totals until explicitly relinked or removed.
- Make Workflow's Shift+R bulk-review action respond to the uppercase key sent by real terminals. Defer HTTPS handler setup during local HTTP polling while retaining standard HTTPS verification and redirect refusal.
- Add an isolated complete-monitor soak with native ingestion, real terminal interaction, exact review/approval gates, reconnect and shutdown checks, retained-history load and matched polling measurements. Record the completed hour and remaining resource costs in the validation report.

- Recover real native Review evidence: current Codex text/file/command shapes, safe check recognition, preserved operation results, bounded request/update context and readable unclassified commands. Add explicit OpenCode user-turn review alongside unchanged exact-step selection, with authoritative parent membership and conservative partial usage.
- Index source Activity and MCP candidates, keep per-run numeric/live metadata projections, and decode recent session payloads instead of full historical summaries. Preserve source ownership and text in one SQLite snapshot; rebuild interrupted history projections in background batches with readiness/progress.
- Move managed telemetry to private common state storage; generate local tokens, validate Host/Origin, refuse credential-bearing redirects and broaden native secret redaction while preserving JSON primitive types. Add explicit non-destructive SQLite migration and 14-day retention only for genuinely new managed stores.
- Separate unknown status from actionable attention and stop shared-daemon activity from implying session progress/liveness. Add recent/history completion filtering, frozen-ID bulk review, graceful receipt draining, direct Review JSON task links and truthful bounded `--once` statuses.

- Add headless `agenturm review` for one explicit producer/agent/session/trace, with bounded paging, receiver identity checks and the same evidence projection as terminal Review. Keep captured claims separate from recorded check results and disclose partial coverage.
- Copy readable frozen evidence briefs, retain `j` Copy JSON, and preview non-overwriting private Markdown/HTML receipt pairs. Recheck identity-level capture policy across run changes, reads, formatting and export confirmation.
- Exclude recognized informational commands from validation counts, share modifying-edit facts between Workflow and Review, and refresh exact-run lifecycle/usage alongside evidence. Require complete producer/agent/session ownership before allocating whole-trace facts; bound later-edit reference expansion.

- Limit Agents error reminders to unseen, concrete evidence in the two most recently active conversations per project/runtime. Keep workers with their parent, suppress reminders after matching later success, and persist viewed-error receipts without clearing task outcomes or approvals. Retain all captured error history in Activity and Traces.

- Replace the narrow agent-session dropdown with a centred, searchable chooser that shows task titles and runtime/project/identity context, with arrow-key selection, explicit apply/cancel and exact worker scoping.

- Give alternating agent blocks a subtle theme-aware background shade while preserving spacing, hierarchy guides and the stronger selection highlight.

## Agenturm 0.2.3

- Fix branch priority for completed parents with running or attention-needing descendants without changing the parent’s own displayed outcome.
- Prevent Claude local-only caveats, control envelopes and stdout/stderr from starting a running turn, replacing a completed root, or clearing a pending request. Preserve real continuations, mixed requests, raw activity and metadata-only capture behaviour.
- Include the roster readability, three main scan states and stable first-request identity changes from the unpublished candidates below.

0.2.1 and 0.2.2 were release candidates superseded before publication. Restart Agenturm and any separate receiver after upgrading.

## Agenturm 0.2.2 (unpublished candidate)

- Give the Agents roster quiet whitespace, aligned task/source lines, and four-cell hierarchy indentation with continuous ancestor guides.
- Remove striped bands, duplicate selection arrows, recent-activity text, and repeated parent-not-reported boilerplate from roster rows.
- Use three main scan labels: In progress, Needs attention, and Ready for review. Keep lifecycle/process evidence precise in the inspector.
- Count unavailable status as a status check, separate from actual input requests, errors, and desktop notifications. A connection alone is not an active task.
- Exclude Claude Code local-command caveats, control envelopes, and local stdout/stderr from task identity, including canonical truncated caveats in old labels. Preserve raw prompt records.
- Retain completion outcomes for parents with working children, stable selection during refresh/resize, and keyboard branch navigation at compact sizes.

Includes the stable task identity and documentation changes prepared for the unpublished 0.2.1 candidate below. Restart Agenturm and any separate receiver after upgrading. No automatic model calls or database migration are introduced.

## Agenturm 0.2.1 (unpublished candidate)

- Keep Agents task labels anchored to the first substantive captured request, so model switches, acknowledgements, and later follow-ups do not rename the work.
- Preserve original prompts and per-turn requests while keeping recent activity separate from the session identity.
- Recover initial task identity from a bounded prefix of large native session files and retain it through receiver restarts and stored history.
- Prefer the first substantive OpenCode request over generated titles, with bounded identity reads and cache invalidation on database replacement.
- Preserve exact worker scope, metadata-only capture, and internal-review redaction for the new identity metadata.
- Refresh the README and add a task-led website walkthrough, actual terminal captures, a captioned video, and a written transcript.

Restart Agenturm and any separately running receiver after upgrading. Task labels remain local; AI summaries are still explicitly requested. Existing capture and memory-stability limits continue to apply.

## Agenturm 0.2.0

- Make prompt browsing work directly with arrow keys, provide persistent F1 help, and preserve navigator/reader focus across section changes and resize.
- Restore terminal settings on external SIGINT/SIGTERM, preserve prior signal handlers, and return meaningful interrupt, termination and failure exit statuses.
- Add a workflow inbox for waiting requests, failures and agent-reported completion, with opt-in local notification delivery and explicit acknowledgement.
- Keep selected work and reading positions stationary during background refreshes, and clarify current work versus agent-reported completion.
- Add exactly scoped, lazy recorded-work review with check outcomes, later edits, bounded paging and frozen copy/export.
- Persist local attention acknowledgements and desktop delivery claims with stable request/run identities, silent restart inventory and seen-but-pending requests.
- Add structured saved-task briefs, immutable decision versions, explicit excerpt drafts, native lifecycle links and continuity CLI commands.
- Keep saved links and usage separate across receivers/producers, preserve old notes-only databases, and provide an explicit pre-migration SQLite backup command.
- Offer opt-in bounded repeated-work observations in Findings, with polling exclusions and captured-window qualifications.
- Reorganize the session inspector into Overview, Prompts, and Details, with recent agent-reported progress before history and a selectable, wrapped prompt reader.
- Separate known runtime context from requests, preserve the original captured text, and keep meaningful task descriptions through short follow-up replies.
- Correct worker evidence and usage attribution, load bounded history for quiet sessions, and preserve prompt selection and reading position during updates.
- Separate agents with alternating row backgrounds and extra spacing on roomy terminals; keep compact rows, prioritize working and attention counts, honor collapsed branches, and reveal hidden children during navigation.
- Support a usable 60×18 inspector with a clear resize message below that minimum.
- Give the inspector a native keyboard tab strip, visible focus, scoped Tab/Shift+Tab navigation, and preserved reading positions between sections.
- Reduce startup history-query work and keep available live agents visible when stored reads are delayed, with explicit missing/stale evidence and safe filter-scoped retention.

Restart Agenturm and any separately running receiver after upgrading. The release remains Python-based; the experimental Rust ingestion change was reverted.

Known limitation: a mixed headless 20-minute validation run showed RSS rising from about 70 to 125 MiB despite bounded review caches and stable sampled descriptors. Memory stability remains under investigation; see the [validation report](docs/rigorous-validation.html).

## Agenturm 0.1.7

- Reduce local monitoring resource usage, load expensive view data on demand, and index source lookups to avoid startup timeouts.
- Show truthful connection/loading progress, retry feedback, and a Retry now action without claiming an empty session list before data arrives.
- Make session inspectors readable with bounded, indented previews and full recorded evidence available in Activity.
- Add working-first, updated-time, and status sorting, red error filters, and clearer failure investigation.
- Show tokens and cost for each task's latest recorded run; keep input/output and cached-input breakdowns in the inspector, with exact values under `u`.
- Improve compact layouts, keyboard navigation, copying, and pausing live updates without losing the selected session.

Restart Agenturm after upgrading. Restart any separately running receiver as well so it serves the new task-usage fields.

## Agenturm 0.1.6

- Show exact recorded delegations as an expandable agent tree, with a flat fallback, subtree activity/attention summaries, and canonical child inspection.
- Discover Codex subagent rollouts, Claude Code subagent sidecars, and OpenCode child sessions; keep forks and unlinked observations distinct from delegated workers.
- Persist normalized agent identities and bounded relationship provenance in additive SQLite tables, with `/api/hierarchy` and exact/subtree scope parameters for Activity, MCP, Traces, and Findings.
- Add explicit SDK/OTLP hierarchy attributes and document runtime capabilities and limitations.
- Add an Updated ↓/↑ sort control (and `o` shortcut) that always keeps working sessions first and terminated sessions last, with updated-time ordering inside each group.

## Agenturm 0.1.5

- Install only the `agenturm` command; remove the legacy `agent-observatory` and `agent-goechala` entry points.
- Show recorded reasons when a session fails.
- Make attention states actionable and evidence-based, and persist dismissed attention failures.
- Avoid caching inspector text at a hidden-pane width.
- Refresh the terminal walkthrough media.

## Agenturm 0.1.4

- Rework the terminal cockpit with a compact status overview and a separate, clearly framed view navigator.
- Keep the agent list uncapped, add Recent / Active / All filtering, and surface recorded prompts and activity in the inspector.
- Capture OpenCode user prompts locally when detail capture is enabled; metadata-only mode continues to omit prompt content.
- Improve MCP evidence, session prioritization, responsive navigation, themes, and graceful shutdown.

## Agenturm 0.1.3

- Rename and brand the terminal monitor as Agenturm, with a tower identity and walkthrough.
- Refresh the TUI with the Alpine Ember theme and tower mark.
- Keep selected Activity filter labels and keyboard shortcuts visible.
- Improve ADK protocol span handling and clarify release tagging for the renamed package.

## Agent Observatory 0.1.2

- See the GitHub releases for earlier release notes.
