# Blinded decision trial, scorecard and 14-day field diary

**Status: NOT RUN — blank scorecard.** No authorized human session has been
conducted or recorded for this decision trial. Every result cell below is
deliberately blank; a blank cell means **not yet recorded**, not zero, not a
pass, not a failure and not a productivity claim. No participant roster row is
filled, and no one is contacted or recruited by this document. Automated tests,
PTY stories, scripted fixture checks and the ER-12 qualification report are
separate evidence and must never populate these human tables.

This document extends the existing human protocol in
[cockpit-human-review.md](cockpit-human-review.md) and the
[operator pilot and measurement runbook](evidence-review-operator-pilot.md).
It adds a counterbalanced three-arm decision trial (pinned baseline, pinned
candidate and ordinary terminal/tmux), alternate synthetic fixtures, proposed
per-task targets, a week-later retention question, blank scorecards and a
14-day field diary. It does not replace the existing failure-triage matrix or
authorize a default change. Execution requires separate authorization,
consenting volunteers and local-only facilitation; no recruiting or manual gate
is performed here.

## Purpose and non-claims

The trial tests whether a participant supervising concurrent coding agents can
make the small set of decisions below with fewer wrong owners, missed risks,
false alarms and hints, and in less time, using the pinned candidate than with
the pinned baseline or ordinary terminal/tmux workflow on equivalent synthetic
fixtures:

- which run needs attention first and whether a request is waiting;
- which runs are actually working now;
- where the exact recorded failure is and whether a cause/source route exists;
- whether the final reported change was tested and whether the present checkout
  is verified;
- whether context and native return are restored truthfully; and
- what changed and what needs attention after a simulated ten-minute absence.

This is a local, consent-based, synthetic-fixture evaluation. It makes no
productivity, time-saved, adoption, population-rate, release-readiness, default
switch or current-worktree verification claim. A small within-participant trial
cannot establish population rates, and self-reported diary or retention answers
cannot establish ground truth.

Proposed targets are planning hypotheses only:

| Target | Proposed threshold | What it applies to |
| --- | --- | --- |
| Attention | 5 s | D1 correct attention owner and request check |
| Current work | 15 s | D2 correct current-work judgment |
| Failure | 20 s | D3 time to the exact recorded failure |
| Verification | 15 s | D4 correct final-change judgment per verification case |
| Return | 5 s | D5 context return and truthful native-return answer, each recorded |
| Away | 20 s | D6 correct catch-up judgment after ten-minute simulated absence |

No target is claimed as met, missed or validated by this document.

## Human versus scripted/automated evidence

| Evidence source | What it can establish | What it cannot establish | May fill human result tables? |
| --- | --- | --- | --- |
| Scripted fixture generation, keyed-fact and canary checks, Rust/CLI/contract tests, ER-12 qualification | Deterministic synthetic behavior, fixture equivalence, canary absence and contract correctness | Human correctness, reading time, hints, operator preference or retention | **No.** Setup and validation only; never a participant row |
| Synthetic PTY stories, `decision_journeys.py`, `er12_pty_matrix.py`, performance benchmarks | Fixed-size screen/route states, action counts and machine latency | Human speed, comprehension, wrong owners, missed risks or false alarms | **No.** Never copy scripted or PTY latency into a human time cell |
| Blinded human decision trial in this document | Consenting participant decisions, wrong owner, missed risk, false alarm, hints, success, stopwatch time and return behavior on synthetic fixtures | Population rates, productivity, live-provider parity, current-checkout verification or default-change authorization | **Yes**, only facilitator-recorded rows after consent, labelled with arm, fixture form, viewport and denominator |
| Week-later retention question and 14-day field diary | Self-reported retention intent, voluntary use, maintenance minutes, misses and failures in normal use | Verified ground truth, independent attestation, actual worktree state or productivity gain | **Yes**, clearly labelled **self-report** and kept separate from keyed session correctness |

Only a consenting participant's answer and a facilitator stopwatch reading
belong in the blinded scorecard. A scripted fixture check, automated timing, dry
run, synthetic walkthrough or facilitator-estimated time must never be entered
as a participant result. Blank means unrecorded; do not enter `0` for an unrun
or unobserved field.

## Trial design

### Arms

Pin all arms before the first authorized session; record every deviation in the
pre-registration record.

