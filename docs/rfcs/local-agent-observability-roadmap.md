# Make Agenturm answer “Who needs me?”

**Start with the developer who has three agents running and has been away for ten minutes.** When they open Agenturm, the first selectable row should tell them which agent is waiting, what it asked for, and where to respond. When they come back, that same request should explain what decision was recorded and what the agent did afterward. On a quiet day, the reason to open Agenturm is to see what changed and which results are ready to review.

This is a proposed implementation roadmap for the Rust cockpit. The review used the 0.3.17 checkout at `f90357dd` and the subsequent keyboard and mouse navigation change at `f0a2c603`. The screen observations below use synthetic sessions. The usability targets are proposed release criteria.

[Start with the ordered implementation tickets](local-agent-observability-build-guide.md) · [Try the interactive terminal reference](local-agent-observability-preview.html)

## Plugin architecture

A new agent that reports the same facts must get the same cockpit experience through configuration alone. Its harness translates native records into typed observations. The plugin host validates them, the store indexes them, and Home, Workflow, Permissions and Review consume the shared facts. A provider that only reports requests gets a useful waiting row. Additional decision and operation evidence fills in the same timeline. Terminal handoff is a separate, optional action verified by the host. [Workspace architecture](../rust-workspace-architecture.md) · [Implementation boundaries and test](local-agent-observability-build-guide.md#plugin-boundaries)

Prove this with two sources during implementation: a bundled reader and the independently built test harness loaded through the configured plugin catalog. The latter must reach the same request, decision and result screens without adding its name to production code. Ticket 01 establishes the fixture and ticket 18 exercises the complete path. [Standalone harness](../../crates/applications/agenturm-app/tests/fixtures/standalone_harness)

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

## First launch and local tracing

On first interactive local launch, show Home while discovery runs and ask **Enable local tracing for your agents?** Explain that selected harnesses can send operation traces to Agenturm on this machine. **Enable** opens a checklist of detected harnesses. Each row shows its human name, current setting and whether its installed version supports local OpenTelemetry trace export. Space toggles a supported row and Enter applies the choices. **Skip** opens Home immediately. Remember the choice and expose **Manage local tracing** in the palette so users can turn individual harnesses on or off later. [Build ticket](local-agent-observability-build-guide.md#05a--offer-local-tracing-on-first-launch)

## One continuous operator flow

The reference follows **Invoice rounding**, a Codex task in **billing**, from a waiting request through a recorded decision, execution and review. The title, owner and breadcrumbs stay recognizable across every screen. The reference includes synthetic future capture to illustrate the full flow. A live source that supplies only the request kind shows “Approval requested”.

| What the developer does | What Agenturm shows |
| --- | --- |
| Launch beside the running agents | **Needs you** first. The selected task, the requested action and the age are visible together. Below them, **For review** holds the Pi task that changed after its tests, and **Working** holds ongoing work. A failed run alone creates no request. |
| Inspect the Codex request | **billing › Invoice rounding** and the recorded command. Inspecting is read-only. For an eligible main session, **Locate terminal** finds the verified owner. The Kiro worker uses **Release notes › Changelog** from its recorded parent and role. |
| Answer in the native terminal and return | The open detail updates in place. After an explicit allow-once and resume, it shows the actor, scope and that no execution has been observed. The task moves to **Working**. When an identified tool result and turn end arrive, the task moves to **For review**. A tool result by itself updates only that operation. |
| Inspect Permissions from either the request or the finished run | Both routes open the same timeline. Each entry has its own timestamp and source event. A decision with no operation result stays visible. A rule, one-time answer, tool denial and current effective grant each require their own evidence. |
| Open a particular result, then back out | Enter opens the selected piece of evidence. Esc retraces one step at a time to the same subject, including after it moves sections. Returning to the review shows the relevant check and any later edit. |

Try the **native answer** and **tool result** replay controls while the request detail is open. They belong to the fixture outside the terminal. The production equivalent is a collector update after action in the provider. [Interactive reference](local-agent-observability-preview.html)

## What the terminal should look like

At **120×32**, use one task list and a quiet preview with the selected request’s substance. At **80×24** and **60×18**, use one column and let Enter reveal detail. In all three layouts the first actionable task starts by row three. Drop the root tab strip, filter counters, framed Tasks heading, repeated column headings and duplicate loaded/shown footers from Home. A single footer shows the keys that apply here. Keep existing numeric destinations and the palette for telemetry, grouping and history. Fit text in terminal cells and keep focus legible in monochrome.

Use the task title as the heading, the action as the sentence and project, provider and age as supporting text. Use a consistent selection bar, a warm accent for a pending question and restrained emphasis for results. Leave one line between groups where space permits. Give the preview space for the command, question, or change the operator is deciding about. A second rendering of the row’s labels uses that space poorly. Apply the same hierarchy to request, timeline, evidence and review.

**An ID is a routing key.** On ordinary screens show a name, a path, an action or a time. Keep UUIDs, event hashes, session keys and snapshot tokens inside typed routes and machine output. The existing explicit technical Details view and a deliberate copy action are appropriate places to retrieve them. Preserve literal user-authored prompt and command content. The build guide covers missing titles, duplicate worker names, stale metadata, and how to test every screen for ID leaks.

## Release order

| Increment | Deliverable | Release decision |
| --- | --- | --- |
| 1. A selectable Home and connected detail screens | Human labels throughout the daily flow, existing Workflow request data, one navigation path for keyboard and click, and instant return to the selected task. | Exercise the reference fixture in the real TUI before changing the default. |
| 2. Reliable attention | Store and page open requests. Share one result between Home, Workflow and the attention CLI. Handle partial coverage, old archives and restart. | Switch the default once the continuity tests and five-second triage test pass. Existing users can still open the full Agents roster through the palette. |
| 3. Permission history | Qualify a native provider with known input and output. Ship the partial cases even where the source omits the decision. Associate an effect only with matching source, owner and operation evidence. | Demonstrate a real provider path through reader, store and TUI before claiming decision-to-execution coverage for that provider. |
| 4. Review after completion | Put the task, reported outcome, relevant changes and last check in order. Let users follow a particular edit or result and return to the same review. | The returning developer can answer “what changed after the last check?” without opening a telemetry view. |

Implement these increments using the [build guide](local-agent-observability-build-guide.md). It defines which existing Rust types to extend, the fixture for each ticket, and how to verify the complete round trip.

## How to decide whether to ship it

1. **Compare task completion.** Give five developers who regularly run multiple terminal agents equivalent mixed-session histories on the old and new designs. Alternate the order. Ask “Which agent is waiting for you, why, and where would you respond?” Aim for at least four of five to identify the owner and reason within five seconds, unaided. Record wrong selections and time to reach the correct native terminal separately.
2. **Test permission comprehension.** Give each developer an allowed operation with a result, an allowed operation without a result and a rule-denied attempt followed by a retry. Ask what ran, who authorized it and how far the grant extended. Target four of five correct across all three, with zero false claims of execution or continuing authority in rendered fixtures.
3. **Measure waiting and responsiveness separately.** Reuse the release PTY benchmarks for first selectable row, key-to-detail and receipt-to-visible request under sustained activity. Keep the existing warm targets of 500 ms p95 for a selectable home and 16 ms p95 for selection. Set a proposed two-second p95 from local collector receipt to visible request on the reference fixture. Report discovery delay separately. [Existing performance targets](../cockpit-performance-plan.md) · [Attention timing fixture](../../crates/applications/agenturm-app/tests/attention.rs)
4. **Check voluntary use.** After the task tests, have participants keep the candidate beside their own agents for a week. Ask for one instance where it brought them back to a waiting agent and one where it interrupted them unnecessarily. Collect timings and observations locally by consent. Use missed waits and mistaken permission conclusions to choose the next reader or UI change.

For the first release demo, leave a working agent, a failed run and a Codex session awaiting approval on screen together. Select the request, locate its verified terminal, answer it there and watch the wait clear in Agenturm. Replay the same scenario with a delegated worker to demonstrate how the operator finds its owning session.
