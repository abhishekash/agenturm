# Agenturm: why the features may not feel useful

**Product and UX review · 16 November 2026**  
**Scope:** current repository, published product story, local-agent workflows, implementation and validation evidence. This is a desk review, not a user study.

## Executive summary

Agenturm appears to have a **value translation and focus problem more than a feature shortage**. It collects agents, activity, tool calls, traces and other records, then adds review, attention and handoff workflows. But a user who sees a roster and event stream still has to figure out: *What should I do now, and what does this change for me?*

The repository is candid that the product has **0 observed pilot participants, 0 observed sessions and 0 repeat-use observations**. It has extensive implementation, fixture and contract validation, but no evidence here that unfamiliar users understand the product, that it saves time, or that they return to it voluntarily. The product walkthrough docs make the same distinction: a better explanation and passing automation do not establish adoption. (Sources: `docs/pilot-kit.md:3-5`; `docs/rfcs/review-notes-completion-plan.md:17-28`; `docs/product-demo.md:57-63`.)

The current story tries to make several valuable but different jobs equally prominent: monitor a fleet, inspect activity, investigate MCP failures, verify reported completion, preserve decisions, export receipts, understand usage, and continue work later. The result can read as **“a lot of agent telemetry”** instead of **“here is the next useful decision.”**

### Recommendation

For a narrowly defined audience—developers who regularly run several local coding-agent sessions—lead with one loop:

> **See which recorded agent request needs you, understand why, and return to the right terminal.**

Then make Review, Activity, MCP and traces supporting evidence for that loop. Keep saved tasks and receipts available for users who need them, but do not ask every new user to understand those workflows first. Do not add another user-facing feature until this existing loop has been observed with target users.

This is a **testable positioning hypothesis**, not a conclusion about market demand. The research note itself ranks attention as Agenturm’s best initial fit and names parallel-session engineers as its initial customer hypothesis, while explicitly leaving adoption and repeat use unvalidated (`docs/research/2026-11-11-terminal-agent-research.md:5-7, 119-142`).

## What I reviewed

- Product promise, first-run instructions, keymap, and feature inventory in `README.md`.
- The current UX/IA contract in `docs/terminal-ux-spec.md` and the Agents experience assessment in `docs/agents-experience-review.md`.
- Attention and Workflow behavior in `docs/usage.md` and `docs/validation/persistent-attention.md`.
- Review and receipt boundaries in `docs/work-receipts.md` and `docs/releases/0.2.4.md`.
- Continuity and pilot protocols in `docs/saved-tasks.md`, `docs/rfcs/workflow-pilot.md`, and `docs/pilot-kit.md`.
- Positioning research in `docs/research/2026-11-11-terminal-agent-research.md` and the walkthrough assessment in `docs/product-demo.md`.

This review assesses the repository and its claims, not the current behavior of every published binary or runtime adapter. Human-use statements below are limited to what repository records establish.

## The central problem: records are visible; outcomes are not yet obvious

Seeing a session, prompt, event, or tool call is an input to a decision, not itself a user outcome. A useful product needs to answer, in the user's context:

1. **What needs me now?**
2. **Why does it need me, and what is the evidence?**
3. **Where do I go to act, and how will I know the item is resolved?**

The current README is more outcome-aware than a generic observability pitch: it says “which run produced this result, and what supports ‘done’?” and lists attribution, evidence review and continuity (`README.md:25-42`). But it then exposes seven views and multiple secondary workflows (`README.md:159-175`). A newcomer can therefore understand the inventory without learning which view is the daily entry point or what successful use looks like.

This is especially costly because Agenturm is read-only with respect to the agents: users reply or approve in the native terminal, and the product does not launch or control the work (`README.md:40`; `docs/usage.md:255, 265`). The essential value is consequently in **routing attention and reducing reconstruction**, not in collecting more panels.

## Findings, ordered by importance

### P0 — Product usefulness and repeat use are unproven

**Repository fact:** the pilot kit records zero participants, sessions and repeat-use observations. The acceptance ledger says continuity adoption is not observed; the quality report says human reconstruction/repeat-use and live-producer qualification remain open. (`docs/pilot-kit.md:3-5`; `docs/validation/review-notes-acceptance.md:287-301`; `docs/validation/quality-completion.md:31`.)