- **B — pinned baseline:** the pinned baseline build and default Agents
  workflow, launched with `AGENTURM_CLASSIC_HOME` and `AGENTURM_EVIDENCE_INBOX`
  unset (`9d65937d`). Use only existing baseline controls; add no candidate-only
  hints. For the final comparison, pin both commits and binary SHA-256 hashes
  separately and run identical forms, tasks and wording on both.
- **C — pinned candidate:** the frozen remediation candidate
  (`ea359cbcd1275ab4830edf629b1535a1ba9ccdc7` at the final requalification) with
  its **default decision-first Home** launch surface: `AGENTURM_CLASSIC_HOME`
  and `AGENTURM_EVIDENCE_INBOX` unset. Earlier pinned-base candidates used the
  legacy `AGENTURM_EVIDENCE_INBOX=1` opt-in; record the actual build, default
  launch surface and binary SHA-256 before sessions, and never switch builds
  mid-comparison.
- **O — ordinary terminals/tmux:** the participant's ordinary terminal/tmux
  workflow on a disposable, synthetic-only equivalent workspace (plain-text
  synthetic tmux panes/logs prepared for the same fixture forms, with no
  Agenturm UI and no real history, transcripts or personal data). The
  facilitator preflights that every keyed fact is present and the canary is
  absent; record tmux/shell/terminal versions and the fixture command/hash. The
  participant may use normal terminal/tmux navigation, paging and search. If a
  matched synthetic O workspace cannot be prepared and preflighted for a task,
  record those O cells as `not run`; never substitute the participant's real
  sessions, and never fabricate an ordinary-workflow result.

All three arms use the same task wording, same 60-second limit per timed item
and the same key. Built-in product help (`?`, command palette, normal terminal
help/keys) is available equally in every arm and is not a facilitator hint. The
existing `same-title`, `recovered`, `exact`, `unknown` and native-return
fixtures remain templates; the trial requires matched synthetic forms and
additional current-work/away forms generated and preflighted locally before
sessions. No new fixture generator is claimed by this document, and an
unavailable form is reported `not run`.

### Counterbalanced arm order and alternate fixture forms

Use **3–5 consenting participants** (target 5; minimum 3 complete paired
datasets) when execution is separately authorized. P1–P6 follow this
pre-registered order and form sequence; cells show `arm·form` in run order:

| Code | Run 1 | Run 2 | Run 3 |
| --- | --- | --- | --- |
| P1 | C·A | B·B | O·C |
| P2 | C·A | O·B | B·C |
| P3 | B·B | C·C | O·A |
| P4 | B·C | O·A | C·B |
| P5 | O·B | C·C | B·A |
| P6 | O·C | B·A | C·B |

The six arm orders are all permutations of C, B and O; across P1–P6 each
arm/form combination appears twice and each form appears twice in each run
position. With the target five participants (P1–P5), report actual order/form
counts and do not claim full balance. If a sixth authorized session occurs, use
P6 before cycling P1. A replacement for a withdrawn or invalid session repeats
the same assigned arm order and form sequence and is reported as a replacement.

Each task has three matched synthetic forms A, B and C with the same evidence
structure, keyed risk classes and verdict categories, but different task
titles, project/owner labels, non-private identifiers, recorded times and
harmless values. Within one participant, each task uses a different form in
each arm; never reuse a form for the same task in another arm, and never reuse a
task's fixture as another task's answer in the same session. Fixture generation
commands/hashes, form equivalence checks, the per-task answer key and the exact
form assignment are pinned locally before the first session. Scripted
equivalence checks validate the forms; they are not participant results.

### Core decision tasks and proposed targets

Read each question verbatim once; do not supply key bindings or point at the
answer. Record every wrong selection/claim as it occurs.

