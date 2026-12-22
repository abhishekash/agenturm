# D09 archive index accounting and physical reclamation

**Current result: D09 accounting implementation and synthetic controls PASS;
the reproduced D08R sealed evidence FAILs the physical ceiling and is BLOCKED
for incomplete lifecycle/reclamation evidence.** This review does not qualify
D08R, does not choose or allocate an archive format, and does not change the
D08 gate or its tests. The real D08R tool-heavy pair is sealed-only evidence:
its archive allocates 14,409,728 bytes against a 12,861,440-byte baseline
(allocated), a ratio of `1.120382` against the D08 ceiling of `0.30`. The D09
gate therefore reports `physical FAIL`, `lifecycle BLOCKED`, and
`reclamation BLOCKED`, with overall status `FAIL`.

The synthetic supported-lifecycle pair in `scripts/test_v2_d09_accounting.py`
passes all six D09 checks. It is a disposable control for the accounting,
lifecycle and reclamation machinery, not an A06/D08R fixture measurement or a
qualification result.

## Scope and method

`scripts/storage_v2_archive_accounting.py` adds the D09 accounting and
measurement layer without modifying `scripts/storage_v2_archive_gate.py`,
`scripts/storage_v2_compare.py`, or their tests. It provides CLI subcommands:

```sh
# Measure selected stage/arm layouts into a report; never opens source DBs writable.
python3 -B scripts/storage_v2_archive_accounting.py measure \
  --stage sealed=baseline=/path/to/baseline-layout \
  --stage sealed=archive=/path/to/archive-layout \
  --candidate-sha <40-hex-sha> --fixture tool-heavy \
  --fixture-digest <64-hex-digest> --scratch-root /tmp/d09-scratch \
  --evidence-out /tmp/d09-report.json

# Evaluate a complete report, independently re-inventorying and re-measuring
# the sealed artifacts under an artifact root.
python3 -B scripts/storage_v2_archive_accounting.py gate \
  --evidence /tmp/d09-report.json --artifact-root /path/to/evidence-root
```

`-` can be used for `--evidence` (the gate reads the report JSON from
stdin; tested by `test_v2_d09_gate_reads_evidence_from_stdin`). Gate exit codes
are `0` for `PASS`, `1` for `FAIL`/`INCOMPLETE`, and `2` for `BLOCKED`. `build_accounting_evidence`
in the Python module builds a complete report from supported lifecycle
builders, including the sealed build, an independently checkpointed copy, a
separately rebuilt identical pair, and the paired `VACUUM INTO` measurements.
The module exports schema constants:

- accounting report: `agenturm-storage-v2-archive-accounting/1`;
- reclamation report: `agenturm-storage-v2-archive-reclamation/1`;
- recovery report: `agenturm-storage-v2-archive-recovery/1`;
- lifecycle attestation: `agenturm-storage-v2-archive-lifecycle/1`;
- binding, attribution, reconciliation, and gate summaries: their respective
  `agenturm-storage-v2-archive-*/1` schemas.

### Layout inventory: raw length and allocation are separate

Every regular file in a layout directory is inventoried recursively and counted
once. Each entry records its relative `path`, `role`, raw `raw_bytes`
(`st_size`), filesystem `allocated_bytes` (`st_blocks * 512`), `sha256`, and
`nlink`. The report keeps separate totals for `raw_bytes` and
`allocated_bytes`, plus role subtotals and ordered `sidecars`. Main database,
`-wal`, `-shm`, `-journal`, sidecar SQLite files, locators, blocks, indexes,
replay and other files are included; nothing is silently omitted. Symlinks,
non-regular files, hard-linked files (`nlink != 1`), and inode aliases are
rejected. A missing allocation count is not invented or replaced with raw
length. `included_once` is true and `double_counted` is false.

Raw length and block allocation can legitimately differ by a page. The D08R
baseline file has raw length 12,857,344 bytes and current-filesystem allocation
12,861,440 bytes (one additional 4,096-byte block), while its archive file is
14,409,728 bytes for both. The D09 inventory reports both values rather than
conflating them.

