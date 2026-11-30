# Agenturm terminal audit: panel evidence ledger

[Verdict and ranked fixes](results.html) · [Original test prompt](audit-prompt.html) · [Agent evidence skill](../../.agents/skills/agenturm-inspect/SKILL.html)

Each row is a **settled screen** from a real Linux terminal session, not a code-reading guess. The quoted cells are from the candidate at 80×24 unless noted. The entry column gives the route from the named starting view, not a universal key binding. `:` opens the palette; ↵ is Enter. The selected native run is the Pi checkout task unless the route says otherwise.

**Reading the flag column.** Numbers are starting terminal widths, not scores: `80/120 → —` means the mechanical scan found an issue at those two widths before, and at none after. It looks for recognizable UUID fragments, long hex keys, generated temporary titles, numeric snapshots/epochs, and two known incorrect Overview statements. It does not detect every opaque name, an incorrect count denominator, missing context, or a wrong selection. **— does not mean usable.** Source readers and exact receipts are deliberately outside the ordinary-view ban, but still subject to the private-payload check. Inspector Details and generic “Enter inspect” previews count as ordinary because neither requires choosing “exact references.” Wider panes frequently uncover defects that a short screen merely clips.

A run at each size visited the same 62 states; 55 were ordinary, five were intentional prompt-reader states and two were explicit receipts. The last row is a **resize from** the stated size: 60×18 and 80×24 to 120×32, 120×36 to 100×32. It is not an extra full run at either destination size. All quoted material is synthetic.


## Find a run and decide whether it needs attention

| Panel and entry | Observed cells | Widths flagged: before → after | Change or keep; how to retest |
| --- | --- | --- | --- |
| **Agents / History** · 1 (archive landing) | `Clipboard image` | 60/80/120 → — | Fixed the generated title. The two Checkout reviews now differ by provider before the clipped time. Next: collapse repeated provider text; changing sort order must never change the selected owner. |
| **Agents / Today** · T from History | `T Today` | 60/80/120 → — | At the time of this audit, Today included older active work. The [filter follow-up](filters.html) changed Today to the local date of Updated; look for older open requests in History / Attention or Home. |
| **Agents / search** · O, /, type a nonexistent task | `No sessions match this search` | — → — | Keep the no-match recovery; distinguish “leave editor” from “clear search.” Esc then reset must recover the prior roster, not silently broaden its scope. |
| **Help** · ? from roster | `Counts cover the loaded page` | — → — | Lead with three questions: who needs me, what ran, what changed? A new operator should find Home and Tools without reading the whole key list. |
| **Session chooser** · :Choose agent session ↵ | `Checkout review · 支払い · Claude Code` | 60/80/120 → — | Keep the readable choices and separate All sessions from the result count. Same-provider duplicates need a verified project/time or an explicit ambiguity; never auto-pick the first. |
| **Home** · :Home ↵ | `No open requests` | — → — | For review and Working are different from Needs you. Explain why the selected row is here and put its exact-turn action first; a failed collector must not yield a reassuring empty inbox. |
| **Exact-turn review** · Home → For review ↵ | `no check recorded` | — → — | Keep session-only checks out of this turn. Use “change target reported” for an invocation without a verified write; do not declare this edit tested. |

## Read workspace activity, calls, telemetry and usage

