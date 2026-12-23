# H02 native performance qualification gate

23 December 2026 · Linux x86-64 and native Apple Silicon · evidence gate only

[Self-contained HTML](v2-performance.html)

**Gate defined; qualification not yet claimed.**

This change defines the fail-closed H02 qualification validator and synthetic
unit controls. It does **not** attach or manufacture native qualification
measurements. Qualification remains open until an actual distinct baseline and
candidate release pair is measured on equivalent Linux x86-64 and native arm64
macOS runners and the resulting evidence bundle passes
`scripts/storage_v2_qualification.py`.

`scripts/storage_v2_qualification.py` accepts one explicit JSON evidence
document with schema `agenturm-storage-v2-performance-evidence/1`. It prints a
JSON result with schema `agenturm-storage-v2-performance-qualification/1`,
`status` of `PASS`, `FAIL`, or `BLOCKED`, `qualified`, per-case details under
`checks`, and flattened `failures` and `missing` lists. The CLI exits 0 for
`PASS`, 1 for `FAIL`, and 2 for `BLOCKED`; absent, malformed, or incomplete
evidence never passes and absent measurements are never treated as zero.
Trailing `--pretty` or `--summary` controls output formatting.

The evidence document contains `platforms.linux-x86_64` and
`platforms.macos-arm64`, each with `baseline` and `candidate` arms. Every arm
contains a D-035 benchmark `report` (`agenturm-macos-benchmark/1`), a
`storage` record, and a `recovery` record. `scripts/benchmark-macos-cockpit.py`
now emits p50 and p99 alongside median and p95; p95 and p99 remain `null` for
fewer than five samples. The harness now defaults to at least 12 warm launch
samples, at least 200 post-warmup interactions per measured interaction type,
a 60-second idle CPU sampling window, peak RSS and logical/physical I/O, WAL
state and maintenance stalls, recovery checks, whole-store bytes, 1, 7, 30, and
90 simulated retention days, and a million-event scenario with 1,000,000
observations across at least 201 sessions reporting
`million_event_roster_refresh_ms`. Synthetic unit tests build a generated report
with synthetic storage and recovery evidence to prove it passes the validator,
and prove that missing samples, idle evidence, or million-event evidence fails.
No existing budget or tolerance was changed.

The `million_event_roster_refresh_ms` workload opens the cockpit on the seeded
million-observation fixture and waits for the initial 200-session page (the 201
synthetic source sessions plus a Pi source session). For each launch it appends
one event through the normal watcher/collector ingestion path to the oldest
synthetic session below the page boundary, using a timestamp that moves that
session to the top, and times until the same open cockpit renders the refreshed
page. Initial launch and roster loading, selection redraw, and the plan's
SQLite summary/cursor/query-plan comparisons are outside this harness metric.

