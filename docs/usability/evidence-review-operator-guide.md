# Evidence review inbox: local operator guide, limits and rollback

**Status: NOT RUN.** Operator value is unmeasured. This guide documents the
opt-in candidate behavior and how to return to the existing Agents workflow.
The blinded human review in [cockpit-human-review.md](cockpit-human-review.md)
and the pilot in [evidence-review-operator-pilot.md](evidence-review-operator-pilot.md)
have not been run. Automated qualification results are not human results and
this guide makes no claim that operators prefer the inbox.

## What the opt-in inbox is

With `AGENTURM_EVIDENCE_INBOX=1`, the existing Home route loads a bounded,
read-only evidence review inbox from saved history. It is provider-neutral,
metadata-first and never starts collection, reads native transcripts, creates
or widens a content grant, approves a request, or executes a resume command.

The inbox projects saved observations through the shared exception contracts
and shows the selected run's reason, latest retained fact, safe next action,
human-readable time and evidence references. Raw identifiers stay behind `#`.
When evidence is partial, the screen says `Partial evidence` and points to
`Collection attention` or an older scan; it never presents a bounded page as
complete history.

### Queue categories

| Category | What it groups | Example reason text |
| --- | --- | --- |
| `Needs response` | Recorded requests awaiting a response | `Approval request waiting` |
| `Working` | Running or working agents | `Agent is working` / `Worker agent is working` |
| `Ready for review` | Completed work, including stale-check cases | `Recorded check passed for retained evidence` / `Passing check predates a later reported edit` |
| `Collection attention` | Capture or summary coverage gaps, separate from agent failure | `Capture unavailable; source permission denied`, `Capture is metadata-only; raw output was not retained`, `Capture coverage is partial` |

A recorded check failure, source read failure and agent lifecycle failure stay
distinct. `unsupported`, `metadata_only`, `unavailable`, `partial`, `unknown`,
`inferred`, `withheld` and stale states are not collapsed into zero, failure or
success. Approval or review acknowledgement never changes verification.

### Controls

Open the inbox from the candidate build:

```sh
AGENTURM_EVIDENCE_INBOX=1 agenturm cockpit --db ./history.sqlite
```

The accepted opt-in values are `1`, `true`, `TRUE` and `yes`. Without the
variable the shell uses the unchanged default Agents workflow.

1. Open the command palette (`Ctrl+P` or `:`) and run `Home`. With the opt-in
   variable set, Home loads the evidence review inbox from saved history.
2. Use `j`/`k` or the arrow keys to select a row. `Home`/`End` and
   `PageUp`/`PageDown` move within the visible list.
3. Press `Enter` for the run detail inspector. `Esc` returns to the queue with
   the same selection, filter, scroll, reference toggle and order; when the
   origin run is no longer present, the nearest row is kept and the screen says
   so. `Esc` in the queue exits the inbox and returns to Agents.
4. `f` cycles the category filter; `0`-`4` select All, Working, Needs response,
   Ready for review and Collection attention.
5. `#` toggles technical references in the inspector. `r`/`R` reloads the inbox
   from saved history; it does not run collection.
6. `q` exits the cockpit.

### One safe next action per run

| Selected run | Action shown | What activation does |
| --- | --- | --- |
| Pending request (no verified live route attached) | `Inspect the open request` | Asks the existing shell to open the recorded request when it is still in the loaded page. It never guesses a terminal or acknowledges a request. |
| Pending request (verified live route attached by the shell) | `Return to the verified native terminal` | Uses only the typed verified route state after the shell's immediate handoff recheck; never auto-executes. |
| Pending request (copy fallback attached) | `Copy safe resume command; no live terminal` | Copy-only fallback for a verified exact main-session request; the screen never runs it or approves the request. |
| Recorded failure (run or worker) | `Open recorded failures` / `Open the recorded run failure` / `Open the failed worker's evidence` | Opens the exact recorded failure scope and snapshot without widening to a sibling owner. |
| Completed run | `Open review chronology` | Opens exact-turn review for the recorded owner and turn. |
| Running run | `Inspect running turn chronology` / `Inspect worker turn chronology` | Opens exact-turn review for the recorded owner and turn; a worker never inherits a session view. |
| Collection coverage gap | `Open collection diagnostics` | Opens the existing collection diagnostics view; it does not enable capture. |

### Current build limit: live native route is not attached to the inbox snapshot

The current Home inbox adapter reads saved history only and deliberately does
not consult live terminal routing. Every owner therefore starts with the
explicit `Unknown` route state (`No live terminal route was verified.`). If a
return or copy action is activated without an attached route, the shell reports:

`No verified native route is attached to this read-only inbox snapshot; no command was executed`

No synthetic or live tmux target is created by the inbox or its fixtures, and
copy/resume execution remains a separate, explicit operator action in the
existing request detail. A verified live target is offered only when the shell
has a unique, freshly rechecked route; a worker, ambiguous target, vanished
target, unsupported source or unavailable platform stays an explicit
limitation. Copying a resume command never resumes the conversation, and the
inbox never runs the command or answers the request.