| Panel and entry | Observed cells | Widths flagged: before → after | Change or keep; how to retest |
| --- | --- | --- | --- |
| **Workspace activity** · 2 | `session_discovered` | 60/80/120 → 60/80/120 | Lead with task, verb, time and result. Replace storage event names such as session_discovered with operator language; move exact keys out of the default preview. |
| **Event inspector** · Activity → Enter | `Revision` | 60/80/120 → 60/80/120 | Its first detail is structured like a receipt. Show what happened and when first, put exact source/event/revision behind References, and preserve them there. |
| **MCP calls** · 3 | `search_code` | 120 → — | Time, tool and failed result now fit; wide defaults no longer show event keys. Add the owning task or a direct scoped route. A start and finish are two records, not two independent invocations. |
| **MCP inventory** · MCP → i | `configuration has no health data` | — → — | Two page records and one failure do not mean two calls or a broken server. Label the denominator and separate observed use, configured inventory and measured health. |
| **MCP detail** · MCP → Enter; # for references | `Call arguments not shown` | 60/80/120 → — | Keep server, tool, observed UTC and result above technical refs. Keep a missing target or unshared query explicit; # must not request a payload. |
| **Traces** · 4 | `Root result` | 60/80/120 → 60/80/120 | The row name is the trace key even beside an error. Lead with a permitted recorded span name or “Trace with reported error,” duration and time. Never borrow a task by matching just a session ID. |
| **Execution tree** · Traces → Enter | `error · 17 ms` | 60/80/120 → 60/80/120 | Describe root/child and the recorded status, then drill to exact span refs. With no retained span name, do not recover one from private telemetry or invent a service. |
| **Host archive** · 5 | `No recorded host samples` | — → — | This is an honest empty archive, followed by “Select another row.” Remove the impossible action; distinguish missing history from an idle host and offer refresh/back. |
| **Metric catalog** · 6 | `All authorized metric sources` | 60/80/120 → — | Keep name, kind and scope in view. Two gauges with the same name must be distinguishable by reported source/service/unit without using the series digest as the title. |
| **Metric points** · Metrics → Enter | `17 ms` | 60/80/120 → — | Fixed UTC time, millisecond distinction and gauge unit. For other instrument kinds label count versus sum, apply units only where valid, and test missing values. |
| **Metric point detail** · Points → Enter | `Start Unreported` | 60/80/120 → — | Retain unknown start and the measured 17 ms. Decode known flags in words; raw flag bits and series/exemplar refs belong in Evidence, not the headline. |
| **Findings** · 7 | `6 groups · 6 occurrences · 36 examined` | 60/80/120 → 60/80/120 | Keep grouped signals and denominator. The selected summary still begins with a source key. Name the owner and latest occurrence; distinguish a signal from root cause. |
| **Finding occurrences** · Findings → Enter on failed check | `Session` | 60/80/120 → 60/80/120 | A session UUID is the distinguishing column, followed by revision. Use owner, time and reported result; Enter should be the first step that needs exact event provenance. |
| **Exact occurrence** · Occurrences → Enter | `Source route` | Exact receipt | Intentionally exact. Keep revision and position; add UTC alongside the exact timestamp and a one-line explanation. An unavailable private source must remain unavailable. |
| **Evaluation occurrences** · Findings → Evaluation did not pass → Enter | `Revision` | 60/80/120 → 60/80/120 | The selector is a trace hash plus revision. Lead with failed verdict, suite/task if reported, and observation context; retain trace identity only in the receipt. |
| **Evaluation receipt** · Evaluation occurrences → Enter | `Current evaluation at read time` | Exact receipt | Keep “current evaluation” distinct from pinned trace evidence. Show the verdict and that distinction before refs; do not present a missing score or unretained reason as zero. |
| **Operations** · 9 | `Shell command` | 120 → — | Keep UTC, action class and result even at 60 columns. Add task context on the mixed list; count operations separately from records. Do not recover targets from opaque operation IDs. |
| **Operation detail** · Operations → Enter on latest change | `Exact tool and target not shown` | 60/80/120 → — | This change started; the attempt is not a confirmed write. Keep the time-ordered facts on the first page and the source/session/operation context behind #. |
| **Usage chart** · U | `nonduplicated evidence` | — → — | Keep all-source scope, missing days and partial-today marker. Put the date range and selected measure near the bars; turning missing observations into zero fails. |
| **Usage list** · Usage chart → v | `COVERAGE` | — → — | Keep reports, units and coverage together. Chart and list should give the same 120 input tokens from one report, without adding output or span duplicates. |

## Inspect one selected run, its actions and its requests

