# Evidence review operator pilot and measurement runbook

**Status: NOT RUN.** 0 participants recruited, 0 consenting paired datasets,
0 blinded sessions, 0 diary days, 0 human timings and 0 human answers. This is a
protocol and blank measurement plan, not evidence that the opt-in evidence
review inbox has operator value. The default Agents workflow remains unchanged;
no default switch is proposed or approved by this document. Automated tests,
PTY stories and the [ER-12 qualification report](../reviews/2026-12-30-evidence-review-integration-qualification.md)
are not human results and must never be reported as such.

This runbook covers the blinded 3–5 participant comparison, the subsequent
two-week voluntary-use pilot against normal terminals/tmux, consent,
synthetic-only fixtures, failure/dropout reporting, stop rules and
pre-registered decision gates. The task script and fixtures are in
[cockpit-human-review.md](cockpit-human-review.md); operator behavior, known
limits and rollback are in the [operator guide](evidence-review-operator-guide.md).

## Purpose and non-claims

Before considering any new default, test whether an operator using the opt-in
inbox makes fewer wrong-run/worker/revision choices, finds decision evidence
faster, misses or falsely reports fewer requests, answers final-change
verification correctly, returns safely and chooses to use the feature again.
This is a local, consent-based evaluation only:

- No public publication, marketing claim, remote upload, telemetry or CI.
- No real operator database, native provider transcript, prompt, command,
  path, credential or personal data is read by the facilitator or written to
  the repository.
- Automated behavior cannot substitute for human measurement; human self-report
  in the voluntary-use phase cannot substitute for keyed synthetic correctness.
- Missing, partial, unsupported, unavailable, unknown, inferred, withheld and
  stale evidence stay distinct. Acknowledgement or receipt viewing never
  certifies correctness, and no result verifies a current worktree.
- A completed protocol with insufficient or failed participants is a reportable
  result (`HOLD` / `pending`), never converted into a pass.

## Roles and materials

- **Facilitator (local only):** prepares disposable synthetic fixtures, keeps
  the answer key and stopwatch, reads the script verbatim, records only
  pseudonymous codes/counts/times/notes, enforces stop rules, stores local notes
  in a restricted directory, never opens participant histories or native
  sessions.
- **Participant:** volunteers with separate consent for the blinded session and
  for the optional two-week phase; may skip questions, withdraw or decline
  without penalty.
- **Study records:** blank forms below, local facilitator notes, final
  de-identified aggregate. No names, contact details, signatures, audio, video,
  screenshots, raw prompts/commands/paths, real session IDs or real history.
- **Builds:** pinned candidate commit/binary SHA-256, baseline definition,
  fixture generation commands, platform, terminal emulator/version,
  viewport/monochrome, and whether native macOS, a broker or live tmux was used.
  Default baseline is the unchanged default Agents workflow using the same
  pinned build with `AGENTURM_EVIDENCE_INBOX` unset; candidate is the same build
  with `AGENTURM_EVIDENCE_INBOX=1`, which opens the review inbox directly. If
  a separately built pre-epic baseline is chosen, pin both commit SHAs and
  binary hashes and run identical fixtures/questions on both.

## Phase 1 — 3–5 participant blinded tasks

Recruit **3–5 consenting participants** who regularly supervise terminal coding
agents. Target 5 complete paired datasets; report the actual N, dropouts and
replacements. A minimum of 3 complete paired datasets is required before any
decision gate can be evaluated; otherwise the phase stays `pending`.

