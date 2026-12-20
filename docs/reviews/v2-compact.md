# C10 compact-store qualification gate

**Owner decision: accepted for iterative development under an explicit C10
qualification waiver.** The storage-reduction minimum was revised from 50% to
**strictly more than 40%**, and the owner waived the broader C10 qualification
campaign for iteration. The existing combined test-only diagnostic reports
53.54% and 56.21% allocated-file savings on Standard and Tool-heavy, with
matching C07/C08 reads, and a separate opt-in usage diagnostic with 19,924
exact standard reports. The normal Standard C09 query remains partial at
16,384 reports; the opt-in result does not change the default reader. These
results are diagnostic evidence, not a technical qualification of an
integrated production store; C10 is not technically qualified. An explicit
production-code `CompactStore` API for fresh compact stores is available, and
C25 adds compact telemetry/push-export admission. This is a library opt-in
only: legacy `Store` open paths, application startup and collectors remain on
legacy storage. C10's iterative disposition accepts allocated-file savings
only; raw-byte savings remain unproven. The evidence gate below remains
available for later full qualification.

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
commands and test booleans are not evidence.
Keep the original ZIP bytes under the artifact root; extracted/repacked
artifacts will not match GitHub's server-side digest.

The bundle must establish:

- All seven **full A01** fixtures, each with matching A01 seed, logical digest,
  counts and coverage on reference and compact stores.
- Identical hardware, journal mode, SQLite version, source SHA and seed;
  retained counts equal A01 and both stores are explicitly unpruned.
- A complete one-time file inventory for each store. Raw and allocated bytes
  must reconcile to independently hashed files and role totals, including main
  DB, WAL, SHM, journals, indexes, auxiliary files, replay data, blocks and
  other files. SQLite page attribution separately covers tables, indexes,
  receipts, retired identities, auxiliary metadata and other pages. It is
  logical page accounting, not physical bytes added a second time. Missing
  sidecars, forged page counts, sparse-allocation mismatches, duplicate files,
  and unaccounted allocation fail.
- **Strictly more than 40% reduction in both raw and filesystem-allocated bytes** for
  `standard` and `tool-heavy` independently.
- Candidate-scoped A03 parity and A04 fault results from the exact compact
  qualification module, not legacy `Store`/collector tests. A03 compares
  compact observation snapshots and the actual V1/compact trace-overflow
  projection results. A04 kills a child process at compact-admission
  precommit/postcommit barriers against a synthetic file-backed compact
  database, then reopens it to verify rollback or replay; an injected
  precommit rollback is also checked.
- Four matched repeats of the million-observation workload, operation samples
  whose p50/p95 summaries reconcile, no p95 regression against the reference,
  and passing existing interaction-budget evidence.
- Explicit integration evidence for schema 36, migration, Store dispatch,
  admission, C08/C09 readers, maintenance and receipt helpers.

The gate compares integer byte totals and requires a reduction strictly greater
than 40% (compact bytes strictly below 60% of reference); it will not
accept missing metadata, unequal retention, or an omitted WAL/index/auxiliary/
replay allocation as a storage win. Size ratios are computed from the
independently scanned artifact files.

## Current blockers

The explicit fresh compact-library API and compact schema composition are not
dispatched by legacy `Store` open paths. No automatic migration or startup /
collector switch is enabled; older histories remain on the legacy path.

Compact standard and push-export admission is available through the explicit
`CompactStore` API, including C25's telemetry path, but it does not dispatch
from `Store::open`, `Store::open_collector`, or `Store::open_read_only`.
The C08/C09 APIs are exposed through `CompactStore`; production `Store`
dispatch and end-to-end C10 integration/qualification remain incomplete.
Remaining qualification work includes compact retention, grants, payload
handling, and receipt reference/digest helpers. C03 receipt helpers expect wide
observation columns; use the compact observation reference/digest path instead.
Preserve writer leases and private-storage checks, bounded/resumable migration,
atomic admission, and recovery behavior. No compact-aware backup/restore API is
available yet; D07 owns that work. Do not dual-write.

The prior A03 trace-overflow mismatch is now covered by
`v2_a03_compact_trace_overflow_matches_v1_partial_coverage` in
`v2_compact_qualification.rs`. It compares the actual V1 and compact usage
pages before deriving and printing the `C10_TRACE_OVERFLOW` marker; both must
report partial coverage and the payloads must be equal. The historical
`TraceScopeTooLarge` result is not accepted as a passing substitute. This
synthetic fixture qualifies the selected reader behavior only; it does not
establish production Store dispatch.

The existing ignored `benchmark_million_observation_roster` currently compares
the legacy aggregate and indexed paths, not the wired schema-36 compact
candidate. Extend the benchmark/integration path so its four alternating runs
actually exercise reference and compact stores. Until then, its output is not
C10 compact performance evidence. The interaction cap in the gate is the
existing 2,000 ms roster-page assertion in
`session_catalog/tests.rs`; it is not a new product latency claim.

The opt-in `workflow_dispatch` C10 producer now runs the compact-specific A03
and A04 selectors and uploads the versioned run-result ZIPs required by the
gate. No fresh candidate-bound run or its original digest-bound ZIPs are
attached to this review yet. Synthetic ZIPs and injected test verifiers only
exercise the gate and cannot replace that CI provenance.

The compact A04 tests use real file-backed SQLite/WAL state and process kills,
but their schema is assembled directly from the candidate modules. They do
not exercise `Store` writer leases, production open/dispatch, migration, or
operator databases. Those integration and recovery paths remain unqualified
and keep the overall gate blocked.

## Validation

Named controls use disposable synthetic SQLite/WAL layouts and synthetic
digest-bound CI artifacts only:

```sh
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

No fresh candidate evidence bundle or digest-bound C10 CI artifact run is
attached here. Passing synthetic unit controls verify the scan, provenance,
digest, command, and test-result checks only; they are not candidate size or
performance measurements and do not qualify the integrated store.