**Implication:** passing tests, synthetic examples and detailed engineering contracts demonstrate that particular behaviors are implemented or bounded. They do not demonstrate that people understand them, prefer them to existing habits, or get a better result. Avoid phrases that imply proven time savings, reliable cross-runtime coverage or habitual value.

**Action:** pause expansion of user-facing jobs. Run a small, consented, observed test of the existing attention loop with the intended user cohort. The pilot protocol already gives a safe foundation and warns against treating generated fixtures as human evidence (`docs/rfcs/workflow-pilot.md:1-22`; `docs/pilot-kit.md:5-11`).

### P1 — Too many product jobs compete for the first-use story

The product currently teaches a five-chapter journey: find who needs you, read prompts, review “done,” investigate a failed MCP call, and preserve a handoff (`docs/product-demo.md:11-20`). The README similarly emphasizes roster, hierarchy, prompt reading, review, continuity, telemetry integrations and seven views (`README.md:31-40, 94-149, 159-175`). These are legitimate capabilities, but a new user must infer which one is the reason to keep Agenturm running.

**Impact:** feature breadth increases the explanation and navigation burden. It also makes the product sound like a dashboard with optional tools rather than a focused workflow. This fits the user-reported symptom; it does not prove that breadth alone causes non-use.

**Action:** one home-screen path, one demo scenario, and one sentence of positioning should explain the attention job. Surface other views as “inspect why” / “review what happened” routes from a selected item, not as equally important destinations in the product narrative.

### P1 — “Observability,” “evidence,” “receipt,” and “continuity” are not equally strong entry points

- **Observability** describes the system category and its many data sources, but does not tell an individual engineer why to open it now.
- **Evidence** becomes compelling when connected to a decision: e.g., a check passed, then a later edit happened. On its own it is abstract.
- **Receipts** are useful export artifacts, but the repo explicitly says reduced reconstruction time and fewer mistaken verification conclusions remain unmeasured hypotheses (`docs/work-receipts.md:3-17`). The CLI has identity, receiver, paging and privacy prerequisites (`docs/work-receipts.md:19-37`), which make it a poor first-run path.
- **Continuity** addresses a real problem, but saved tasks require deliberate authored notes, decisions, links and handoff review (`README.md:118-138`; `docs/saved-tasks.md`). This is a higher-effort, likely more episodic workflow; no voluntary repeat-use evidence is recorded.

**Action:** use these capabilities as supporting benefits only when they help finish the chosen attention job. Promote Review when a completion has evidence worth examining. Offer saved tasks when a user explicitly needs to resume or hand off. Keep receipts as an output option, not the headline.

### P1 — The default screen may make users inspect data instead of take a next step

The interface work is thoughtful: task-first rows, precise statuses, exact hierarchy, evidence explanations, selection preservation and compact layouts are documented (`docs/terminal-ux-spec.md:123-211, 289-368`; `docs/agents-experience-review.md:19-27, 91-101`). The important UX risk is not simply clutter. It is whether the selected record yields a clear, trustworthy **next step** without requiring the user to know a keymap or visit several views.

Some high-value paths are discoverable through secondary controls: Workflow inbox is `w`; saved tasks are `b`; palette and inspector modes have their own conventions (`README.md:70-72, 159-173`). The README does describe them, but the first-launch sequence itself is agent selection → inspector → Review/inbox, leaving the value proposition to be assembled by the reader (`README.md:68-74`).

**Action:** test the actual first launch, not only the spec or screenshot. Give the user one prompt: “Which agent needs you, why, and how do you get back to it?” Observe where they look, what they believe the badges mean, and whether they can reach the source terminal. Do not assume existing documentation knowledge.

### P1 — The attention workflow is promising, but capability boundaries constrain the promise

Attention is a concrete recurring job for people with parallel sessions. There is already a Workflow inbox; a seen request remains pending until fresh evidence resolves it, and monitor/collector state is distinguished from agent state (`docs/usage.md:261, 662-703`; `docs/validation/persistent-attention.md:15-21`). The watcher supports explicit desktop attempts, but desktop delivery is opt-in (`docs/validation/persistent-attention.md:5-16`).

