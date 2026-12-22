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
  C10/D08 savings, attach evidence or open blockers. The current evidence is
  one Linux four-repeat run; no native arm64 Mac run exists and the compact
  roster-refresh p95 regression against indexed remains unresolved.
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
profiles (36.99%/36.99% Standard and 37.99%/37.98% Tool-heavy); only the
test-only hybrid diagnostic exceeds both targets (53.67%/56.35%), and it is
not default reader or production Store dispatch. The normal Standard C09 query
remains partial at 16,384 reports; the opt-in 19,924-report usage diagnostic
does not change the default reader. Compact roster refresh p95 regressed
against the indexed legacy arm; no native Apple Silicon H02 evidence exists.
The candidate-bound A03/A04 run and four-repeat million-row samples are
recorded above, but a complete evidence bundle with all seven full A01 fixture
layouts, independent allocation scans, four-repeat gate-format performance
evidence, integration requirements, and the A03/A04 artifact descriptors still
does not pass the gate. The gate therefore remains fail-closed and exits 2
until those items are implemented and attached. Passing synthetic unit
controls and these diagnostic measurements do not qualify the integrated
store or authorize production readiness.

## Validation

Focused and supporting commands use disposable synthetic SQLite/WAL layouts
and synthetic digest-bound CI artifacts only:

```sh
cargo test --release --locked -p agenturm-store --lib v2_compact_qualification::v2_a03_ -- --nocapture
cargo test --release --locked -p agenturm-store --lib v2_compact_qualification::v2_a04_ -- --nocapture
AGENTURM_CATALOG_BENCH_REPEATS=4 cargo test --release --locked -p agenturm-store --lib benchmark_million_observation_roster -- --ignored --nocapture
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
