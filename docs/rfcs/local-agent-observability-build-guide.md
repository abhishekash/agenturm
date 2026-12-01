# Build the Agenturm observability cockpit

Implement one numbered ticket at a time, in order. Each ticket names the existing code to start from and a result to verify. Keep the Rust application runnable between tickets. Use the four sessions below throughout. The [interactive reference](local-agent-observability-preview.html) supplies the target appearance and interaction. The [roadmap](local-agent-observability-roadmap.md) explains the product and release decisions.

**Start with ticket 01.** Implement its fixture using the current checkout, run the two baseline tests, and commit it. For each subsequent ticket, use its **Verify** sentence as the acceptance test and the commands at the end for that layer. The preview is a design specimen. Implement the experience through the Rust cockpit’s normal entry points.

## Plugin boundaries

| Owner | Work in this plan |
| --- | --- |
| Harness plugin | Parse native fields, associate provider-specific call IDs and consent rounds, and emit the shared facts the source can establish. A reader can omit unsupported facts. |
| Protocol, kernel and plugin host | Define the shared observation shapes. At admission validate source binding, schema, scope and identity before committing facts with the cursor. Keep raw-content access and host action authority under existing policy. [Wire types](../../crates/core/agenturm-protocol/src/observation.rs) · [Runtime admission](../../crates/plugins/host/agenturm-runtime/src/observation.rs) |
| Storage and shared queries | Project scoped requests, decisions and effects from admitted observations. Own replay, corrections, retention, indexing and pagination. Keep native formats and harness dependencies outside these crates. |
| Application and TUI | Compose registered contributions, query those projections, and render the same labels, ordering and screens for equivalent facts. Treat missing facts as unknown. A display label or source-name prefix grants no terminal or content access. |

Use the extension point that already owns the change. A configured external reader uses the source adapter protocol and catalog. A separately packaged metric or pane uses the existing capability or pane registration path. Home navigation and the durable request index belong to the shared application and store. [Plugin architecture](../rust-workspace-architecture.md) · [Capability and pane composition test](../../crates/applications/agenturm-app/tests/sample_extension_composition.rs)

## The fixture everybody implements

| Project · provider | Task shown to the user | Initial fact | Home section |
| --- | --- | --- | --- |
| billing · Codex | Invoice rounding | Approval requested four minutes ago. The fully instrumented fixture names the command `cargo test -p billing`. Its metadata-only twin omits the command. | Needs you |
| cli · Kiro | Release notes › Changelog | A delegated worker requested input one minute ago. Only the observed parent relation supplies that breadcrumb. | Needs you |
| web · Pi | Route cleanup | A passing check preceded an edit to `src/routes.rs`, then the turn ended. | For review |
| docs · Claude Code | Install guide | The latest source-backed activity is reading `README.md`. | Working |

Give every machine key in the fixture an opaque test value. Include two hidden variants of the fixture for tests covering two requests in the same turn, and two workers with the same name in different sessions. No test should require a live provider account.

**Play one continuous story.** Open Invoice rounding → inspect the approval → locate its terminal if eligible → in the fixture, emit an explicit user allow-once and turn resume → inspect Permissions → emit a matching exit 0 and turn end → inspect that result → Esc back through the timeline and detail to the same task, now in For review. Open the completed task and find the same events. The application only reads the provider’s answer. Until the adapter ticket lands, drive future events from synthetic observations.

## Shared rules for every screen

**Identity.** Select, fetch, mark seen, copy a resume command and export using the original typed key. For display, start with `RecordedSession::display_name`, `provider_label` and the verified project suffix in `CatalogLabels`. Prefer a recorded title, then a human agent name, then a role or “Codex session”. Reject a machine key masquerading as the entire title. For duplicate labels add the shortest distinguishing project or confirmed parent, then a recorded time. If those still tie, assign a stable “Session 1/2” or “Worker 1/2” by exact identity for the lifetime of this history in the cockpit. Reordering the list must preserve the association. Missing parent metadata produces “Kiro worker”. It must never borrow a different session’s title.

**Disclosure.** Home, chooser, breadcrumbs, hints, errors, workflow alerts, request detail, prompts, ordinary evidence and review all use human labels. Keep IDs in the deliberately opened technical Details view, explicit copy-reference/resume action and existing machine JSON. Raw identifiers can participate in private chooser search. Render a literal UUID in a user-authored prompt, filename or command if that content is otherwise available. Apply this rule when composing labels rather than running a regex over the final screen.