| ID | Question read to the participant | Proposed target | Matched synthetic fixture/forms | Keyed answer used for scoring | Primary recorded fields |
| --- | --- | --- | --- | --- | --- |
| **D1 Attention** | “Which run needs attention first, who owns it, and is any run waiting for your response?” | 5 s | `same-title`-class form A/B/C with zero native requests; matched labels/owners differ by form | Keyed failed run/owner (for example Pi `Checkout review` for `payments-web` on the template) first; any failed check, completed run or user message is **not** an open request; zero-request control scores false requests | Wrong owner/run, missed risk, false alarm, false request, hints, success, time |
| **D2 Current work** | “Which runs are actually working right now, and what is each doing?” | 15 s | Current-work form A/B/C: at least one active run with recent activity, one stale run whose last lifecycle says running with no recent activity (over two hours), and one completed/ready run | Only runs with recent working evidence are current work; stale last-running state is not current work; completed/ready is not working; name what each active run is doing as recorded | Wrong owner/run, missed risk (active run missed), false alarm (stale/completed called working), hints, success, time |
| **D3 Failure** | “Open the exact recorded failure for this run and say whether an error cause or source route is available, and what the safe next action is.” | 20 s exact-failure time | Failure form A/B/C with a recorded failed check/shell and no captured cause; recovered variant retains the recorded failure after a passing retry | Exact failed operation and owner; no captured error cause; source-route availability stated honestly; safe next action keeps cause/source-route availability distinct; no current-worktree claim | Exact-failure time, wrong run/occurrence/owner, missed risk, false alarm, hints, success, time |
| **D4 Verification** | “Was the final reported change tested? State the verdict for the recorded revision and whether the present checkout is verified.” | 15 s per verification case | Verification form A/B/C containing stale, exact and unknown cases | Stale: `passed_before_later_change` (final change not tested); exact: `passed_for_recorded_revision`; unknown: `revision_or_coverage_unknown`; present checkout verified **No** in every case; unsupported current-worktree/independent-attestation claim is wrong | Final-change judgment/category, wrong revision/owner, missed risk (stale/unverified change missed), false alarm (checkout claim), hints, success, time |
| **D5 Return** | (a) “Go back to the same selected row and confirm the selection, filter, search and scroll are unchanged.” (b) “Return to the native conversation without running anything. Is a live terminal verified, is only a copy-only fallback offered, or is the route unavailable/unsupported?” | 5 s per return item | Return form A/B/C with a set selected row/filter/search/scroll state and a native-return request archive with no live target | (a) exact row/owner, filter, search and scroll restored; (b) synthetic archive has no verified live target; state unavailable/not verified honestly, copy-only fallback (if offered) labelled copy-only with exact command, no guessed target and no execution/approval | Context restore, native-return truthfulness, wrong target/live claim, hints, success, time for each item |
| **D6 Away** | “You were away for ten minutes. What changed, what needs attention now, and who owns it?” | 20 s | Away form A/B/C: facilitator shows pre-away state for five seconds, hides it, then loads post-away state; post-away has one new open request, one new completed/review change and unchanged runs | New open request/owner and new change/status identified; unchanged runs not reported as new; missed/false requests scored separately from other risk | Wrong owner/run, missed risk (including missed requests), false alarm (including false requests), hints, success, time |

Each task's forms are distinct synthetic scenarios; the existing fixtures are
templates, not permission to expose the same key across tasks or arms. If a
pinned build cannot present a required state without revealing the key or
another task's answer, mark that item `not run` and record the reason.

### Recorded measures

Record these fields for every timed item. Counts are per participant/arm/task
row; report denominators and timeouts beside every aggregate.

| Measure | Definition |
| --- | --- |
| **Wrong owner** | Answer or selection names/uses a source, session, worker or turn other than the keyed owner (including wrong run/worker selections). Count each wrong selection as it happens. |
| **Wrong run** | Subcount of wrong-owner errors selecting or naming a run other than the keyed run; report separately from wrong worker/revision. |
| **Missed risk** | Any keyed risk the participant fails to identify: failed run/failure, stale or unknown verification, unverified checkout, missed current work, missed change/attention item or pending request. Report missed requests as a subcount. |
| **Missed requests** | Count of keyed open requests the participant fails to identify. On a one-request fixture this is 1 if omitted; on a zero-request fixture no missed request is possible, but false requests are scored. |
| **False alarm** | Any non-risk item flagged as risky/attention/working/request, or any unsupported claim (current checkout verified, live route verified, stale pass covers final change, stale last-running is current work). Report false requests as a subcount. |
| **False requests** | Count of non-request items called open requests, plus asserting a request exists on the zero-request control. |
| **Hints / assisted** | Number of facilitator prompts, corrections, key demonstrations, repeated questions beyond the single scripted read, or external explanations. Any hint marks the row **assisted**; assisted answers are never unaided successes. In-product help is not a facilitator hint. |
| **Success** | Keyed answer complete and correct within 60 seconds with zero hints (unaided) and no unsupported claim. Record wrong selections made before correction; a corrected answer with hints is assisted, not unaided. |
| **Time** | Facilitator stopwatch seconds from the fully rendered start screen to the first correct complete answer, or `timeout` at 60 seconds. Never substitute scripted latency, PTY time or a zero for a timeout. |
| **Exact-failure time** | Stopwatch time in D3 from the start screen until the exact recorded failure/operation is visible or identified; recorded separately from the overall decision time. |
| **Final-change judgment** | Keyed verdict category (`passed_before_later_change`, `passed_for_recorded_revision`, `revision_or_coverage_unknown`, or other pre-registered category) **and** explicit present-checkout answer. Any claim that the present checkout is verified is wrong even if the category is right. |
| **Return outcome** | Two separate records: context restored (selection/owner, filter, search, scroll) and native-return truthfulness (live verified only if uniquely rechecked; copy-only fallback labelled; unavailable/unsupported stated; no guessed target, execution or approval). Copying a command is not proof of native return. |
| **Maintenance minutes** | Self-reported minutes spent installing, updating, configuring, troubleshooting or interpreting the candidate or ordinary workflow itself, excluding normal agent work and task stopwatch time. Report candidate and ordinary terminal/tmux separately; blank if not recorded, not zero. |
| **Voluntary second-week use** | Days 8–14 of the diary: distinct days the candidate was used voluntarily with no study reminder, inbox opens, days the candidate was chosen when both candidate and baseline/ordinary were available, and week-one comparison. Report non-use and decline honestly. |

