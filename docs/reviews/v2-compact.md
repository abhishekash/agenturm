# C10 compact-store qualification gate

**Owner decision: accepted for iterative development under an explicit C10
qualification waiver; C10 is not technically qualified and the waiver is not
production acceptance.** The storage-reduction minimum was revised from 50% to
**strictly more than 40%**, and the owner waived the broader C10 qualification
campaign for iteration. The historical waiver evidence covered allocated-file
savings of 53.54% on Standard and 56.21% on Tool-heavy while raw-byte savings
remained unproven. This follow-up reproduces the raw-byte gap, measures raw and
filesystem-allocated bytes together on every required profile, adds
candidate-bound A03/A04 evidence and four-repeat million-row performance, and
records the exact remaining live-dispatch requirements. The threshold was not
lowered and the waiver is not claimed as a pass.

On 2026-12-23 the owner approved development and isolated opt-in evaluation of
a hybrid session index without unconditional promotion, waiver of C10, or a
default durable schema change. The test-only four-engine evaluation measures
fresh hybrid admission as clearing the strict >40% raw and allocated gates on
both profiles (53.67% Standard, 56.35%/56.34% Tool-heavy) with exact parity,
while post-admission conversion of sealed default compact storage fails >40%
(35.47%/35.46% Standard, 36.35%/36.34% Tool-heavy) because inherited
full-order WAL frames remain. Direct roster tracing attributes the p95 gap to
the shared compact per-session fact-loading query pattern (805 queries per
200-row roster), not to the hybrid index specifically. The measured promotion
recommendation is **DO_NOT_PROMOTE_YET**; no production schema, `Store::open`
dispatch, migration, or collector switch was activated.

An explicit production-code `CompactStore` API for fresh compact stores is
available, and C25 adds compact telemetry/push-export admission. This is a
library opt-in only: legacy `Store::open` paths, application startup and
collectors remain on legacy storage. The production compact storage dispatch
path has not yet been activated, so C10 remains **blocked** and **not
technically qualified** until F04/H01/H02 and the orchestrator integration
requirements are implemented and independently qualified.

## What the gate accepts

`scripts/storage_v2_compact_gate.py` consumes one explicit JSON evidence bundle
(`agenturm-storage-v2-compact-evidence/2`) and a separate artifact root. It
emits a JSON report and exits with status 2 unless every qualification
requirement passes. It does not open Agenturm homes, create fixture databases,
infer absent results, or write Beads. Use disposable synthetic stores.

For file-allocation and A03/A04 evidence, the gate does not trust
`inventory_complete`, `included_once`, `passed`, or `result_present` flags. It
rescans each layout with the A05 inventory implementation, hashes every file,
rejects aliases and links, and compares the independent results with the
manifest. It profiles the actual main SQLite database and its WAL, SHM,
journals, and known sidecars from a read-only snapshot using the A02 profiler.
Logical page size/count/free-page attribution is compared with that profile;
it is not added to raw or filesystem-allocated bytes. Sparse-file allocation
remains the OS-reported allocated size.

A03/A04 evidence must identify a GitHub Actions run attempt, artifact ID, and
local ZIP path. The gate queries GitHub for the exact repository, candidate
SHA, workflow, successful CI job, artifact identity, and server-side SHA-256
digest, then verifies the downloaded ZIP digest. It parses the archived raw
logs for the exact command marker, candidate/run marker, exact expected test
names, passing Cargo summary, and trace-overflow outcome. Caller-supplied
commands and test booleans are not evidence. Keep the original ZIP bytes under
the artifact root; extracted/repacked artifacts will not match GitHub's
server-side digest.

The bundle must establish:

- All seven **full A01** fixtures, each with matching A01 seed, logical digest,
  counts and coverage on reference and compact stores.
- Identical hardware, OS, compiler, journal mode, SQLite version, source SHA
  and seed; distinct baseline and candidate release binary SHA-256 digests;
  non-empty sample counts; fixture logical digests for all seven A01 families;
  retained counts equal A01 and both stores are explicitly unpruned.
- A complete one-time file inventory for each store. Raw and allocated bytes
  must reconcile to independently hashed files and role totals, including main
  DB, WAL, SHM, journals, indexes, auxiliary files, replay data, blocks and
  other files. SQLite page attribution separately covers tables, indexes,
  receipts, retired identities, auxiliary metadata and other pages. It is
  logical page accounting, not physical bytes added a second time. Missing
  sidecars, forged page counts, sparse-allocation mismatches, duplicate files,
  and unaccounted allocation fail.
- **Strictly more than 40% reduction in both raw and filesystem-allocated bytes**
  for `standard` and `tool-heavy` independently. Both integer byte comparisons
  must pass; a pass in one metric cannot offset a failure in the other.
- Candidate-scoped A03 parity and A04 fault results from the exact compact
  qualification module, not legacy `Store`/collector tests. A03 compares
  compact observation snapshots and the actual V1/compact trace-overflow
  projection results. A04 kills a child process at compact-admission
  precommit/postcommit barriers against a synthetic file-backed compact
  database, then reopens it to verify rollback or replay; an injected
  precommit rollback is also checked.
- Four matched repeats of the million-observation A01 `large` workload, with
  its logical digest bound in the performance evidence, operation samples
  whose p50/p95 summaries reconcile, no p95 regression against the matched
  reference, and passing existing interaction-budget evidence.
- Explicit orchestrator integration evidence for schema 36, migration, Store
  dispatch, admission, C08/C09 readers, maintenance and receipt helpers.

The gate compares integer byte totals and requires a reduction strictly greater
than 40% (compact bytes strictly below 60% of reference); it will not accept
missing metadata, unequal retention, or an omitted WAL/index/auxiliary/replay
allocation as a storage win. Size ratios are computed from the independently
scanned artifact files.

## Measured evidence (2026-12-22)

Measurements used distinct baseline and candidate release test binaries and
disposable synthetic output directories; no live Agenturm or provider history
was read or modified.

- Base commit: `2a9af1cabb5fd524985c44841bca1ebf5b55a439`.
- Code candidate commit: `ec5168d5c81aff10dd4a9f0181ecae342106e70a`.
- Baseline release test binary: `/tmp/c10-baseline-release-test-bin`, SHA-256
  `010c7b4e6753fff15941a0755d47ca6975c060c5e551edf7be73a8347e29dce3`.
- Candidate release test binary: SHA-256
  `c5d6920069b6c1029d17518284be0a16fa574f56b93742df16714c2469060594`.