| Panel and entry | Observed cells | Widths flagged: before → after | Change or keep; how to retest |
| --- | --- | --- | --- |
| **Inspector overview** · 1 → selected Pi review → Enter | `1 file-change record` | 80/120 → — | Fixed missed change targets and null counters. Next rank the last meaningful operation above a later message-role marker; still show the marker time separately. |
| **Inspector prompts** · Inspector → Prompts (Tab) | `Select a prompt to display it` | — → — | An index says Request 2 of 2 but still asks for selection. Say “Enter to read this request”; do not fetch or display unrelated content for a label. |
| **Inspector details** · Inspector → Details (Tab ×2) | `Session details` | 60/80/120 → 60/80/120 | Source/session precede task/provider. Treat this as an ordinary tab since Tab traverses it. Put collection, scope, project provenance and coverage first; offer opt-in exact references. |
| **Inspector activity** · Inspector → Activity (Tab ×3) | `session_discovered` | 60/80/120 → 60/80/120 | Keep the selected task context. Use a readable action and hide identities from the peek; the global timeline and scoped timeline should describe the same event consistently. |
| **Inspector MCP (no foreign calls)** · Inspector → MCP (Tab ×4) | `No recorded operations on this page` | — → — | Keep the page-local wording. Say “No MCP calls for this owner on this page”; never pull in the Claude search with the same native session ID. |
| **Inspector tools** · Inspector → Tools (Tab ×5) | `File operation` | 120 → — | A successful file operation, failed shell command, successful shell command and later started change are distinguishable. Promote Tools from the inspector landing when it contains the answer. |
| **Shell retry detail** · Tools → second row → Enter | `Result    succeeded` | 80/120 → — | Keep the reported test pass linked to this operation and observed time. Offer previous attempt, but never use this result to certify the subsequent file change. |
| **Shell failure detail** · Tools → third row → Enter | `Result    failed` | 80/120 → — | Keep “test · failed” with the failed shell operation. Say when command text, exit code and cause were not retained; do not label the session itself failed. |
| **File completion detail** · Tools → fourth row → Enter | `file · succeeded` | 80/120 → — | The native screenshot read is visible here only as a file operation. Show class, outcome, observed UTC and missing target; no invented read verb, path, or image contents. |
| **Permission timeline** · Inspector → Permissions (Tab ×6) | `Allowed now: unknown` | — → — | Keep outcomes separate from authority. Introduce rows as Request, Decision or Execution; three outcomes without a decision must leave current authority unknown. |
| **Permission event** · Permission history → Enter | `Recorded metadata only` | — → — | Keep a pinned result and its time. Where admitted, show actor/scope/target for the decision, not for a nearby outcome; Esc must restore the exact selected row. |
| **Prompt reader** · 1 → P | `Inspect the checkout screenshot` | Source reader | Source reader by explicit action. Keep request number and source availability; show one “loaded” footer rather than two. Do not relabel or normalize the original text. |
| **Earlier request** · Prompt reader → [ | `Triage the checkout regression` | Source reader | Keep ordinal and prompt body in sync. Moving to the older request must not retain the newer text; signal the page boundary. |
| **Latest request** · Earlier request → ] | `Request 2 of 2` | Source reader | Return to the later exact request, not a prompt from a same-ID owner. Preserve focus and clearly distinguish latest loaded from latest ever. |
| **Readable form unavailable** · Prompt reader → z | `Readable form unavailable` | Source reader | The adapter supplied no readable normalization. Keep original as an explicit option; never synthesize a “cleaned” prompt to fill the gap. |
| **Original prompt** · Unavailable readable form → z | `Inspect the checkout screenshot` | Source reader | Label this as captured text; verify redaction/close on revocation. The human-title rewrite must never change these bytes. |

## Test scope, review and failure investigation