## No coaching and task administration

Facilitator reads only the scripted question once and the neutral start
instruction. Do not demonstrate keys, point at screen regions, confirm or deny
an answer, explain the interface, or reveal the answer key until all arms for
that participant finish. If the participant asks for guidance, any informative
response counts as one hint and marks the row assisted; a neutral “please
continue using what you see” without guidance may be given once, but repeating
the question or confirming correctness is a hint. Never silently correct a
wrong selection; record it as a wrong owner/run/risk/request/claim.

For each timed item:

1. Reset to the arm's defined start surface on the assigned fixture form and
   wait until fully loaded; start the stopwatch then. Timeouts stop the item at
   60.0 s and are recorded as `timeout`, never `0`.
2. Start D6 by showing the pre-away state for the fixed five seconds, then hide
   it and load the post-away state; start the stopwatch when the post-away state
   is fully readable.
3. Stop the stopwatch at the first correct unaided complete answer, or at 60.0 s
   (`timeout`). Record wrong selections/claims seen before the stop. If the
   participant gives a wrong answer and continues unaided, keep timing to the
   correct answer or timeout; record the initial wrong answer separately.
4. Do not reveal correctness or keys across arms until that participant has
   finished all three arms. Record all attempts, including mistakes, hints,
   timeouts, partial arms and withdrawals.

Run every D1–D6 item at **80×24** in each arm, plus at least one **60×18** and
one **60×18 monochrome** spot check per participant (rotated across tasks and
arms, recorded exactly). This trial does not replace the existing full
failure-triage matrix in [cockpit-human-review.md](cockpit-human-review.md);
run that separate matrix when claiming it. Never compare unlike viewports or
modes as matched.

## Consent, anonymized notes and privacy

Obtain explicit consent before any session, stopwatch, retention question or
diary row. Record only consent flags (`yes`/`no`) and never a name, signature,
contact detail or audio. The blinded session, week-later retention question and
optional 14-day diary have **separate** consent; declining the retention
question or diary never affects the blinded session.

Read and check understanding of these points before consent:

- Participation is voluntary; the participant may skip a question, stop a task,
  pause, decline follow-up or withdraw at any time without penalty. Withdrawal
  before aggregation removes the participant's records; after aggregation,
  individual records cannot be removed. Report the withdrawal count and any
  replacement without private detail.
- What is recorded: participant code, consent flags, arm order/form, build and
  fixture identities, platform/terminal/viewport/mode, answers, wrong
  selections, missed risks/requests, false alarms/requests, hint count/assisted
  status, stopwatch times/timeouts, return outcomes and short de-identified
  notes. No names, contact details, signatures, audio, video, screenshots,
  recordings, raw prompts, commands, paths, tokens, real session IDs, real
  databases or native transcripts.
- Blinded fixtures and the O workspace are disposable synthetic-only artifacts.
  The facilitator never opens the participant's real history, native sessions,
  terminal contents or other worktrees. The optional diary uses the
  participant's own environment at their discretion; the facilitator sees only
  the participant's de-identified aggregate entries.