- Hardware: `11th Gen Intel(R) Core(TM) i7-1165G7 @ 2.80GHz; Linux
  7.0.0-44-generic x86_64`.
- OS: `linux x86_64`. Compiler: `rustc 1.100.0 (0ef1bc386 2026-11-09)`.
- Seed: `35035`. Required profiles: `standard` and `tool-heavy`, each with
  20,000 observations, 2 sources, 200 sessions, 80 and 82 producer batches,
  retention `unpruned`, WAL journal mode, and 4,096-byte SQLite pages.
- Fixture logical digests matched A01: `standard`
  `6dff434cc11573f83ac8b471ac42819eb0ce3b147f250eba45a96b6703be29e5`;
  `tool-heavy`
  `dcc4c3f5c2007dc2bcb97f2fcc932023d751c0092ddbf691a64cc09df58c1f37`.
- Both reports recorded `distinct_baseline_and_candidate_binaries: true`
  and `fixture_logical_digest_matched: true`.

### Reproduced raw-byte gap on the default full-order path

Command:

```sh
AGENTURM_C10_OUTPUT_DIR=/tmp/c10-final-default \
AGENTURM_C10_BASELINE_BINARY=/tmp/c10-baseline-release-test-bin \
AGENTURM_C10_BASELINE_SOURCE_SHA=2a9af1cabb5fd524985c44841bca1ebf5b55a439 \
AGENTURM_C10_SOURCE_SHA=ec5168d5c81aff10dd4a9f0181ecae342106e70a \
cargo test --release --locked -p agenturm-store --lib \
  c10_disk_qualification_runner -- --ignored --nocapture
```

Result: `1 passed; 0 failed; 490 filtered out` in 24.04s; report at
`/tmp/c10-final-default/report.json`, overall status
`measurement_only_not_qualified`. Failed evidence is preserved and the target
is not relaxed:

| Profile | Raw V1 -> compact | Raw savings | Raw ceiling / headroom | Allocated V1 -> compact | Allocated savings | Allocated ceiling / headroom | Result |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `standard` | 65,555,312 -> 41,301,160 | 3,699 bp (36.99%), fail | 39,333,187 / -1,967,973 | 65,560,576 -> 41,308,160 | 3,699 bp (36.99%), fail | 39,336,345 / -1,971,815 | `measurement_only_not_qualified` |
| `tool-heavy` | 61,130,432 -> 37,906,280 | 3,799 bp (37.99%), fail | 36,678,259 / -1,228,021 | 61,136,896 -> 37,912,576 | 3,798 bp (37.98%), fail | 36,682,137 / -1,230,439 | `measurement_only_not_qualified` |

Measured blockers recorded by the runner: both raw and allocated DB/WAL/SHM
reduction must exceed 40% and fail on both profiles; `standard` also records
the pending repeated default-profile performance runs and the C09 unscoped
usage query scan-limited on both V1 and compact. The unpruned WAL dominates
both stores' allocation (V1 WAL 65,186,672 raw / 65,191,936 allocated for
`standard`; compact WAL 40,981,672 / 40,988,672). The allocated-only waiver
numbers do not close the raw-byte requirement and are not production
acceptance.

### Diagnostic hybrid session-index measurement

Command adds `AGENTURM_C10_SESSION_INDEX_PATH=hybrid-promoted` and
`AGENTURM_C10_STANDARD_USAGE_DIAGNOSTIC=1` to the same runner command, writing
`/tmp/c10-final-hybrid/report.json`. Result: `1 passed; 0 failed; 490 filtered
out` in 33.55s. Both profiles met both targets, but this path is test-only
diagnostic configuration and cannot qualify the default reader:

| Profile | Raw V1 -> compact | Raw savings | Raw headroom | Allocated V1 -> compact | Allocated savings | Allocated headroom | Status |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `standard` | 65,555,312 -> 30,366,872 | 5,367 bp (53.67%), pass | 8,966,315 | 65,560,576 -> 30,371,840 | 5,367 bp (53.67%), pass | 8,964,505 | `hybrid_session_index_diagnostic_only` |
| `tool-heavy` | 61,130,432 -> 26,679,472 | 5,635 bp (56.35%), pass | 9,998,787 | 61,136,896 -> 26,685,440 | 5,635 bp (56.35%), pass | 9,996,697 | `hybrid_session_index_diagnostic_only` |

Remaining blockers on the hybrid diagnostic: pending repeated default-profile
performance runs on both profiles, and `standard` C09 usage scan-limited on
both V1 and compact (`19,924` native reports matched by the opt-in usage
diagnostic, complete, but the default reader is unchanged). The hybrid
session-index path is a test-only diagnostic; it is not live Store dispatch
and the candidate is not qualified.

### 2026-12-24 bounded Standard C09 report-limit diagnostic (not qualification)

On exact main `b5e0d5afbc4d86d65da772ca3e563bd0022594e6`, the existing opt-in `AGENTURM_C10_STANDARD_USAGE_DIAGNOSTIC=1` arm was rerun without source changes:

```sh
AGENTURM_C10_OUTPUT_DIR=/tmp/opencode/c10-c09-diagnostic-b5-rerun \
AGENTURM_C10_STANDARD_USAGE_DIAGNOSTIC=1 \
cargo test --locked -p agenturm-store --lib c10_hybrid_evaluation_runner -- --ignored --nocapture --test-threads=1
```

The first invocation exited 101 before measurement because an empty output directory had been pre-created (`refusing existing qualification destination /tmp/opencode/c10-c09-diagnostic-b5`). The successful retry used a fresh output directory and completed in 226.57 s (`1 passed; 0 failed; 0 ignored; 573 filtered out`). Report: `/tmp/opencode/c10-c09-diagnostic-b5-rerun/report.json`, SHA-256 `a9a7e6e3e2f27bc1d2110a7c718b5489c79c55b0b301e6646a32acbf96ae026b`.

This test-only `measure_standard_usage` diagnostic uses report limit 65,536, candidate-scan budget 65,536, and page size 64. It does **not** raise the existing candidate-scan budget or modify production query limits. The default C09 owner-gate query still uses the 16,384 report ceiling and returns 16,384 native reports with `scan_limited=true` on both V1 and compact (`matched=true`, `complete=false`).