### Binding facts and source protection

Each arm's inspection binds its report to the `candidate_sha`, `fixture`,
`fixture_digest`, SQLite `page_size`, `journal_mode`, `sqlite_version`,
`schema_version`, `user_version`, integrity result, main-database `sha256`,
and any `agenturm_store_meta` fixture/logical digests. The top-level binding
carries the paired fixture digest and per-arm bindings; `validate_binding`
rejects malformed SHAs/digests, mismatched fixture digests, missing required
fields, and expected-binding disagreements. When the database stores no
fixture digest (the reproduced D08R databases store none), the caller must
supply one; `meta_fixture_digest` is `null`, `meta_matches_fixture_digest` is
`null`, and the external supplied digest remains bound in the report. When the
database does store one, it must match the supplied digest.

No source artifact is opened writable or by SQLite. Source files are read
only for hashing/copying (`rb`); SQLite inspection, `PRAGMA` queries, and
`VACUUM INTO` all run against private disposable copies under a scratch
workspace. Each measurement records `source_unchanged`, `source_hashes` (a
map of relative layout path to SHA-256 from the after-inventory), a
`writable_source_opens: 0` design invariant (the source is only opened
read-only for hashing/copying, not a kernel counter), `inspection_copy_used`,
and a before/after source inventory comparison. The source inventory is
re-read after the operation and must remain unchanged.

### SQLite dbstat attribution, including indexes

Attribution uses `dbstat` joined to `sqlite_schema` by object name, grouped by
`sqlite_schema.tbl_name`. Automatic indexes are included even though their
`sqlite_schema.sql` is null. An object with no known owner is reported as
`unknown_ownership` and fails attribution; duplicate dbstat/schema objects
fail; a missing `dbstat` virtual table is explicit (`missing_dbstat: true`,
status `INCOMPLETE`) rather than treated as zero. SQLite's own `sqlite_schema`
and `sqlite_sequence` objects are classified as known structural-internal live
bytes, not unknown ownership.

The locator family is attributed to the locator table and its three explicit
or automatic indexes:

- `agenturm_v4_observation_locators` table (row payload/primary B-tree);
- `agenturm_v4_observation_locators_by_sequence` explicit index;
- `agenturm_v5_active_locators_by_owner_time` partial V5 owner-time index;
- `sqlite_autoindex_agenturm_v4_observation_locators_2` slot-uniqueness
  `UNIQUE(block_id, record_ordinal)` autoindex.

The legacy Rust `attribute_database` prefix rule (`name.starts_with(
"agenturm_v4_observation_locators")`) includes the table and sequence index
but omits the V5 owner-time index and the slot-uniqueness autoindex. D09 keeps
`legacy_rust_prefix_bytes` for comparison and reports both omitted index
objects under `omitted_index_objects` and `omitted_index_bytes`. Each locator
index summary carries `present`, `attributed_to_locator`, `origin`, `bytes`,
and `pages`; missing owner-time, slot-uniqueness, or sequence index fails
`v2_d09_indexes`. Replay and blob component attribution remains separate, and
every logical component is marked `included_in_physical_total: false`.
Logical pages/components are never added to physical disk totals.

### Reconciliation and physical totals

Reconciliation checks both equations independently:

```text
page_count = live_dbstat_pages + freelist_pages + structural_overhead_pages
main_raw_bytes = live_dbstat_bytes + freelist_bytes + structural_overhead_bytes
```

`live_dbstat_bytes` is the `dbstat` sum, including structural-internal pages;
`freelist_bytes = freelist_count * page_size`; structural overhead is the
non-page rounding/header residual (zero for the reproduced pair). It also
records physical layout raw/allocated bytes from the independent inventory,
marks free pages as not disk savings (`freelist_is_disk_savings: false`), and
asserts that logical/components, pages, and freelist are not included in the
physical total. It also checks that the attribution's `live_pages` equals the
measured `dbstat.total_pages` when dbstat is available. Missing dbstat makes
reconciliation `INCOMPLETE`; an equation mismatch fails it.