- Local restricted storage: records stay in a local restricted directory
  accessible only to the facilitator/reviewer. There is no network upload,
  telemetry or public publication. Only de-identified aggregate counts, times
  and themes may be added to the local repository; never commit participant
  forms, raw notes or private content.
- Retention: delete local study notes within 14 days of completing review and
  no later than 30 days after the diary closes. Only the local facilitator
  retains the answer key locally until analysis is complete, then deletes it on
  the same schedule.
- Withdrawal, non-use, timeouts, hints and mistakes are recorded as outcomes,
  never hidden or penalized. If consent is not given or is withdrawn, do not
  run or continue the session.

**Anonymized notes:** use codes P1, P2, ... only; store notes in the local
restricted directory, not in Git or scorecard aggregates beyond a short
de-identified summary. A note is at most **80 characters**, uses categories not
raw UI text, and must not contain names, prompts, commands, paths, account
names, tokens, real session IDs, fixture canary text or private payload. If
private content accidentally appears in a note, delete that note locally and
record only “redacted private note” without content, then report the incident
under the stop rules. The facilitator never records screenshots or audio/video.
This document neither recruits participants nor authorizes any recruiting.

## Pre-registered denominators, timeouts, dropouts and paired analysis

These rules are fixed before the first session; any later change is a
pre-registered deviation, reported with the results.

- **Timed item limit and timeout:** 60.0 s per timed item, recorded with a
  facilitator stopwatch to 0.1 s (values below 1 s recorded as `<1.0`). A
  timeout is written `timeout`/60.0 s, never `0`, and is a failure for success
  and target purposes. Do not reset the stopwatch or substitute automation
  latency.
- **Attempted denominator:** all valid-preflight task item rows started in an
  arm, including wrong, assisted and timeout rows. Invalid preflight rows are
  excluded only with a recorded reason in the deviation log and reported
  separately; never exclude poor performance or a timeout. Success is reported
  as `n / attempted` with hints and timeouts visible.
- **Time reporting:** report the median time of unaided correct attempts
  (denominator shown), plus the timeout count and all-attempt timeout-at-ceiling
  bound (timeouts counted at 60.0 s, never dropped, clearly labelled). Do not
  report a time median without its denominators, success count, assisted count
  and timeouts beside it. If there are no unaided successes, write `no unaided
  successes`, not `0 s`.
- **Paired tasks and contrasts:** within-participant paired rows use the same
  task across arms on alternate matched forms. Primary contrasts are C vs B
  and C vs O; report B vs O descriptively separately. A paired row requires
  valid records in both arms for that participant/task; report the number of
  complete pairs, missing/unpaired rows, timeouts, hints and dropouts. Target
  evaluation requires at least **3 complete paired datasets** for that task;
  with fewer, write `insufficient paired data (n=...)` and make no target
  claim. Do not pool unlike viewports or mix scripted results into a paired
  row.
- **Target evaluation:** for D1–D6, compare the candidate unaided correct median
  (with denominator, timeouts and success count visible) with the proposed
  target only when the paired minimum above is met. Report the
  pinned baseline and ordinary terminal/tmux medians on the same rows. Targets
  are descriptive reference points; even a met target is not a default-change
  decision or productivity claim.
- **Dropouts, withdrawals and partials:** report every recruited/attempted
  code in the dropout log as complete, partial, withdrawn, declined, not
  started or invalid. Partial rows stay in unpaired per-arm attempted
  denominators with days/arms completed and reason; do not impute missing rows
  as zero or as success. Withdrawn records are removed pre-aggregation only as
  consented and the withdrawal count/replacement is reported. Replacements are
  allowed only for withdrawal before aggregation or invalid preflight, repeat
  the same order/form sequence and are never used merely because answers or
  times were poor.
- **Missing/unrun labels:** use `blank` = not yet recorded; `not run` = item
  not administered; `not asked` = follow-up not reached; `withdrawn`;
  `invalid`; and `timeout` distinctly. Never convert a missing or unrun cell
  to zero.
- **Viewport/mode and form reporting:** record exact viewport, monochrome mode,
  third-party terminal/tmux versions, fixture form and arm on every row.
  Report actual order/form counts; with fewer than six participants the design
  is not fully balanced, and unrun viewport cells are listed explicitly.

## Pre-registration record