| Test-only compact arm | V1 reports | Compact reports | Matched / complete | Compact candidates / pages / VM steps |
| --- | ---: | ---: | --- | --- |
| default compact | 19,924 | 19,924 | true / true | 20,000 / 316 / 1,085,169 |
| fresh hybrid | 19,924 | 19,924 | true / true | 20,000 / 316 / 1,085,169 |
| converted hybrid, uncheckpointed | 19,924 | 19,924 | true / true | 20,000 / 316 / 1,085,169 |
| converted hybrid, checked checkpoint | 19,924 | 19,924 | true / true | 20,000 / 316 / 1,085,169 |

V1 exhausted its cursor after 19,924 rows (312 page queries, 19,531,563 VM steps). The 64-budget boundary control returned 64 reports on both V1 and compact and marked both `scan_limited`, confirming the truncation signal. The diagnostic demonstrates that 65,536 candidate-scan budget is sufficient for the Standard fixture when the test-only report ceiling is raised; it does not make the production 16,384-report query complete and is explicitly not part of the C10 owner gate.

The report remains `hybrid_evaluation_measurement_only`, `qualified=false`; baseline and candidate are the same debug binary SHA `c0ea491417c04882684f6b5949c8405da1e3a3666871e9d7f47c024859c4ea02`, `distinct_baseline_and_candidate_binaries=false`, and `source_sha=null`. Distinct release binaries, source SHA, candidate-bound A03/A04 and four-repeat H02 evidence remain absent. A production continuation/cursor contract or other explicitly approved C09 API resolution would be needed to make the default bounded query complete; it is outside this test-only diagnostic and C10 remains unqualified.

### Four-repeat million-row benchmark

`benchmark_million_observation_roster` now seeds a schema-36 `CompactStore`
with 1,000,000 observations through bounded `admit_batch` calls, checkpoints
it, and exercises three alternating arms (legacy aggregate, legacy indexed,
and compact) for four repeats with matched workload state. Command:

```sh
AGENTURM_CATALOG_BENCH_REPEATS=4 \
cargo test --release --locked -p agenturm-store --lib \
  benchmark_million_observation_roster -- --ignored --nocapture
```

Result: `1 passed; 0 failed; 490 filtered out` in 307.69s;
`compact_seed_ms=178722.443`; four samples per arm:

| Arm | Commit p50 / p95 ms | Roster refresh p50 / p95 ms |
| --- | --- | --- |
| aggregate (legacy) | 184.5702 / 208.5239 | 6368.9626 / 6586.9373 |
| indexed (legacy) | 189.1818 / 194.1865 | 4.0697 / 4.1636 |
| compact (schema 36) | 9.2653 / 11.6218 | 32.0533 / 36.1736 |

`added_commit_p50_ms=4.6116`, `added_commit_p50_percent=2.50`. Compact commit
latency is lower than both legacy arms and compact roster refresh is far below
the existing 2,000 ms interaction budget, but compact roster refresh p95
(36.17 ms) is an 8.7x regression against the indexed legacy arm's p95
(4.16 ms). If the matched reference for gate performance evidence is the
indexed arm, the gate's no-p95-regression rule remains a measured blocker; if
the reference is the pre-index aggregate arm, compact improves both
operations. No threshold or budget was lowered, and this single Linux
four-repeat run does not satisfy H02's native Linux plus Apple Silicon release
performance qualification.

### Candidate-bound A03/A04 evidence

The opt-in `workflow_dispatch` producer ran on commit
`ec5168d5c81aff10dd4a9f0181ecae342106e70a` in GitHub Actions run
`51150339327`, attempt `1`, job `Rust protocol and plugin adapters`, which
completed successfully. Both compact-specific selectors passed and uploaded
original digest-bound ZIP archives:

- A03 (`agenturm-c10-a03`): artifact ID `17587296138`, archive
  `/tmp/c10-artifacts/agenturm-c10-a03.zip`, server-side SHA-256 digest
  `sha256:4c56533c436d1a29e3c6164f879a5e08dd285fb7b2457447a1fbf8911d98a379`
  (downloaded ZIP bytes hash to the same value). Log marker
  `C10_CANDIDATE suite=a03 schema=36 sha=ec5168d5c81aff10dd4a9f0181ecae342106e70a
  run=51150339327 attempt=1`; exact `C10_INVOKE` command marker; result:
  `2 passed; 0 failed; 489 filtered out`; tests
  `v2_a03_compact_observation_snapshots_match_v1` and
  `v2_a03_compact_trace_overflow_matches_v1_partial_coverage`; trace outcome
  `C10_TRACE_OVERFLOW v1=partial compact=partial`.
- A04 (`agenturm-c10-a04`): artifact ID `17584629988`, archive
  `/tmp/c10-artifacts/agenturm-c10-a04.zip`, server-side SHA-256 digest
  `sha256:da58bbd30c5d683ae14c3033e53ca235da27bc79e2b4d1a76b53d67a02bf2a00`
  (downloaded ZIP bytes hash to the same value). Log marker
  `C10_CANDIDATE suite=a04 schema=36 sha=ec5168d5c81aff10dd4a9f0181ecae342106e70a
  run=51150339327 attempt=1`; exact `C10_INVOKE` command marker; result:
  `3 passed; 0 failed; 488 filtered out`; tests
  `v2_a04_compact_failed_admission_rolls_back_rows_receipt_and_cursor`,
  `v2_a04_compact_precommit_kill_preserves_checkpoint`, and
  `v2_a04_compact_postcommit_kill_keeps_replayable_commit`.

Both archives were checked locally with the gate's live
`GitHubArtifactVerifier` plus `_validate_a03`/`_validate_a04`: no missing items
or rejection reasons; repository, candidate SHA, workflow, successful job,
artifact identity, and server-side SHA-256 matched the original ZIP bytes.
The prior review's statement "No fresh candidate-bound run or its original
digest-bound ZIPs are attached here" is superseded by this run. These are
compact-specific synthetic qualification module results; they do not exercise
production Store dispatch, migration, writer leases, or operator databases.
The historical `TraceScopeTooLarge` result remains rejected as a passing
substitute; the accepted trace result is the `partial` V1/compact parity above.

## Owner-scoped hybrid evaluation (2026-12-23)

Owner decision recorded verbatim:

> Approve development and isolated opt-in evaluation of hybrid session index; do NOT promote unconditionally, waive C10 or change default durable schema. Measure actual hybrid candidate against indexed legacy and default compact on identical fixtures. Investigate 36.17ms vs 4.16ms roster p95 directly; do not attribute to hybrid without measurement. Require strictly >40% savings in both raw and filesystem-allocated bytes on standard and tool-heavy individually, exact parity, fault recovery, migration and rollback evidence, applicable performance gates. Record unmet gates explicitly. Return measured promotion recommendation before durable production switch.