| Panel and entry | Observed cells | Widths flagged: before → after | Change or keep; how to retest |
| --- | --- | --- | --- |
| **Workspace overview** · 1 → g | `Latest lifecycle evidence` | 80/120 → 80/120 | Counts are useful; the latest lifecycle line appends source/session and turn keys. Replace that tail with the named task, state, time and a link to evidence. |
| **Metrics from session** · 1 → K | `All authorized metric sources` | 60/80/120 → — | This shortcut is not a session filter. Keep its scope banner visible; if adding a session filter later require an explicit link, never just a matching string. |
| **Session usage** · 1 → u | `Input tokens` | 60/80/120 → 60/80/120 | The owner header wraps two machine keys across two lines. Replace with selected task + provider; keep machine scope available separately and retain the same totals. |
| **Unlinked session traces** · 1 → t | `No trace evidence explicitly linked to this session` | 60/80/120 → 60/80/120 | The absence is correct despite an OTLP record with the same session string. Keep that explanation; replace the raw source/session footer with the human task label. |
| **Session review** · 1 → Ctrl+R | `test · passed` | — → — | Both outcomes and a file change are present, grouped by event kind. Add a chronological sentence: failed, passed, later change reported; exact-turn review may still say no check. |
| **Turn chooser** · Session review → T | `completed` | 60/80/120 → 60/80/120 | Rows are named with turn IDs and source/session keys. Use turn order, time, observed state and a permitted request label; exact turn selection and back navigation must remain stable. |
| **Turn activity** · Turn chooser → Enter | `Turn owner  Main agent` | — → — | Keep the proven owner. Order actions with timestamps and distinguish tool result from assistant message; do not attach the unbound session-level shell tests to this turn. |
| **Investigation scope** · 1 → :Investigate failures ↵ | `Reported lifecycle, tool, MCP, check, trace and log failures` | 60/80/120 → 60/80/120 | Lead with selected task and time/page budget, not its composite key. Make the scope preview explicit before Enter runs a search. |
| **Failure search results** · Investigation → Enter | `Tool failed` | 60/80/120 → 60/80/120 | Two results here are shell and check failure signals, not two root causes. Show time, failure kind and task on each row; keep cursor and scope in an exact receipt. |

## Return to work and hand it to someone else

| Panel and entry | Observed cells | Widths flagged: before → after | Change or keep; how to retest |
| --- | --- | --- | --- |
| **Workflow inbox** · 1 → w | `No pending requests in loaded history` | — → — | Retain that scope qualification. Do not offer locate/resume as if actionable on an empty list; do not equate “seen” with “responded.” |
| **Workflow incidents** · Workflow → Tab | `Observed Unix ns` | 80/120 → 80/120 | Use UTC and relative time in the ordinary incident detail, not nanoseconds. Keep delivery (unrecorded here), completion and correctness as separate facts. |
| **Workflow settings** · Workflow → S | `Use watch configuration` | — → — | With zero values shown for thresholds, say whether they mean disabled, inherited or literally zero, according to the policy model. Cancel must not save changes. |
| **Saved tasks** · 1 → b | `Open  Clipboard image` | 60/80/120 → — | Path-only titles are fixed, but both Checkout rows still look identical here. Add confirmed workspace/provider to each; selecting payments-web must never open the payments-api anchor. |
| **Linked runs** · Saved tasks → r | `Pi · Clipboard image` | 60/80/120 → — | Name and provider survive the link. Include last observed action/time when safe; unlink must identify the human run and require the same stored anchor. |
| **Task brief** · Saved tasks → p | `Acceptance criteria` | — → — | The initially selected artifact task has empty fields. Show the task title, distinguish empty from unavailable, and carry the approved next action into a handoff. |
| **Task decisions** · Saved tasks → v | `↑↓ versions` | — → — | For this undecided task the pane is blank apart from controls. Say “No decisions recorded for this task”; test that the named review’s accepted decision remains scoped to it. |
| **Handoffs** · Saved tasks → o | `No saved handoffs` | — → — | Offer one valid next step to create a handoff instead of edit/export/delete on an empty selection. A generated task brief is not a saved From/To handoff. |
| **Handoff draft** · Saved tasks → h | `From  Pi · Clipboard image` | 60/80/120 → — | Fixed the From label. Remove the repeated provider in To and surface both projects when known. Preview should state goal, last action, blocker, next step and omissions. |
| **Handoff after resize** · Resize focused draft; do not save | `To    Pi · Checkout review` | 60/80/120 → — | Keep From, To and unsaved state across layout change. Retest with two equally named destinations and an unsaved note; recovery must not link a different run. |

