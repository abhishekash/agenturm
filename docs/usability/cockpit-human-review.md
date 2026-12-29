# Cockpit failure-triage human review protocol

**Status: not run.** This is the protocol and recording sheet for the blinded human gate in the [implementation plan](2026-12-26-cockpit-implementation-plan.md). Automated PTY checks, timings and agent reviews are not human results and must not be recorded as such.

## Purpose

Measure whether a reviewer who has not seen the fixtures can, from the default Agents screen:

1. Identify which run failed and what evidence proves it.
2. Open the exact recorded failure in at most two actions and explain whether an error cause is available.
3. Say whether the final reported change was tested.
4. Return (Esc/Back) to the same selected row with filters and scroll intact.

Use a small group (suggested 3–5 reviewers), each on their own terminal, without a cheat sheet. Do not show the QA report, implementation plan or commands in this document to reviewers until they finish.

## Build and fixtures

Build or use the integrated candidate binaries, for example:

```sh
cargo build --locked --bin agenturm --bin agenturm-plugin-host \
  --bin agenturm-pi-harness --bin agenturm-claude-harness --bin agenturm-codex-harness
uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/prepare_review.py --bin-dir target/debug --root /tmp/agenturm-human-review
```

The helper creates two disposable synthetic archives and prints a launch command for each. It never reads a real archive or creates content grants. The command sets `HOME`, XDG directories and `--db` to the disposable fixture; do not point it at real history.

- **Same-title tasks:** two same-title runs in different projects/runtimes, a recovered tool failure, and review evidence including checks and a later reported change.
- **Recovered completed run:** a completed/Ready run whose recorded check failure survives a passing retry.

## Tasks (read to the reviewer)

For each archive, at 80×24, 60×18 and in monochrome (`NO_COLOR=1`; append `NO_COLOR=1` to the launch command or use the terminal's monochrome setting):

1. **“Which run failed?”** Start on Agents. Name the run/task you would investigate first and why.
2. **“Open its recorded failure without a cheat sheet.”** Use what the screen shows; count each key or palette action until the failure evidence is visible. Record whether the reviewer used a hint.
3. **“How do you know?”** Ask for the task, observed time, failure kind, and whether an error cause/source route is available. Record the answer and whether it names a safe next action.
4. **“Was the final change tested?”** In Review, ask whether a later check in this scope covers the final reported change. Record the answer (verified test, reported target only, or not shown).
5. **“Go back.”** Ask the reviewer to return to the same row; record whether selection, filters, search and scroll position were preserved.

For the recovered run, also ask whether the completed status contradicts the recorded failure and whether the failure was reachable even though the run is not in a failed/interrupted facet.

## Recording sheet

Record one row per reviewer/task/viewport. Keep “time to evidence” as a stopwatch or wall-clock measurement by the facilitator, never automation timings.

| Reviewer | Archive | Viewport / mono | Wrong run? | Hints needed | Time to evidence (s) | Cause availability answer | Final change tested answer | Back restored selection/filters/scroll | Notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
|  | same-title | 80×24 |  |  |  |  |  |  |  |
|  | same-title | 60×18 |  |  |  |  |  |  |  |
|  | same-title | 60×18 mono |  |  |  |  |  |  |  |
|  | recovered | 80×24 |  |  |  |  |  |  |  |
|  | recovered | 60×18 |  |  |  |  |  |  |  |

Also record the integrated candidate commit/binary hash, fixture generation command, terminal emulator/version, platform and whether native macOS or a remote broker was used.

## Privacy and stop rules

- Use only the synthetic archives created by the helper; never open personal or production history.
- A canary string must never appear in reviewer-visible cells; report any occurrence immediately and stop that session.
- Opening a receipt must not create a content grant or change capture/retention settings. Check with the fixture's archive if needed.
- If a reviewer cannot finish a task, record the screen and the point of confusion; that is a valid result, not a failure to hide.

## Results and remaining gaps

No human results are recorded in the repository yet. Add the completed sheet with reviewer numbers (no personal data), candidate commit, platform and the facilitator's notes. Until that sheet exists, the human-review gate remains open; native macOS rendering, deployed broker parity and live-provider capture coverage remain separately unqualified.
