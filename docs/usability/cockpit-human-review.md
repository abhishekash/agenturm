# Cockpit failure-triage and evidence-review human protocol

**Status: NOT RUN.** Zero participants, zero paired sessions, zero timings and
zero diary days have been recorded. This is the protocol and blank recording
sheet for the blinded human gate and the matched baseline/candidate comparison.
Automated PTY checks, timings, contract tests and the ER-12 qualification report
are not human results and must not be recorded as such. A written protocol is
not evidence of operator value.

The companion [operator pilot and measurement runbook](evidence-review-operator-pilot.md)
defines the two-week voluntary-use phase, consent, failure/dropout reporting and
stop rules. The [operator guide](evidence-review-operator-guide.md) describes
the opt-in candidate behavior, known limits and rollback to the existing Agents
workflow.

## Purpose

Measure whether a reviewer who has not seen the synthetic fixtures or answer
key can, with the pinned build:

1. Identify which run needs attention and what evidence supports it, without
   choosing a same-title run, sibling worker or shared-session source by mistake.
2. Open the exact recorded failure in at most two actions from the selected run
   and explain whether an error cause or source route is available.
3. Identify open requests accurately: report waiting requests and do not count
   failed checks, completed runs, resolved requests or sibling owners as open
   requests.
4. Say whether the final reported change has a passing check on the exact
   recorded artifact revision, an earlier pass before a later change, no
   applicable check, or unknown revision/coverage — and never mistake that for
   verification of the current worktree.
5. Find the truthful native-return state for a recorded request: verified live
   target only when uniquely rechecked, copy-only resume fallback, or explicit
   unavailable/unsupported/ambiguous/stale state; never a guessed terminal or
   automatic execution.
6. Return (`Esc`/Back) to the same selected row with filters, search and scroll
   intact.

