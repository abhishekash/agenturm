# Agenturm Rust 0.3.33

## Decision-first Home

Agenturm now opens on a decision Home built from retained local evidence. It answers three questions before the full archive is read:

- **Who needs me?** `Needs a response` leads with recorded requests waiting for your response. Running, review and recently finished work stay in their own sections, and capture coverage gaps stay under their own filter. Workers keep exact-owner rows and never inherit a parent or sibling session's evidence.
- **What changed?** `While away` compares the loaded page with your last deliberate review baseline. Press `w` to inspect waiting, finished, recovered and verification-gap changes, `m` to mark displayed changes reviewed and `u` to undo the latest review. Opening Home does not clear changes.
- **What should I check?** `Enter` opens a decision review that leads with the plain-language status, reason, recorded time, recovery, missing cause, recommended check, check timing beside artifact linkage and one safe next action. `#` reveals technical provenance only when requested.

`Mark reviewed` and the while-away baseline are stored in private local sidecar files beside the history database. They hold bounded exact-identity review metadata, counts and timestamps, never prompt, command, path or payload text. Read-only or damaged sidecars fail closed with a notice.

Classic Agents remains available with `AGENTURM_CLASSIC_HOME=1`, by pressing `Esc` from Home, or by launching the previous binary against the same history. `AGENTURM_EVIDENCE_INBOX=1` keeps the older opt-in review inbox. Remote attach and broker clients keep the classic Agents view and their limited metadata reader.

## Progressive startup and live refresh

The Home publishes a bounded, indexed summary before loading full evidence, so selectable rows appear promptly on large archives. Full evidence replaces the summary progressively without blocking the input thread, preserving selection, filter, scroll and reviewed state when updates arrive.

Committed history changes refresh the Home automatically without pressing `R`. Paused collectors do not trigger updates or refresh cycles, and idle views stay within their read, CPU and file-descriptor budgets. Opening saved history remains read-only and leaves collection scope unchanged.

## Failure triage and review

- Selected Agents rows expose a **Recorded failures** shortcut that opens the selected owner's failure evidence in one action, even when a failure was recovered by a later passing retry.
- Retained failure search filters to failure kinds before applying the page limit and offers bounded continuation with explicit scope and snapshot coverage instead of pretending an empty page searched the whole archive.
- Exact worker and turn scopes stay separate; ambiguous or sibling workers never widen to a session view.
- Failure occurrences lead with readable task, owner, time, result and safe action. Records, signals and invocations are labelled distinctly, and collection diagnostics are separated from recorded findings.
- Review chronology shows checks and later reported changes in recorded order with their proof strength. A reported target is not a verified write; a session-scope check is never borrowed into an exact-turn review.
- Compact help, scope labels, empty decisions and saved-task recovery are clearer at 60×18 and 80×24.

## Storage budgets and explicit maintenance

Saved storage budgets now support explicit preview-confirmed cleanup batches and conditional offline compaction when over budget. A cleanup confirmation covers at most 500 candidates, expires after 15 minutes and requires a matching history snapshot, saved limits and selected rows. `agenturm storage compact --if-over-budget` checks the saved budget under the writer lock and reclaims free SQLite pages only when eligible.

Saved preferences remain advisory: they never activate automatic retention, delete data, schedule cleanup, throttle collection or change the active maintenance policy. Physical compaction requires an offline history and never expires observations.

## Privacy, compatibility and qualification

- Decision Home reads bounded pages (at most 24 sessions, 500 observations per session and 128 owner rows); truncated or partial reads are marked `Partial history`. Missing facts stay `not recorded`; a recorded pass describes the recorded revision only and never verifies the present checkout.
- Ordinary rows never paint raw source, session, worker or event identifiers. `#` reveals exact references only behind an explicit detail view. The first-use privacy strip is nonblocking, tool payload permissions stay separate from local prompt history, and exports require an explicit preview and confirmation.
- Existing 0.3.30–0.3.32 histories use schema 35 and need no migration. Review sidecars are additive local files; no inbox action changes schema, retention policy, saved preferences, content grants or stored observations.
- Automated synthetic validation covers 132 terminal acceptance rows, live-refresh/resource regressions, workspace tests, compatibility drift and matched release startup/RSS gates (all eight small/large metrics within 10% of the pinned baseline, scroll p95 below 100 ms, zero input-thread non-terminal reads). These are synthetic engineering checks, not human productivity evidence.
- Human blinded developer pilot and native platform qualification are not run and are not claimed by these release notes. The runtime compatibility matrix still reports zero live-qualified provider cells; synthetic fixtures are not live qualification.

## Upgrade

Quit older cockpits and stop older collectors before replacing the binary or rerunning the installer. Confirm `agenturm --version` reports `agenturm 0.3.33`. Keep a backup before maintenance. See the [install guide](../install.html) and [usage guide](../usage.html) for installation, classic fallback and privacy-safe operation.