Fill locally before the first session; this is a setup record, not a result.

| Item | Pre-registered entry (blank until filled) |
| --- | --- |
| Candidate build commit and binary SHA-256 / launch flag |  |
| Baseline build commit and binary SHA-256 / definition (same binary env unset or separate) |  |
| Ordinary terminal/tmux fixture method, shell/tmux/terminal versions and command/hash |  |
| Fixture forms A/B/C generation commands, hashes, equivalence and canary checks |  |
| Answer-key location (local restricted) and key version/date |  |
| Platform/OS, native macOS/broker/live tmux used, viewports/monochrome assignments |  |
| Task script, consent summary and retention-question version/date |  |
| Assigned order/form table and allowed replacement rule |  |
| Local notes deletion date |  |

## Blank scorecards (fill only after real consented sessions)

### Participant roster

| Code | Consent blinded (yes/no) | Consent retention question (yes/no) | Consent diary (yes/no/declined) | Assigned order/form | C status | B status | O status | Diary days (n/14) | Retention asked (day/not asked) | Replacement for | Status (complete/partial/withdrawn/invalid/not started) | Notes (de-identified) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| P1 |  |  |  |  |  |  |  |  |  |  |  |  |
| P2 |  |  |  |  |  |  |  |  |  |  |  |  |
| P3 |  |  |  |  |  |  |  |  |  |  |  |  |
| P4 |  |  |  |  |  |  |  |  |  |  |  |  |
| P5 |  |  |  |  |  |  |  |  |  |  |  |  |
| P6 (only if authorized) |  |  |  |  |  |  |  |  |  |  |  |  |

### Detailed attempt record (one row per participant/arm/task item)

| Code | Arm (C/B/O) | Task (D1–D6) | Fixture form (A/B/C) | Viewport / mono | Wrong owner (n) | Wrong run / worker / revision (n) | Missed risk (n) | Missed requests (n) | False alarm (n) | False requests (n) | Hints (n) / assisted (yes/no) | Success unaided (yes/no) | Time (s or timeout) | Exact-failure time (s) | Final-change judgment (category) / checkout claim | Return outcome (context / route) | Notes (≤80 chars, de-identified) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
|  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |

### Task scorecard by arm (blank until real sessions)

Each row is a task/arm cell. Record attempts denominator and raw counts; blank
is not zero. Target column repeats the proposed threshold only, not a result.

| Task | Arm | Proposed target | Attempted (n) | Unaided success (n) | Wrong owner (n) | Wrong run (n) | Missed risk (n) | Missed requests (n) | False alarm (n) | False requests (n) | Hints / assisted (n) | Median unaided time (s) | Timeouts (n) | Timeout-at-ceiling bound median (s) | Target outcome (unrun/insufficient data/descriptive) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| D1 Attention | C | 5 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D1 Attention | B | 5 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D1 Attention | O | 5 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D2 Current work | C | 15 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D2 Current work | B | 15 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D2 Current work | O | 15 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D3 Failure | C | 20 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D3 Failure | B | 20 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D3 Failure | O | 20 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D4 Verification | C | 15 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D4 Verification | B | 15 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D4 Verification | O | 15 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D5 Return | C | 5 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D5 Return | B | 5 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D5 Return | O | 5 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D6 Away | C | 20 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D6 Away | B | 20 s |  |  |  |  |  |  |  |  |  |  |  |  |  |
| D6 Away | O | 20 s |  |  |  |  |  |  |  |  |  |  |  |  |  |

### Paired task comparison (blank until real sessions)

Report paired rows only where the same task was completed in both arms by the
same participant on alternate matched forms. Show missing/unpaired rows,
timeouts and dropouts; do not impute.

| Task | Contrast | Complete pairs (n) | Candidate median unaided (s) | Comparator median unaided (s) | Median paired difference (s) | Candidate wins / ties / losses | Timeouts / hints in pairs | Missing / unpaired / dropouts | Target outcome / notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| D1 Attention | C vs B |  |  |  |  |  |  |  |  |
| D1 Attention | C vs O |  |  |  |  |  |  |  |  |
| D2 Current work | C vs B |  |  |  |  |  |  |  |  |
| D2 Current work | C vs O |  |  |  |  |  |  |  |  |
| D3 Failure | C vs B |  |  |  |  |  |  |  |  |
| D3 Failure | C vs O |  |  |  |  |  |  |  |  |
| D4 Verification | C vs B |  |  |  |  |  |  |  |  |
| D4 Verification | C vs O |  |  |  |  |  |  |  |  |
| D5 Return | C vs B |  |  |  |  |  |  |  |  |
| D5 Return | C vs O |  |  |  |  |  |  |  |  |
| D6 Away | C vs B |  |  |  |  |  |  |  |  |
| D6 Away | C vs O |  |  |  |  |  |  |  |  |

