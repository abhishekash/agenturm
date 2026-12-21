# D08 archive footprint and integrity gate

**Current result: BLOCKED.** The gate and synthetic controls are implemented,
but this worktree contains no agreed A06 V1 baseline copies or D08 compressed
V2 archive fixture copies. It therefore has no actual archive ratios. Safety
also lacks candidate-bound Rust test results. Test-only sparse and continuous
V5 measurements are now available, but numeric ceilings still need owner
approval and candidate-bound evidence packaging. Missing evidence is reported
as `BLOCKED`; it is not treated as zero, and it cannot produce an overall
`PASS`.

## Method

Run `scripts/storage_v2_archive_gate.py` with an explicit JSON evidence bundle
and an artifact root containing disposable copies of both arms:

```sh
python3 scripts/storage_v2_archive_gate.py \
  --evidence /path/to/d08-evidence.json \
  --artifact-root /path/to/d08-artifacts
```

The evidence schema is `agenturm-storage-v2-archive-evidence/2`. The required
set is the seven full A01 families from `storage_v2_baseline.py`: `tiny`,
`standard`, `large`, `tool-heavy`, `telemetry-heavy`, `payload-heavy`, and
`long-id`. Each family needs a V1 `baseline` layout and a compressed V2
`archive` layout. Paths are relative to the artifact root; layouts are
independently scanned and hashed.

The gate reuses `storage_v2_compare.inventory_layout` and the bounded layout
preflight from `storage_v2_compact_gate.py`. It inventories every regular file
under each layout, recursively, so the main database, `-wal`, `-shm`,
`-journal`, companion sidecar databases, indexes, blocks, and other files are
counted once. Links and hard-link aliases are rejected. The qualification
measure is **filesystem-allocated bytes** (`st_blocks * 512`), not apparent
file size; an unavailable allocation count is BLOCKED. Logical SQLite page or
component attribution is not added a second time to the physical file total.

The existing compact gate's ratio helper encodes a different 40% reduction
threshold. D08 keeps its integer validation and cross-multiplication discipline
but applies the requested limit directly:

```text
archive_allocated_bytes * 100 <= baseline_allocated_bytes * 30
```

No floating-point boundary rounding is involved. Every one of the seven full
fixtures must meet the ceiling independently.

### Equivalent quiescence

Before measuring either arm, the producer must be stopped, every SQLite
connection closed, and a truncating WAL checkpoint completed. Each arm must
carry `quiescence.store_stopped`, `quiescence.connections_closed`, and
`quiescence.checkpointed`, all explicitly `true`. A missing claim is BLOCKED;
an explicit `false` is FAIL. The gate independently reads the WAL header and
file length and fails if any WAL frame or partial frame remains. A non-empty
rollback journal also fails. The zero-frame WAL/sidecar files, when present,
remain in the allocation inventory. This prevents a live or non-equivalently
checkpointed store from being measured as a smaller archive.

### Named checks

- **`v2_d08_size`** — independently inventoried allocated-byte ratio for every
  agreed fixture, with a maximum ratio of `0.30`.
- **`v2_d08_overhead`** — the V2 accounting must reconcile its total to the
  independent archive inventory and report locator, replay, and BLOB byte
  attribution against the inventoried main-database digest. Each component
  must be marked included in the total. These logical attributions describe
  bytes already resident in the database; they are not added a second time.
  Removing either locator or replay inclusion fails. The payload-heavy fixture
  must report nonzero BLOB bytes.
- **`v2_d08_safety`** — consumes outcomes for existing Rust checks, not new
  Python substitutes: privacy (`v2_d07_access`), backup/restore parity
  (`v2_d07_mixed`), and corrupt archive rejection (`v2_d07_corrupt`). Any
  failed outcome fails this check. Missing candidate-bound results blocks it.
- **`v2_d08_decode`** — requires measurements for sparse and continuous
  workloads: locator work units, SQLite VM steps, pager page acquisitions,
  separately reported pager-cache misses, retained decoded uncompressed bytes,
  numeric ceilings, and an owner approval reference. Locator work units are the
  sum of raw locator visits, latest-revision probes, and revalidation probes.
  Pager page acquisitions are `SQLITE_DBSTATUS_CACHE_HIT` plus
  `SQLITE_DBSTATUS_CACHE_MISS`, sampled on the connection; misses are not
  physical disk I/O, and attached-database pagers are aggregated. Retained
  decoded uncompressed bytes are payload bytes kept in the bounded decoded
  block cache, not process RSS or allocator overhead. Exceeding a ceiling fails;
  absent instrumentation or owner approval blocks it. No bounds are inferred
  from timing or fixture size.

The summary prints the per-fixture allocated-byte ratio and all four check
statuses. Overall status is `FAIL` if any check fails, otherwise `BLOCKED` if
any check is blocked, and only `PASS` if all four pass. The process exits 0,
1, or 2 for those respective outcomes.