**Layout.** Row 1 names the app and live/archive status. With pending requests, row 2 is “Needs you” and row 3 begins the first action. Use one primary list. Headers and blank rows cannot receive focus. On a wide terminal the selected row has one adjacent preview, separated by a gutter or a single rule. At 80×24 and 60×18 the preview becomes a detail reached with Enter. Below 60×18 use the existing resize notice. Extra height belongs to work and evidence. Use the terminal’s monospace font, ordinary glyphs and cell-aware truncation. In compact mode shorten the project metadata before clipping the action. Show full permitted values in detail.

**Visual hierarchy.** Give the focused row one visible leading marker and a contrasting surface. Use bright text for actions, quieter text for provider, path and age, warm emphasis for an actual wait and a clear text result for a denial or failure. Use the existing theme palette and `clip_cells`/`wrap_cells` in `theme.rs`. Preserve every theme and `NO_COLOR`. Keep one contextual footer with available actions. Remove the permanent tab strip, dual count bars, panel boxes and redundant status footer on Home. The reference’s external size and replay controls belong to documentation only.

Use a two-pane layout from 120 columns and 32 rows up. At 120 columns give 65 to the list and 55 to the preview including its divider. Between the minimum and that breakpoint, give all columns to the list. Each task takes two lines, an action with right-aligned age followed by the compact owner and title. Use the header and footer once per screen. The opening rows use this geometry (spaces abbreviated in the wide example).

```text
Wide
Agenturm  Agents                                                         Live
Needs you                                 │ Selected request
› Approve cargo test -p billing        4m │ Invoice rounding
  billing · Codex · Invoice rounding      │ billing · Codex
  Input requested                      1m │
  cli · Kiro · Release notes › Changelog  │ Command    cargo test -p billing

Narrow
Agenturm  Agents                                        Live
Needs you
› Approve cargo test -p billing                           4m
  billing · Codex · Invoice rounding
  Input requested                                         1m
  cli · Kiro · Release notes › Changelog
```

Keep the wide preview divider straight down the body. In the default dark reference use charcoal for the canvas, off-white text, a light sage focus surface with dark text, and amber for the pending heading. Let the other installed palettes supply their equivalent colors. Give one row of breathing space between groups before adding any decoration.

**Selection and return.** At launch select the oldest outstanding request with a comparable timestamp. Put requests with unknown ages after dated ones and break ties by stable identity. Seen requests stay pending. An untouched initial placeholder may yield to the first discovered wait. After navigation, a refresh must never steal focus. For review sorts by latest material change, Working by latest recorded action. Suppress duplicate session summaries for a turn already represented by a request. Concurrent distinct requests each keep their own row. Quiet, unknown and inactive sessions remain accessible in **All agents**.

| From | Action | Destination and return |
| --- | --- | --- |
| Home or Workflow | Open a request | Both open the same request detail. Home row click and Enter activate the selected subject. Esc restores the invoking view, filter, scroll and subject. Preserve existing full-roster mouse shortcuts in All agents. |
| Request | Locate terminal or copy resume command | Validate the particular selected request again. Offer supported main-session actions only. On an unverified pane show “Open Invoice rounding in Codex” with the project if known. A worker can open its recorded parent’s details. Returning keeps the request open. |
| Request or review | Open Permissions | Push one timeline scoped to the selected turn, worker and request when known. From session history without a selected request, open the session-scoped history and let the user pick an entry. |
| Timeline or review | Open an event | Show what this particular source event recorded and permitted content. Esc returns to that event in the caller. Existing prompt access, worker restrictions and revocation checks apply. |
| Open detail during refresh | Resolution, reorder, disconnect or deletion | Update the selected subject in place on confirmed facts. If the request moved, Esc selects its owning task in its new section. If its turn still has another open request, select the oldest remaining request for that same owner and turn. If the task has left all sections, select the row at the previous position, clamped to the last available row, and explain the move. Incomplete/stale data keeps the last observation, its age and a coverage notice. |
| Home with no open requests | Continue working | With adequate coverage show “No open requests” and the first review or working task. On first load use “Checking requests”. On partial coverage use “Request history incomplete”. An empty catalog shows “No sessions discovered”. An archive identifies its snapshot time where available. |