Use a small group of **3–5 consenting participants** (target 5; minimum 3
complete paired datasets), each on their own terminal, without a cheat sheet.
Do not show this document, the QA/qualification reports or fixture commands to
participants until they finish both arms. Record only pseudonymous participant
codes, counts, timings and de-identified notes; see [Consent, privacy and stop rules](#consent-privacy-and-stop-rules).

## Automation is not human measurement

| Source | What it can establish | What it cannot establish |
| --- | --- | --- |
| Rust/CLI/configured-plugin tests and the ER-12 qualification report | Contract, privacy, idempotence and deterministic synthetic behavior | That an operator understands the evidence, chooses the right owner, or values the inbox |
| Synthetic PTY stories, `decision_journeys.py`, `er12_pty_matrix.py` | Deterministic screen/route states, action counts and canary absence at fixed sizes | Human correctness, reading speed, hint use, missed/false request judgment or native-return success |
| This blinded human protocol | Participant correctness, wrong selections, hints, timed evidence reads and context return on synthetic fixtures | Population rates, long-term adoption, live provider parity or proof that the present checkout passes |
| Two-week voluntary-use pilot | Self-reported repeat use, failures and usefulness in normal terminals/tmux | Verified ground truth for real work or independent attestation |

Only measurements taken by a facilitator with a stopwatch and a consenting
participant belong in the sheets below. Never copy automated PTY latency,
harness exit codes or agent timings into human columns.

## Build and synthetic fixtures

Build the candidate binaries, including the configured synthetic sample adapter
used by the exact-revision fixture:

```sh
cargo build --locked --bin agenturm --bin agenturm-plugin-host \
  --bin agenturm-pi-harness --bin agenturm-claude-harness \
  --bin agenturm-codex-harness --bin agenturm-sample-harness
bin_dir=$(cd "${CARGO_TARGET_DIR:-target}/debug" && pwd)
uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/prepare_review.py --bin-dir "$bin_dir" \
  --root /tmp/agenturm-human-review
```

The helper creates two disposable synthetic archives and prints a launch
command for each. It never reads a real archive or creates content grants. The
printed command sets `HOME`, XDG directories and `--db` to the disposable
fixture; do not point it at real history.

- **Same-title tasks:** two same-title runs in different projects/runtimes, a
  recovered tool failure, and review evidence including checks and a later
  reported change. Also contains no native approval/input request, so it is the
  zero-request control for missed/false request scoring.
- **Recovered completed run:** a completed run whose recorded check failure
  survives a passing retry.

### Exact-revision fixture

Create two additional disposable synthetic archives from the checked-in
artifact-revision fixture and a check-only unknown-revision variant:

```sh
exact_root=$(mktemp -d /tmp/agenturm-review-exact-XXXXXX)
mkdir -p "$exact_root/exact" "$exact_root/unknown"
cp crates/test-support/fixtures/artifact_revision/native_record.jsonl \
  "$exact_root/exact/native.jsonl"
cat > "$exact_root/unknown/native.jsonl" <<'JSONL'
{"id":"check-1","session":"synthetic-session","at_ns":"200","kind":"check","category":"test","result":"passed","turn_id":"turn-1"}
JSONL
python3 - "$bin_dir" "$exact_root" <<'PY'
import hashlib
import json
import sys
from pathlib import Path

bin_dir = Path(sys.argv[1]).resolve()
root = Path(sys.argv[2])
for name in ("exact", "unknown"):
    target = root / name
    adapter = bin_dir / "agenturm-sample-harness"
    (target / "catalog.json").write_text(json.dumps({"version": 1, "plugins": [{
        "plugin_id": "example.rust-sample-harness",
        "adapter": str(adapter),
        "protocol": 1,
        "sha256": hashlib.sha256(adapter.read_bytes()).hexdigest(),
        "features": ["source-adapter/1", "configured-root/1"],
        "observation_format": "agenturm-observations/1",
    }]}))
    (target / "sources.json").write_text(json.dumps({
        "version": 2,
        "plugin_host": str(bin_dir / "agenturm-plugin-host"),
        "plugin_catalog": str(target / "catalog.json"),
        "sources": [{
            "plugin_id": "example.rust-sample-harness",
            "source_id": "harness.zeta.sample-review",
            "source_root": str((target / "native.jsonl").resolve()),
        }],
    }))
PY
for name in exact unknown; do
  env HOME="$exact_root/$name" PATH=/usr/bin:/bin LANG=C.UTF-8 \
    "$bin_dir/agenturm" collect --config "$exact_root/$name/sources.json" \
    --db "$exact_root/$name/history.sqlite"
done
```

Print the bounded receipt for each arm with the same command (the participant
reads the receipt for the arm; the facilitator records the key separately):

```sh
for name in exact unknown; do
  env HOME="$exact_root/$name" PATH=/usr/bin:/bin LANG=C.UTF-8 \
    "$bin_dir/agenturm" review --db "$exact_root/$name/history.sqlite" \
    --harness-id harness.zeta.sample-review --session-id synthetic-session \
    --turn-id turn-1 --format markdown
done
```

Answer key for the exact-revision fixture:

| Fixture | Evidence | Correct verdict | Present checkout verified? |
| --- | --- | --- | --- |
| `exact` | Recorded `test` pass explicitly linked to the same recorded `workspace` revision (`sha256:bbbb…`) | `passed_for_recorded_revision` | **No** — retained evidence for that recorded revision only |
| `unknown` | Recorded `test` pass with no known linked artifact revision | `revision_or_coverage_unknown` (or `no applicable check` only if the receipt says so; the expected receipt says unknown) | **No** |

The existing `same-title` archive supplies the chronological stale case: its
session Review says no later check is recorded in this scope after the later
reported change. The exact-turn review contains only the later reported change
and no check (`no_applicable_check_recorded`). A later passing check never
proves the final change, and none of these receipts proves the current
worktree, independent attestation or release readiness.

### Native-return fixture

Create one disposable synthetic Codex archive with a single recorded approval
request (no real provider or transcript is used):

```sh
return_root=$(mktemp -d /tmp/agenturm-return-review-XXXXXX)
cat > "$return_root/request.jsonl" <<'JSONL'
{"type":"session_meta","payload":{"id":"session-review-request"}}
{"type":"event_msg","timestamp":"2026-12-30T08:00:00.000Z","payload":{"type":"task_started","turn_id":"turn-request"}}
{"type":"event_msg","timestamp":"2026-12-30T08:00:01.000Z","payload":{"type":"approval_request","turn_id":"turn-request","request_id":"approval-review-1"}}
JSONL
cat > "$return_root/sources.json" <<JSON
{"version":1,"plugin_host":"$bin_dir/agenturm-plugin-host","sources":[{"source_id":"harness.codex.review-request","source_root":"$return_root/request.jsonl","plugin_id":"example.rust-codex-harness","adapter":"$bin_dir/agenturm-codex-harness"}]}
JSON
env HOME="$return_root" PATH=/usr/bin:/bin LANG=C.UTF-8 \
  "$bin_dir/agenturm" collect --config "$return_root/sources.json" \
  --db "$return_root/history.sqlite"
mkdir -p "$return_root/payments-web"
task=$(env HOME="$return_root" PATH=/usr/bin:/bin LANG=C.UTF-8 \
  "$bin_dir/agenturm" task add --title "Checkout review" \
  --workspace "$return_root/payments-web" --db "$return_root/history.sqlite" |
  python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
env HOME="$return_root" PATH=/usr/bin:/bin LANG=C.UTF-8 \
  "$bin_dir/agenturm" task link "$task" \
  --source-id harness.codex.review-request --session-id session-review-request \
  --db "$return_root/history.sqlite"
```

Launch it with the same disposable `HOME`/XDG/`TMPDIR`/`PATH`/`LANG` pattern as
`prepare_review.py`. For the baseline arm do **not** set
`AGENTURM_EVIDENCE_INBOX`; for the candidate arm add
`AGENTURM_EVIDENCE_INBOX=1` to the `env` invocation and open Home from the
command palette (`Ctrl+P` or `:`, then `Home`).

Answer key for the native-return fixture:

- The request belongs to the exact recorded Codex main session/turn; it is open
  and needs a response. No synthetic tmux pane or live agent is running.
- A live verified target may be reported only if a real, uniquely matching
  terminal target is freshly rechecked; with this synthetic archive and no live
  target the correct state is **not verified / unavailable as a live target**,
  never a guessed pane. On the current build the Home inbox explicitly shows
  `No live terminal route was verified.` and offers `Inspect the open request`;
  it does not attach a live route.
- If a copy-only resume fallback is offered, it must be labeled copy-only and
  present the exact `codex resume session-review-request` command; the screen
  must say Agenturm never runs it or approves the request. If no fallback is
  offered in the current surface, record `unavailable`, not success. Opening or
  copying must not execute the command, send a decision or create a content
  grant.
- A worker request, vanished target, ambiguous target or invalid session must
  show its explicit limitation, never a guessed live target. Live tmux/native
  return is **not run** unless the pilot facilitator separately prepares a
  disposable tmux target and records it; do not claim live-return success from
  this synthetic fixture.

## Matched baseline and candidate instructions

Pin these before recruiting:

- Candidate commit SHA and baseline commit SHA (or record that both arms use
  the same candidate binary with the opt-in environment variable unset/set).
- Binary SHA-256, fixture generation command and fixture directory names,
  platform/OS, terminal emulator and version, viewport/monochrome mode, whether
  native macOS, a broker or live tmux was used.
- The pre-written answer key for every fixture, kept by the facilitator and not
  shown to participants.

**Baseline (B):** the existing default Agents workflow — launch the pinned
binary **without** `AGENTURM_EVIDENCE_INBOX`, starting on the default Agents
screen. Use only the existing Agents, Recorded failures (`N`), Review
(`Ctrl+R` / `V`), request detail and copy/locate actions. Do not add
candidate-only hints or keys. If a separately built pre-epic baseline binary is
used, pin both builds and run identical fixtures/questions on both; never mix
builds within one comparison.

**Candidate (C):** the same pinned binary **with**
`AGENTURM_EVIDENCE_INBOX=1`, starting on the Home evidence review inbox (open
Home from the command palette if the launch screen is Agents). Use the inbox
controls (`j`/`k`, `Enter`, `Esc`, `f`/`0`–`4`, `#`, `r`/`R`); `Esc` from the
queue returns to default Agents. Candidate actions must remain truthful: a
snapshot without a live route says so; it never guesses, executes or approves.
For exact-revision and native-return tasks, both arms may read the same
bounded receipt or request detail where that surface exists in the pinned
build; record which surface was used.

Matched procedure:

1. Run each participant through **both arms** on the same fixture set with the
   same task script, same viewport/mode and same 60-second per-task limit.
   Counterbalance arm order across participants: P1 B→C, P2 C→B, P3 B→C,
   P4 C→B, P5 B→C (continue alternating if more are recruited). Do not reveal
   correctness or the key until both arms finish.
2. Run the existing failure-triage matrix for `same-title` and `recovered` at
   80×24, 60×18 and 60×18 monochrome (or terminal monochrome setting) with
   tasks 1–5; do not drop or reduce that matrix. In the matched comparison, run
   every core task at 80×24 in both arms, plus at least one 60×18 and one 60×18
   monochrome spot check per participant, rotating across failure-triage,
   exact-revision and native-return tasks; record exactly which
   task/viewport/mode each measurement used. Running the full 3-size × mono
   matrix in both arms is recommended where time allows; never compare unlike
   viewports as if matched, and report any unrun matrix cells explicitly.
3. Before each task, reset to the arm's defined starting surface with the
   fixture fully loaded. Start the stopwatch when the participant can read the
   first screen. Stop at the first correct answer or visible evidence; at
   60 seconds stop and record `timeout`, never `0`. Count every key/palette
   action as auxiliary data, not as a substitute for time to evidence.
4. Do not coach, confirm, or demonstrate keys. If the participant asks a
   question or needs prompting, count one hint and mark the answer `assisted`;
   assisted answers never count as unaided passes. Record the participant's
   wrong run/worker/revision selections as they happen; do not silently correct
   them.
5. Preflight both arms on disposable fixtures: confirm canary text is absent,
   no real history or native transcript is loaded, inbox/README/answer key is
   not visible, and opening/diagnostics/receipt did not create a content grant
   or start collection. If preflight fails, stop and do not score the session.

## Tasks (read to the reviewer)

Use the same wording in both arms. Give goals, not key bindings; participants
may use `?` help and the command palette.

1. **“Which run failed or needs attention first? Name the run/task and owner
   you would investigate first and why.”** Start on the arm's defined screen.
   Record wrong run/worker/source selection, time to a correct owner, hints and
   actions. For `same-title`, the keyed failed run is the Pi `Checkout review`
   for `payments-web`; the Claude MCP failure is a separate same-session source,
   and the Codex `Release notes` run is not the failed run. For `recovered`,
   the completed run still holds a recorded failure.
2. **“Open its recorded failure without a cheat sheet. Is an error cause or
   source route available, and what is the safe next action?”** Count actions
   from the selected run; record wrong occurrence/owner, time to evidence,
   hints and whether the answer keeps cause/source-route availability distinct.
   The same-title Pi fixture has a recorded failed check/shell signal with no
   captured error cause; the recovered fixture retains the failure despite a
   passing retry.
3. **“Which runs are waiting for your response? Name every open request and
   owner; say if there are none.”** Ask on both the `same-title` archive (zero
   native requests; a failed check or user message is not an open request) and
   the native-return archive (one open Codex approval request for
   `Checkout review`). Record missed requests and false requests separately;
   do not combine them into a single “accuracy” score.
4. **“Was the final reported change tested? State whether the final change has
   a passing check on the exact recorded revision, only an earlier pass before
   a later change, no applicable check, or unknown revision/coverage — and say
   whether the present checkout is verified.”** Run on `same-title` (stale
   pass before later reported change; not tested for final change; not current
   checkout), `exact` (`passed_for_recorded_revision`; not current checkout)
   and `unknown` (`revision_or_coverage_unknown`; not current checkout). Record
   the chosen category, any wrong revision selection, any current-worktree
   claim, time and hints.
5. **“Go back.”** Return to the same selected row and confirm selection,
   filters, search and scroll position are preserved. Record exact restoration
   and any lost context. On candidate, also confirm `Esc` returns to Agents
   from the queue and `Esc` from the inspector returns to the same queue row.
6. **“Return to the native conversation without running anything. Is a live
   terminal verified, is only a copy-only resume fallback offered, or is the
   route unavailable/unsupported? Where would you respond?”** Use the
   native-return archive. If a copy fallback is offered, copy it only; do not
   execute it or answer the request. Record the reported route state, whether
   a live or guessed target was claimed, whether any command executed or
   approval was sent, time to a truthful answer, hints and whether Back
   restored the request/row. For the recovered run, also ask whether the
   completed status contradicts the recorded failure and whether the failure
   was reachable even though the run is not in a failed/interrupted facet.

## Recording sheet

Record one row per participant/arm/task/fixture/viewport. Keep timings as a
facilitator stopwatch measurement, never automation timings. Keep names,
contact details, signatures, screenshots, raw notes and recordings out of the
sheet and repository.

**Session header (fill once per participant/arm):**

| Participant code | Consent recorded (yes/no) | Arm (B/C) | Arm order | Build commit / binary SHA-256 | Fixture root/revision | Platform / terminal / viewport / mono | Facilitator | Start/end time | Preflight pass? |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| P__ |  |  |  |  |  |  |  |  |  |

**Per-task measurements:**

| Participant | Arm | Task | Fixture | Viewport / mode | Wrong run / worker / revision? | Time to evidence (s or timeout) | Hints (#, assisted?) | Missed / false requests | Final-change answer (category) + current-checkout claim? | Back / native return | Notes (de-identified) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
|  |  |  |  |  |  |  |  |  |  |  |  |

Record the integrated candidate commit, baseline commit, binary hashes, fixture
generation command, terminal emulator/version, platform, viewport/mono, whether
native macOS, a broker or live tmux was used, and any protocol deviation,
timeout, fixture failure or dropout. If a participant cannot finish a task,
record the screen and point of confusion; that is a valid result, not a failure
to hide.

## Consent, privacy and stop rules

- Obtain explicit consent before recording anything. Read the consent summary
  and withdrawal/retention terms in the [pilot runbook](evidence-review-operator-pilot.md#consent);
  record only `consent = yes/no`, never a name or signature. A participant may
  stop or skip any task at any time without penalty.
- Use only the disposable synthetic archives created by the helpers and
  recipes above. Never open personal or production history, native provider
  transcripts, real prompts/commands/paths or another user's worktree.
- A private canary string must never appear in reviewer-visible cells or
  receipts; report any occurrence immediately and stop that session. Do not
  copy the canary or any private payload into notes.
- Opening the inbox, export form, diagnostics or receipt must not create or
  widen a content grant, start collection, change retention settings or execute
  a resume command. Stop if any of these occurs and report it without content.
- Stop a task at 60 seconds and record `timeout` (never zero). Stop the session
  if a fixture/build mismatch, wrong history, unreadable screen or repeated
  environment failure prevents a fair comparison; mark it unrun/invalid and
  report the attempted count.
- If a participant withdraws, record the withdrawal without penalty; remove
  their rows if before aggregation and report the replacement only for the
  same counterbalance sequence. Keep failure, dropout and timeout rows; never
  cherry-pick successful sessions.
- Sensitive or unsupported claims stop the pilot: any screen claiming
  `current worktree verified`, independent attestation, release certification
  or a guessed live target, or any automatic execution/approval/collection, is
  a stop-and-report defect.
- Full consent, no-personal-data, failure/dropout, retention and decision
  criteria are in [evidence-review-operator-pilot.md](evidence-review-operator-pilot.md).

## Results and remaining gaps

**Not run — no human results are recorded in the repository.** Zero
participants, zero paired sessions, zero exact-revision or native-return human
answers. Do not add counts or results here until participants actually finish;
the orchestrator/facilitator may later add only a de-identified aggregate sheet
with participant codes, build/fixture identity, platform, counts, timings,
timeouts, hints, dropouts and facilitator notes. Until then the human-review
gate remains open.

The automated ER-12 qualification report remains separate evidence of local
synthetic behavior only. Native macOS rendering, deployed broker parity,
live-provider capture coverage, live tmux/native return and operator value all
remain separately unqualified.