Important limits: direct terminal selection requires a uniquely verified Linux/tmux pane; native replies and approvals still happen elsewhere (`docs/usage.md:265`). The native lifecycle bridge is opt-in, and the validation report says Codex notifications provide completion only, while approval/request contracts for Claude, Pi and OpenCode are not guessed; live Claude/Pi and actual desktop delivery were not validated (`docs/validation/persistent-attention.md:23-27, 57-72, 84`).

**Action:** make the promise specific to recorded signals and disclose what is unavailable in the current environment. Do not say “never miss an approval” or imply every runtime can be taken directly to its terminal. Measure false alerts and missed known requests as well as success.

### P2 — The user must already have usable records before the first-run promise appears

The quick start assumes supported agents are running and recent records are discoverable. An empty screen is explicitly possible, and the instruction is to run an agent and open diagnostics (`README.md:58-74`). This is honest, but it means a first-time user may encounter setup/coverage uncertainty before seeing the benefit.

**Action:** add no fake user data. Instead make the empty state a short activation checklist with: supported source detected/not detected; last successful collection; capture limitations; and one concrete way to produce a first record. Keep this truthful and avoid implying that absence of a record means no request occurred.

### P2 — The walkthrough is coherent but asks too much of a first demo

The current demo goes from attention and prompt context through completion review, MCP investigation and handoff (`docs/product-demo.md:11-20`). Its own validation section explicitly says explanation improvements do not establish adoption and do not replace sessions with unfamiliar developers (`docs/product-demo.md:57-63`).

**Action:** shorten the acquisition demo to one scenario: two agents, one recorded request, identify the owner/reason, return to the exact native terminal when supported, then see that it remains pending until source evidence resolves it. A brief second beat can show why “check passed, then edit” merits review. Label synthetic content as synthetic. Do not require the viewer to learn five feature families.

### P2 — Engineering validation is exceptionally deep, but can crowd out product learning

The repo contains extensive implementation plans, performance/coverage records, fixtures and acceptance ledgers. That rigor is an asset for a local evidence product, where false attribution or false certainty would be damaging. Yet the most important external gate remains unrun. A prepared pilot and a synthetic test cannot substitute for an unfamiliar user's observed behavior.

**Action:** keep correctness work, but make the next milestone a learning milestone with a denominator and decision. Do not treat another architecture pass, UI polish pass or more detailed docs as evidence of usefulness.

## The product should preserve these strengths

1. **Evidence honesty.** A reported completion is not certification; a passing check followed by an edit is different evidence (`README.md:112-116`; `docs/work-receipts.md:13-17`).
2. **Exact ownership and conservative uncertainty.** Parent/worker relationships and scoped evidence avoid attributing one agent's work to another (`README.md:102-104`; `docs/agents-experience-review.md:13-15`).
3. **Read-only authority boundary.** Responses happen in native agent terminals; Agenturm does not pretend to approve, launch or control work (`README.md:40`; `docs/usage.md:255, 265`).
4. **Local-first privacy controls and explicit sharing.** These are important trust prerequisites, though not proven acquisition drivers (`README.md:151-157`).
5. **Focused Review insight.** Check → later edit is a clear, teachable, actionable example (`docs/work-receipts.md:13-17`).
6. **Explicit coverage limits.** “Not captured,” unknown status, bounded history and unavailable terminal handoff should remain visible rather than being smoothed into confident claims.

The product should not remove telemetry depth or useful secondary tools simply to appear smaller. It should make their relationship to the primary user job obvious.

## Proposed product focus

### Target-user hypothesis

An engineer who **regularly runs two or more supported local coding-agent sessions**, has to check terminals for requests or completion, and already uses some combination of tmux, hooks, scripts or notes. A user with one short-lived agent session may not have enough repeated coordination pain to justify another monitor. This matches the repo's own customer hypothesis (`docs/research/2026-11-11-terminal-agent-research.md:132-142`).

### Promise

> **Know which recorded agent request needs you, why it needs you, and where to continue.**

Supporting sentence: “Agenturm watches supported local agent records and keeps explicit requests visible until fresh evidence resolves them. Reply or approve in the agent’s own terminal.”

“Recorded” and “supported” matter: the product must not promise complete capture or universal approval detection.

### First-use loop, using current capabilities