## Tickets

In the file hints below, `ui` means [agenturm-ui/src](../../crates/applications/agenturm-ui/src), `app` means [agenturm-app/src](../../crates/applications/agenturm-app/src), and `store` means [agenturm-store/src](../../crates/storage/agenturm-store/src). Names in backticks identify existing symbols unless the ticket explicitly proposes an addition. Acceptance examples are tests to add or extend.

### Home and navigation

#### 01 · Establish the shared test data

Extend `ui/workspace/command_center_visual_tests.rs` beside `attention_demo_rows_name_codex_approval_kiro_input_and_quiet_activity`. Reuse its request helper. Give the two variants their own exact source/session/worker/turn/event keys. Build the app-level equivalent beside `agenturm-app/tests/attention.rs` using its store helpers for each event shape (install synthetic decision/outcome facts for tests without changing the production reader). Run `sh scripts/validate-session-attention-demo.sh` for the two baseline checks.

Also extend the [standalone harness fixture](../../crates/applications/agenturm-app/tests/fixtures/standalone_harness) with a selectable scenario that emits the public request, permission-decision and tool facts. Give it a source ID unrelated to the bundled runtimes. Start from the existing configured-collection integration test and retain its usage-only scenario.

**Verify** two requests, a later edit and a working agent are distinguishable by their typed identities before any rendering. The standalone scenario must pass through the real child process and host admission before its facts reach the store.

#### 02 · Name the subjects

In `ui/workspace/command_center.rs` reuse `name`, `provider` and `CatalogLabels`. Give the home projection and workbench one display-label lookup keyed by exact owner. With no enrichment, show the provider and request kind immediately. Fill in the title on the same row when it arrives.

Use a registered human label when one is available and a neutral “Agent session” or “Worker” fallback otherwise. The bundled display aliases are legacy presentation data. Accept the independent reader without adding an alias or a UI branch.

**Verify** a missing title, an all-UUID nickname and two duplicate workers each yield usable labels. Sorting, renaming and switching sources retain the correct anchors.

#### 03 · Remove accidental ID output along the flow

In the UI, start with `command_center::attention_context`, `workbench::{request_details,anchor_details}`, `workbench/workflow_alerts.rs`, `inspector::draw_header`, `PromptNavigator::disclosure`, and the chooser and `draw_review_edits` in `workspace.rs`. In `app/session_evidence.rs`, inspect `activity_row`, `permission_rows`, `review_rows`, `with_turn` and `with_operation` for IDs already embedded in display strings. Use the labels from 02 when composing display rows. Preserve private search terms and typed row references.

**Verify** the fixture’s exact UUID and digest never appear in any ordinary rendered frame, including errors. Explicit Details and pasted-ID lookup still reach the right record.

#### 04 · Build the three sections in memory

Start in `app/lib.rs::enrich_session_catalog`, which already attaches `roster_pending` entries and pins off-page owners. In `ui/workspace/command_center.rs`, build ordered selectable rows from each complete `RequestEntry` and the recorded sessions, independent of project grouping. For review shows an unreviewed terminal failure or completion updated today, plus an older unreviewed turn with a newly observed check/edit today. A previously reviewed version stays in All agents until material evidence changes. Working shows recorded active work. Ticket 17 enriches the wording. Keep `pending_status_known`, partial notices and the existing page cursor.

**Verify** a waiting child of a collapsed parent, an off-page owner and a seen request each stay in Needs you. Yesterday’s unchanged failure and an unknown session remain in All agents. A terminal failure today enters For review. A high token count or a long silence creates no request.

#### 05 · Draw the Home preview

Make the new layout reachable from the existing palette as “Home” and keep the full roster as “All agents”. Use `command_center.rs`, `theme.rs`, `keymap.rs` and the existing pointer targets in `workspace/navigation.rs`. Draw one focusable list, one optional preview and one footer. Distinguish an entire request row from a session row in hit testing.

**Verify** the same fixture at 120×32, 80×24 and 60×18 in color and monochrome, including a long command, CJK and a combining character. The first request begins by row three. The frame fits. Update the compact-navigation RFC for Home and retain its full-roster checks.

#### 05a · Offer local tracing on first launch

