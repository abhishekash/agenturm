# C10 compact-store qualification gate

**Status: blocked; compact storage is not qualified.** No candidate size,
parity, fault, or million-row performance measurements are attached here. The
gate is evidence tooling, not a compact-store implementation or a benchmark
runner.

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
- At least **50% reduction in both raw and filesystem-allocated bytes** for
  `standard` and `tool-heavy` independently.
- Candidate-scoped A03 parity and A04 fault results, including every named test
  in the baseline evidence contract, plus trace-overflow parity.
- Four matched repeats of the million-observation workload, operation samples
  whose p50/p95 summaries reconcile, no p95 regression against the reference,
  and passing existing interaction-budget evidence.
- Explicit integration evidence for schema 36, migration, Store dispatch,
  admission, C08/C09 readers, maintenance and receipt helpers.

The gate compares integer byte totals at the exact 0.50 boundary; it will not
accept missing metadata, unequal retention, or an omitted WAL/index/auxiliary/
replay allocation as a storage win. Size ratios are computed from the
independently scanned artifact files.

## Current blockers

Schema 36 is reserved by `crates/storage/agenturm-store/src/v2_migration.rs`,
but the C01 schema-36 candidate still has the baseline-wide shape. The
orchestrator must make schema creation and validation use the compact dictionary
and index composition, then wire the schema-35 migration into that shape.

The compact admission code is not dispatched by `Store::open`,
`Store::open_collector`, or `Store::open_read_only`. Integration must route
standard and push-export admission; C08/C09 reads; retention, grants and
payload handling; and receipt reference/digest helpers through compatible
compact paths. In particular, C03 receipt helpers currently expect wide
observation columns; use the compact observation reference/digest path instead.
Preserve writer leases and private-storage checks, bounded/resumable migration,
atomic admission, and recovery behavior. Do not dual-write.

There is a known A03 semantic mismatch to resolve, not waive:
`v2_c09_trace_scope_candidate_work_is_bounded` documents that V1 returns
**partial** coverage when the trace-member lookup exceeds its work budget,
while compact returns `TraceScopeTooLarge`. The gate requires equal outcomes
and a passing `v2_c10_trace_overflow_parity` result.

The existing ignored `benchmark_million_observation_roster` currently compares
the legacy aggregate and indexed paths, not the wired schema-36 compact
candidate. Extend the benchmark/integration path so its four alternating runs
actually exercise reference and compact stores. Until then, its output is not
C10 compact performance evidence. The interaction cap in the gate is the
existing 2,000 ms roster-page assertion in
`session_catalog/tests.rs`; it is not a new product latency claim.

There is not yet a C10 CI producer that publishes the versioned A03/A04
run-result ZIPs required by the gate. The repository's current CI does not
upload those test logs as digest-bound artifacts. Until that producer exists,
real A03/A04 qualification evidence is unsupported and the gate remains
blocked; synthetic ZIPs and injected test verifiers only exercise the gate.

## Validation

Named controls use disposable synthetic SQLite/WAL layouts and synthetic
digest-bound CI artifacts only:

```sh
python3 -m unittest discover -s scripts -p "test_v2_c10_*.py" -v
python3 -m unittest discover -s scripts -p "test_benchmark_macos_cockpit.py" -v
python3 -m py_compile scripts/storage_v2_compact_gate.py scripts/test_v2_c10_gate.py scripts/test_v2_c10_docs.py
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

No candidate evidence bundle or C10 CI artifact producer is included in this
change. Passing synthetic unit controls verify the scan, provenance, digest,
command, and test-result checks only; they are not candidate measurements and
do not qualify the store.