### Reclamation: VACUUM INTO on disposable copies only

`vacuum_into_copy` copies a layout's main database to a private scratch
workspace, verifies the copy, and runs `VACUUM INTO` on a writable connection
to that disposable copy only. The original layout is never opened by SQLite
and is re-hashed/re-inventoried afterward. The vacuumed output is inspected
in the same way and must report:

- `freelist_pages == 0`, integrity `ok` for both input and vacuumed copies, and
  `journal_mode` recorded for both (the reproduced `VACUUM INTO` output is
  `delete`);
- A03 public parity: the public snapshot digest over non-SQLite tables,
  rows, columns, schema, and meta content is identical before and after, and
  per-object row counts match; parity or integrity mismatch makes the
  reclamation `FAIL`;
- separate raw and allocated reclaimed bytes for the main database, with
  free pages never counted as reclaimed disk savings
  (`free_pages_are_disk_savings: false`), plus `reclaimed.whole_layout`
  recording whole-layout input/output/reclaimed raw and allocated totals and
  sidecar subtotals for every regular file in the layout;
- `elapsed_ms`, free space before/after, peak temporary disk usage sampled at
  approximately 5 ms from the scratch workspace (raw and allocated), and the
  temporary workspace path/removal state. SQLite inspection and `VACUUM INTO`
  connections redirect `PRAGMA temp_store_directory` to
  `workspace/sqlite-temp` and record `sqlite_temp_directory`;
  `sqlite_temp_store_redirected` starts `false` and is set `true` only after
  the main connection's temp-directory redirect succeeds, and complete
  reclamation evidence requires `true`. Peak temporary disk is
  workspace-scoped: it samples all regular files under the scratch workspace,
  including redirected SQLite temp files, not unrelated host temp files. The
  workspace is removed only when integrity, parity, and source checks pass;
  a validation-failed `INCOMPLETE` record retains the workspace with
  `workspace_preserved: true` and `partial_evidence_preserved: true`;
- preserved evidence on interruption, validation failure, or preflight
  free-space failure: status `INCOMPLETE`, `complete: false`,
  `partial_evidence_preserved: true`, interruption `kind`/`phase`/`reason`,
  source layout unchanged, and the partial workspace retained. Tested cases
  are disk-full preflight (free-space override zero, before VACUUM),
  cancellation during VACUUM via a progress handler (SQLite `interrupted`, no
  output database), and source change during VACUUM detected by the
  before/after source hashes and inventory.

`recover_interrupted_reclamation(evidence, workroot, evidence_path=None)`
validates preserved interrupted evidence without rewriting it: it requires
status `INCOMPLETE`, `workspace_preserved: true`, an existing workspace and a
recorded source inventory. It inventories the workspace, reopens any preserved
`input` (required integrity `ok`) and `vacuumed` database read-only through
inspection copies, compares the current source layout signature with the
inventory recorded before interruption, and only if validation passes reruns a
fresh `VACUUM INTO` from the original source layout. The recovery report
(schema `agenturm-storage-v2-archive-recovery/1`) records `RECOVERED` or
`INCOMPLETE`, `workspace_sqlite_checks`, `workspace_validated`,
`source_unchanged_since_interruption`, `restarted`, the fresh `reclamation`
result, interruption/recovery peak and elapsed accounting, and `failure`.
Recovery peak temporary disk spans the preserved workspace, recovery
validation scratch, and fresh reclamation workspace; the report records
separate raw/allocated recovery peaks, preserved-workspace byte fields, and a
`recovery_scope` label. When workspace validation and source-change checks
both fail, `failure.reason` preserves both reasons. Recovery does not resume
or reuse a partial `VACUUM INTO` output, leaves the interrupted evidence
`INCOMPLETE`, and preserves the workspace. Tested cases recover after
cancellation, reject a source changed since interruption, and preserve both
reasons when workspace validation and source change fail together.

### Supported lifecycle and comparison stages