No production schema, `Store::open` dispatch, migration, writer lease, or
collector wiring was changed. The evaluation harness is a `#[cfg(test)]` child
module (`v2_c10_hybrid.rs`) with the ignored runner
`c10_hybrid_evaluation_runner`, writing schema
`agenturm-storage-v2-c10-hybrid-evaluation/1`. For each profile it builds four
stores from the same deterministic A01 producer batches: indexed legacy
schema-35 V1, default schema-36 compact, a fresh compact store configured with
the test-only hybrid session index before admission, and a post-admission copy
of the sealed default compact store converted to hybrid in place. The hybrid
schema, trigger, and thread-local reader guard remain test-only and
deliberately fail normal `CompactStore` shape validation; the hybrid store
cannot reopen through the production lifecycle. The default durable schema and
default reader are unchanged.

Command:

```sh
AGENTURM_C10_OUTPUT_DIR=/tmp/c10-hybrid-eval-2026-12-23-v2 \
AGENTURM_C10_STANDARD_USAGE_DIAGNOSTIC=1 \
cargo test --locked -p agenturm-store --lib \
  c10_hybrid_evaluation_runner -- --ignored --nocapture
```

Result: `1 passed; 0 failed; 545 filtered out` in 515.49s; report at
`/tmp/c10-hybrid-eval-2026-12-23-v2/report.json`. This was a debug test-binary
measurement with the same baseline/candidate test binary SHA-256
`0fa55a57fcd0811159b917ced6dde56fd00fb0edf01124058a4393465f480dae` and null
source-SHA fields; it is not a distinct-release-binary qualification bundle
and does not pass the gate. Fixture logical digests matched A01 `standard`
`6dff434cc11573f83ac8b471ac42819eb0ce3b147f250eba45a96b6703be29e5` and
`tool-heavy` `dcc4c3f5c2007dc2bcb97f2fcc932023d751c0092ddbf691a64cc09df58c1f37`.
All four stores admitted identical producer batches (20,000 observations,
80/82 receipts and history batches, 2 sources, 200 session summaries,
retention state `[[1,0,0,0]]`, zero retention actions).

### Raw and filesystem-allocated storage

| Profile / engine | Raw bytes | Raw savings vs V1 | Allocated bytes | Allocated savings vs V1 | Strict >40% result |
| --- | --- | --- | --- | --- | --- |
| `standard` / indexed V1 | 65,555,312 | baseline | 65,560,576 | baseline | reference |
| `standard` / default compact | 41,301,160 | 3,699 bp (36.99%) | 41,308,160 | 3,699 bp (36.99%) | fail raw and allocated |
| `standard` / fresh hybrid compact | 30,366,872 | 5,367 bp (53.67%) | 30,367,744 | 5,367 bp (53.67%) | pass both |
| `standard` / post-admission hybrid conversion | 42,302,320 | 3,547 bp (35.47%) | 42,307,584 | 3,546 bp (35.46%) | fail raw and allocated |
| `tool-heavy` / indexed V1 | 61,130,432 | baseline | 61,132,800 | baseline | reference |
| `tool-heavy` / default compact | 37,906,280 | 3,799 bp (37.99%) | 37,912,576 | 3,798 bp (37.98%) | fail raw and allocated |
| `tool-heavy` / fresh hybrid compact | 26,679,472 | 5,635 bp (56.35%) | 26,685,440 | 5,634 bp (56.34%) | pass both |
| `tool-heavy` / post-admission hybrid conversion | 38,907,440 | 3,635 bp (36.35%) | 38,912,000 | 3,634 bp (36.34%) | fail raw and allocated |

The fresh hybrid candidate clears the strict >40% raw and allocated gates
independently on both profiles, confirming the earlier diagnostic. Its
unpruned WAL shrank to 7,301 frames (`standard`) and 6,406 frames
(`tool-heavy`) from V1's 15,822 and 14,748 frames. Fresh hybrid index
accounting (`dbstat`) is identical on both profiles: narrow session/time index
405,504 bytes, promoted dense index 4,096 bytes, dense group sidecar table
4,096 bytes, hybrid order sidecar 8,192 bytes, session index plus sidecar
413,696 bytes (default full-order index 974,848 bytes), and no session group
reached the 32-row promotion threshold (`0` promoted groups/rows); total dbstat
is 10,526,720 bytes (`standard`) and 8,032,256 bytes (`tool-heavy`).

The post-admission conversion fails the storage gate on both profiles. It
restores the sealed default compact DB/WAL/SHM snapshot (9,947 WAL frames
`standard`, 9,123 `tool-heavy`) and installs the hybrid index/trigger in place
without a checkpoint. Conversion appends frames (to 10,190 and 9,366) and
cannot erase WAL history already written for the default full-order index, so
the converted history retains 42,302,320 raw bytes (`standard`) and
38,907,440 raw bytes (`tool-heavy`). This makes migration/checkpoint behavior a
measured open gate for F04: a production migration must define and prove a safe
checkpoint, rebuild, or cutover strategy rather than claiming that an in-place
index swap retroactively shrinks WAL allocation. The failed conversion
evidence is preserved and no threshold was relaxed.

### Exact parity, migration, rollback and fault recovery

All four engines matched every compared read surface on both profiles: C07
observation history, C07 session-scoped observation history, C08 session
roster, and C09 usage projection returned equal logical digests and pages.
The default bounded unscoped C09 query on `standard` remains scan-limited on
V1 and compact (the default reader is unchanged); the opt-in diagnostic with
budget 65,536 and page rows 64 matched all `19,924` native reports across
default, fresh hybrid, and converted hybrid, while the 64-report boundary
control was scan-limited on both stores. Compact counted `1,085,169` VM steps
against V1's `19,531,563`, identical across the three compact variants.
`tool-heavy` C09 was complete and matched.

