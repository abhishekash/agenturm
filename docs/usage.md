# Using Agenturm

Agenturm is a native Rust terminal monitor for local AI-agent sessions and
OpenTelemetry data.

## Start the monitor

Install Agenturm using the [installation guide](install.md), then run:

```sh
agenturm
```

The monitor discovers supported local Codex, Claude Code, OpenCode, Pi, and
Kiro sessions. It reads their existing records; it does not launch or control
those agents. Press **F1** in the monitor for keyboard help.

## Choose which agents send local traces

On the first interactive local launch, press **E** to set up OpenTelemetry traces and metrics or **S** to skip future prompts. Press **Esc** to decide on your next launch. Press **Ctrl+P** and search for **Manage local tracing** to open the picker again.

The first-run picker selects detected, supported harnesses. Use **↑/↓** to select a row and **Space** to include or exclude it. Press **Enter** to apply or **Esc** to discard the draft. Each row reports its own result. Start a new harness session after applying. Keep the cockpit or its collector running while using that session. **Configured · next session** records a settings change. Open **Traces** to inspect received spans and **Metrics** to inspect received measurements. In **Manage local tracing**, an older managed trace-only setup shows **Add metrics on apply** when an upgrade is available.

| Harness | Verified version | What enabling changes |
| --- | --- | --- |
| Claude Code | 2.1.331 | Enables native beta tracing in user settings and points the trace and metrics exporters at the local collector. [Claude Code monitoring](https://code.claude.com/docs/en/monitoring-usage) |
| Codex | 0.172.0 | Adds native OTLP/HTTP trace and metrics exporters to the user configuration. [Codex configuration](https://developers.openai.com/codex/config-reference/) |
| OpenCode | 2.2.5 | Adds a local server plugin that records prompt admission and a prompt count with its session ID. [OpenCode server hooks](https://opencode.ai/docs/build/plugins/server) |
| Pi | 1.7.0 | Adds a local extension that records a span and a duration measurement for each completed agent run with its session ID. [Pi extensions](https://docs.pi.dev/latest/extensions) |

Pi and OpenCode send structural spans and measurements without prompt text, arguments, or tool results. Turning either off removes its Agenturm extension. For Claude Code and Codex, turning tracing off removes Agenturm’s exporter settings. The picker leaves conflicting settings in place and explains disabled rows. The picker checks the local receiver when enabling a harness. Codex batches exports and a short-lived session can exit before a batch arrives. Other versions require qualification. Kiro appears read-only when detected.

The collector accepts OTLP/HTTP on loopback at `/v1/traces` and `/v1/metrics`. The embedded collector defaults to port `14318`; `AGENTURM_OTLP_PORT` selects a different local port. [OpenTelemetry OTLP specification](https://opentelemetry.io/docs/specs/otlp/)

## Recent backfill and saved history

Agenturm backfills up to the 10 most recently updated native sessions per runtime, within the last 48 hours. Older and out-of-cap sessions remain readable in History wherever Agenturm already holds evidence. Opening saved history leaves collection scope unchanged. There is no older-backfill override.

Open **2 Work log** for backfill state and the current phase. Press **C** while the Work log table is focused to cancel a running backfill. The collector stops at a page boundary and keeps the evidence and checkpoint already committed. Agenturm retains collected evidence indefinitely and reads native sources without modifying them.

## Recorded findings and collection diagnostics

**7 Recorded findings** shows grouped recorded failure metadata across authorized sources. It is not live collector health. On an exact occurrence, press **s** only when the receipt offers a source route; the existing proof and content-grant checks still apply and no capture is enabled by opening a receipt. Where no route is offered, the receipt states only what the reader can establish: **Recorded metadata only**, **Not captured**, **Unsupported for this evidence**, **Source unavailable** or **Permission required**; otherwise it gives one truthful generic state and one safe next action to check the owning agent or configured exporter.

**d Collection diagnostics** opens the collection-status report: source read errors, saved-history state, freshness/coverage and the recent-backfill limit. A source collection error is shown separately from recorded agent failures, and source errors stay visible alongside the failed session. Opening saved history, or this report, does not start collection or change collection scope.

## Storage budget preferences

Use the storage commands to inspect a history, save a budget preference, and
preview cleanup without changing data:

```sh
agenturm storage configure --profile balanced --max-size-mib 250 --db ./history.sqlite
agenturm storage status --db ./history.sqlite
agenturm storage status --db ./history.sqlite --json
agenturm storage cleanup --dry-run --db ./history.sqlite
```

`configure` writes a saved preference. A profile preset resets an earlier size
override; an override supplied with the preset wins, while an override by itself
keeps the selected preset. Run `status` again after restarting Agenturm to verify
the saved preference. To change it, configure another preset or pass a new
`--max-size-mib` value. The Settings screen also has a deliberate two-step
profile save; **Esc** cancels a staged choice, and preview/navigation do not
save it.
The available presets are `lightweight`, `balanced`, and `observatory`.

The saved byte limit and pressure warning are **advisory only**. They report
measured physical allocation against the saved budget; warnings include the
exact overage. Saving does not activate retention, delete data, schedule a job,
checkpoint SQLite, or throttle collection. The separate active policy shown by
status continues to control automatic maintenance.

To reclaim free pages, stop Agenturm processes using this history and run
`storage compact --if-over-budget --dry-run` first. The apply command checks the
saved limit and skips work without a finite limit, below budget, or when no
free pages exist. It never expires observations and cannot shrink live data.
It is safe to schedule in an offline maintenance window.

To delete expired observations, explicitly initialize workspace protection for
a history that has never tracked pins, review a saved-policy cleanup preview,
then apply the returned short-lived preview token. Cleanup uses the preset's
age limits and may delete eligible history even below the byte budget. Missing
or unverifiable saved-task or pinned-evidence state blocks deletion. Back up
the history and workspace first. See the [offline storage guide](storage-preferences.html)
for exact commands and retention limits.

If measurement or saved preference state is unavailable, status reports
`unknown` with a reason rather than treating it as zero or unlimited. Unlimited
is shown only for an explicitly unlimited saved budget. Configure writes can be
refused when the database is read-only, busy, unsupported, or the request is
stale; a refused write leaves the previous saved preference in place. See the
[offline storage preferences guide](storage-preferences.html) for the complete
command reference.

## Developer work log

The session inspector's **Work log** (key **s**, or **2** for all authorized sources) is a chronological account of what one agent did: the user request, file operations and reported edits, commands and checks with their results, MCP calls, worker delegation, permission requests, pull requests and the turn outcome. Start and finish records for one operation appear once; an unfinished operation stays **Started**.

The log uses retained evidence only. Where metadata did not capture a path, command, directory, exit code or arguments, the row says so instead of guessing, and no usage, cost, metric, host or trace rows appear (those keep their own views). Press **Enter** for the selected operation's recorded detail, **/** to filter the loaded actions, **f** to cycle Files, Commands, Checks, MCP and Errors, **W** to scope to the main agent or one worker derived from the loaded page, and **#** to show technical references. Private command, edit and MCP payloads still load only through the existing grant reveal (**C**/**e**/**M**) for the exact selected operation; the work-log page itself is filtered to work evidence before its limit, so telemetry cannot crowd it out.

## Recorded failures

Select a row in **Agents** and press **N** or choose **Recorded failures** in
the command palette to start a search of the selected run's retained failure
metadata. Press **Esc** to return to the same row and filters. An empty results
page can still have more history to scan.

**E Failed/interrupted runs** filters the Agents roster. A run can complete after
a failed check and passing retry and still have recorded failures. To filter the
work log's loaded actions, use its separate **f → Errors** filter.

## Prompt history

Press **P** from the agent list or choose **Prompts** in the inspector.
The latest request opens automatically; use **[** and **]** to move through the
prompts. Local prompt text opens without an enable step, including after a prior
content revocation. The reader stays open until closed or another prompt is
selected; there is no display timeout or acknowledgement. Tool payloads remain
separately permissioned.

The default live cockpit follows the bundled discovery roots. A managed collector
supplies its own configuration. To pin an embedded cockpit to a custom collection,
place the configuration in `live-sources.json` beside `history.sqlite`.
If you previously used `sources.json` there to select live sources, copy it to
`live-sources.json`. Explicit archive reads still use `sources.json` or
`AGENTURM_CONTENT_CONFIG`.

See [local prompt history and privacy boundaries](default-prompt-history.html).
Native prompt reading is available on Linux and macOS.

## Collect OpenTelemetry from a process

`agenturm run` starts a local receiver, configures standard OTLP/HTTP
environment variables for the selected process, and stores the received data
in a SQLite database:

```sh
agenturm run --db ./history.sqlite --source-id otlp.example -- ./your-agent
```

The selected program must already use an OpenTelemetry SDK and OTLP exporter.
The launcher does not inject an SDK or modify the program. It forwards the
program's standard input, output, exit status, and termination signals.

To send data to an already-running authenticated receiver instead:

```sh
agenturm run \
  --endpoint http://127.0.0.1:14318 \
  --token-file /path/to/receiver.token \
  -- ./your-agent
```

The receiver owns storage and source identity. See the [receiver guide](receiver.md)
for authentication, JSONL watching, migration, and retention details.

## Privacy

Native session records and telemetry can include prompts, commands, paths, and
tool results. Keep the local database private and review evidence before
sharing it. The [privacy guide](privacy.md) describes collection bounds,
redaction, exports, and retention limits.

## Releases

The [changelog](../CHANGELOG.md) summarizes changes. Versioned notes for past
releases are kept in [`docs/releases`](releases/).