The gate requires evidence produced by the real supported lifecycle, not a
hand-vacuumed or cherry-picked pair. `evaluate_accounting_evidence` rejects
`hand_vacuumed: true`, `cherry_picked: true`, missing `supported`, missing
producer identity, missing lifecycle, incomplete stages, or missing stage
comparison. `build_accounting_evidence` obtains artifacts from builders in
this order:

1. **`sealed`** — the builder's stopped, checkpoint-and-closed store layout.
2. **`post_checkpoint`** — a copied arm layout whose main database receives an
   explicit `PRAGMA wal_checkpoint(TRUNCATE)` on a separate disposable copy,
   recording `busy`, `log_frames`, and `checkpointed_frames`.
3. **`rebuilt`** — a fresh, separately constructed pair from the same
   deterministic builders, without copying the sealed database.

For each arm it records main-database SHA-256, public snapshot digest, schema
and meta digests, and quiescence at every stage. The two arms must share the
same fixture binding; each arm's three stages must have identical main SHA,
public digest, schema/meta and quiescence. Paired fixture metadata must be
present: sealed baseline and archive `meta_fixture_digest` values must be
non-null, equal to each other, and equal to the report's `fixture_digest`;
missing or mismatched metadata fails lifecycle rather than bypassing the
fixture binding. It then runs the
disposable-copy `VACUUM INTO` reclamation comparison for both arms at every
stage and records the stage comparison (`all_identical`) and lifecycle
pairing result (`paired_fixture_identical`). Missing or differing stage
artifacts fail or block the lifecycle check; the gate never substitutes a
different stage.

### Gate checks and precedence

`evaluate_accounting_evidence` emits six checks:

- `v2_d09_binding`: candidate/fixture/digest/SQLite/page/journal/meta binding
  and source-protection facts;
- `v2_d09_inventory`: every layout file and sidecar, separate raw/allocated
  totals, no links/duplicates, and physical total inclusion once;
- `v2_d09_indexes`: dbstat availability, grouped attribution, all locator
  indexes including autoindexes, unknown/duplicate/missing detection, and
  reconciliation;
- `v2_d09_lifecycle`: supported producer attestation, sealed/post-checkpoint/
  rebuilt stages, identical arm identity across stages, paired fixture, and
  reusable evidence fields;
- `v2_d09_reclamation`: complete reclamation, parity/integrity and
  whole-layout accounting results for every stage/arm. Common invariants
  (schema, status contradictions, disposable-copy target, writable source
  opens, source hashes/inventory unchanged, free-page flag) are checked on
  incomplete records too. Incomplete records that still carry completed
  integrity, parity, or measurement evidence have those integrity/parity/
  whole-layout arithmetic checks enforced rather than skipped; partial records
  without that evidence remain `INCOMPLETE`. Complete records additionally
  require `sqlite_temp_store_redirected: true` and
  `workspace_preserved: false`. Any reclamation violation yields `FAIL`
  whenever reclamation failures are non-empty; otherwise any incomplete entry
  yields `INCOMPLETE`, then missing evidence yields `BLOCKED`, else `PASS`.
  An incomplete entry
  cannot downgrade another entry's failure;
- `v2_d09_physical`: independent allocated-byte ceiling
  `archive_allocated_bytes * 100 <= baseline_allocated_bytes * 30`, with no
  float boundary rounding (exact ceiling boundary tested).

Overall status precedence is `FAIL` > `INCOMPLETE` > `BLOCKED` > `PASS`.
If `artifact_root` is supplied, the gate re-inventories every stored layout
and re-measures the sealed layouts' binding/attribution/reconciliation against
the stored report; source artifacts are again only read/hashed/copied. Missing
evidence is labeled `BLOCKED`, never zero; incomplete runs are labeled
`INCOMPLETE` and never `PASS`.

## Reproduced existing D08R evidence

Source: `/tmp/opencode/d08r-qualification-v5-20261222-final`, read-only,
candidate `e96312b62f6545b1a4c4c56b4de55152e4f470ab`, fixture `tool-heavy`
(20,000 events, 200 blocks). The recorded `d08-evidence.json` is schema
`agenturm-storage-v2-archive-evidence/3` with `qualification_status: FAIL`.
The D08R evidence does not store a fixture digest in the databases; the D09
measurement binds the supplied `official_a01_logical_sha256` from the recorded
archive attestation:
`dcc4c3f5c2007dc2bcb97f2fcc932023d751c0092ddbf691a64cc09df58c1f37`.