## Capture diagnostics CLI

```sh
agenturm capture-diagnostics --db ./history.sqlite
agenturm capture-diagnostics --db ./history.sqlite --json --limit 2048
```

`--limit` is bounded to `1..=16384` (default `2048`). The command opens the
existing store read-only and reports one bounded page of saved-history
diagnostics with per-source capability qualification from registered provider
descriptors.

- It does not probe providers, read native content, start collection, or create
  or change a content grant.
- It keeps saved history, backfill cap, source error, delayed collection,
  metadata-only, permission denied, unsupported revision linkage, unsupported
  evidence class, collection-limited and unknown coverage separate. Each
  condition carries one safe next action that never enables capture.
- A percentage over a loaded page says so; no global health or complete-history
  claim is made from one source or one page.
- Capability qualification comes from registered descriptors. `synthetic-only`
  is never promoted to `live-qualified`, and no descriptor implies live parity
  or current-worktree verification.

## Artifact-aware review receipt

```sh
agenturm review --db ./history.sqlite \
  --harness-id <source-id> --session-id <session-id> --turn-id <turn-id> \
  --format markdown
```

`--format` accepts `text`, `json`, `markdown` or `html`. `--output <new-directory>`
exports `review.json`, `review.md` and `review.html` into a new directory
(existing destinations are refused; the directory is created private). The
receipt presents retained evidence only:

- `passed_for_recorded_revision` / `failed_for_recorded_revision`: an explicit
  recorded check is linked to the same recorded artifact revision for the exact
  source/session/worker/turn scope.
- `passed_before_later_change`: a passing check predates a later compatible
  recorded change; the later change is not covered by that pass.
- `no_applicable_check_recorded`: the complete exact scope has no applicable
  recorded check.
- `revision_or_coverage_unknown`: the link, revision, ordering or coverage
  cannot establish an exact recorded-revision result.
- `current_worktree_verified` is always `false`: the receipt does not verify the
  present checkout, does not provide independent attestation or release
  certification, and does not establish that unrecorded work was absent.

Only a producer that explicitly records an artifact revision and an exact link
can produce an exact-revision verdict. The receipt never infers a historical
revision from wall-clock time or the current worktree.

## Known limits

- **Saved-history page, not complete history.** The inbox reads at most 24
  sessions and up to 500 observations per session; truncated sessions or
  observation pages set partial coverage. A missing row can be page or capture
  truncation, unsupported capture or an absent event — the screen must not turn
  that into an agent-failure conclusion.
- **No live route attachment in the inbox snapshot.** The read-only inbox
  projection keeps route state explicit and unknown; live tmux/terminal routing
  and the exact handoff recheck must be exercised through their own shell path
  and remain unqualified on live targets.
- **Exact revision is narrow by design.** It appears only when the source
  supplies explicit artifact-revision metadata and an exact recorded link.
  Metadata-only, unsupported, missing, inferred, conflicting or partial evidence
  stays `revision_or_coverage_unknown` or its own explicit state.
- **No current-worktree or independent verification.** A passing check or
  receipt describes retained evidence for a recorded revision; it does not
  prove the present checkout passes or that an independent check ran.
- **Default Agents behavior is unchanged.** Without the environment variable
  the existing Agents workflow, filters, recorded failures, Review and request
  detail remain the default. The inbox is an opt-in Home projection, not a new
  default.
- **Human value is unmeasured.** The blinded human protocol and two-week pilot
  are not run. Automated PTY stories, contract tests and qualification reports
  are not human evidence and do not justify a default switch.
- **Platform/provider gaps remain.** Native macOS rendering, live provider
  parity, live native return, remote broker parity and live-provider capture
  coverage remain separately unqualified. The capability matrix's
  `synthetic-only` cells stay synthetic-only.

## Rollback to the existing Agents workflow

Rollback is immediate and local:

1. Do not set `AGENTURM_EVIDENCE_INBOX`, or remove it from the launch command.
   If the inbox is open, `Esc` from the queue returns to Agents; restarting
   without the variable starts the unchanged default Agents workflow.
2. No storage schema, migration, database content, retention policy or content
   grant is changed by the inbox, capture diagnostics, or receipt read/export.
   There is nothing to migrate back and no saved preference to edit.
3. If you want the previous binary after a separate install, launch the pinned
   previous binary against the same database. Existing history stays readable.
4. Remove only disposable synthetic scratch directories you created for the
   review/pilot. Never delete a real history database, native transcript or
   another user's files as part of rollback.
5. If a manual content grant was created outside this flow, use the existing
   grant revocation controls; opening the inbox, diagnostics or receipt never
   creates or widens one.

## Related local documents

- [Human validation protocol](cockpit-human-review.md)
- [Operator pilot and measurement runbook](evidence-review-operator-pilot.md)
- [ER-12 integration qualification](../reviews/2026-12-30-evidence-review-integration-qualification.md)
- [Provider capability matrix](../reviews/2026-12-30-provider-capability-matrix.md)