Migration and rollback checks use disposable copies: pre-migration default
compact opened through validated `CompactStore` lifecycle and its roster digest
matched the sealed default; rollback restored the sealed pre-migration default
DB/WAL/SHM files, reopened through the validated default lifecycle with hybrid
objects absent, and matched the original roster digest (observations 20,000;
receipts 80 `standard` / 82 `tool-heavy`). The converted hybrid store
intentionally does not reopen through validated production shape validation,
which is recorded as an unmet production-migration gate. The new focused test
`c10_hybrid_admission_failure_rolls_back_and_replay_survives_raw_reopen`
injects an admission failure and verifies row, receipt, and cursor rollback;
retry commits once; after dropping the store and reopening the database as a
raw WAL/FULL/foreign-keys connection, compact batch replay finds the committed
receipt and preserves counts and cursor. Candidate-bound A03/A04 evidence from
run `51150339327` remains bound to the default compact candidate only; no
candidate-bound hybrid A04 archive exists, so
`hybrid_candidate_bound_a04_fault_recovery` is recorded false despite the
local injected-fault test.

### Roster p95 investigation

`benchmark_million_observation_roster` was extended to four alternating arms
(legacy aggregate, legacy indexed, default compact, and fresh hybrid compact
configured on a copy of the checked-in compact base before timing) plus an
opt-in round-0 query trace in `v2_roster::roster_work` that is disabled unless
a test guard explicitly enables it. Command:

```sh
AGENTURM_CATALOG_BENCH_REPEATS=4 \
cargo test --release --locked -p agenturm-store \
  benchmark_million_observation_roster -- --ignored --nocapture
```

Result: `1 passed; 0 failed; 545 filtered out` in 470.20s;
`compact_seed_ms=270600.306`; four matched samples per arm (shared host load
produced timing spikes, including an indexed commit outlier, so these are
diagnostic timings and not gate- or H02-qualified performance evidence):

| Arm | Commit p50 / p95 ms | Roster refresh p50 / p95 ms |
| --- | --- | --- |
| aggregate (legacy) | 224.6325 / 264.9746 | 7017.8393 / 7542.1780 |
| indexed (legacy) | 208.8160 / 1389.0643 | 8.6720 / 11.9400 |
| compact (schema 36) | 17.4490 / 64.9930 | 37.0634 / 48.9992 |
| hybrid (test-only) | 9.8991 / 12.1177 | 29.1921 / 45.8173 |

Direct trace attribution on round 0 (the indexed trace used the non-cacheable
`query_sessions_from_sources` path with all four fixture sources so it measured
an actual query rather than a cached page):

- Indexed legacy: `elapsed_ms=3.3065`, `used_catalog=true`; catalog list
  statement `fullscan=200`, `vm=3654`; per-row fact statement `fullscan=0`,
  `sorts=0`, `vm=8500`.
- Default compact: `elapsed_ms=49.0916`, `total_queries=805`,
  `total_query_nanos=47444849`; the 805 calls are `current_rows` 1,
  `gap_floor` 4, `max_sequence` 200, `relationship` 200, `worker` 200, and
  `candidates` 200. `relationship` consumed 23.80 ms and `max_sequence`
  17.57 ms of the 47.44 ms query total.
- Test-only hybrid: `elapsed_ms=26.1866`, `total_queries=805`,
  `total_query_nanos=25265290`; the same call counts (`current_rows` 1,
  `gap_floor` 4, `max_sequence` 200, `relationship` 200, `worker` 200,
  `candidates` 200), with `relationship` at 12.69 ms and `max_sequence` at
  9.31 ms.

The earlier `36.17 ms` versus `4.16 ms` roster p95 gap is therefore not a
hybrid-specific regression: both default compact and hybrid share the
`v2_roster::load_facts` per-session query pattern, issuing four
prepared lookups per returned session (800 queries for 200 rows) plus the
roster query and four cached gap-floor lookups (805 total). Hybrid reduced
query time relative to default compact on this trace, but it still executed
805 queries and its roster-refresh p95 (45.82 ms, p50 29.19 ms) remains above
the indexed legacy p95 (11.94 ms; observed p95 also varied upward under host
load). The no-p95-regression gate against the matched indexed reference is
unmet for both compact and hybrid. The 2,000 ms interaction budget remains
met and no threshold or budget was lowered. The direct attribution belongs to
the compact roster's per-session fact-loading query pattern, not to the hybrid
index itself.

### Current-main 12-repeat release-mode roster benchmark (2026-12-24)

A separate matched benchmark ran on exact source `b7c04c966c9160825808bf82233c1c741127906d` from clean worktree `/tmp/opencode/wt-v2-c10-roster-b7`. Command:

```sh
AGENTURM_CATALOG_BENCH_REPEATS=12 cargo test --release --locked -p agenturm-store \\
  benchmark_million_observation_roster -- --ignored --nocapture --test-threads=1
```

Result: `1 passed; 0 failed` in 587.59 s. Report: `/tmp/opencode/c10-roster-main-b7-20261224/report.json` (SHA-256 `a3407979b812546723ed1984c6077507d6d326bde078f30ad132c389990d068b`); full log: `/tmp/opencode/c10-roster-main-b7-20261224/run.log` (SHA-256 `6614cede1d368c6bd6d90d23cff1447b24b44a1133a8212852e2dc4521a7c26e`). The single release test binary SHA-256 is `807a838abc0363d12fc5b4ef62bbb81c527afff0d0be298c795ecf42e41237ea`; this is one source/binary across four in-process arms, not a distinct-release baseline/candidate bundle.

| Arm | Commit p50 / p95 ms | Roster refresh p50 / p95 ms |
| --- | --- | --- |
| aggregate (legacy) | 182.1143 / 188.7792 | 6293.6869 / 6448.0417 |
| indexed (legacy) | 176.2647 / 190.5503 | 3.9466 / 6.9476 |
| compact (schema 36) | 10.2269 / 15.6283 | 28.0091 / 42.6826 |
| hybrid (test-only) | 9.5142 / 14.8804 | 29.1105 / 45.1224 |

With 12 samples per arm, hybrid refresh p95 is `6.495x` indexed legacy and `1.057x` compact; the no-p95-regression comparison fails. Hybrid commit p50 is modestly lower than compact, but that does not offset the roster-refresh regression. Setup was `schema_ms=2030.098`, `backfill_ms=4063.221`, `compact_seed_ms=177750.124`, `longest_writer_step_ms=29.908`, and `checkpointed_growth_bytes=53248`.

The release-run trace still measured 805 queries for 200 compact/hybrid roster rows: `current_rows=1`, `gap_floor=4`, and `max_sequence=200`, `candidates=200`, `worker=200`, `relationship=200`. Compact query time was 24.608705 ms; hybrid was 23.581620 ms. Indexed legacy used the catalog; its list trace had 200 fullscans / 3,654 VM steps and its fact trace had no fullscan/sort / 8,500 VM steps. The run is supplementary current-main performance evidence only; it does not supply candidate-bound A03/A04, H02, distinct release baselines, or production integration and does not qualify C10. No source or production code changed.