### Sealed allocation, DB facts, and the original failure

| Quantity | Baseline | Archive |
|---|---:|---:|
| Raw `st_size` | 12,857,344 | 14,409,728 |
| `st_blocks * 512` | 12,861,440 | 14,409,728 |
| `page_size` | 4,096 | 4,096 |
| `page_count` | 3,139 | 3,518 |
| `freelist_count` | 0 | 1,544 |
| `freelist_count * page_size` | 0 | 6,324,224 |
| `dbstat` live bytes / pages | 12,857,344 / 3,139 | 8,085,504 / 1,974 |
| Structural-internal live (`sqlite_schema` + `sqlite_sequence`) | 28,672 (7 pages) | 40,960 (10 pages) |
| `journal_mode` | `wal` | `wal` |
| `PRAGMA integrity_check` | `ok` | `ok` |
| Public snapshot digest | `6b25730e6f0668a2f36c959bb345b860315b81d049bdc782188ea29b57610bb3` | `971b9a186db389919f5ecff3db597fcffe8a21acfbb5eac224ff5ee9c33dc7fb` |

The physical ceiling result is a **failure**: archive allocation 14,409,728
exceeds baseline allocation 12,857,344 (raw) and 12,861,440 (current FS
allocated) by a ratio of `1.120739` (using the recorded baseline allocation
from D08R) or `1.120382` (using the current filesystem baseline allocation).
The D08R checksums/evidence recorded baseline allocation as 12,857,344 equal
to raw length; the current filesystem allocates 12,861,440, one extra 4,096
byte block. This one-page difference is why the recomputed ratio differs at
the sixth decimal and is not missing data. Both ratios exceed the D08 `0.30`
ceiling. `PRAGMA integrity_check` passes and the A03 public parity check inside
`VACUUM INTO` passes; neither changes the physical failure.

### Archive dbstat attribution and index-accounting fix

Archive dbstat rows grouped by `sqlite_schema.tbl_name` (pages and bytes):

| Object / group | Pages | Bytes | Component |
|---|---:|---:|---|
| `agenturm_v4_observation_locators` (table) | 971 | 3,977,216 | locator |
| `agenturm_v4_observation_locators_by_sequence` | 183 | 749,568 | locator |
| `agenturm_v5_active_locators_by_owner_time` | 292 | 1,196,032 | locator |
| `sqlite_autoindex_agenturm_v4_observation_locators_2` | 197 | 806,912 | locator (slot uniqueness) |
| **Locator component total** | **1,643** | **6,729,728** | **83.23% of live** |
| `agenturm_evidence_blocks` | 235 | 962,560 | blob |
| `agenturm_evidence_blocks_by_owner` | 7 | 28,672 | blob |
| **Blob component total** | **242** | **991,232** | |
| `agenturm_v3_replay_blocks` + replay manifest/overflow | 3 | 12,288 | replay |
| **Replay component total** | **3** | **12,288** | |
| `sqlite_schema` + `sqlite_sequence` | 10 | 40,960 | structural internal |
| Other user schema tables/indexes (each 1–4 pages) | 76 | 311,296 | other schema objects |
| **Live dbstat total** | **1,974** | **8,085,504** | |

Reconciliation for the archive:

```text
page_count:       3,518 = 1,974 live + 1,544 freelist + 0 structural overhead
main_raw_bytes:  14,409,728 = 8,085,504 + 6,324,224 + 0
component sum:    7,733,248 = 6,729,728 locator + 991,232 blob + 12,288 replay
```