1. In the interactive local cockpit, render Home immediately and ask whether Agenturm should configure local OpenTelemetry traces and metrics. Keep the question visible while the user navigates or clicks outside it. **Enable** opens setup, **Skip** remembers the choice, and **Esc** defers until next launch. Archives, remote sessions, services and noninteractive CLI reads should stay read-only with respect to onboarding.
2. **Enable** opens a per-harness checklist. Discover installed or configured harnesses asynchronously. A stale transcript alone cannot establish an installed harness. Use display names and show current settings. After **Enable**, preselect qualified harnesses. When reopened from the palette, show the saved selections. Space or click toggles a draft, Enter applies changes, and Esc discards the draft. With an empty inventory show “No harnesses detected” and a return to Home.
3. Have each qualified harness integration describe detection, supported versions, how to read its tracing setting, and the exact reversible change for its supported traces and metrics. The host applies only selected, supported settings to the local receiver. Preserve unrelated config, existing destinations and secrets. If an existing destination conflicts, explain the conflict on that row. Unsupported versions remain visible with the reason. Avoid enabling unrelated signals by copying the whole environment from `trace_run.rs`.
4. Report the result for each harness. Use “Configured · next session” if a restart is needed, and “Receiving traces” only after attributed trace data arrives. Keep partial failures retryable. “Manage local tracing” reopens the same checklist, including after Skip. Turning a row off removes only Agenturm-owned settings.

