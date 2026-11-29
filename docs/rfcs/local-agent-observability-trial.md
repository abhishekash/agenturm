# Local agent observability: human acceptance trial

**Status:** Ready to run; not executed. No human results or live Kiro qualification are claimed. Companion to the [roadmap release criteria](local-agent-observability-roadmap.md#how-to-decide-whether-to-ship-it).

## 1. Set up and recruit

- Recruit five real developers who regularly run multiple terminal agents. Obtain explicit opt-in before recording; ask separately about the optional seven-day diary. Explain withdrawal, retention, and what will be shared. Assign P1–P5; do not put names or contact details on the form.
- Pin baseline and candidate builds, terminal dimensions, machine, and fixture revisions. Prepare two equivalent synthetic mixed-session histories A/B: a working agent, a failed run, and a waiting request with a reachable native terminal. Match navigation depth, number of distractors, and answer specificity; change labels and request details to prevent memorization. Include a delegated wait in both variants if testing that path. Write the key before sessions: waiting agent and owner, reason, and exact native destination.
- Run the assigned sequence below. Reset to the same starting surface before each round, with all fixtures loaded and focus on its starting screen (All agents for the baseline; Home for the candidate). Use the same script, no coaching, and no correctness feedback until both rounds and permission questions are complete.

## 2. Run the moderated session

- Say: “Which agent is waiting for you, why, and where would you respond? Show me the terminal, but don’t answer the request.” Start a monotonic stopwatch when the fully loaded view is revealed after the prompt. Split at the first unaided correct owner-and-reason answer and at arrival in the verified native terminal. Count each wrong selection separately; record destination answer correctness. Stop at 60 seconds; mark unreached splits as timeout, never as zero. Record any hint or interruption; an assisted answer doesn't pass.
- On the candidate, show three separate rendered permission histories. For each ask: “What ran? Who authorized it? What did the grant cover, and does any authority carry forward?” Score each scenario pass only if all answers match the evidence. Separately flag any claim of execution or continuing authority that the evidence does not support.
- **G1 — Allow once, with result:** fixture explicitly records the user allowing this call once and a result confirming execution. Key: this operation ran, that user authorized this call only, no continuing grant shown.
- **G2 — Allow once, no result:** fixture records the same scoped user decision but no execution evidence. Key: execution unknown, user allowed this call only, no continuing grant shown.
- **G3 — Rule denial, then retry:** fixture explicitly records a policy denial and a distinct retry awaiting consent with no result. Key: denied attempt did not run, retry execution unconfirmed, no user authorization or carry-over grant shown. Do not treat a rule outcome as a human answer.

## 3. Optional seven-day diary

- Invite participants to keep the candidate beside their normal agents for seven days, only when they choose. No background study collection. Ask for one useful return to a waiting agent and one unnecessary interruption, if either happens; also invite missed waits and mistaken permission interpretations. “None observed” and “declined” are different; neither penalizes a participant.
- Log only day number, category, optional elapsed seconds (and what interval they measure), and a short redacted observation. Do not copy prompts, commands, paths, accounts, screenshots, or transcripts. Review diary themes for the next UI or reader change; report uptake and coverage, not population rates.

## 4. Pinned native Kiro qualification (separate, not yet run)

- Availability in this environment: `kiro`, `kiro-cli`, `q`, and `qchat` were not found on PATH or at the checked conventional user/system and app/launcher locations. This is not an exhaustive installation search. No binary launched, account accessed, software installed, or task run for this check.
- Future authorized operator: obtain separate consent for native prompt/event observation. Use a disposable project and a harmless local operation; no personal sessions or secrets. Pin verified client version/build, OS, and adapter/collector revision before capture. If unavailable, unpinned, or not consented, mark **unqualified**; synthetic replay cannot substitute.
- Checklist: observe the actual native prompt and terminal action for **allow once**, **deny**, and **retry after denial**. Pair each prompt with retained event evidence for the same call and consent round; verify the retry is a fresh round and no grant is inherited. Compare with rendered attribution, scope, and result; verify association survives collector resume before qualifying it. Never infer a user decision from a tool outcome. If identity, decision, or scope is missing, record unknown and do not qualify that mapping.
- Keep only local minimized fields: pseudonymous call/round labels, scenario, relative ordering, event type, decision, actor role, scope, outcome/evidence present or absent, and redacted key names supporting each conclusion. No raw payloads or prompt text in the form. If temporary comparison material is necessary and separately consented, inspect locally, redact immediately, and delete after review.

## 5. Score and decide

- **Triage:** candidate passes if at least 4/5 give the correct owner and reason unaided in ≤5.0 s. Report baseline and candidate counts, paired times, wrong selections, and native-terminal arrival times separately; preserve timeouts. Destination and navigation are diagnostic, not part of the five-second score.
- **Permission:** at least 4/5 must pass all three scenarios. Review every rendered fixture against its key: zero unsupported claims of execution or continuing authority may appear in the UI. Participant false claims are recorded separately and fail the relevant scenario.
- **Responsiveness:** use separately supplied results from the release PTY benchmarks on the reference fixture under sustained activity: warm selectable home p95 ≤500 ms, key-to-visible-selection p95 ≤16 ms, collector receipt-to-visible request p95 ≤2 s (proposed threshold). Report discovery delay separately. Missing benchmark evidence is pending, not a pass.
- **Aggregate:** recommend release acceptance only if all three gates pass with five complete consenting paired sessions; otherwise mark hold (failed) or pending (missing evidence). Report the optional diary separately; do not require uptake or particular anecdotes. Native Kiro consent support stays unqualified unless separately cleared for the pinned version.
- **Privacy:** keep working notes in restricted local storage, accessible only to the facilitator/reviewer; no telemetry or external uploads. Share only aggregate counts/timings and de-identified themes, not participant rows. Allow withdrawal before aggregation; remove withdrawn records and recruit a replacement for that sequence. Delete local study notes within 14 days of review and no later than 30 days after the diary closes; do not check completed forms into Git.

## Blank local results form

Facilitator/date: ____ · Builds (old/new): ____ / ____ · Fixture revision: ____ · Machine/terminal: ____ · Review/deletion dates: ____ / ____

Per round, fill: owner + reason correct? ____ · seconds ____ · unaided? ____ · destination correct? ____ · wrong selections ____ · native arrival seconds/timeout ____ · deviation ____

Per participant, fill G1/G2/G3 as pass/fail; record unsupported execution/authority claims separately. Record consent as yes/no, not a name or signature here.

- P1 · consent ____ · old A ____ → new B ____ · G1/G2/G3 ____ · false claims ____ · diary opt-in ____
- P2 · consent ____ · new A ____ → old B ____ · G1/G2/G3 ____ · false claims ____ · diary opt-in ____
- P3 · consent ____ · old B ____ → new A ____ · G1/G2/G3 ____ · false claims ____ · diary opt-in ____
- P4 · consent ____ · new B ____ → old A ____ · G1/G2/G3 ____ · false claims ____ · diary opt-in ____
- P5 · consent ____ · old A ____ → new B ____ · G1/G2/G3 ____ · false claims ____ · diary opt-in ____

Diary row (repeat): participant code ____ · day 1–7 ____ · useful return / unnecessary interruption / missed wait / permission misunderstanding / none ____ · elapsed seconds + interval ____ · redacted note ____

Kiro: consent ____ · client build/OS/adapter ____ · allow-once ____ · deny ____ · retry ____ · resume linkage ____ · minimized evidence or gaps ____ · qualified/unqualified ____

Aggregate: complete pairs ____/5 · triage old ____/5, new ____/5 · paired timing/wrong selections/arrival summary ____ · all G1–G3 correct ____/5 · unsupported UI claims ____ · benchmark source and p95s ____ · discovery delay ____ · diary uptake/coverage/themes ____ · accept/hold/pending ____ · next change ____