| Named case | Rejection and acceptance rules |
| --- | --- |
| `v2_h02_identity` | Baseline and candidate must be clean, release-profile builds with distinct source SHAs and distinct executable SHA-256 digests on each platform. The validator records and checks binary version/size, plugin host and Pi adapter digests, compiler version, `RUSTFLAGS`, Cargo release profile flags, and dirty state. An explicit `null` `rustflags` is accepted as an unset value, while a missing `rustflags` key, missing or non-object `cargo_profile_release`, or empty profile map without `build_flags_note` fails. Same executable digest, debug/custom profile, dirty tree, or missing compiler fails. |
| `v2_h02_platform` | Both required runners must exist: Linux x86-64 and native Darwin arm64 with Apple Silicon hardware. A Linux report or environment placed under the macOS key fails; the macOS arm also requires AC power, normal power mode, low-power mode off, and a pmset source. Baseline and candidate must match on OS, architecture, chip, memory, compiler, flags, power, fixture seed/retained counts/digest, workload `metadata.parameters` (scenario list, runs, duration, seed, observations, burst rate/seconds, intervals, width/height, mode repeats, sample interval), and the `metadata.million_event` manifest (seed, 1,000,000 requested/retained observations, at least 201 sessions, fixture digest, seed exit code). Standard fixture seed is 35035 with 20,000 requested and retained observations. |
| `v2_h02_samples` | Each arm needs at least 12 warm launch samples for the first roster, rename refresh, and million-event roster refresh, plus at least 200 post-warmup interactions for each required UI interaction type: roster selection, prompt reader, prompt reveal, prompt page, and prompt back. All seven standard scenarios plus the million-event scenario, all required measurements, drains, resource summaries, and parameter records must be present; omitting a required measurement or interaction fails. The million-event manifest must record 1,000,000 requested and retained observations across at least 201 sessions. Idle evidence and the recorded duration must cover at least 60 seconds. Missing or short samples fail closed. |
| `v2_h02_metrics` | Every measurement summary is reconciled against its recorded samples for p50/p95/p99, min, median, max, and unit. The documented warm p95 budgets remain 500 ms first roster, 16 ms selection/back, 50 ms reader, 150 ms reveal/page, and 1000 ms million-event roster refresh. Idle resource evidence must also stay at or below 1% of one CPU core per quiet process (`cpu_percent` and both halves). Candidate measurements and resources must stay within the existing baseline tolerances: 25%+50 ms for cold/rename/missing-refusal/drain, 25%+1 pp CPU, 15%+16 MiB peak RSS, 50%+4 KiB/s disk read, 25%+1/s wakeups, and 0%+2 open descriptors. Missing peak RSS, CPU, disk, wakeup, descriptor, or leak evidence fails. |
| `v2_h02_storage` | Baseline and candidate must use identical whole-store accounting metadata, the same component set (`main`, `wal`, `shm`, `sidecars`), and the same quiescent WAL/journal state. Component logical and physical byte sums must equal their totals and `whole_store_bytes` must equal physical allocation. Logical and physical read/write bytes must be recorded. Maintenance stalls require p50/p95/p99 samples. Simulated retention must record exactly 1, 7, 30, and 90 days with whole-store bytes, WAL state, retained observations, and checkpoint success. |
| `v2_h02_recovery` | Every benchmark drain must have matching expected, observed, and distinct event counts, a final cursor equal to the expected sequence, zero missed events, zero duplicates, and `passed: true`. Missing-source must fabricate zero events, sleep-resume must record the SIGSTOP/SIGCONT proxy and 20 suspended events, watch modes must use the native macOS backend or the honest Linux `fallback-no-native-backend` label, and collector processes must exit 0. Recovery checkpoints must be a non-empty list containing at least one accepted and one rejected checkpoint; a rejected checkpoint that is applied or listed as accepted fails. Action identities must be unique with no missed or duplicated actions. Recovery timing requires p50/p95/p99 and the recovered store must pass integrity, state-match, and checkpointed-WAL checks. |

## Current blockers and honest status

- No native Linux plus Apple Silicon H02 evidence bundle is attached here. The
  tests use synthetic records only to exercise the validator and cannot qualify
  a release. Existing Linux PTY and four-repeat store measurements in
  `docs/cockpit-performance-results.md` and `docs/reviews/v2-compact.md` are not
  a substitute for the required paired native runners.
- The prior D-035 harness default recorded 72 selection samples over 12 launches
  and a 5-second default duration, and did not emit the required million-event
  scenario or 1,000,000-observation manifest. The validator intentionally
  rejected such a report as H02 evidence; no sample count or threshold was lowered to admit it. The harness now defaults to 12 warm launches, 200
  post-warmup interactions per measured interaction type, a 60-second idle
  window, simulated retention days, whole-store and recovery accounting, and the
  million-event scenario, but no native paired evidence bundle has yet been
  generated with those defaults, so H02 qualification is still not claimed.
- The `million_event_roster_refresh_ms` harness workload measures the open
  cockpit's 200-session roster refresh after one event is appended through the
  watcher/collector path. It excludes initial launch/roster loading and
  selection redraw, and does not assert the per-source summary, cursor, or
  query-plan comparisons in the plan's acceptance workload.
- The compact roster-refresh p95 regression against the indexed legacy arm
  recorded in the C10 review remains an open measured blocker, and no native
  Apple Silicon H02 evidence exists for that path.
- C10/D08 storage savings remain owned by their separate gates; this validator
  requires equivalent accounting and complete long-running storage evidence but
  does not invent missing savings numbers or claim production acceptance.

## Validation

```sh
python3 -m unittest discover -s scripts -p "test_v2_h02_*.py" -v
python3 -m unittest discover -s scripts -p "test_benchmark_macos_cockpit.py" -v
python3 -m py_compile scripts/storage_v2_qualification.py scripts/benchmark-macos-cockpit.py
git diff --check
```

Run the gate against a real evidence bundle with:

```sh
python3 scripts/storage_v2_qualification.py \
  --evidence /path/to/h02-evidence.json \
  --pretty
```

A non-passing result must identify the named case and its failures or missing
fields; it must not be edited into a pass.