## Empty, live and conditional surfaces

These are separate from the 62-state matrix. “Test” in the last column is a proposed acceptance check where the evidence is missing, not a claim that it ran.

| Surface or condition | Evidence status | Action and acceptance check |
| --- | --- | --- |
| Empty history | Real empty configured archive; ten routes at each size: Agents, Activity, MCP, Traces, Host, Metrics, Findings, Operations, Usage and Home. The skill roster was empty. | Keep empty, missing and unauthorized distinct. Suppress actions that require a selected row; no fake zero measurement and no auto-discovery of user histories. |
| Live Home, selected request and permissions | Replayed full and degraded release stories in disposable homes. “Awaiting response” survived an unavailable collection source. A new outcome arrived without moving a selected decision. | Keep task/worker, requested action, actor, scope and effect separate. A retry must not inherit a previous allow or successful result. |
| Delegated work and independently registered provider | The degraded scenario reached the explicitly identified child “Release notes › Changelog.” An external standalone adapter ran through configured collection, once with a decision and once without. | Keep the child distinct from the parent; state when there is no verified terminal to return to. Test identical names under different parent owners, not inferred relationships. |
| Local Host Now, populated Host history, processes | Only the empty archive was in the matrix; no reading of the operator’s current process list. | Put hostname/recorded scope, capture time and units together. Test a synthetic retained host versus local live sample; neither may impersonate the other. |
| Telemetry exemplars, multi-span trees, evaluation lists/revisions and protected payload readers | One structural error span, two gauge points and a failed evaluation receipt were replayed. These deeper conditional routes were not an end-to-end visual sweep. | Seed a linked exemplar and a broken link; show measured value, unit and actual link evidence. Preserve revision/capture scope. Test missing, denied and revoked details without exposing bodies. |
| Investigate paths/commands/instructions, private file edits, Git diff, internal review, review receipts/excerpts/notes | Failure mode was traversed; workspace tests cover native content gates and scoped review. No claim of visually qualifying every protected reader or export format. | Make “reported target,” “authorized source preview,” and “verified diff” distinct. Test stale grants, mismatched histories and missing sources; the empty state should explain the next safe action. |
| Task editing, decisions, handoff preview/export/delete, clipboard | Opened drafts/empty lists and verified a populated saved brief through a fresh CLI process. No OS clipboard copy, deletion, or saved From/To draft in the panel sweep. | Confirm recipient/project, selected fields and destination before an explicit write. Reopen a saved draft in a new process and verify the same owner and next action; cancellation must be inert. |
| Theme selection, mouse, focus, accessibility | Keyboard, text cells, Unicode and a focused resize were exercised. No visual contrast, screen reader, real terminal/font or mouse usability study. | Ensure color is redundant with words; test mouse and keyboard reach the same action; test contrast, wide glyphs, focus announcement and recovery in actual terminals. |
| Live receiver / remote or legacy readers / platform-specific runtime locate-resume | Inspected inventory (Agents, Activity, Traces, Findings, Pending). No external receiver, SSH target, personal multiplexer, macOS, or real Kiro client was qualified. | Repeat owner, offline/partial, revoked and unsupported cases through a disposable authorized receiver. Require a verified native destination or say that the return route is unavailable. Do not advertise remote parity on local evidence. |
| Diagnostics, collection recovery, notification delivery/retry | Degraded live collection and metadata-only requests covered by PTY stories; no real desktop notification, service install, delivery retry or capture-policy change. | State what failed and what history is still readable. Test that repair/notification actions identify their target and never grant execution authority. |

For exact cells at every size rather than these excerpts, run the [reproduction commands](results.html#reproduce) with `--cells`. The runner creates its own history; it takes no user archive.