The legacy Rust D08R `attribute_database` reported locator bytes `4,726,784`
(table 3,977,216 + sequence index 749,568), blob `991,232`, and replay `12,288`.
It omitted the V5 owner-time index (1,196,032) and the slot-uniqueness
autoindex (806,912), totaling **2,002,944 bytes** (13.90% of the archive
file). The corrected D09 locator attribution is **6,729,728 bytes**, and both
omitted indexes are explicitly listed as attributed to the locator table.
Logical attribution does not add bytes to the physical total: the physical
archive total remains 14,409,728 bytes from the layout inventory, and the
6,324,224 free bytes remain on disk before reclamation.

### D09 gate result on reproduced D08R evidence

| Check | Result | Reason |
|---|---|---|
| `v2_d09_binding` | PASS | candidate/fixture/digest/page/journal/SQLite/meta binding validated; source unchanged; writable source opens 0 |
| `v2_d09_inventory` | PASS | complete recursive layout inventory, raw/allocated separate, sidecars counted once |
| `v2_d09_indexes` | PASS | dbstat available; all locator indexes attributed, including owner-time and slot autoindex; reconciliation exact |
| `v2_d09_lifecycle` | BLOCKED | only sealed stage present; missing supported lifecycle attestation, post-checkpoint/rebuilt stages, and in-database fixture metadata |
| `v2_d09_reclamation` | BLOCKED | only sealed pair supplied; missing post-checkpoint and rebuilt reclamation comparisons |
| `v2_d09_physical` | FAIL | archive 14,409,728 > 30% ceiling; ratio 1.120382 (1.120739 against recorded baseline allocation) |
| **Overall** | **FAIL** | physical failure; lifecycle/reclamation incomplete/blocked; no qualification |

The reproduced evidence is therefore preserved as a failed, incomplete
D08R qualification artifact, not promoted to passing evidence.

### Measured physical reclamation (VACUUM INTO on copies)

Both sealed arms were copied into a private scratch workspace; SQLite 3.45.1
(the Python `sqlite3` runtime) ran `VACUUM INTO` on the copies only. A
cross-check with Rust `libsqlite3-sys` bundled SQLite 3.50.2 produced the same
output raw sizes on identical inputs. Source layouts were not opened by SQLite
and their hashes/inventories were unchanged.

| Quantity | Baseline | Archive |
|---|---:|---:|
| Input main raw / allocated | 12,857,344 / 12,861,440 | 14,409,728 / 14,409,728 |
| Vacuumed output raw / allocated | 11,128,832 / 11,128,832 | 7,360,512 / 7,360,512 |
| Reclaimed raw / allocated | 1,728,512 / 1,732,608 | 7,049,216 / 7,049,216 |
| Savings vs input raw | 13.44% | 48.92% |
| Output pages / freelist | 2,717 / 0 | 1,797 / 0 |
| Output journal mode | `delete` | `delete` |
| Integrity input / output | `ok` / `ok` | `ok` / `ok` |
| A03 public parity | PASS | PASS |
| Peak temporary disk observed | 35,115,008 bytes | 29,130,752 bytes |
| Elapsed (one observed run) | 1,899.9 ms | 1,658.5 ms |
| Free space before / after | 90,272,714,752 / 90,272,296,960 | 90,272,747,520 / 90,272,739,328 |
| Free pages counted as disk savings | false | false |

The table above shows main-database reclaimed deltas. Each reclamation record
also reports `reclaimed.whole_layout` with whole-layout input/output/reclaimed
raw and allocated totals and sidecar subtotals; the D08R pair has no extra
sidecar bytes beyond the measured layout totals. The `VACUUM INTO` outputs are
deterministic for these inputs in the measured
setup; `freelist_count` becomes zero and all 1,544 archive free pages
(6,324,224 bytes) are removed from the output file, which accounts for the
archive's large raw reduction. `peak` and `elapsed` and free-space counters
are host/timing dependent and are recorded, not used as pass thresholds. The
temporary workspace is removed after complete measurements; incomplete runs
preserve the workspace and partial report.

## Prior ticket diagnostic numbers and discrepancy