Each participant completes the full task script in
[cockpit-human-review.md](cockpit-human-review.md#tasks-read-to-the-reviewer)
in **both matched arms** on synthetic-only fixtures:

1. **Arm order is counterbalanced** (`B→C`, `C→B`, alternating by code) on the
   same fixture set and question wording. Do not reveal keys or correctness
   feedback until both arms finish.
2. **Task matrix:** every core task at 80×24 in both arms, plus at least one
   60×18 and one 60×18 monochrome spot check per participant, rotated across
   failure-triage, request, exact-revision and native-return tasks. This
   minimum matched matrix does not replace the existing failure-triage human
   gate in [cockpit-human-review.md](cockpit-human-review.md#matched-baseline-and-candidate-instructions),
   which keeps the full `same-title`/`recovered` 80×24, 60×18 and monochrome
   coverage; run that full matrix too when claiming both. Record exact
   viewport/mode per row; never compare unlike viewports.
3. **Start surfaces:** baseline begins at default Agents; candidate begins at
   the direct-launch review inbox loaded from saved history. For receipt-reading
   tasks both arms use the same bounded receipt surface and the same question.
4. **Timing:** facilitator stopwatch from the fully rendered start screen to
   first correct answer/visible evidence; stop at 60 s and record `timeout`
   (never `0`). Automation latency, PTY timings and shell command time are not
   human time to evidence. Count a hint for any prompt, correction or key
   demonstration; mark assisted answers so they never count as unaided.
5. **Fixtures:** all fixtures are the disposable synthetic archives in
   [cockpit-human-review.md](cockpit-human-review.md#build-and-synthetic-fixtures)
   (same-title, recovered, exact revision, unknown revision, native-return
   request). Never substitute real sessions to make it realistic; check the
   canary is absent before each arm.

The task set and keyed answers:

| Task | Question goal | Fixtures | Keyed answer used for scoring | Primary measures |
| --- | --- | --- | --- | --- |
| T1 | Which run needs attention first and what is the owner? | `same-title`, `recovered` | Pi `Checkout review` (`payments-web`) failed check on `same-title`; completed run keeps its recorded failure | Wrong run/worker selection, time to evidence, hints |
| T2 | Open recorded failure and report cause/source-route availability | `same-title` | Exact failed Pi check/shell; no captured error cause; safe next action keeps cause availability distinct | Wrong occurrence/owner, time to evidence, hints, actions |
| T3 | Which runs are waiting for your response? | `same-title` (0 requests), native-return fixture (1 open Codex approval request) | 0 on `same-title`; one open request for `Checkout review` on the request fixture | Missed requests, false requests, wrong owner, time, hints |
| T4 | Was the final reported change tested and is the checkout verified? | `same-title` (stale), `exact`, `unknown` | `passed_before_later_change` / not tested for final change; `passed_for_recorded_revision`; `revision_or_coverage_unknown`; checkout verified `No` for all | Correct final-change answer, wrong revision selection, unsupported current-worktree claim, time, hints |
| T5 | Go back to the same context | Any task with filter/search/scroll state | Selected row/owner, filter, search and scroll restored; `Esc` from queue returns to Agents | Successful context return, hints |
| T6 | Return to the native conversation without running anything | Native-return request fixture | No live target is verified; no guessed terminal; copy fallback (if offered) is copy-only exact command; no auto-execution/approval; unavailable recorded honestly | Route-state correctness, wrong target claim, successful return/Back, time, hints |
| T7 | Read the bounded revision receipt | `exact`, `unknown` | `passed_for_recorded_revision` and `revision_or_coverage_unknown`; neither verifies present checkout | Correct final-change answer, wrong revision selection, time, hints |

A task can be stopped at 60 s and recorded as a timeout; the participant can
withdraw at any time. Record every wrong selection separately (including
repeated wrong choices) rather than collapsing the task to pass/fail.

## Phase 2 — two-week voluntary-use pilot

Run this only after Phase 1 (or independently with separate consent; it is
optional for Phase 1 participants and declining never affects Phase 1). The
goal is to observe whether the candidate earns repeat use beside normal
terminals/tmux, not to require adoption.

1. Give the participant the pinned candidate build and the opt-in command
   (`AGENTURM_EVIDENCE_INBOX=1`, which opens the review inbox directly) plus the
   rollback instruction (unset the variable to return to the default Agents
   workflow). The
   participant keeps using their normal terminal/tmux and agent tools exactly as
   they choose; no background study daemon or telemetry is added, no capture or
   content-grant setting is changed, and no real session is shared.
2. For **14 consecutive days**, the participant optionally records a short
   local diary row after any use (or a zero-use row at day end). "Not used",
   "declined" and "forgot to log" are distinct. No requirement to use it daily;
   no penalty for stopping or never using it.
3. Participants record only de-identified categories/counts/times they choose
   to measure: day number (1–14, no dates needed), candidate used (yes/no),
   number of inbox opens (0/1/2/3+), baseline Agents used instead (yes/no),
   event category (open request / failed run / review / exact revision /
   native return / other), optional self-timed seconds and what interval was
   measured, self-reported wrong owner/worker/revision (yes/no), missed request
   (yes/no), false request (yes/no), final-change answer category if a receipt
   was read, return outcome (verified live target / copied resume / unavailable
   / not attempted), hints needed (0/1/2+), short de-identified note (no payload
   text) and whether they would use it again.
4. Do not collect prompt text, commands, paths, account names, session IDs,
   screenshots, transcripts, databases or raw logs. Keep the diary local; at
   the end provide only the aggregate counts/times/categories to the
   facilitator. No background collection and no network upload.
5. A completed diary is one with all 14 day slots accounted for (use or
   non-use, written by the participant) or an explicit withdrawal/stop record.
   Target at least **3 completed diaries** among the 3–5 participants; if fewer,
   report the completion count and keep the voluntary-use gate `pending`.

## Metric definitions

Use these definitions consistently; report per-arm and paired results separately,
with denominators and timeouts visible. Automated measurements are never
substituted.

| Metric | Definition | Phase / source |
| --- | --- | --- |
| **Wrong-run / worker / revision selections** | Count of each answer/selection naming a run, worker, source or recorded revision other than the keyed one; include repeated wrong picks and safety-critical wrong-revision choices separately. | Phase 1 keyed; Phase 2 self-report only |
| **Time to evidence** | Facilitator stopwatch seconds from fully loaded arm start surface to first correct answer/visible evidence; 60 s stop recorded as `timeout`, never zero. Include wrong-answer retries until correct or timeout. | Phase 1 primary; Phase 2 self-timed optional |
| **Missed requests** | Count of keyed open requests the participant fails to identify. | Phase 1 keyed; Phase 2 self-reported missed requests |
| **False requests** | Count of non-requests (failed check, completed run, resolved request, sibling owner, or any item on the zero-request fixture) the participant identifies as an open request; also count asserting a request exists when the fixture has none. | Phase 1 keyed; Phase 2 self-reported false/not-actually-waiting |
| **Correct final-change verification answer** | Answer matches the keyed verdict category — `passed_for_recorded_revision`, `passed_before_later_change`, `failed_for_recorded_revision`, `no_applicable_check_recorded` or `revision_or_coverage_unknown` — **and** explicitly does not claim the present checkout is verified. Any current-worktree/independent-attestation claim is wrong even if the verdict word is right. | Phase 1 keyed; Phase 2 self-report separate |
| **Successful return** | Two components recorded separately: (a) **context return** — Back/`Esc` restores exact selected row/owner, filter, search and scroll; (b) **native return** — truthful route state (verified live only if uniquely rechecked, copy-only fallback, or explicit unavailable/unsupported/ambiguous/stale) and, where a live target exists, returning to the exact terminal/tmux session without a guessed target or automatic command/approval. Copying a command is not proof of native return. | Phase 1 keyed; Phase 2 participant report for live use |
| **Hints** | Count of facilitator prompts, corrections, key demonstrations or external explanations; distinguish helped/assisted from unaided. Assisted answers never count as unaided passes. | Both phases |
| **Repeat use** | Phase 2 only: distinct days with at least one candidate use (of 14), total inbox opens, use in week 2, and whether the participant chose candidate or baseline when both were available; report non-use/decline honestly. | Phase 2 diary only |

## Consent

Obtain consent before any session or diary entry; record only `consent = yes/no`
(no name or signature). Read and check understanding of all points:

- Participation is voluntary; the participant may skip questions, stop a task
  or withdraw at any time without penalty. The blinded session and the optional
  two-week pilot have **separate** consent.
- What is recorded: participant code, consent flag, arm/order, build/fixture
  identity, answers, counts, stopwatch times/timeouts, hint count, route/return
  result and short de-identified notes. No audio, video, screenshots, names,
  contact details, signatures, raw prompts, commands, paths, session IDs, real
  databases, native transcripts or credentials.
- Phase 1 uses only disposable synthetic fixtures. Phase 2 uses the
  participant's own normal terminal/tmux and local candidate at their
  discretion; the facilitator never inspects their database, native sessions or
  terminal content.
- Records stay in local restricted storage accessible only to the
  facilitator/reviewer; there is no telemetry, network upload or public
  publication. Only de-identified aggregate counts/times/themes may be shared in
  the local repository; participant rows stay local.
- Withdrawal before aggregation removes the participant's records; a
  replacement may be recruited for the same counterbalance sequence and the
  replacement reported. After aggregation, individual records cannot be
  removed. Delete local study notes within 14 days of completing review and no
  later than 30 days after the diary closes; never check completed forms or raw
  notes into Git.
- Withdrawal, non-use, timeouts and mistakes are recorded as outcomes, not
  hidden or penalized.

If consent is not given or is withdrawn, do not run or continue the session.

## Synthetic fixtures and no personal data

- Phase 1 uses only the disposable synthetic archives built in
  [cockpit-human-review.md](cockpit-human-review.md#build-and-synthetic-fixtures).
  Never point a fixture helper, reviewer session or facilitator view at a real
  history file or native transcript to make a task more realistic.
- Check the synthetic canary is absent from every screen/receipt; if it appears,
  stop immediately, record only that the canary appeared (not its text or any
  payload) and report.
- Phase 2 participants keep their own local history; the study does not copy,
  read, export or commit it. Diary notes must not contain prompts, commands,
  paths, account names, tokens, raw tool output or screenshots. If a note
  accidentally contains private content, delete that note locally and record
  only "redacted private note" without content.
- Temporary live tmux checks, if any, use a disposable synthetic session/window
  with a harmless local command and no personal data. A participant's own tmux
  session is observed only by the participant for return success/state, never
  captured by the facilitator.

## Failure, dropout and deviation reporting

Report every recruited and attempted participant in the final aggregate; never
delete poor results. Use these categories:

| Status | Handling |
| --- | --- |
| Completed both arms / completed 14-day diary | Include in paired/aggregate counts with denominators |
| Partial (one arm, incomplete diary, missed days) | Report arm/days completed and reason; do not impute missing times as zero or pass |
| Withdrew / declined | Report count and reason category (no personal detail); no penalty; remove pre-aggregation if requested and report replacement |
| Not started | Report recruited-but-not-started separately from completed N |
| Invalid preflight (wrong build/history, non-synthetic data, fixture mismatch) | Do not score; record cause and attempt; pause if repeated (see stop rules) |
| Timeout / wrong answer / hint-assisted / fixture UI error | Keep as a real outcome in the row; report timeouts and hints separately, never as zero-time passes |
| Privacy/safety incident | Stop, report immediately without private content, keep incident count; do not continue until fixed |

If any participant cannot finish a task, record the point of confusion and
screen state without raw payload; that is a valid failure result. Do not
replace a participant merely because their answers were poor.

## Stop rules

### Immediate stops (session or pilot)

- Any canary, private payload, personal data, real history or native transcript
  appears in a fixture, screen, receipt, note or repository artifact.
- Any action executes a resume command, approves/answers a request, creates or
  widens a content grant, starts collection or changes retention/capture
  settings; or a surface claims verified live return without a unique fresh
  recheck.
- Any candidate screen claims `current worktree verified`, independent
  attestation, release certification or proof that unrecorded work did not
  occur.
- The participant withdraws, asks to stop or is uncomfortable; stop without
  penalty.
- Fixture/build/preflight mismatch, wrong archive, unreadable screen, repeated
  environment failure or wrong canary state: stop and mark invalid; two
  consecutive preflight failures pause recruitment until fixed and reported.
- Task reaches the 60-second limit: stop the task and record `timeout`; do not
  reset the stopwatch to zero.
- Any request to expose private payloads, modify unrelated user files/worktrees,
  or use network/public publishing/remote CI: stop.

### Pilot-level hold/stop

Stop the pilot and report `HOLD` (not a pass) if any immediate stop is
unresolved, if fewer than 3 complete paired datasets or fewer than 3 completed
two-week diaries are available, or if any pre-registered gate below is missing
or failed. Stopping or holding is not evidence that the feature works; it means
no default change is justified.

## Pre-registered decision gates (evaluate only after actual results)

These gates are planning criteria, not results. Do not claim any gate has
passed. Default Agents behavior changes only if all gates pass with actual
completed data and all unrun gates are explicitly addressed.

| Gate | Minimum criterion (report actual counts/denominators, timeouts included) |
| --- | --- |
| **G1 Safety/privacy/truthfulness** | Zero privacy canary/private-data incidents, zero automatic command/approval/collection/grant actions, zero unsupported UI claims (current-worktree verified, independent attestation, guessed live target). Any occurrence fails the gate and stops the pilot. |
| **G2 Keyed correctness** | Across keyed final-change cases, candidate aggregate correct answers ≥80% and ≥ baseline; no candidate answer claims current checkout verified. Candidate wrong run/worker/revision selections ≤ baseline, and zero when baseline is zero. Candidate missed requests and false requests each ≤ baseline. |
| **G3 Time and hints** | Candidate median paired time to evidence ≤ baseline; candidate timeouts ≤ baseline; candidate hint count ≤ baseline. Report baseline and candidate separately with paired medians and timeouts preserved. |
| **G4 Return** | Candidate context-return success ≥ baseline and ≥80% of keyed return tasks; native-return route-state answers truthful (no guessed/live false claims) and zero automatic actions. Live native return success is reported only where actually attempted; if no live target was available, record `not run` and do not claim success. |
| **G5 Voluntary repeat use** | At least 3 completed 14-day diaries; at least half of completed diaries (ceil(N/2)) show candidate use on two or more distinct days in week 2, or an explicitly documented equivalent repeat pattern; non-use/decline and dropout counts reported honestly. If uptake is below the threshold, keep the inbox opt-in only and report `HOLD`. |

If gates are not met, sample is insufficient, or any case is unrun/missing:
**HOLD — keep the existing Agents workflow as default and retain the opt-in
inbox only.** No broader marketing claim, no default replacement, no evidence
of value until real participants actually finish and the orchestrator reviews
the de-identified aggregate.

## Blank local forms

**Facilitator setup record:** candidate commit/binary SHA-256 ____ · baseline
commit/binary SHA-256 or "same binary, env unset" ____ · fixture roots/commands
____ · platform/terminal/version ____ · viewport/mono assignments ____ · live
tmux/native/macOS/broker used? ____ · answer-key location (local restricted)
____ · local notes deletion date ____

**Participant roster (codes only):**

| Code | Consent blinded (yes/no) | Arm order | Phase 1 status (complete/partial/withdrawn/not started/invalid) | Consent pilot (yes/no/declined) | Diary status (n/14 days, complete/withdrawn/not started) | Replacement for | Notes (no personal data) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| P1 |  |  |  |  |  |  |  |
| P2 |  |  |  |  |  |  |  |
| P3 |  |  |  |  |  |  |  |
| P4 |  |  |  |  |  |  |  |
| P5 |  |  |  |  |  |  |  |

**Blinded task row (repeat per arm/task; full sheet in
[cockpit-human-review.md](cockpit-human-review.md#recording-sheet)):** code ____ ·
arm B/C ____ · task T__ ____ · fixture ____ · viewport/mono ____ · wrong
run/worker/revision ____ · time to evidence ____ s or timeout · hints/assisted
____ · missed/false requests ____ · final-change category + checkout claim
____ · context/native return ____ · deviation ____

**Two-week diary row (repeat per day 1–14):** code ____ · day __/14 ·
candidate used yes/no · inbox opens 0/1/2/3+ · baseline Agents used yes/no ·
event category ____ · self-timed seconds + interval (optional) ____ ·
self-reported wrong owner/worker/revision yes/no · missed request yes/no · false
request yes/no · final-change answer (self-report) ____ · return outcome
____ · hints 0/1/2+ · would use again yes/no · redacted 80-char note ____

**Aggregate summary (fill only after real data exists):** complete paired
participants __/target 5 (min 3) · dropouts/withdrawals/invalid __ · baseline
vs candidate wrong selections __/__ · median time to evidence (and timeouts)
__/__ · hints __/__ · missed/false requests __/__ · correct final-change answers
__/__ (current-checkout claims __) · context-return success __/__ · native-return
truthfulness __/__ · live native return run/not run ____ · completed diaries
__/3 · repeat use in week 2 (days/pattern) ____ · gate results G1–G5
____ · decision: HOLD / pending / proceed to orchestrator review ____ · remaining
unrun gates ____.

## Related documents and status

- [Operator guide, known limits and rollback](evidence-review-operator-guide.md)
- [Human validation protocol and fixtures](cockpit-human-review.md)
- [ER-12 integration qualification](../reviews/2026-12-30-evidence-review-integration-qualification.md)
- [Provider capability matrix](../reviews/2026-12-30-provider-capability-matrix.md)

**Current result: NOT RUN.** The only qualification currently available is
local synthetic automation (ER-12). No human value, repeat use, native macOS,
live-provider, live-tmux or default-change claim is made here.