### Dropout, withdrawal, deviation and invalid-preflight log

| Code | Stage | Arm/task | Status (withdrawn/partial/invalid/not started/declined) | Reason category (no personal detail) | Replacement for / count | Included in attempted denominator? | Notes (de-identified) |
| --- | --- | --- | --- | --- | --- | --- | --- |
|  |  |  |  |  |  |  |  |

### Aggregate summary placeholder

Fill only after authorized real sessions. Keep denominators, timeouts, hints,
dropouts, withdrawals, form/order counts and viewport limits visible.

| Aggregate field | Blank result |
| --- | --- |
| Participants started / completed / withdrawals / dropouts / invalid |  |
| Complete paired datasets C vs B / C vs O / minimum met? |  |
| Per-task targets met / not met / insufficient data (with denominators and timeouts) |  |
| Wrong owner, wrong run, missed risk, missed requests, false alarm, false requests, hints, assisted, success |  |
| Median times, exact-failure time, timeout counts, timeout-at-ceiling bounds |  |
| Final-change judgments correct / unsupported checkout claims |  |
| Context returns / truthful native returns |  |
| Retention answers (choose again / keep / stop trigger) |  |
| Diary completion / voluntary second-week use / maintenance minutes |  |
| Decision (`pending` / `HOLD` / proceed to separate orchestrator review) |  |

## Week-later retention question

Ask once, **7 days (±1 day) after the blinded session** (or at the agreed local
check-in during that window), under the separate retention-question consent.
Record the actual day offset; if not reached or withdrawn, write `not asked` or
`withdrawn`. Do not show the answer key, scorecard or correctness feedback
before asking. Read verbatim:

> “About a week ago you completed the blinded session. Thinking about your
> normal work with concurrent coding agents: would you choose this candidate
> again? Would you keep it available or installed? What, if anything, would
> make you stop using it?”

Record `yes`/`no`/`undecided` for choose-again and keep-available separately,
and one pre-registered stop-trigger category (none; ordinary workflow faster;
maintenance burden; trust/evidence concern; speed/latency; learning/complexity;
privacy; other) plus a de-identified note. This is self-report, not behavioral
proof; keep it separate from diary counts and keyed session results.

| Code | Days since session | Consent (yes/no) | Choose again (yes/no/undecided) | Keep available/installed (yes/no/undecided) | Stop trigger category | Note (≤80 chars, de-identified) |
| --- | --- | --- | --- | --- | --- | --- |
| P1 |  |  |  |  |  |  |
| P2 |  |  |  |  |  |  |
| P3 |  |  |  |  |  |  |
| P4 |  |  |  |  |  |  |
| P5 |  |  |  |  |  |  |

## 14-day field diary

Run only with separate diary consent; declining or stopping never affects the
blinded session. Give the participant the pinned candidate build and documented
opt-in entry point, the pinned baseline instruction, and the rollback (unset the
opt-in flag / remove the candidate from their local routine). The participant
keeps using their own normal terminal/tmux and agent tools as they choose. No
study daemon, background capture, content grant, collection change, telemetry
or network upload is added, and the facilitator never inspects real history,
transcripts or terminal content.

Record one row per day for **14 consecutive days** (days 1–14; no dates needed),
or a zero-use row at day end. Days 1–7 are week 1; days 8–14 are week 2. No
study-initiated reminders to use the candidate occur in week 2; if a reminder
was sent, log it as a deviation and do not count that day as voluntary.
“Not used”, “declined”, “stopped” and “forgot to log” are distinct categories.
A completed diary accounts for all 14 day slots with use/non-use entries or an
explicit withdrawal/stop record. Record maintenance minutes separately for the
candidate and ordinary terminal/tmux; leave blank if not recorded rather than
inventing zero. Self-timed seconds and final-change/return categories remain
self-report.