The D08R ticket's earlier diagnostic record reports the same 20,000-event,
200-block tool-heavy fixture with offline `VACUUM INTO` on both arms at
7,983,104 / 12,857,344 bytes (37.91% savings). It also reports prototype
layouts: lookup-only 3,698,688 bytes (71.23% savings), inline replay 3,592,192
bytes (72.06%), and inline replay plus per-event time index 4,661,248 bytes
(63.75%). All 20,000 locator records round-tripped in those diagnostics, but
the layouts did not prove equivalent constraints, reads, replay, permissions
or recovery, and no prototype qualifies D08R.

D09's reproducible measurement is 7,360,512 bytes for the archive
`VACUUM INTO` output and 11,128,832 bytes for the baseline output under both
Python SQLite 3.45.1 and Rust SQLite 3.50.2. The ticket's 7,983,104 /
12,857,344 pair is not reproduced by the measured procedure; the ticket's
baseline value equals the sealed baseline raw size, and the archive output
differs by 622,592 bytes. The evidence records the exact SQLite version,
procedure, input hashes, and output stats so D12U/T or D14 can reconcile the
difference rather than cherry-picking a favorable number. This review makes no
claim that a prior prototype or repack number qualifies any format.

## Reusable evidence fields for D12U/T and D14

The report includes a `reusable_evidence_fields` object so downstream
consumers do not parse prose or invent parallel fields:

- `binding`: `candidate_sha`, `fixture`, `fixture_digest`, per-arm
  `database_sha256`, `page_size`, `journal_mode`, `sqlite_version`,
  `schema_version`, `user_version`, `integrity`, and meta digest fields;
- `inventory`: per-stage/arm layouts with files, roles, raw vs allocated
  totals, sidecars, hashes, `included_once`/`double_counted`;
- `attribution`: grouped objects, locator index summaries, component
  attribution with `included_in_physical_total: false`, missing/unknown/
  duplicate objects, legacy prefix comparison and omitted index bytes;
- `reconciliation`: live/freelist/structural page and byte equations, physical
  layout totals, and flags for free pages/logical components not added;
- `reclamation`: per-stage/arm main-database input/output raw+allocated,
  reclaimed bytes and `whole_layout` input/output/reclaimed totals and sidecar
  subtotals, free pages removed, integrity and public parity digests/row
  counts, interruption/free-space/elapsed/peak-temp fields, SQLite temp
  redirect fields, and workspace state. Interrupted evidence can be passed to
  `recover_interrupted_reclamation`, whose report records workspace validation,
  source-change detection, restart status, recovery peak/elapsed values, the
  recovery peak scope, and combined failure reasons.

D12U/T can consume binding, inventory, attribution, reconciliation, and
reclamation fields directly; D14 can consume the lifecycle producer identity,
stage comparison, and all stage/arm reclamation records for supported-runner
integration. No live provider history or operator data is used by the tests or
measurements.

## Validation

Red control before implementation: with `scripts/test_v2_d09_accounting.py`
present and `scripts/storage_v2_archive_accounting.py` absent, discovery
failed with `ImportError: Failed to import test module:
test_v2_d09_accounting` / `ModuleNotFoundError: No module named
'storage_v2_archive_accounting'` (1 test collected, errors=1). After
implementation, the named tests are:

- `test_v2_d09_allocation` (and `..._distinguishes_one_page_raw_allocation`,
  `..._binds_facts_and_never_writes_source`) — 3 tests;
- `test_v2_d09_indexes` (and `..._missing_dbstat_unknown_and_duplicates_fail`)
  — 2 tests;
- `test_v2_d09_reclaim` (and `..._compares_sealed_checkpoint_rebuilt_pairs`,
  `..._red_control_fails_physical_gate_with_free_pages`,
  `..._gate_rejects_hand_vacuumed_cherry_picked_and_bad_evidence`,
  `..._reports_whole_layout_with_sidecar_delta`) — 5 tests;
- interruption/recovery: `test_v2_d09_interruption` (and
  `..._cancellation_mid_vacuum_preserves_source`,
  `..._vacuum_detects_source_change_during_run`,
  `..._recover_preserved_workspace_after_interruption`,
  `..._recover_rejects_source_changed_since_interruption`,
  `..._recover_preserves_workspace_and_source_change_failure_reasons`) — 6
  tests;