### Test-only bounded max-sequence batching diagnostic (2026-12-24)

A parent-owned release-mode diagnostic compared the existing compact roster path with a `#[cfg(test)]` batched max-sequence path on the same deterministic one-million-observation compact fixture. The test-only source is `74f4c5a65f4bb80965c8b326cbf0aeac713822cc`, based on `418d25cbcac3580f743109cb0228d96587e9ab90`. The diagnostic leaves the production query path, C10 gate, schema and default dispatch unchanged.

Command:

```sh
AGENTURM_ROSTER_BATCH_REPEATS=12 cargo test --release --locked -p agenturm-store --lib benchmark_batched_max_sequence_roster -- --ignored --nocapture --test-threads=1
```

The test passed 1/1 in 218.50 s. Report `/tmp/opencode/c10-roster-batched-maxseq-74f4c5a6-20261224/report.json` (SHA-256 `774eed7b0f72840e687865b227a43bfcd548ac39ed926bd823d87e8056960a27`); run log `/tmp/opencode/c10-roster-batched-maxseq-74f4c5a6-12repeat-20261224/run.log` (SHA-256 `f30905cdb449f9a313e2e9ef83c75726f3a2192f200060c6e7519cfbc36fa07f`); test-binary SHA-256 `5e4ad84caf862b9b86c065791e79bc8cd624c8b64441811f921924ba0e38bb68`.

| Diagnostic arm | Commit p50 / p95 ms | Roster refresh p50 / p95 ms |
| --- | --- | --- |
| compact | 10.2059 / 28.4340 | 30.5673 / 42.7071 |
| compact + batched max-sequence (test-only) | 10.6456 / 17.5078 | 21.9273 / 25.6567 |

Across the two arms, roster-refresh p50 fell 8.64 ms (28.2655%) and p95 fell 17.050449 ms (39.9241%). With nearest-rank p95 and 12 samples, p95 is the maximum sample. The traced 200-row roster used 805 total SQL calls and 200 max-sequence calls on compact versus 606 total and one max-sequence call on the batched path; traced total query time fell from 27.300519 ms to 20.434385 ms (25.1502%). This is a bounded diagnostic result only: the run had no indexed arm, no distinct release baseline/candidate, no candidate-bound A03/A04 and no H02 evidence. It does not establish C10's no-p95-regression gate, authorize production dispatch, or change `qualified=false`; all C10 promotion blockers remain.

### Matched indexed, hybrid and hybrid + batching diagnostic (2026-12-24)

Six release-mode rounds used all six arm orderings. Both formats admitted the same deterministic million observations, source cursors and append; each round timed refresh of a 200-row page. Hybrid and hybrid + batching returned identical complete pages, including tokens. Indexed matched all visible fields, retained counts and continuation sort keys, excluding format-specific snapshot and receipt tokens.

| Test-only arm | Refresh p50 / nearest-rank p95 (ms) |
| --- | ---: |
| Indexed legacy | 1.8384 / 1.9363 |
| Hybrid | 28.3992 / 34.5431 |
| Hybrid + max-sequence batching | 20.4880 / 31.1016 |

Batching cuts hybrid p95 by 9.96%, but batched hybrid is still **16.06×** indexed on this matched fixture. At six samples p95 is the maximum. Tracing records 805 → 606 total SQL calls and 200 → 1 max-sequence calls. The remaining 200 relationship calls took 14.0574 ms out of 19.2027 ms traced query time in the batched arm, making relationship lookup the next profiling target. Trace timings are from one separate traced refresh, not medians. These release-mode results use one test binary, not shipped release builds or H02; they neither change production nor qualify C10.

Source `30e1f49908fa3d136d2636b0167fd645be25ba0c` (base `25917a1c625fc43b9cfb4218919ee9ecd52338aa`); 1 test passed in 465.98 s. Evidence: `/tmp/opencode/c10-matched-roster-30e1f499/report.json`, SHA-256 `c8c22b45048afb2422a83b8ee52dd4c69aeed9ba1ae351042aa013f4d9499eab`; run log SHA-256 `40d5aefa095738fc73e9226b531e7bace7a467b0c1cadfa29ad1b6087e3ec234`; test binary SHA-256 `eb035565bbeb4181bd1798d64ad398b32c8ad2f1f7b4333bfe1d2c76b825501d`. `qualified=false`.

### Relationship statement reuse diagnostic (2026-12-24)

Reused the matched million-observation fixture and three arms from PR #699; added a fourth arm for hybrid + max-sequence batching + connection-local relationship statement reuse. Eight release-mode rounds balance arm position and predecessor. The cache arm warms one page, as do the other arms. SQL text, index, bindings, ordering and per-session work are unchanged; the cache flag is test-only. All hybrid pages matched exactly, including tokens. Indexed pages matched visible fields and continuation sort keys, excluding format-specific tokens. A separate smoke test also covered nonempty relationships, correction after warming, no-parent rows, and same-named sessions in different sources.

| Diagnostic arm | Refresh p50 / nearest-rank p95 (ms) |
| --- | ---: |
| Indexed legacy | 2.0790 / 2.7153 |
| Hybrid | 41.7898 / 47.3359 |
| Hybrid + max-sequence batching | 29.5654 / 37.5253 |
| Hybrid + batching + relationship statement reuse | 8.7685 / 12.4289 |

Within this run, reusing the statement reduced batched-hybrid p95 by **66.88%**, but cached hybrid was still **4.58×** indexed. At eight samples p95 is the maximum. The traced batched arms both executed 606 SQL calls, including 200 relationship calls; aggregate traced relationship time fell from 18.8111 to 1.0456 ms in one separately traced refresh. This is evidence that statement preparation dominated that lookup on this fixture, not evidence that relationship rows are universally cheap or that the remaining gap has been closed. No production query, schema, gate or dispatch changed. C10 remains `qualified=false`; this is not H02 or a distinct release comparison.

Source `f94eaf5bb903a9260bf4c62b888b7c85c945514f` (base `d867bd4028d9769ccb2368206cc632b09813903f`), release run 1 passed in 808.05 s. Evidence: `/tmp/opencode/c10-relationship-f94eaf5b/report.json`, SHA-256 `f09f99a9089307e95b5b8142d0a54a000bcf27756b4de1feae13052ef431966e`; run log SHA-256 `617e1cb978f7e7d115eff311697af8b72223acd38974e70092bd85ad2ddf8797`; binary SHA-256 `90977abae01b0c5e6de9d10e03e8a88aac98b6dfcccbe3b4b71bd92a5aa9ab0b`.