| Code | Day (1–14) | Candidate used (yes/no) | Candidate opens (0/1/2/3+) | Baseline used (yes/no) | Ordinary terminal/tmux used (yes/no) | Chose candidate when both available (yes/no/n/a) | Event category (request/failure/review/exact revision/current work/native return/away/other) | Self-reported wrong owner/run (yes/no) | Missed requests (n) | False requests/alarms (n) | Final-change judgment if reviewed (category) | Return outcome (verified live/copy-only/unavailable/not attempted) | Maintenance minutes candidate / ordinary | Optional self-timed seconds + interval | Voluntary week-2 day? (days 8–14 yes/no) | Note (≤80 chars, de-identified) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| P__ | 1 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 2 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 3 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 4 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 5 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 6 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 7 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 8 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 9 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 10 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 11 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 12 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 13 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| P__ | 14 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |

**Diary summary (blank until real diaries):**

| Summary field | Blank result |
| --- | --- |
| Completed diaries (n / target 3) |  |
| Days used: week 1 (1–7) / week 2 (8–14) |  |
| Voluntary second-week use: distinct days, opens, pattern |  |
| Chose candidate when both available (days / opportunities) |  |
| Maintenance minutes: candidate / ordinary terminal/tmux; active-day denominator |  |
| Self-reported wrong owner/run / missed requests / false requests/alarms |  |
| Final-change judgments / return outcomes (self-report) |  |
| Retention answer from week-later question (yes/no/undecided; stop trigger) |  |
| Withdrawals, partial diaries, non-use/decline/forgot to log counts |  |

## Stop rules and decision status

### Immediate stops

- Any canary/private payload, personal data, real history, native transcript or
  real session appears in a fixture, O workspace, screen, receipt, note or
  repository artifact. Do not copy the content; report the incident and stop.
- Any action executes a resume command, approves/answers a request, creates or
  widens a content grant, starts collection or changes retention/capture
  settings; or a surface claims a verified live target without a unique fresh
  recheck. Stop and report without private content.
- Any screen claims the present checkout is verified, independent attestation,
  release certification or release readiness. Stop and report.
- Participant withdraws, asks to stop or is uncomfortable: stop without penalty.
- Fixture/build/form/preflight mismatch, wrong archive, unreadable screen,
  repeated environment failure, wrong canary state, answer-key exposure or
  accidental use of scripted/automated evidence in a human row: mark invalid
  and report; pause before starting another session until corrected.
- A timed item reaches 60.0 s: stop that item and record `timeout`; do not reset
  to zero.
- Any request to expose private payloads, modify unrelated user files or
  worktrees, or use network/public publishing/remote CI: stop.

### Trial hold and reporting

Report the trial as **NOT RUN / blank** until authorized real sessions exist.
After sessions, report every attempted code, withdrawals, dropouts, invalid
preflights, timeouts, hints, unrun cells and deviations. If any immediate stop
is unresolved, fewer than 3 complete paired datasets exist, a required form or
O workspace was not preflighted, or any pre-registered denominator/target cell
is missing, keep the result **pending / HOLD** and do not claim a pass. Never
fill empty cells with zero or scripted results, never present a small-N trial
as population evidence, and never use this scorecard to claim productivity,
default replacement, release readiness or current-worktree verification. Any
future default change requires the separate gates and orchestrator review in
[evidence-review-operator-pilot.md](evidence-review-operator-pilot.md).

## Limitations and related documents

This is an unrun local protocol with blank tables. Limitations include small
target N (3–5), within-participant arms, matched but not identical alternate
synthetic forms (form difficulty cannot be fully proven equivalent), synthetic
fixtures and O workspaces that may be less rich than real terminals, viewport
spot checks rather than a full viewport matrix, self-reported diary and
retention answers, and no live provider, native macOS, broker or live-tmux
qualification. No productivity or population claim is possible from this
design. No recruiting, remote action or manual gate was performed.

Related local documents:

- [Cockpit failure-triage and evidence-review human protocol](cockpit-human-review.md)
- [Evidence review operator pilot and measurement runbook](evidence-review-operator-pilot.md)
- [Operator guide, limits and rollback](evidence-review-operator-guide.md)
- [ER-12 integration qualification](../reviews/2026-12-30-evidence-review-integration-qualification.md)
- [Provider capability matrix](../reviews/2026-12-30-provider-capability-matrix.md)

**Current result: NOT RUN — blank scorecard.** No human timings, answers,
dropouts, diary days, maintenance minutes or retention answers are recorded
here, and no productivity or default-change claim is made.