- gate: `test_v2_d09_gate_exact_thirty_percent_ceiling_boundary`,
  `..._gate_prefers_failure_over_incomplete_and_checks_incomplete_entries`,
  `..._gate_reads_evidence_from_stdin`,
  `..._gate_rejects_tampered_stored_artifact`,
  `..._gate_rejects_validation_failures_in_incomplete_entries`,
  `..._gate_requires_paired_fixture_metadata_and_whole_layout`,
  `..._gate_requires_sqlite_temp_store_redirect_on_complete_entries` — 7
  tests.

Commands and observed results:

```sh
python3 -B -m unittest discover -s scripts -p "test_v2_d09_*.py" -v
# Ran 23 tests in 12.621s -- OK

python3 -B -m unittest discover -s scripts -p "test_v2_d08_*.py" -v
# Ran 12 tests in 0.323s -- OK

git diff --check
# clean (no output)
```

The D08 gate and its tests were run unchanged and still pass. The synthetic
red controls include a deliberately over-the-ceiling archive with free pages
(physical FAIL while reclamation is COMPLETE), the exact ceiling boundary and
one byte over it, mutations that reject hand-vacuumed, cherry-picked,
missing-lifecycle, missing paired fixture metadata, incomplete-reclamation,
failure-plus-incomplete classification, tampered whole-layout totals,
tampered stored artifacts, unattributed-index, modified-inventory, and
bad-binding reports, detection of a source changed during vacuum,
validation failures retained inside incomplete reclamation entries, missing
SQLite temp-store redirect on complete entries, and preserved-workspace
recovery with source-change rejection and combined failure reasons. No tests
were weakened.

## Limitations and open risks

- **No real supported lifecycle pair exists yet in D09.** The real D08R
  evidence has only sealed snapshots; D09's supported lifecycle builder is
  exercised by synthetic tests. D14 must connect the actual candidate runner
  to produce sealed, post-checkpoint, and separately rebuilt arm artifacts and
  a producer attestation before any fixture can pass lifecycle/reclamation
  checks.
- **No format is selected or qualified.** This review measures and accounts
  for the failed D08R pair and synthetic controls only. It does not implement
  an archive format, approve a layout, or establish D08R qualification.
- **Fixture digest binding is external for D08R.** The D08R databases do not
  store a fixture digest; the report binds the recorded
  `official_a01_logical_sha256` and marks in-database metadata as absent
  (`null`), so the binding evidence is only as trustworthy as that supplied
  record. The gate's lifecycle check requires paired non-null in-database
  fixture metadata matching the report digest, so the real D08R sealed-only
  evidence also lacks the metadata required to pass lifecycle.
- **Reclamation size differs from the prior ticket diagnostic.** Reproduced
  `VACUUM INTO` sizes are 7,360,512 / 11,128,832 bytes, not 7,983,104 /
  12,857,344; the reason is not established by the available evidence (pinned
  SQLite versions agree in the cross-check). D12U/T or D14 should reconcile
  the original procedure before comparing archive designs on reclaimed size.
- **Timing, free-space, and peak-disk samples are host-dependent.** Peak
  temporary disk is workspace-scoped for reclamation and spans the preserved
  workspace, validation scratch, and fresh reclamation workspace for recovery
  (SQLite temp is redirected under the scratch workspace); it is sampled
  every ~5 ms, so it may miss a sub-interval peak and does not measure
  unrelated host temporary usage. Elapsed times vary with host load. These
  fields are evidence, not pass thresholds.
- **Recovery is an explicit validation-and-restart operation.** It reopens
  preserved workspace databases read-only, rejects source changes and reruns a
  fresh disposable-copy `VACUUM INTO`; it does not resume or reuse a partial
  output and is not an automatic process-crash supervisor. Recovery is
  exercised by synthetic tests, not by the real D08R evidence.
- **D08R synthetic lifecycle tests are not A06 qualification.** Their passing
  status proves the gate's accounting, rejection, parity, and interruption
  behavior only; the seven real fixtures and Rust safety/decode results remain
  required for D08.
