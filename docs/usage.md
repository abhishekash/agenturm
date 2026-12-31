# Using Agenturm

Agenturm is a **local coding-agent review inbox** and terminal observability cockpit. It opens on the **classic Agents roster** by default. The optional decision-first Home (`AGENTURM_DECISION_HOME=1`) answers three questions from retained local evidence: **who needs me**, **what changed**, and **what should I check**. It is not an agent orchestrator, test runner or CI service. See [scope and non-claims](#scope-and-non-claims) and the [R2 runtime compatibility matrix](reviews/decision-compatibility.md) ([offline HTML](reviews/decision-compatibility.html)).

## Optional decision-first Home

Set `AGENTURM_DECISION_HOME=1` to open the opt-in decision-first Home instead of classic Agents. The rest of this section describes that opt-in view.

### Who needs me?

`Needs a response` leads Home with recorded requests waiting for your response. Each row is one exact run or worker owner and shows a safe task label, project and runtime context, a plain-language reason, the recorded time and the one action `Enter` will take. Workers keep their own rows and never inherit a parent or sibling session's evidence.

A recorded wait is not inferred from silence. `Capture` attention, such as a partial page or a metadata-only gap, is available under its own filter (`4`) and never crowds the primary run queue. A recorded check failure, source read failure and agent lifecycle failure stay distinct; `unsupported`, `metadata_only`, `unavailable`, `partial`, `unknown`, `inferred`, `withheld` and stale states are not collapsed into zero, failure or success.

Opening the Home page from saved history does not answer a request, widen a grant, start collection, read native transcripts, probe a terminal route or execute a command. Request actions are explicit, and the default saved-history inbox snapshot attaches no verified live terminal route.

### What changed?

When you return to a history with new activity, the `While away` summary shows changes since your last deliberate review baseline: waiting, finished, recovered and needs-verification changes. A first visit with no changes does not fabricate a backlog.

- Press `w` (`View changes`) to open the change drill-down. In the drill-down, `↑`/`↓` or `j`/`k` move, `Enter` folds or unfolds a group, `m` marks the selected group or entry reviewed, `M` marks all displayed changes reviewed, and `Esc` returns to Home.
- From Home, `m` (`Mark reviewed`) marks the currently displayed changes reviewed and advances that displayed baseline; on a first visit with changes the same control starts tracking. `u` (`Undo`) restores the previous baseline and revokes only the keys added by the latest review.
- Opening Home or viewing changes does not clear them. A change that arrives during an acknowledgement stays pending. If the displayed change list is partial or truncated, whole-display marking is refused with a note to review individual items; use `w` and mark the specific group or entry instead.
- If review state is read-only or damaged, changes remain visible but `m` and `u` fail closed with a notice. Review state is stored in private sidecar files beside the history database (see [privacy and safe sharing](#first-use-access-privacy-retention-and-safe-sharing)); it never changes verification, evidence or the underlying request.

### What should I check?

Press `Enter` on a row to open its decision review. The review leads with the answer and retained-evidence boundary:

- plain-language decision status and headline;
- `Retained evidence only · checkout not verified`;
- subject, owner, recorded time, recovery state (including a linked earlier failed attempt recovered by a later pass), reported target when disclosure allows it (otherwise an explicit withheld reason), missing cause, recommended check and coverage;
- recorded checks with their timing beside artifact linkage (exact source link, different revision, timing only, conflicting or absent);
- linked incidents and later attempts, then actions: `Enter` for the primary action, `V` for `Review the work`, `2` for `Work log`, and `#` for technical provenance.

`#` shows exact references (source, session, event, revision, snapshot and recorded note) only inside that explicit technical view. Ordinary rows keep raw identifiers, paths, commands and payloads out. `Esc` closes provenance first, then returns to Home with the same selection, filter, scroll and order; if the origin run left the page, the nearest recorded row is kept and Home says so.

Each row advertises one safe next action:

| Selected run | Action shown | What activation does |
| --- | --- | --- |
| Pending request, no verified live route | `Read the request` | Opens the recorded request in saved evidence when it is still in the loaded page. It never guesses a terminal, answers the request or executes a command. |
| Pending request, verified live route attached by the shell | `Return to the agent` | Uses only the typed verified route after the shell's immediate fresh recheck; never auto-executes. This route is not attached to the saved-history inbox snapshot. |
| Pending request with copy fallback | `Copy resume command` | Copy-only fallback for a verified exact main-session request; the screen never runs the command or approves the request. |
| Recorded failure (run or worker) | `Recorded failures` | Opens the exact recorded failure scope and snapshot without widening to a sibling owner. |
| Running, completed, stale-check or recovered run | `Review the work` | Opens exact-owner review chronology; a worker never inherits a session view. |
| Capture or summary coverage gap | `Check capture status` | Opens collection diagnostics; it does not enable capture or change collection scope. |

With no attached verified live route, the review states `No live terminal route was verified.` If a return or copy action is activated without an attached route, the shell reports `No verified native route is attached to this read-only inbox snapshot; no command was executed`. A worker, ambiguous target, vanished target, unsupported source or unavailable platform stays an explicit limitation. Copying a resume command never resumes the conversation.

### What finished means

`Recently finished` is a narrow retained-evidence label, not a correctness or checkout claim. It appears for a completed run with a recorded passing check or a passing verdict for the exact recorded revision, with no later-change warning. `Ready for review` keeps completed work that needs judgment: a check that passed before a later reported change, a recorded failed check or tool action, a failed or interrupted run, and unknown or partial verification.

A recorded pass describes the recorded revision and scope only. It never verifies the present worktree, proves an independent check ran, certifies a release, or establishes that unrecorded work was absent. The run detail always carries `Retained evidence only · checkout not verified`; `current_worktree_verified` is always false.

## Open the cockpit: default, saved database and switches

### Default local classic Agents

```sh
agenturm
```

The local cockpit opens the classic Agents roster by default from the managed history. To use the optional decision-first Home instead, set `AGENTURM_DECISION_HOME=1` before launching. Live discovery and backfill remain governed by the existing collection and privacy rules; opening, filtering, refreshing, marking reviewed or reviewing a row does not itself start collection or read native transcripts.

To inspect one explicit saved history file:

```sh
agenturm cockpit --db ./history.sqlite
```

An explicit `--db` path opens in saved-history mode: classic Agents by default, or the opt-in decision Home when `AGENTURM_DECISION_HOME=1` is set. In saved-history mode the header reads `Saved history`, the first-use status reads `Saved history only`, and `R` refreshes saved history. Live discovery, collection and the optional tracing setup are disabled for that launch. `agenturm inspect --db ./history.sqlite` opens the same explicit saved history UI. Reading a saved page leaves the database's observations and collection scope unchanged.

### Decision Home opt-in, classic override, legacy opt-in and remote limit

```sh
AGENTURM_DECISION_HOME=1 agenturm
AGENTURM_CLASSIC_HOME=1 agenturm
AGENTURM_EVIDENCE_INBOX=1 agenturm cockpit --db ./history.sqlite
```

- `AGENTURM_DECISION_HOME=1` opts into the decision-first Home for that launch. Remove the variable to restore the classic Agents default on the next launch. Accepted truthy values are `1`, `true`, `TRUE` and `yes`.
- `AGENTURM_CLASSIC_HOME=1` remains supported as an explicit classic override and takes precedence over the decision Home.
- `AGENTURM_EVIDENCE_INBOX=1` opens the older opt-in review inbox (accepted values `1`, `true`, `TRUE` and `yes`). It shows one row per run with its own filters and actions; raw identifiers stay behind `#` in its inspector. If both variables are set, the legacy inbox takes precedence at startup.
- Remote attach (`agenturm cockpit --endpoint ... --token-file ...`) and broker cockpit clients keep the classic Agents view and their limited metadata reader.
- Press `Esc` from the opt-in decision Home to return to the classic Agents view in the same session. In the legacy opt-in inbox, `Esc` from the queue returns to Agents.

Rollback is local and requires no migration: switch the variable or launch the previous binary against the same history. No inbox action changes schema, retention policy, saved preferences, content grants or stored observations. Review sidecars described below are additive local files; leave them in place to preserve your reviewed baseline.

### Decision Home keys (opt-in)

The decision Home footer is compact; press `?` or `F1` for the full current keymap. Classic Agents keeps its own keymap. Text-entry focus suspends these plain shortcuts.

| Key | Action |
| --- | --- |
| `↑`/`↓` or `j`/`k` | Move between runs |
| `Home`/`End`, `PageUp`/`PageDown`, `Tab`/`Shift+Tab` | Move within the Home list or between sections |
| `Enter` | Open the selected run's decision review, or activate the advertised action; in the change drill-down, fold or unfold a group |
| `Esc` | Close privacy details or provenance; return to Home with the same selection/filter/order; from Home, return to classic Agents; from the change drill-down, return to Home |
| `w` | `View changes`: open the `While away` change drill-down when a summary is present |
| `m` | `Mark reviewed` the displayed while-away changes (or start tracking on a first visit); in the drill-down, mark the selected group or entry |
| `M` | In the change drill-down, mark all displayed changes reviewed |
| `u` or `U` | `Undo` the latest review; the while-away summary returns |
| `R` (also `r`) | Refresh the loaded page from saved history; preserves selection and filter, and does not run collection |
| `f` | Cycle the filter |
| `0` `1` `2` `3` `4` | Direct filters: All, Needs you, Review, Working, Capture |
| `#` | Show or hide technical references in the run detail; in the legacy opt-in inbox inspector, toggle notes and references. Ordinary Home rows never paint raw identifiers. |
| `i` | Open read-only privacy details; `i` or `Esc` closes them; `↑`/`↓` or `j`/`k` and `PageUp`/`PageDown` scroll |
| `?` or `F1` | Help |
| `q` | Quit the cockpit |

Counts and filter scope stay visible in the header/status line. A bounded page is marked `Partial history`. If review state is read-only, the screen says changes are shown but cannot be marked reviewed; no silent write occurs.

## First-use strip, optional setup and local tracing

The first Home frame is useful before any setup is requested. A compact nonblocking privacy strip sits at the bottom (`Privacy · local history can contain private prompts and tool output · i details`). `i` opens read-only guidance covering local prompts, retention and cleanup, and exports; it creates no grant, changes no settings and is not an acknowledgement wall.

On a first interactive live launch, the optional `Local tracing` offer appears **after** Home has presented useful content or status:

- Press `E` to enable local OpenTelemetry traces and metrics for detected, supported harnesses.
- Press `S` to skip future prompts.
- Press `Esc` to decide on your next launch.
- Press `Ctrl+P` and search for `Manage local tracing` to open the picker again.

The picker leaves harness settings untouched until you explicitly apply. Use `↑`/`↓` to select a row and `Space` to include or exclude it; `Enter` applies the draft and `Esc` discards it. Each row reports its own result. Start a new harness session after applying, and keep the cockpit or its collector running while using that session. `Configured · next session` records a settings change; the picker checks the local receiver when enabling a harness. Open **Traces** and **Metrics** to inspect received data. An older managed trace-only setup shows `Add metrics on apply` when an upgrade is available.

| Harness | Verified setup version | What enabling changes |
| --- | --- | --- |
| Claude Code | 2.1.331 | Enables native beta tracing in user settings and points trace and metrics exporters at the local collector. [Claude Code monitoring](https://code.claude.com/docs/en/monitoring-usage) |
| Codex | 0.172.0 | Adds native OTLP/HTTP trace and metrics exporters to user configuration. [Codex configuration](https://developers.openai.com/codex/config-reference/) |
| OpenCode | 2.2.5 | Adds a local server plugin that records prompt admission and a prompt count with its session ID. [OpenCode server hooks](https://opencode.ai/docs/build/plugins/server) |
| Pi | 1.7.0 | Adds a local extension that records a span and a duration measurement for each completed agent run with its session ID. [Pi extensions](https://docs.pi.dev/latest/extensions) |

Pi and OpenCode send structural spans and measurements without prompt text, arguments or tool results. Turning either off removes its Agenturm extension. For Claude Code and Codex, turning tracing off removes Agenturm's exporter settings. The picker leaves conflicting settings in place and explains disabled rows. Codex batches exports and a short-lived session can exit before a batch arrives. Other versions require qualification; Kiro appears read-only and its trace setup is unavailable. These verified setup versions are not live reader qualification.

The collector accepts OTLP/HTTP on loopback at `/v1/traces`, `/v1/logs` and `/v1/metrics`. The embedded collector defaults to port `14318`; `AGENTURM_OTLP_PORT` selects a different local port. The receiver is loopback-only; payload and log text capture require separate explicit permission and an owner-only token file. See the [receiver guide](receiver.md).

## Metadata limits and partial history

- **Bounded page:** the decision Home reads at most 24 sessions, up to 500 observations per session and up to 128 owner rows per page. Omitted sessions, truncated observation pages and bound-limited owner/task expansion set `Partial history` or an explicit coverage note. A missing row can be page or capture truncation, unsupported capture or an absent event; do not turn that into an agent-failure conclusion.
- **Missing facts stay missing:** where metadata did not capture a path, command, directory, exit code or arguments, rows say so rather than guessing. Exact owner identity is `(source, session, worker)`; associations are never invented from title or session alone, and a worker never inherits a session view.
- **Safe labels:** ordinary views show task, project basename, runtime and safe worker labels, recorded times and one typed action. Raw source, session, worker, turn, event and operation identifiers stay out of ordinary rows and appear only behind `#` in the run detail.
- **Metadata-only and capture gaps:** permission denied, metadata-only, unavailable, partial, unsupported, unknown, inferred, withheld and stale states stay separate. Opening saved history or diagnostics does not change collection scope or enable capture.
- **Native backfill:** Agenturm backfills up to the 10 most recently updated native sessions per runtime within the last 48 hours. Older and out-of-cap sessions remain readable in History wherever Agenturm already holds evidence. Opening saved history leaves collection scope unchanged; there is no older-backfill override.
- **Task labels:** explicit native names and saved task titles win. On Linux and macOS, `AGENTURM_INFER_TASK_NAMES=1` opts in to showing one bounded first-request line (at most 80 characters) as the task label for native sessions that record no explicit name; that label may appear in screenshots.

## Scope and non-claims

Agenturm describes retained local evidence. It is intentionally limited:

- **Local review inbox, not an orchestrator.** It does not launch, steer, pause or approve agents; answer requests; execute a copied resume command; rerun checks or tests; or verify the present worktree, checkout or release.
- **Evaluation imports, not experiment execution.** `agenturm import-evals --file results.json --db ./history.sqlite --source-id otlp.example` and `agenturm evals --db ./history.sqlite --source-id otlp.example` inspect existing imported evaluation outcomes. They do not run evaluations, experiments, benchmarks or agents.
- **Structural OTLP inspection, not automatic instrumentation.** `agenturm run` and `serve-traces` receive OTLP/HTTP traces, logs and metrics and inspect a narrow structural span projection. The program must already use an OpenTelemetry SDK and OTLP exporter, or you must explicitly configure one of the supported harness tracing setups. Agenturm does not inject instrumentation, patch the program or turn payload capture on implicitly; private payload/log capture has separate permission and token controls.
- **Not a CI substitute.** Recorded checks, review receipts, decision verdicts and `Recently finished` rows describe retained evidence for a recorded revision and exact scope. They do not run CI, certify the present checkout, provide independent attestation or certify a release.
- **No productivity claim.** Human value is unmeasured; the [blinded decision trial](usability/decision-trial.md) and operator pilot are not run. Automated PTY stories, synthetic fixtures and the [R2 compatibility matrix](reviews/decision-compatibility.md) are not human evidence or live qualification: R2 reports **0 live-qualified** cells, most cells `unknown` or `synthetic-only`, some `unsupported`, and Kiro native permission capture unrun. No time-saved, adoption or productivity claim is made.

## First-use access, privacy, retention and safe sharing

Full boundaries are in [privacy and capture boundaries](privacy.md) and [local prompt history](default-prompt-history.html).

### First-use access and revocation limits

- The first-use privacy strip is nonblocking; `i` opens static read-only guidance and changes no setting, capture or grant.
- On Linux and macOS, local prompt history opens without an enable step, display timeout or acknowledgement, including after a prior content revocation. Prompts are bounded and terminal-sanitized, not heuristically secret-filtered; exact source, session and event checks still apply.
- Tool payloads, commands, edits, telemetry and evaluations keep separate permissions. A grant is exact to one content kind and source.
- `agenturm content revoke --db ./history.sqlite --source-id <source-id>` revokes other private-content access for that source, such as tool payloads. It does **not** disable local prompt reading on Linux or macOS and does **not** erase native logs or stored history. Opening the inbox, previewing content or exporting never creates or widens a grant.

### Retention and cleanup

- Managed collection retains evidence indefinitely until a retention limit or explicit cleanup removes it; standalone receivers and imports leave retained evidence in place.
- Inspect saved policy with `agenturm retention status --db ./history.sqlite`. Preview cleanup with `agenturm storage cleanup --dry-run --db ./history.sqlite` and apply only after reviewing the returned short-lived preview token: `agenturm storage cleanup --apply --use-saved --preview <token> --db ./history.sqlite`. Back up the history and workspace first.
- Retention is **logical deletion, not guaranteed secure erasure**. Deleted content may remain in SQLite free pages, journals, filesystem snapshots or backups. Protect the database, native logs, review sidecars and backups as sensitive files.
- `Mark reviewed` and the while-away baseline live in private sidecar files beside the history database (`<history>.decision_visits.json` and `<history>.decision_bookmarks.sqlite`). They store bounded exact-identity review metadata, counts and timestamps, not task labels, prompts, paths, commands or payload text; keep them with the database as sensitive project metadata. Revoking content access does not erase them.

### Safe sharing

- Native session records, telemetry, prompts, commands, paths, tool inputs/results and evaluation details can all contain private project data. Treat the local database and its backups as sensitive.
- Press `x` for the export privacy preview. No file is created until explicit confirmation. Exports include currently loaded selected evidence, not complete session history, can contain private recorded text and are **not** an additional redaction pass. New files are owner-only and existing files are not overwritten.
- Review evidence and exports before sharing; screenshots can include task labels. The local `ui.json` preferences file stores only the selected theme; `AGENTURM_UI_PREFERENCES=0` disables persistence, including the separate review-visibility toggle. It does not store searches, scope, filters or credentials.
- Local inspection introduces no cloud service, model call or website upload. The receiver is loopback-only; the local token is not a sandbox against other processes running as the same OS user.

## Recent backfill and saved history

Agenturm backfills up to the 10 most recently updated native sessions per runtime, within the last 48 hours. Older and out-of-cap sessions remain readable in History wherever Agenturm already holds evidence. Opening saved history leaves collection scope unchanged. There is no older-backfill override.

Open **Work log** (press **2** from the classic Agents view, or **2** in a decision review detail) for backfill state and the current phase. Press **C** while the Work log table is focused to cancel a running backfill. The collector stops at a page boundary and keeps the evidence and checkpoint already committed. Agenturm retains collected evidence indefinitely and reads native sources without modifying them.

## Recorded findings and collection diagnostics

**7 Recorded findings** shows grouped recorded failure metadata across authorized sources. It is not live collector health. On an exact occurrence, press **s** only when the receipt offers a source route; the existing proof and content-grant checks still apply and no capture is enabled by opening a receipt. Where no route is offered, the receipt states only what the reader can establish: **Recorded metadata only**, **Not captured**, **Unsupported for this evidence**, **Source unavailable** or **Permission required**; otherwise it gives one truthful generic state and one safe next action to check the owning agent or configured exporter.

**d Collection diagnostics** opens the collection-status report: source read errors, saved-history state, freshness/coverage and the recent-backfill limit. A source collection error is shown separately from recorded agent failures, and source errors stay visible alongside the failed session. Opening saved history, or this report, does not start collection or change collection scope.

## Storage budget preferences

Use the storage commands to inspect a history, save a budget preference, and preview cleanup without changing data:

```sh
agenturm storage configure --profile balanced --max-size-mib 250 --db ./history.sqlite
agenturm storage status --db ./history.sqlite
agenturm storage status --db ./history.sqlite --json
agenturm storage cleanup --dry-run --db ./history.sqlite
```

`configure` writes a saved preference. A profile preset resets an earlier size override; an override supplied with the preset wins, while an override by itself keeps the selected preset. Run `status` again after restarting Agenturm to verify the saved preference. To change it, configure another preset or pass a new `--max-size-mib` value. The Settings screen also has a deliberate two-step profile save; **Esc** cancels a staged choice, and preview/navigation do not save it. The available presets are `lightweight`, `balanced`, and `observatory`.

The saved byte limit and pressure warning are **advisory only**. They report measured physical allocation against the saved budget; warnings include the exact overage. Saving does not activate retention, delete data, schedule a job, checkpoint SQLite, or throttle collection. The separate active policy shown by status continues to control automatic maintenance.

To reclaim free pages, stop Agenturm processes using this history and run `storage compact --if-over-budget --dry-run` first. The apply command checks the saved limit and skips work without a finite limit, below budget, or when no free pages exist. It never expires observations and cannot shrink live data. It is safe to schedule in an offline maintenance window.

To delete expired observations, explicitly initialize workspace protection for a history that has never tracked pins, review a saved-policy cleanup preview, then apply the returned short-lived preview token. Cleanup uses the preset's age limits and may delete eligible history even below the byte budget. Missing or unverifiable saved-task or pinned-evidence state blocks deletion. Back up the history and workspace first. See the [offline storage guide](storage-preferences.html) for exact commands and retention limits.

If measurement or saved preference state is unavailable, status reports `unknown` with a reason rather than treating it as zero or unlimited. Unlimited is shown only for an explicitly unlimited saved budget. Configure writes can be refused when the database is read-only, busy, unsupported, or the request is stale; a refused write leaves the previous saved preference in place. See the [offline storage preferences guide](storage-preferences.html) for the complete command reference.

## Developer work log

The session inspector's **Work log** (key **s**, or **2** for all authorized sources) is a chronological account of what one agent did: the user request, file operations and reported edits, commands and checks with their results, MCP calls, worker delegation, permission requests, pull requests and the turn outcome. Start and finish records for one operation appear once; an unfinished operation stays **Started**.

The log uses retained evidence only. Where metadata did not capture a path, command, directory, exit code or arguments, the row says so instead of guessing, and no usage, cost, metric, host or trace rows appear (those keep their own views). Press **Enter** for the selected operation's recorded detail, **/** to filter the loaded actions, **f** to cycle Files, Commands, Checks, MCP and Errors, **W** to scope to the main agent or one worker derived from the loaded page, and **#** to show technical references. Private command, edit and MCP payloads still load only through the existing grant reveal (**C**/**e**/**M**) for the exact selected operation; the work-log page itself is filtered to work evidence before its limit, so telemetry cannot crowd it out.

## Recorded failures

Select a row in **Agents** and press **N** or choose **Recorded failures** in the command palette to start a search of the selected run's retained failure metadata. Press **Esc** to return to the same row and filters. An empty results page can still have more history to scan.

**E Failed/interrupted runs** filters the Agents roster. A run can complete after a failed check and passing retry and still have recorded failures. To filter the work log's loaded actions, use its separate **f → Errors** filter.

## Prompt history

Press **P** from the agent list or choose **Prompts** in the inspector. The latest request opens automatically; use **[** and **]** to move through the prompts. Local prompt text opens without an enable step, including after a prior content revocation. The reader stays open until closed or another prompt is selected; there is no display timeout or acknowledgement. Tool payloads remain separately permissioned.

The default live cockpit follows the bundled discovery roots. A managed collector supplies its own configuration. To pin an embedded cockpit to a custom collection, place the configuration in `live-sources.json` beside `history.sqlite`. If you previously used `sources.json` there to select live sources, copy it to `live-sources.json`. Explicit archive reads still use `sources.json` or `AGENTURM_CONTENT_CONFIG`.

See [local prompt history and privacy boundaries](default-prompt-history.html). Native prompt reading is available on Linux and macOS.

## Collect OpenTelemetry from a process

`agenturm run` starts a local receiver, configures standard OTLP/HTTP environment variables for the selected process, and stores the received data in a SQLite database:

```sh
agenturm run --db ./history.sqlite --source-id otlp.example -- ./your-agent
```

The selected program must already use an OpenTelemetry SDK and OTLP exporter. The launcher does not inject an SDK or modify the program. It forwards the program's standard input, output, exit status, and termination signals.

To send data to an already-running authenticated receiver instead:

```sh
agenturm run \
  --endpoint http://127.0.0.1:14318 \
  --token-file /path/to/receiver.token \
  -- ./your-agent
```

The receiver owns storage and source identity. See the [receiver guide](receiver.md) for authentication, JSONL watching, migration, payload-capture permissions, and retention details.

## Releases

The [changelog](../CHANGELOG.md) summarizes changes. Versioned notes for past releases are kept in [`docs/releases`](releases/).