1. Start with the Agents/Today surface and show only the user's discovered coverage and monitor freshness clearly.
2. Put actionable attention ahead of generic activity. Select one exact request and explain owner, reason, evidence age and uncertainty.
3. Offer the strongest verified return action for that environment. If no exact terminal target exists, explain the supported alternative or why it is unavailable.
4. User replies in the native terminal.
5. Agenturm keeps the incident pending until fresh source evidence resolves it; “seen” is an acknowledgement, not approval or resolution.
6. From the same item, offer Review/activity/tool/trace evidence only when it answers the next question.

This is a product focus and presentation recommendation, not authorization to change runtime semantics or claim functionality beyond the current source contract.

## Validation plan and decision criteria

The prepared pilot already proposes appropriate tasks: identify a request and its owner, review a completion with check-after-edit evidence, save/resume a task, and repeat after a week (`docs/rfcs/workflow-pilot.md:7-22`). Narrow the next test to the proposed wedge first.

### Before showing Agenturm

Ask participants to demonstrate their current process for checking parallel agents. Record existing tools, terminal-check frequency, missed requests, and what they do when an agent is blocked. This distinguishes an actual pain from a reaction to a polished demo.

### First-use observed task

With synthetic data initially, and separately with consented real local sessions if available, ask each participant to:

- identify which request needs a response and explain its recorded evidence;
- find the owning session and reach the correct native terminal, or explain why this environment cannot support direct return;
- distinguish “seen” from resolved/approved;
- tell the difference between an agent issue and delayed/incomplete collection;
- identify a reported completion that merits review when a later edit follows a passing check.

Record time, wrong selections, unsupported conclusions, assistance required, and explicit unavailable cases. Include a control/baseline using the user's existing workflow where feasible.

### Repeat-use test

After initial observation, record over an agreed period: known requests surfaced / known requests, actionable alerts / alerts, missed requests, manual terminal checks, time to correct terminal, false status interpretations, use of Review, and voluntary return. Report actual participant/session denominators and missing observations. Do not turn the proposed pilot target of 90% actionable alerts into a claim unless measured (`docs/rfcs/workflow-pilot.md:20-22`).

### Decision gate

**Invest further in the attention loop only if** target users can explain why an item needs them, reach the correct session with less effort than their existing process, do not confuse acknowledgement with resolution, and choose to reuse it without prompting. If that does not happen, interview users about their real last interruption and revise or stop the wedge; do not respond by adding more views.

The sample proposed in repository docs (10–15 discovery participants) is directional and self-selected, not proof of market prevalence (`docs/research/2026-11-11-terminal-agent-research.md:136-142`; `docs/rfcs/workflow-pilot.md:5, 22`).

## What not to do next

- Do not add another dashboard, analytics surface, summary mode, export format or manual continuity field before the pilot.
- Do not market universal approval detection, guaranteed completion verification, “never miss” alerts, or correctness certification.
- Do not make receipts or saved tasks the default onboarding task.
- Do not add demo records to production empty states; improve coverage/next-step guidance instead.
- Do not treat more stars, clones, synthetic fixtures or internal usage as a substitute for observed target-user behavior.

## Bottom line

Agenturm is not short on features; it is short on **evidence that one existing workflow is sufficiently clear, frequent and valuable to become a habit**. The best-supported next move is to focus the product story and first-use path around actionable attention for parallel local-agent users, use evidence and review to support that loop, and run the human pilot that repository plans already call for.

If people do not choose to return to that loop, more feature breadth will not solve the underlying problem.

## Source index

- `README.md` — product promise, first-run path, capabilities and navigation.
- `docs/terminal-ux-spec.md` — intended IA, evidence and state contracts.
- `docs/agents-experience-review.md` — specific inspector, hierarchy and capture-scope issues and their implementation outcome.
- `docs/research/2026-11-11-terminal-agent-research.md` — qualitative external research, target-user hypothesis and proposed priorities.
- `docs/rfcs/workflow-pilot.md`, `docs/pilot-kit.md` — prepared but unrun human validation.
- `docs/validation/review-notes-acceptance.md`, `docs/validation/quality-completion.md` — explicit external-evidence gaps.
- `docs/usage.md`, `docs/validation/persistent-attention.md` — actual workflow and runtime/notification boundaries.
- `docs/work-receipts.md`, `docs/saved-tasks.md` — Review/receipt and continuity workflows and limitations.
- `docs/product-demo.md` — demo structure and its own adoption-validation caveat.