### Bounded worker-presence diagnostic (2026-12-24)

After max-sequence batching and relationship statement reuse, the next test-only arm adds a single presence probe over at most 200 roster keys under the existing SQLite read fence. An absent key has no raw worker lifecycle candidate and skips the ranking query; every possible hit uses the original query and filters. A separate positive control verifies exact corrected worker state, 64-result truncation, and no leakage into a same-named session from another source. No shipping SQL, schema or behavior changes.

Six order-balanced release-mode repetitions replayed the same million observations and append. This timing fixture has **no worker lifecycle rows**; it measures the sparse case, not performance on worker-rich pages. Exact hybrid page/token and indexed visible page/continuation parity passed.

| Test-only arm | Refresh p50 / nearest-rank p95 (ms) |
| --- | ---: |
| Indexed legacy | 1.9197 / 2.4808 |
| Hybrid + max-sequence batching + relationship statement reuse | 6.6272 / 7.0023 |
| Same + worker-presence probe | 5.1217 / 5.3330 |

The additional arm improves sparse p95 by 23.84% yet remains **2.15× indexed**. At six samples p95 is the maximum. One traced refresh replaces 200 empty worker queries with one presence query and reduces total SQL calls 606 → 407; worker query time 1.7540 ms versus 0.7815 ms for the probe. Do not compare absolute timings across separate runs. Missing worker-rich performance, full C09/migration/fault evidence, distinct release baselines, and H02 still prevent qualification; `qualified=false`.

Source `1f27dee4f7db4041de158058f3aca823020b5e38` (base `ebcae4334d92709aeea1ebb9a6e8bd243a240e71`); 1 test passed in 446.17 s. Report `/tmp/opencode/c10-worker-presence-1f27dee4/report.json`, SHA-256 `3457bfcf29935e436b793ada7f58b1ee012aefa4c488a85ce4d8e6eecc52f2bd`; release test-binary SHA-256 `87e7d3d98e8b4fa6f2616dbc341a2259599954e05a4218ee6e81856c80ccda1b`; log SHA-256 `a91ef58221ad52f817d8deeea48e522a977f9aceb270bd412508d220c5c147ba`.

### Promotion recommendation and unmet gates

Measured recommendation before any durable production switch:
`DO_NOT_PROMOTE_YET`. Fresh hybrid admission clears the measured >40% raw and
allocated storage gate and exact parity on both profiles, but the
post-admission conversion fails >40% because it retains full-order WAL frames;
production migration/checkpoint behavior, F04/H01/H02 integration, C09
resolution, applicable performance qualification, and an explicit owner
promotion decision remain outstanding. Both profiles record
`qualified: false` and `status: hybrid_evaluation_measurement_only`.

Unmet gates recorded explicitly: default compact raw/allocated storage fails
on both profiles (36.99%/36.99% `standard`, 37.99%/37.98% `tool-heavy`);
post-admission hybrid conversion fails raw/allocated storage on both; the
`standard` default C09 unscoped query remains scan-limited; production
`Store::open`, migration, admission, reader, and collector dispatch are not
implemented (F04/H01); H02 distinct release builds, native arm64 evidence,
opt-in collector switch, and production rollback procedure are pending;
candidate-bound hybrid A04 fault evidence is absent; and
`scripts/storage_v2_compact_gate.py` remains fail-closed without a complete
bundle of all seven full A01 fixtures, independent allocation scans,
gate-format performance evidence, integration requirements, and A03/A04
artifact descriptors.

## Live compact storage dispatch and opt-in collector switch requirements

The following requirements are not implemented by this ticket (no production
Store dispatch, migration, or schema changes were made) and continue to keep
C10 blocked and not technically qualified:

- **F04 (`agenturm-acy.6.4`): migrate existing histories with recovery and
  explicit opt-in.** Implement `agenturm storage migrate --dry-run` or
  `--apply [--db PATH]` with preflight schema, free-space estimate, active
  clients, and same-filesystem permissions; dry run creates nothing. Under
  supported offline coordination, create an owner-only candidate, checkpoint
  restartable conversion, and verify source identity, A03 parity, integrity,
  replay, ledgers, and grant policy before switching. Use durable
  same-filesystem cutover with a recoverable original and explicit rollback
  instructions; resume or recover safely from interruption; never combine
  migration with retention removal; already-current migration must be a no-op.
  No compaction migration path is active today.
- **H01 (`agenturm-acy.8.1`): qualify privacy, compatibility, and synthetic
  plugin support.** Ordinary `Store::open`, `Store::open_read_only`, and
  `Store::open_collector` must dispatch schema 36 to the compact implementation
  while preserving supported legacy histories, with writer leases, private
  storage checks, atomic admission, C08/C09 readers, compact retention/grant/
  payload handling, compact receipt reference/digest helpers, push-export
  admission, and no provider-name branches. Qualification must cover legacy,
  compact, mixed, archived, and restored stores; grants/revocation, source and
  worker scope, private sentinels, malformed blocks, missing source and unknown
  usage through CLI, TUI, and broker; and a synthetic sixth configured plugin
  through ordinary registration. No compact-aware backup/restore API is
  available yet (D07 owns that work), and the C03 receipt helpers still expect
  wide observation columns.
- **H02 (`agenturm-acy.8.2`): qualify native Linux and Apple Silicon release
  performance.** Compare distinct baseline/candidate release builds on
  equivalent Linux and native arm64 Mac runners, recording source SHA, binary
  digest, OS, compiler, hardware, flags, power, fixture, and journal state;
  reject same binary or unmatched workload. Use fresh processes, 12 warm
  launches per arm, and at least 200 post-warmup UI interactions per measured
  type, recording p50/p95/p99, sample counts, peak RSS, logical/physical I/O,
  idle CPU over 60 s, WAL, maintenance stalls, recovery, and whole-store bytes.
  Require the documented warm p95 budgets, selection/reveal/idle limits, and
  C10/D08 savings, attach evidence or open blockers. Evidence now includes a
  Linux four-repeat diagnostic and a current-main 12-repeat release-mode
  test-only benchmark from one source/binary; neither is distinct baseline /
  candidate release qualification. No native arm64 Mac H02 run exists and the
  compact roster-refresh p95 regression against indexed remains unresolved.
