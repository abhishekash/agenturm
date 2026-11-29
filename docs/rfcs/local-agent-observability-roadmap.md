# Make Agenturm answer “Who needs me?”

**Start with the developer who has three agents running and has been away for ten minutes.** When they open Agenturm, the first selectable row should tell them which agent is waiting, what it asked for, and where to respond. When they come back, that same request should explain what decision was recorded and what the agent did afterward. On a quiet day, the reason to open Agenturm is to see what changed and which results are ready to review.

This is a proposed implementation roadmap for the Rust cockpit. The review used the 0.3.17 checkout at `f90357dd` and the subsequent keyboard and mouse navigation change at `f0a2c603`. The screen observations below use synthetic sessions. The usability targets are proposed release criteria.

## What gets in the operator’s way today

| Finding | Consequence | What to build on |
| --- | --- | --- |
| In the 14-session fixture, the first selectable task is on **row 9** at both 80×24 and 60×18. At 120×32, seven destinations and eight counts appear above the list. At 60×18, just six task titles fit. | The developer reads the application’s navigation and filter state before reading a single agent’s work. A wide preview spends space repeating the selected row’s title, state and provider. | Keep stable selection, the compact drill-down, prompt access and the keyboard/mouse improvements. Spend the recovered rows on the actual question or last meaningful action. [Command center](../../crates/applications/agenturm-ui/src/workspace/command_center.rs) · [Rendered fixture](../../crates/applications/agenturm-ui/src/workspace/command_center_visual_tests.rs) |
| The Attention filter includes failed, interrupted and blocked sessions alongside pending requests. The fixture’s failed session contributes to both Attention and Errors. The separate Workflow view already lists pending requests by owner. | “Attention 1” can mean a failed run that ended yesterday or a developer blocking a worker right now. Those call for different responses. | Promote the Workflow request list into the default Agents view. Keep failures discoverable under work to review. [Filter and selection](../../crates/applications/agenturm-ui/src/workspace.rs) · [Workflow](../../crates/applications/agenturm-app/src/cockpit_workflows.rs) |
| Transcript attention uses the latest 5,000 observations and the latest lifecycle state per source, session, worker and turn. The bound native event bridge has its own durable query. The combined list is capped at 200. | A burst of activity elsewhere can push an older transcript request out of view. Two requests in one turn can collapse to one wait. A partial-coverage flag preserves honesty but cannot recover a missing row. | Use the bridge’s request identity and replay semantics as a model for durable transcript attention. [Request projection](../../crates/applications/agenturm-app/src/cockpit_workflows.rs) · [Native attention store](../../crates/storage/agenturm-store/src/native_attention.rs) |
| The Permissions pane starts with “Allowed now / Unknown”. The protocol already represents a decision, target, scope and origin. None of the five bundled Rust transcript readers reviewed emits that typed decision. | A new Permissions tab would still leave the operator guessing whether someone said yes, a rule intervened, or a command ran. | Start with one reader and one real decision shape. Present the request, decision and observed operation together when their identities match. [Permission contract](../../crates/core/agenturm-protocol/src/permission.rs) · [Current pane](../../crates/applications/agenturm-app/src/session_evidence.rs) · [Bundled readers](../../crates/plugins/harnesses) |

Three design choices from other terminals apply directly here.