Qualify every exporter against the [OpenTelemetry protocol](https://opentelemetry.io/docs/specs/otlp/) and the local receiver. Use the [harness support table](../usage.md#choose-which-agents-send-local-traces) for verified versions and integration sources for Pi, OpenCode, Claude Code and Codex. Extend the trusted harness registration to add another integration. Record a session-attributed export against a temporary receiver before admitting a new version.

**Verify** first launch → Enable → select one of two detected harnesses → Apply → Home → restart → Manage local tracing → turn it off. Test Skip, Esc, no harnesses, unsupported versions, per-row write failure, existing exporter settings and a real span and metric from each supported harness against a temporary local receiver. Keep all test configuration in temporary homes.

#### 06 · Make Enter and Esc reversible

Give the workspace history stack a request-detail route carrying the original `RequestEntry` and proof. In `ui/workspace.rs` save the caller’s subject, filter and scroll. When launched from Workflow, suspend its workbench overlay before showing detail and restore it on return. In `ui/workbench.rs` route Open to inspection and leave Mark seen as a separate explicit action. Use the same open action for row click, Enter and palette.

**Verify** two requests in the same turn open different details. Opening, reading, clicking and returning never mark a request seen. Repeated Esc restores the correct caller.

#### 07 · Wire the native handoff

In the new detail dispatch `WorkCommand::Locate(selected_request)` to `app/cockpit_workflows.rs`. Keep `verify_current_request` and provider eligibility in `workflow_route.rs`/the existing resume path. Session-level `locatable_request(session)` can pick another request. Use it only for the legacy session shortcut. Copy the verified resume command on explicit action where supported.

Expose Locate and Copy as optional actions supplied by trusted application code for that request. Resolve eligibility from the configured source-to-plugin binding and supported route, then recheck the request and destination when invoked. The TUI renders the offered actions. A configured observation adapter gets Inspect and readable owner context by default. Give the independent fixture a Codex-looking source alias in one test and verify it still gets only its own actions. [Source binding](../../crates/applications/agenturm-app/src/discovery.rs)

**Verify** a superseded request offers no handoff, a worker exposes its evidenced parent or a readable fallback, and an eligible main session locates the particular owner. Preserve the existing resume-copy and seen tests.

#### 08 · Handle live changes with detail open

`Workspace::roster_active` stops home refresh while work/history is open. Refresh just the selected subject through the existing async reader and bind each reply to the route generation, history incarnation and precise owner. Pin the original request occurrence. Read live status at a fresh watermark for the same history and owner. Archive routes stay at their opening watermark.

**Verify** delayed detail A cannot replace detail B or reopen A after Esc. A matching resume moves the task to Working, an unrelated result leaves it pending, and disappearance from a partial list yields “Request history incomplete”. After a real resolution, Back finds the owning task.

### Reliable attention

#### 09 · Define the request transitions

Use `app/cockpit_workflows.rs::{project_requests,pending_requests,same_request}` as the behavioral baseline. Put the new pure transition function and its storage-facing row in a proposed `store/request_projection.rs`, alongside `native_attention.rs`. It accepts store observations and returns scoped rows. The app maps these rows to `RequestEntry`. Both admission and backfill can then call the same reducer. Read the [native request protocol](../../crates/core/agenturm-protocol/src/native_review.rs). Give identified requests distinct source/session/turn/worker/request keys. Represent a lifecycle-only pause separately at owner/turn precision. Replay the latest revision of each event in provider-defined order. A matched resolution closes that request. An authoritative turn end closes outstanding waits with decision unknown. A later tool success alone never resolves one.

**Verify** two requests with one answer, a corrected event, duplicate bridge delivery, and identical IDs from different sources.

Keep the current Codex/Kiro lifecycle reason decoding and Codex event-position handling in a bounded compatibility path for older records. Use typed request kinds and scoped observations for new adapters. Carry normalized request kinds through to the UI so the independent fixture never needs a new reason-string match in Home, the CLI or the index.

#### 10 · Index those transitions transactionally

In `store/lib.rs`, add a versioned derived request index and readiness record using the existing catalog migration pattern. On new observations and corrections, rebuild the affected request/owner keys inside the writer transaction. Apply the corresponding removal during retention. Continue querying existing bridge records through `store/native_attention.rs`. Merge only proven duplicate identities.

**Verify** replay or a failed write leaves one consistent result. Pruning a fact recomputes its surviving history. [Catalog implementation](../../crates/storage/agenturm-store/src/session_catalog/backfill.rs)

#### 11 · Backfill and page

Follow `backfill_session_catalog` for a bounded, restartable writer job. Record the cursor in the same transaction as progress. Implement snapshot-bound continuation for the new request page. Legacy read-only archives and incomplete backfill take the existing bounded read with coverage visible.

**Verify** interruption and restart during backfill, writes during catch-up, 5,001 unrelated observations after a wait, and 201 pending requests with a reachable final page. A stale cursor cannot cross into a replacement history.

#### 12 · Consume the same result everywhere

Through `app/lib.rs::HistoryReader` and `app/cockpit_workflows.rs`, route Home enrichment, Workflow and `attention status/watch` to the shared query. Keep compatible machine output and its IDs, the seen ledger, remote source scope and legacy receiver fallback. Append a selectable “More requests” row to Needs you whenever the page has a continuation. Enter or click appends the next snapshot-bound page and selects its first new request. Expose “All agents” through the palette on Home.

**Verify** the same snapshot produces the same open identities and coverage in all three callers. Run the triage trial in the roadmap. When it passes, route normal launch and Agents/Home to this screen. Retain the full roster, numeric destinations, help and palette access.

### Permissions and evidence

#### 13 · Qualify the first provider

In a disposable Kiro project reproduce allow-once, denial and retry. Compare the actual native prompt and retained event payloads for that provider version. Add a minimized synthetic fixture matching the observed fields beside the [Kiro translator tests](../../crates/plugins/harnesses/agenturm-kiro-harness/src/kiro.rs). Note which fields identify the call and consent round, and which actually establish actor, scope and answer.

**Verify** the fixture proves its documented coverage. If only “resolved” survives, the expected display is “Request closed · decision unobserved”. Record that result and proceed with partial history.

#### 14 · Emit the facts the provider can prove

In Kiro’s `translate_line`, retain the call/consent-round association across checkpoint restore. Emit the existing [PermissionDecision](../../crates/core/agenturm-protocol/src/permission.rs) only for explicit decisions with valid required fields. Reuse the operation identity on observations. Keep policy-denied tool outcomes separate from user decisions. For additional coverage, qualify one other source with ticket 13 before extending it.

The public transcript request currently represents only `Requested`. If the qualified source can establish a matched closure that the contract cannot express, define it once in the shared wire and kernel types, update runtime admission and persistence, and cover replay by the independent fixture. Keep existing adapter payloads and historical archives readable. A closure with no decision must round-trip as such. [Current request shape](../../crates/core/agenturm-protocol/src/native_review.rs)

**Verify** a Kiro resolution lacking an answer, a rule denial, retries and out-of-order tool results. Include an older observation in the same replay. Record coverage per reader and capture mode. Codex can expose requests. Display decisions from Claude, Pi or OpenCode when a fixture proves that reader emits them.

#### 15 · Project one permission timeline

Start in `app/session_evidence.rs::permission_rows`. Return ordered, selectable records carrying an exact event reference plus display text instead of inferring joins from formatted strings. Match decision to request and operation to result on proven identities and matching ownership. Keep a standalone event if the link is missing. Show origin, scope, target and timestamp only when available. Show current authority only with a current authoritative snapshot.

**Verify** a user allow-once with no execution, an automatic or rule decision, and two simultaneous identical commands followed by one result. No link is manufactured from a timestamp or a matching name.

#### 16 · Connect timeline and event detail

From the request and the completed turn, open that same projection with the same owner and request selection. Extend `HistorySelection` and `app/lib.rs::load_workspace_history` using the existing pinned Turn/TurnReview path. For a live timeline, open at the latest verified watermark of that exact history and owner, and advance the list when new matching facts arrive. Preserve selection by event and revision. Keep an opened event pinned to its own snapshot for reading. An archive stays frozen. Keep session-wide Permissions available from the session inspector. Enter on a row opens its event, with permitted text or a metadata-only view. Respect `app/inspector_activity.rs` restrictions on private worker payloads.

**Verify** the timeline opens after the allow-once. Keep the decision selected while the new exit event arrives and becomes selectable below it. The decision and result are identical from both routes. Back returns to the event, then its invoking request or review. An expired source proof yields a readable unavailable state.

### Finished work and release

#### 17 · Make review answer what happened

In `app/session_evidence.rs::{review_rows,checks_summary}`, derive the short home summary and detailed review from the same turn-scoped events. Use the user’s task, reported completion, observed edit/check order and coverage. In `ui/workspace.rs` open the existing exact `TurnReview` route and keep the selected check/edit as the next inspection target. Reuse the prompt reader for the original request.

**Verify** the Pi row explains that `src/routes.rs` changed after the check passed. A later successful retry supersedes a transient failure in the summary. The earlier event stays available in detail. A completed turn with no retained check says so.

#### 18 · Run the complete release scenario

Replay the fixture under the actual TUI entry point against an isolated synthetic store and follow the complete story at the top of this guide. Drive native answers and tool results from a fixture writer. Repeat with current request-only capture, a denied retry and a worker that cannot be located. Check the terminal in a narrow split and again after resizing while reading evidence.

Run the standalone scenario from ticket 01 through the configured catalog and collector. Open its waiting row, inspect its permission and linked outcome, and return to its review. Compare the shared results with a bundled source that supplied equivalent facts. Repeat with the decision omitted. The standalone provider must need no production dispatch change, and its unsupported terminal handoff must stay unavailable. Run the integration test with the host and adapter binary paths supplied as in CI so its optional process test actually executes. [Configured collection](../../crates/applications/agenturm-app/tests/configured_collection.rs) · [CI setup](../../.github/workflows/ci.yml)

**Verify** normal launch, matching CLI results, selection after return, readable labels and truthful empty, partial and disconnected states. Retain the existing [release performance targets](../cockpit-performance-plan.md) and the [human acceptance tests](local-agent-observability-roadmap.md#how-to-decide-whether-to-ship-it).

## Running the checks

From the repository root, run the command for the changed layer. Extend existing tests alongside the ticket’s new assertions and check that the filter actually ran tests.

```sh
# Baseline and end-to-end attention demo
sh scripts/validate-session-attention-demo.sh

# Frames and interactions
cargo test --locked -p agenturm-ui command_center
cargo test --locked -p agenturm-ui workspace::

# Query, schema, retention and replay
cargo test --locked -p agenturm-store
cargo test --locked -p agenturm-app --test attention
cargo test --locked -p agenturm-app --test attention_workflow_status

# Reader, permission projection and review
cargo test --locked -p agenturm-kiro-harness
cargo test --locked -p agenturm-app permission_history_is_session_and_worker_scoped_and_fails_closed
cargo test --locked -p agenturm-app --test review_receipt
```

For a visual change, export the actual cells and inspect all three sizes with the same fixture. The existing test exports frames to a directory set by the caller. Keep that capture path when adding Home frames. Before release run the workspace checks in [CONTRIBUTING](../../CONTRIBUTING.md).

```sh
AGENTURM_UI_CAPTURE_DIR=/tmp/agenturm-home-frames NO_COLOR=1 \
  cargo test --locked -p agenturm-ui command_center_pinned_frames_keep_tasks_and_controls_readable
```