## Results obtained

No D08 evidence bundle or fixture layout paths were present in this worktree.
Consequently, no actual V1/V2 allocated-byte ratio was measured. These are the
missing inputs for `v2_d08_size`:

| Fixture | Required baseline input | Required archive input | Result |
|---|---|---|---|
| `tiny` | `fixtures.tiny.baseline.layout`, `.database`, `.quiescence` | `fixtures.tiny.archive.layout`, `.database`, `.quiescence` | BLOCKED |
| `standard` | `fixtures.standard.baseline.layout`, `.database`, `.quiescence` | `fixtures.standard.archive.layout`, `.database`, `.quiescence` | BLOCKED |
| `large` | `fixtures.large.baseline.layout`, `.database`, `.quiescence` | `fixtures.large.archive.layout`, `.database`, `.quiescence` | BLOCKED |
| `tool-heavy` | `fixtures.tool-heavy.baseline.layout`, `.database`, `.quiescence` | `fixtures.tool-heavy.archive.layout`, `.database`, `.quiescence` | BLOCKED |
| `telemetry-heavy` | `fixtures.telemetry-heavy.baseline.layout`, `.database`, `.quiescence` | `fixtures.telemetry-heavy.archive.layout`, `.database`, `.quiescence` | BLOCKED |
| `payload-heavy` | `fixtures.payload-heavy.baseline.layout`, `.database`, `.quiescence` | `fixtures.payload-heavy.archive.layout`, `.database`, `.quiescence` | BLOCKED |
| `long-id` | `fixtures.long-id.baseline.layout`, `.database`, `.quiescence` | `fixtures.long-id.archive.layout`, `.database`, `.quiescence` | BLOCKED |

| Check | Result | Exact blocker |
|---|---|---|
| `v2_d08_size` | BLOCKED | No baseline/archive layout, database path, quiescence record, or allocated-byte measurement for any agreed full fixture. |
| `v2_d08_overhead` | BLOCKED | No V2 archive accounting for any fixture: `accounting.total_allocated_bytes` and `accounting.components.locator`, `.replay`, and `.blob` (bytes, inclusion, and main-database digest). |
| `v2_d08_safety` | BLOCKED | No candidate SHA and no Rust outcomes for `v2_d07_access`, `v2_d07_mixed`, or `v2_d07_corrupt`. The Rust checks exist, but this gate run has no candidate-bound results. |
| `v2_d08_decode` | BLOCKED | Sparse and continuous Rust work measurements exist, but owner-approved numeric ceilings and an approval reference are pending. The measurements are test-only and are not candidate-bound release evidence. |

### Test-only V5 bounded-read measurements

`cargo test -p agenturm-store --test v2_d05_tiered_history v2_d08_decode_bounds
-- --nocapture` runs the sparse and continuous cases against an independent
file-backed synthetic archive. Each case opens a fresh connection after the
archive is built. The sparse query returns four matching records while scanning
256 locators; the continuous query returns the first 16 records plus one
look-ahead record. The counters are connection-wide SQLite pager-cache
acquisitions, not operating-system or device I/O.

| Workload | Locator visits | Latest-revision probes | Revalidation probes | Total locator work units | VM steps | Pager page acquisitions (hits + misses) | Cache misses | Decoded uncompressed bytes | Proposed locator ceiling | Proposed VM ceiling | Proposed pager-acquisition ceiling | Proposed decoded-byte ceiling |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Sparse | 260 | 4 | 4 | 268 | 29,279 | 1,696 | 32 | 41,472 | 536 | 65,536 | 4,096 | 98,304 |
| Continuous | 34 | 17 | 17 | 68 | 27,995 | 877 | 19 | 20,736 | 136 | 65,536 | 2,048 | 49,152 |

The proposed values use a 2× margin for locator work and decoded bytes, and
round VM/page ceilings up to convenient powers of two. They are proposals only;
the evidence must not include an `approval_ref` until the owner approves them.
These synthetic measurements do not establish production-device I/O or process
peak memory.

Synthetic test layouts exercise the inventory and gate controls only; they are
not A06 or D08 fixture measurements and are not represented as archive savings.
In particular, the tests demonstrate a passing synthetic 0.25 size control and
a deliberately failing 0.50 control, plus failing locator/replay omission
controls. Those test values do not qualify a real store.

## Validation

```sh
python3 -m unittest discover -s scripts -p "test_v2_d08_*.py" -v
python3 -m unittest discover -s scripts -p "test_benchmark_macos_cockpit.py" -v
git diff --check
```

The Rust integrity checks and any decode instrumentation must be run against
the exact candidate and supplied as evidence before this review can move beyond
BLOCKED. No operator data, provider histories, or production homes are needed
or accepted by this gate.