- **Pi** lets a developer navigate to a specific point in the session tree. Give each Agenturm request and result a direct path back to the turn and worker that produced it. [Pi session navigation](https://pi.dev/#tree-structured-shareable-history)
- **Claude Code** distinguishes an immediate permission request, a later prompt reminder and an idle notification. One request deserves one row. A quiet terminal alone supplies no reason to interrupt anyone. [Claude Code notification events](https://code.claude.com/docs/en/hooks#notification)
- **OpenCode** distinguishes allowing a single operation from saving a rule for future operations. Show the scope the provider reports. An observed decision and a subsequent action each deserve their own timestamp and evidence. [OpenCode approval choices](https://opencode.ai/docs/permissions/#approvals)

## The proposed opening screen

The following examples show a **target experience with synthetic evidence**. The Codex row assumes a future source can identify the command. With today’s request-only record the same line would say “Approval requested” and still take the developer to the right session.

**Wide terminal, 120×32.** One list with a preview of the selected request. A user can choose where to go before opening a detail view.

```text
Agenturm   Live
Needs you                                              Selected request
> api      Codex    Approve cargo test            4m   Fix invoice rounding
  cli      Kiro     Input requested               1m   Codex requested shell access 4m ago
                                                       Command   cargo test
For review                                             Decision  Awaiting response
  web      Pi       Edited routes after tests passed   Respond in the Codex terminal

Working
  docs     Claude   Reading install guide

Enter Inspect    L Locate terminal    / Find    : More
```

**60×18 tmux split.** One selectable list. Enter replaces it with the same request detail. Esc restores the selected row and scroll position.

```text
Agenturm   Live
Needs you
> api   Codex   Approve cargo test                4m
  cli   Kiro    Input requested                   1m

For review
  web   Pi      Edited routes after tests passed

Working
  docs  Claude  Reading install guide

Enter Inspect   / Find   : More
```

At 80×24 use the single list with room for task titles and worker breadcrumbs. At 60 columns truncate long targets after the action and reveal the permitted full value in detail. Below the existing 60×18 floor, show the minimum size and an exit hint. Keep selection visible in monochrome. Move grouping, time filters, MCP inventory, token totals, host graphs and trace exploration behind the existing views and palette. Preserve numeric shortcuts for people who already know them. Update the [compact navigation contract](rust-ui-compact-navigation.md) as part of the home-screen change.

**What earns a row**

| Section | Entry and ordering | When it leaves |
| --- | --- | --- |
| Needs you | Explicit approval or reply from an identified owner. Show an identified worker directly, with parent context where recorded. One row per distinct request. For sources that expose only a wait, show one owner-level row at that source’s precision. Oldest comparable open request first, with stable identity as a tie-break. | A matching answer, cancellation or authoritative end of that wait. Marking seen only annotates it. A closed turn can end the wait with the decision still unknown. |
| For review | A recently finished task, terminal failure, or a check followed by another edit. Lead with the consequence, such as “Tests passed, then 2 files changed”. Put the most recent change first. | An operator review of that evidence version. A materially changed outcome can return. A recovered tool error stays inside its turn. |
| Working | Reported active sessions, ordered by the last meaningful recorded step. Show only a few initially, with the full roster reachable in one action. | A new lifecycle record changes the section. Silence alone supplies neither a failure nor a request. |

Keep keyboard focus on the selected identity during refresh. If an inspected request resolves, show its resolution in place until the user returns to the list. If collection is delayed or disconnected, retain the last observation with its age and source status. Label archives as snapshots. Distinguish “No sessions discovered”, “Checking requests”, “No open requests in covered sources” and “Request history incomplete”. Show available work immediately while the rest loads.

## Delivery sequence

Ship the first screen as a preview after step 1. Make it the default once step 2 and the five-second triage test pass. Step 3 is the next release worth demonstrating to users. Step 4 can reuse the same detail navigation once the permission story works end to end.

### 1. Put the existing requests on the first screen

**First pull request.** Change the default Agents presentation to render the existing Workflow requests above the roster. Use the current request owner, reason, age and local seen status. Make Enter inspect the selected request, with a direct route to the owning turn. Expose the existing Locate action for eligible main sessions and the supported resume-command copy action as a fallback. For an unlocatable worker, show its source, project and recorded parent so the developer knows where to look. The user answers in the native agent terminal. [Workflow actions](../../crates/applications/agenturm-app/src/cockpit_workflows.rs) · [Terminal location](../../crates/applications/agenturm-app/src/workflow_route.rs)

Render this increment with the current partial-coverage notice. Deliver it independently of new adapters or a database migration. Use the current roster and Review evidence for the lower sections. Give the home renderer and Workflow a common request presentation so their wording and actions stay aligned.

**Pass when** the existing Codex approval, Kiro interaction and quiet-running fixture puts both requests above the quiet run at 80×24 and 60×18. The first request appears within three rows, with zero navigation. Add a failed run and a collapsed parent with a waiting worker. The failure stays in For review and the worker is directly selectable. Key and click open the same request. Esc returns to it. [Existing acceptance script](../../scripts/validate-session-attention-demo.sh)

### 2. Make the list reliable under load

Start this alongside the home prototype. Extend the store’s request query to include transcript evidence, with an index updated in the same write as admission, correction or retention. Page by stable request identity and ordering. Preserve source, session, turn, worker, request or lifecycle-event identity, revision and clock provenance. Link duplicate bridge and transcript observations only with a proven shared identifier. Preserve owner-level waits when a reader has no request-level evidence. Reuse this query in Agents, Workflow and `attention status/watch`.

Backfill old writable databases in bounded batches using the session catalog pattern. A legacy read-only archive keeps the bounded fallback with its coverage label. Keep the list interactive during backfill and distinguish full coverage from a completed page of partial history. [Store](../../crates/storage/agenturm-store) · [Catalog migration and timing](../cockpit-performance-results.md)

**Pass when** two concurrent waits with distinct IDs survive a restart, a seen acknowledgement, and 5,001 unrelated observations. Resolving one only removes that request. Exercise duplicate replays, out-of-order arrival, revised facts, pruning, source-ID collisions and an older archive. With 201 pending requests the last is reachable. The CLI and TUI agree on identities and coverage at the same snapshot.

### 3. Answer “What did it do with that permission?”

Start provider fixture work alongside step 2. Ship a chronological permission history on the selected turn. The same detail should open from a pending request, a past session, or a linked action. This example assumes the source recorded all three events.

```text
14:32  Requested   Write build/report.json      worker: report
14:33  Allowed     User · this operation only
14:33  Wrote       build/report.json            tool reported success
```

Each line opens its own source event. Record who requested, who or what decided, capability and target, scope, and the linked operation outcome where supplied. Put a saved rule, expiry or revocation on its own line when recorded. An effective grant needs an authoritative current snapshot. If a grant lacks a linked tool result, say “Allowed once · execution unobserved”. If all the reader saw was a denied tool result, say “Tool reported denial · decision source unknown”. Inspecting a run should also reveal standalone operations for which authorization history is unavailable.

| Source on the reviewed Rust path | First deliverable |
| --- | --- |
| Codex records approval and reply requests, including a typed request where exact identity is available. | Lead the attention milestone with this path. Carry the native request ID into detail. Show the resolution or decision only to the precision of the captured event. [Codex reader](../../crates/plugins/harnesses/agenturm-codex-harness/src/codex/approval.rs) |
| Kiro tracks interaction identity and consent rounds, emits a generic wait/resume, and can record a tool denial. | Pilot the permission history here. Preserve call and round across request and resolution. Add typed decisions for versioned records that explicitly encode an answer. If the available format only records resolution, ship that partial history and label the missing decision. [Kiro reader and fixtures](../../crates/plugins/harnesses/agenturm-kiro-harness/src/kiro.rs) |
| Claude Code, Pi and OpenCode have useful session or operation history. Their bundled readers here supply no typed permission decisions. | Publish coverage per reader and capture mode. Qualify a versioned local event, optional hook or extension for each missing fact. First candidate after Kiro is a Claude permission request. A reminder must coalesce only when identity permits. Pi and OpenCode continue to show recorded work during qualification. [Claude hook fields](https://code.claude.com/docs/en/hooks#permissionrequest-input) · [Readers](../../crates/plugins/harnesses) |

Make the first engineering ticket a capture spike on a disposable local project. Exercise an allow-once, a denial and a subsequent retry in a named provider version. Compare the on-screen choices with its retained events. Keep a minimized synthetic fixture with those field shapes. If Kiro omits the decision, use its partial history and move the full example to a provider event or opt-in observer that actually receives the decision and operation IDs. The basic cockpit must still work from local discovery alone.

Use the existing permission contract and operation identity on observations. Put native parsing in the reader, common association rules in one projection, and presentation in the session inspector. Preserve the existing access rules for tool payloads and Linux local prompt reading. The request and its age should display with metadata alone. [Permission fields](../../crates/core/agenturm-protocol/src/permission.rs) · [Local content access](../default-prompt-history.md)

**Pass when** a version-pinned synthetic transcript traverses reader → store → inspector with a verifiable decision, or explicitly demonstrated partial coverage for that reader. Require at least one source-backed decision-and-operation example before advertising the full feature. Test a rule denial followed by a successful retry, a grant with no execution, and two identical concurrent commands with one result. Only a verified identity link justifies attributing that result. Ambiguous operations stay independently inspectable.

### 4. Make returning to finished work worthwhile

Open For review on the user’s request, the agent’s reported outcome, the files or commands observed, and the last relevant check in event order. Reuse the existing turn Review and prompt reader. Show “Tests passed, then src/routes.rs changed” where ordering and scope establish it. Enter opens the check or edit. Group routine reads and repeated calls behind one expandable line. Surface duration, token use, logs or traces in the selected turn when they help explain a delay, retry or failure. [Turn evidence and Review](../../crates/applications/agenturm-app/src/session_evidence.rs) · [Review CLI](../../README.md#inspect-and-hand-off)

**Pass when** someone returning to a completed run can identify the task, the change, the last check and a later edit without opening a telemetry view. A completion claim with missing checks says so. A delegated worker’s checks stay attributed to that worker. The plain CLI review and the TUI agree on the underlying evidence.

## How to decide whether to ship it

1. **Compare task completion.** Give five developers who regularly run multiple terminal agents equivalent mixed-session histories on the old and new designs. Alternate the order. Ask “Which agent is waiting for you, why, and where would you respond?” Aim for at least four of five to identify the owner and reason within five seconds, unaided. Record wrong selections and time to reach the correct native terminal separately.
2. **Test permission comprehension.** Give each developer an allowed operation with a result, an allowed operation without a result and a rule-denied attempt followed by a retry. Ask what ran, who authorized it and how far the grant extended. Target four of five correct across all three, with zero false claims of execution or continuing authority in rendered fixtures.
3. **Measure waiting and responsiveness separately.** Reuse the release PTY benchmarks for first selectable row, key-to-detail and receipt-to-visible request under sustained activity. Keep the existing warm targets of 500 ms p95 for a selectable home and 16 ms p95 for selection. Set a proposed two-second p95 from local collector receipt to visible request on the reference fixture. Report discovery delay separately. [Existing performance targets](../cockpit-performance-plan.md) · [Attention timing fixture](../../crates/applications/agenturm-app/tests/attention.rs)
4. **Check voluntary use.** After the task tests, have participants keep the candidate beside their own agents for a week. Ask for one instance where it brought them back to a waiting agent and one where it interrupted them unnecessarily. Collect timings and observations locally by consent. Use missed waits and mistaken permission conclusions to choose the next reader or UI change.

For the first release demo, leave a working agent, a failed run and a Codex session awaiting approval on screen together. Select the request, locate its verified terminal, answer it there and watch the wait clear in Agenturm. Replay the same scenario with a delegated worker to demonstrate how the operator finds its owning session.
