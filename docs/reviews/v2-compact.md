# C10 compact-store qualification gate

**Status: blocked; compact storage is not qualified.** No candidate size,
parity, fault, or million-row performance measurements are attached here. The
gate is evidence tooling, not a compact-store implementation or a benchmark
runner.

## What the gate accepts

`scripts/storage_v2_compact_gate.py` consumes one explicit JSON evidence bundle
(`agenturm-storage-v2-compact-evidence/1`). It emits a JSON report and exits
with status 2 unless every qualification requirement passes. It does not open
Agenturm homes, create fixture databases, infer absent results, or write
Beads. Use disposable synthetic stores and preserve the input evidence with its
test-run provenance.

The bundle must establish:

- All seven **full A01** fixtures, each with matching A01 seed, logical digest,
  counts and coverage on reference and compact stores.
- Identical hardware, journal mode, SQLite version, source SHA and seed;
  retained counts equal A01 and both stores are explicitly unpruned.
- A complete one-time file inventory for each store. Raw and allocated bytes
  must reconcile to role totals, including main DB, WAL, SHM, journals,
  indexes, dictionaries, auxiliary files, receipts, replay data, blocks and
  other files. SQLite page attribution separately covers tables, indexes,
  receipts, retired identities, auxiliary metadata, replay and other pages.
  That attribution is a breakdown of the main DB, not bytes added a second
  time. Unknown, incomplete, duplicate, or unaccounted allocation fails.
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
replay allocation as a storage win. The size ratios in gate output are
computed only from the caller's validated evidence.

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

## Validation

Named controls use in-memory synthetic evidence only:

```sh
python3 -m unittest discover -s scripts -p "test_v2_c10_*.py" -v
python3 -m unittest discover -s scripts -p "test_benchmark_macos_cockpit.py" -v
python3 -m py_compile scripts/storage_v2_compact_gate.py scripts/test_v2_c10_gate.py
git diff --check
```

Run the gate only with a real, explicit evidence bundle:

```sh
python3 scripts/storage_v2_compact_gate.py --evidence /path/to/synthetic-c10-evidence.json --pretty
```

No evidence bundle is included in this change. Passing synthetic unit controls
verify gate logic only; they are not candidate measurements and do not qualify
the store.