- **Opt-in collector switch.** Production collectors and startup must continue
  on legacy storage until an explicit opt-in switch (configuration/CLI
  selection, default off, with user consent, preflight, crash-safe migration,
  observability, and rollback) is implemented and tested. There must be no
  silent automatic migration, no dual-write, and no environment-only
  qualification path used as production dispatch. The current `Store::open`,
  `Store::open_collector`, and `Store::open_read_only` paths do not route to
  `CompactStore`; the C08/C09 and admission APIs remain library calls only.
- **Orchestrator integration evidence.** Schema 36 integration requirements
  (`schema_36_compact_shape`, `migration_from_schema_35`,
  `store_open_dispatch`, `store_collector_dispatch`,
  `store_read_only_dispatch`, `compact_admission_dispatch`,
  `compact_push_export_dispatch`, `compact_c08_c09_reader_dispatch`,
  `compact_retention_grant_payload_dispatch`,
  `compact_receipt_helpers_dispatch`,
  `writer_lease_and_private_checks_preserved`, and `post_migration_reopen`)
  must pass end-to-end, including compact backup/restore (D07). They are
  currently absent or test-only, not production wiring.

## Current blockers

C10 remains blocked and not technically qualified. The default full-order
candidate fails both raw and allocated strict >40% reduction on both required
profiles (36.99%/36.99% Standard and 37.99%/37.98% Tool-heavy). The 2026-12-23
test-only evaluation shows the fresh hybrid candidate clears both gates
independently on both profiles (53.67% Standard; 56.35% raw / 56.34% allocated
Tool-heavy) with exact read parity, but post-admission conversion of the sealed
default compact snapshot fails both gates (35.47%/35.46% Standard and
36.35%/36.34% Tool-heavy) because the inherited 9,947/9,123 WAL frames from
full-order admission are retained. Migration/checkpoint behavior therefore
remains unqualified, no candidate-bound hybrid A04 fault archive exists, and
the test-only hybrid schema deliberately fails normal shape validation and is
not default reader or production `Store::open` dispatch. The normal Standard
C09 query remains partial at 16,384 reports (the opt-in 19,924-report
diagnostic matches); the bounded unscoped query remains scan-limited. Direct
tracing attributes the compact roster p95 regression to `v2_roster::load_facts`
issuing 805 queries for a 200-row roster (four lookups per session plus the
roster and gap-floor queries) for both default compact and hybrid; hybrid
reduced query time versus default compact but its earlier debug diagnostic
p95 (45.82 ms) still exceeded indexed legacy (11.94 ms). The newer 12-repeat
release-mode benchmark on exact main `b7c04c96` likewise measured hybrid p95
45.1224 ms versus indexed 6.9476 ms and default compact 42.6826 ms (hybrid
6.495x indexed); the no-p95-regression gate remains unmet. The
parent-owned 12-repeat test-only batched max-sequence diagnostic lowered
compact-arm roster-refresh p95 from 42.7071 ms to 25.6567 ms and total traced
queries from 805 to 606, but it contains no indexed arm, distinct release
builds, A03/A04 or H02 evidence. It does not satisfy the gate or change
`qualified=false`. This one-binary
measurement is not H02 or qualification evidence. No native Apple Silicon H02 evidence exists, and fresh
four-engine pre/post-migration parity, rollback, and injected-fault evidence
are recorded above. The candidate-bound A03/A04 run and four-repeat million-row
samples remain recorded, but a complete evidence bundle with all seven full
A01 fixture layouts, independent allocation scans, four-repeat gate-format
performance evidence, integration requirements, and the A03/A04 artifact
descriptors still does not pass the gate. The gate therefore remains
fail-closed and exits 2 until those items are implemented and attached.
Passing synthetic unit controls and these diagnostic measurements do not
qualify the integrated store or authorize production readiness.

## Validation

Focused and supporting commands use disposable synthetic SQLite/WAL layouts
and synthetic digest-bound CI artifacts only:

```sh
cargo test --release --locked -p agenturm-store --lib v2_compact_qualification::v2_a03_ -- --nocapture
cargo test --release --locked -p agenturm-store --lib v2_compact_qualification::v2_a04_ -- --nocapture
AGENTURM_CATALOG_BENCH_REPEATS=4 cargo test --release --locked -p agenturm-store --lib benchmark_million_observation_roster -- --ignored --nocapture
AGENTURM_ROSTER_BATCH_REPEATS=12 cargo test --release --locked -p agenturm-store --lib benchmark_batched_max_sequence_roster -- --ignored --nocapture --test-threads=1
cargo test --locked -p agenturm-store --lib c10_hybrid_admission_failure_rolls_back_and_replay_survives_raw_reopen -- --nocapture
AGENTURM_C10_OUTPUT_DIR=/tmp/c10-hybrid-eval-2026-12-23-v2 AGENTURM_C10_STANDARD_USAGE_DIAGNOSTIC=1 cargo test --locked -p agenturm-store --lib c10_hybrid_evaluation_runner -- --ignored --nocapture
cargo test --locked --color never -p agenturm-store --lib v2_compact_qualification::v2_a03_ -- --nocapture
cargo test --locked --color never -p agenturm-store --lib v2_compact_qualification::v2_a04_ -- --nocapture
cargo test --locked -p agenturm-store
cargo clippy --locked -p agenturm-store --all-targets -- -D warnings
cargo fmt --all -- --check
python3 -m unittest discover -s scripts -p "test_*c10*.py" -v
python3 -m unittest discover -s scripts -p "test_benchmark_macos_cockpit.py" -v
python3 -m py_compile scripts/storage_v2_compact_gate.py scripts/storage_v2_c10_ci_evidence.py scripts/test_v2_c10_gate.py scripts/test_storage_v2_c10_ci_evidence.py scripts/test_v2_c10_docs.py
git diff --check
```

Run the gate with an explicit bundle and the directory containing its fixture
layouts and downloaded GitHub artifact ZIPs (the verifier uses `gh` auth to
check run and artifact metadata):

```sh
python3 scripts/storage_v2_compact_gate.py \
  --evidence /path/to/c10-evidence.json \
  --artifact-root /path/to/c10-artifacts \
  --pretty
```

The candidate-bound run-result artifacts were validated with the gate's live
GitHub verifier as recorded above, and the runner/benchmark commands completed
with the counts shown. The full evidence bundle is not attached here and the
gate still fails closed; synthetic ZIPs and injected test verifiers only
exercise the gate and cannot replace candidate provenance. Waiver evidence is
not production acceptance.
